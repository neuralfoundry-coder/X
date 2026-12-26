//! 배치 저장·적용 (specs/02 §4.7). 이름 있는 배치는 설정 디렉터리의 `layouts.toml`에,
//! 디스플레이 구성별 자동 기억은 상태 저장소에 둔다. 실제 창 제목은 저장하지 않는다 (§12).

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::Instant;
use x_core::{CmdResult, CommandError, Done, Feedback, Invocation, Undo};
use x_i18n::LocalizedText;
use x_pal::{Display, Rect, WindowId, WindowInfo};
use x_viewmodel::{ControlVm, SettingRowVm, SettingSectionVm};

use crate::config::title_matches;
use crate::geom::{Edge, Position, push_inside};
use crate::{CYCLE_TOL, Inner, MODULE_ID, best_display, refusal};

/// 디스플레이 구성별 자동 기억의 예약 이름 (FR-WIN-076).
pub const AUTO: &str = "auto";
const AUTO_KEY: &str = "auto_layouts";
const AUTO_KEEP_DAYS: i64 = 90;
/// 창 이동이 멎고 이만큼 지나면 현재 배치를 다시 읽는다.
const AUTO_QUIET: Duration = Duration::from_secs(2);

/// 저장 당시의 디스플레이.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedDisplay {
    pub id: String,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub builtin: bool,
}

/// 작업 영역 대비 비율 `[x, y, 폭, 높이]`.
type Ratio = [f64; 4];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedWindow {
    pub app: String,
    /// 사용자가 적어 넣는 제목 패턴. 저장할 때 자동으로 채우지 않는다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 같은 앱 안에서의 순서.
    #[serde(default)]
    pub order: usize,
    pub frame: Ratio,
    pub display: SavedDisplay,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<Position>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedLayout {
    pub name: String,
    #[serde(default, rename = "window")]
    pub windows: Vec<SavedWindow>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LayoutFile {
    #[serde(default, rename = "layout")]
    layouts: Vec<SavedLayout>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AutoEntry {
    windows: Vec<SavedWindow>,
    used_at: i64,
}

#[derive(Debug, Default)]
pub(crate) struct AutoState {
    /// 지금 구성에서 마지막으로 본 배치. 구성이 바뀌거나 모듈이 멈출 때 저장한다.
    current: Option<(String, Vec<SavedWindow>)>,
}

/// 구성의 서명: 디스플레이 식별자와 자리.
fn signature(displays: &[Display]) -> String {
    let mut v: Vec<String> = displays
        .iter()
        .map(|d| format!("{}@{},{},{}x{}", d.id.0, d.frame.x, d.frame.y, d.frame.w, d.frame.h))
        .collect();
    v.sort();
    v.join("|")
}

pub fn to_ratio(f: Rect, work: Rect) -> Ratio {
    let (w, h) = (work.w.max(1) as f64, work.h.max(1) as f64);
    [(f.x - work.x) as f64 / w, (f.y - work.y) as f64 / h, f.w as f64 / w, f.h as f64 / h]
}

pub fn from_ratio(r: Ratio, work: Rect) -> Rect {
    // 파일은 사용자가 고칠 수 있으므로 말이 안 되는 값도 작업 영역 안으로 맞춘다.
    let v = |x: f64, lo: f64, hi: f64| if x.is_finite() { x.clamp(lo, hi) } else { lo };
    let (w, h) = (work.w as f64, work.h as f64);
    let size = |x: f64, full: f64| ((v(x, 0.0, 1.0) * full).round() as i32).max(1);
    let r = Rect::new(
        work.x + (v(r[0], -1.0, 1.0) * w).round() as i32,
        work.y + (v(r[1], -1.0, 1.0) * h).round() as i32,
        size(r[2], w),
        size(r[3], h),
    );
    push_inside(r, work)
}

/// 같은 식별자 → 같은 역할 → 주 디스플레이 (FR-WIN-073).
pub fn find_display<'a>(displays: &'a [Display], saved: &SavedDisplay) -> Option<&'a Display> {
    displays
        .iter()
        .find(|d| d.id.0 == saved.id)
        .or_else(|| displays.iter().find(|d| saved.primary && d.primary))
        .or_else(|| displays.iter().find(|d| saved.builtin && d.builtin))
        .or_else(|| displays.iter().find(|d| d.primary))
        .or_else(|| displays.first())
}

/// 저장된 항목마다 맞는 창 번호 (FR-WIN-072). 창 하나는 한 항목에만 쓰인다.
/// `windows`는 보이는 창 먼저, 그 안에서 식별자 순서다.
pub fn match_windows(saved: &[SavedWindow], windows: &[WindowInfo]) -> Vec<Option<usize>> {
    let mut used = HashSet::new();
    let mut out = vec![None; saved.len()];
    for (i, s) in saved.iter().enumerate() {
        let Some(p) = &s.title else { continue };
        out[i] = windows.iter().enumerate().position(|(n, w)| {
            !used.contains(&n) && w.app_id == s.app && w.title.as_deref().is_some_and(|t| title_matches(p, t))
        });
        used.extend(out[i]);
    }
    // 제목 패턴이 없는 항목은 남은 창을 저장 당시의 순서대로 가져간다.
    let mut rest: Vec<usize> = (0..saved.len()).filter(|i| saved[*i].title.is_none()).collect();
    rest.sort_by_key(|i| saved[*i].order);
    for i in rest {
        out[i] = (0..windows.len()).find(|n| !used.contains(n) && windows[*n].app_id == saved[i].app);
        used.extend(out[i]);
    }
    out
}

/// 창 이벤트가 멎을 때마다 현재 배치를 읽어 둔다. 이벤트가 없으면 깨어나지 않는다.
pub(crate) async fn auto_loop(weak: Weak<Inner>) {
    if let Some(me) = weak.upgrade() {
        me.capture_auto().await;
    }
    loop {
        let Some(me) = weak.upgrade() else { return };
        me.changed.notified().await;
        while tokio::time::timeout(AUTO_QUIET, me.changed.notified()).await.is_ok() {}
        me.capture_auto().await;
    }
}

struct Skipped {
    app: String,
    reason: &'static str,
}

impl Inner {
    fn layouts_path(&self) -> PathBuf {
        // 설정 디렉터리는 에이전트가 신호로 알려 준다.
        let dir = self.ctx.env.bus.get("config.dir").and_then(|v| v.as_str().map(PathBuf::from));
        dir.unwrap_or_else(|| self.ctx.env.data_dir.clone()).join("layouts.toml")
    }

    /// 파일이 없으면 빈 목록. 읽지 못하는 파일은 덮어쓰지 않도록 오류로 돌려준다.
    fn read_layouts(&self) -> Result<Vec<SavedLayout>, CommandError> {
        match std::fs::read_to_string(self.layouts_path()) {
            Ok(s) => toml::from_str::<LayoutFile>(&s)
                .map(|f| f.layouts)
                .map_err(|_| CommandError::failed("window.layout.unreadable")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(_) => Err(CommandError::failed("window.layout.unreadable")),
        }
    }

    fn write_layouts(&self, layouts: Vec<SavedLayout>) -> Result<(), CommandError> {
        let failed = |e: String| {
            tracing::warn!(error = %e, "배치 파일을 쓰지 못함");
            CommandError::failed("window.layout.write_failed")
        };
        let s = toml::to_string(&LayoutFile { layouts }).map_err(|e| failed(e.to_string()))?;
        x_config::atomic_write(&self.layouts_path(), s.as_bytes()).map_err(|e| failed(e.kind().to_string()))?;
        self.publish_layouts();
        Ok(())
    }

    /// 지금 보이는 창의 배치 (FR-WIN-070).
    async fn capture(&self) -> Result<(String, Vec<SavedWindow>), CommandError> {
        let mut windows = self
            .pal(|p| {
                p.windows.capabilities().require()?;
                let mut v = p.windows.list()?;
                v.retain(|w| p.windows.is_visible(w.id).unwrap_or(false));
                Ok(v)
            })
            .await?;
        let displays = self.displays().await?;
        windows.sort_by_key(|w| w.id);
        let mut orders: BTreeMap<String, usize> = BTreeMap::new();
        let mut out = Vec::new();
        for w in windows.iter().filter(|w| refusal(w).is_none() && !self.is_ignored(&w.app_id)) {
            let Some(d) = best_display(&displays, w.frame) else { continue };
            let last = self.mem(w.id).last.filter(|p| p.result.approx_eq(&w.frame, CYCLE_TOL));
            let n = orders.entry(w.app_id.clone()).or_default();
            out.push(SavedWindow {
                app: w.app_id.clone(),
                title: None,
                order: *n,
                frame: to_ratio(w.frame, d.work_area),
                display: SavedDisplay { id: d.id.0.clone(), primary: d.primary, builtin: d.builtin },
                position: last.map(|p| p.position),
            });
            *n += 1;
        }
        Ok((signature(&displays), out))
    }

    pub(crate) async fn layout_save(&self, inv: &Invocation) -> CmdResult {
        let name = valid_name(inv.str_arg("name"), "name")?;
        let mut layouts = self.read_layouts()?;
        let old = layouts.iter().position(|l| l.name == name);
        if old.is_some() && !inv.bool_arg("overwrite").unwrap_or(false) {
            return Err(CommandError::Failed { reason: LocalizedText::new("window.layout.exists").arg("name", &name) });
        }
        let (_, mut windows) = self.capture().await?;
        if windows.is_empty() {
            return Err(CommandError::failed("window.layout.empty"));
        }
        let n = windows.len();
        match old {
            Some(i) => {
                // 사용자가 적어 둔 제목 패턴은 같은 자리의 항목에 이어 준다.
                for w in &mut windows {
                    let same = layouts[i].windows.iter().find(|o| o.app == w.app && o.order == w.order);
                    w.title = same.and_then(|o| o.title.clone());
                }
                layouts[i].windows = windows;
            }
            None => layouts.push(SavedLayout { name: name.clone(), windows }),
        }
        self.write_layouts(layouts)?;
        Ok(Done::ok().result(json!({ "name": name, "windows": n })).feedback(Feedback::success(
            "icon.window.layout-save",
            LocalizedText::new("window.layout.saved").arg("name", &name).arg("count", n),
        )))
    }

    /// 저장할 때는 보이는 창만 세었으므로 보이는 창이 먼저다 (FR-WIN-072).
    async fn windows_by_id(&self) -> Result<Vec<WindowInfo>, CommandError> {
        let mut v = self
            .pal(|p| {
                p.windows.capabilities().require()?;
                let mut v = p.windows.list()?;
                v.sort_by_cached_key(|w| (!p.windows.is_visible(w.id).unwrap_or(true), w.id));
                Ok(v)
            })
            .await?;
        v.retain(|w| refusal(w).is_none());
        Ok(v)
    }

    /// 실행 중이 아닌 앱을 띄우고 창을 기다린다 (FR-WIN-074). 창 이벤트가 올 때만 다시 본다.
    async fn launch_missing(&self, saved: &[SavedWindow]) -> Result<Vec<Skipped>, CommandError> {
        let open: HashSet<String> = self.windows_by_id().await?.into_iter().map(|w| w.app_id).collect();
        let mut waiting: Vec<String> = Vec::new();
        let mut skipped = Vec::new();
        for s in saved {
            if open.contains(&s.app) || waiting.contains(&s.app) || self.is_ignored(&s.app) {
                continue;
            }
            let (id, id2) = (s.app.clone(), s.app.clone());
            if self.pal(move |p| p.windows.has_windows_elsewhere(&id)).await.unwrap_or(false) {
                continue;
            }
            match self.pal(move |p| p.apps.launch(&id2)).await {
                Ok(()) => waiting.push(s.app.clone()),
                Err(_) => skipped.push(Skipped { app: s.app.clone(), reason: "launch_failed" }),
            }
        }
        let deadline = Instant::now() + Duration::from_secs(self.cfg.read().launch_timeout_s);
        loop {
            // 확인하는 사이에 온 알림을 놓치지 않도록 먼저 등록한다.
            let created = self.created.notified();
            tokio::pin!(created);
            created.as_mut().enable();
            let open: HashSet<String> = self.windows_by_id().await?.into_iter().map(|w| w.app_id).collect();
            waiting.retain(|a| !open.contains(a));
            if waiting.is_empty() || tokio::time::timeout_at(deadline, created).await.is_err() {
                break;
            }
        }
        skipped.extend(waiting.into_iter().map(|app| Skipped { app, reason: "launch_timeout" }));
        Ok(skipped)
    }

    pub(crate) async fn layout_apply(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let name = inv.str_arg("name").unwrap_or_default().to_string();
        let saved = if name == AUTO {
            let sig = signature(&self.displays().await?);
            self.auto_entry(&sig).ok_or_else(|| CommandError::failed("window.layout.no_auto"))?
        } else {
            let l = self.read_layouts()?.into_iter().find(|l| l.name == name);
            l.map(|l| l.windows).ok_or_else(|| CommandError::invalid("name", "window.layout.unknown"))?
        };
        let launch = name != AUTO && inv.bool_arg("launch").unwrap_or(self.cfg.read().layout_launch);
        let mut skipped = if launch { self.launch_missing(&saved).await? } else { Vec::new() };

        let _g = self.place_lock.lock().await;
        let windows = self.windows_by_id().await?;
        let displays = self.displays().await?;
        let gaps = self.cfg.read().gaps;
        let mut moved: Vec<(WindowId, Rect, crate::WinMem)> = Vec::new();
        for (s, hit) in saved.iter().zip(match_windows(&saved, &windows)) {
            // 취소하면 지금까지 옮긴 만큼으로 끝내 되돌릴 수 있게 한다.
            if inv.context.progress.is_cancelled() {
                break;
            }
            if self.is_ignored(&s.app) {
                skipped.push(Skipped { app: s.app.clone(), reason: "ignored" });
                continue;
            }
            let elsewhere = |app: String| async move {
                self.pal(move |p| p.windows.has_windows_elsewhere(&app)).await.unwrap_or(false)
            };
            let Some(w) = hit.map(|i| &windows[i]) else {
                if !skipped.iter().any(|k| k.app == s.app) {
                    let reason = if elsewhere(s.app.clone()).await { "other_space" } else { "no_window" };
                    skipped.push(Skipped { app: s.app.clone(), reason });
                }
                continue;
            };
            let id = w.id;
            if !self.pal(move |p| p.windows.is_visible(id)).await.unwrap_or(true) {
                skipped.push(Skipped { app: s.app.clone(), reason: "other_space" });
                continue;
            }
            let Some(d) = find_display(&displays, &s.display) else { continue };
            let work = d.work_area;
            let prev = self.mem(w.id);
            let r = match s.position {
                Some(pos) => self.place(w, w.frame, &prev, work, "window.layout.apply", pos, 0).await,
                None => {
                    let target = from_ratio(s.frame, work);
                    let quirk = self.quirk(&w.app_id);
                    let r = self.execute(w, target, (Edge::Start, Edge::Start), work, quirk).await;
                    if r.is_ok() {
                        self.state.lock().mem.remove(&w.id);
                    }
                    r
                }
            };
            match r {
                Ok(_) => moved.push((w.id, w.frame, prev)),
                Err(e @ CommandError::Unavailable { .. }) if moved.is_empty() => return Err(e),
                Err(_) => skipped.push(Skipped { app: s.app.clone(), reason: "failed" }),
            }
        }
        tracing::debug!(moved = moved.len(), skipped = skipped.len(), gap = gaps.inner, "배치 적용");
        self.ctx.env.bus.set("window.layout.active", json!(name));
        let n = moved.len();
        let list: Vec<_> = skipped.iter().map(|s| json!({ "app": s.app, "reason": s.reason })).collect();
        let done = Done::ok()
            .result(json!({ "name": name, "moved": n, "skipped": list }))
            .feedback(self.apply_feedback(n, &skipped));
        Ok(if n > 0 { done.undo(self.undo_all(moved)) } else { done })
    }

    fn apply_feedback(&self, moved: usize, skipped: &[Skipped]) -> Feedback {
        if skipped.is_empty() {
            let t = LocalizedText::new("window.layout.applied").arg("moved", moved);
            return Feedback::success("icon.window.layout-apply", t);
        }
        // 이유가 여럿이면 가장 앞의 것만 HUD에 적는다. 전부는 결과와 활동 기록에 있다.
        let why = self.ctx.env.localizer.text(&format!("window.layout.skip.{}", skipped[0].reason));
        Feedback::warning(
            "icon.window.layout-apply",
            LocalizedText::new("window.layout.applied_partly")
                .arg("moved", moved)
                .arg("skipped", skipped.len())
                .arg("reason", why),
        )
    }

    /// 삭제는 위험도 "확인"이라 되돌리기 대신 미리 묻는다.
    pub(crate) fn layout_delete(&self, inv: &Invocation) -> CmdResult {
        let name = inv.str_arg("name").unwrap_or_default();
        let mut layouts = self.read_layouts()?;
        let before = layouts.len();
        layouts.retain(|l| l.name != name);
        if layouts.len() == before {
            return Err(CommandError::invalid("name", "window.layout.unknown"));
        }
        self.write_layouts(layouts)?;
        Ok(Done::ok().feedback(Feedback::success(
            "icon.window.layout-delete",
            LocalizedText::new("window.layout.deleted").arg("name", name),
        )))
    }

    fn rename_layout(&self, from: &str, to: &str) -> Result<(), CommandError> {
        let mut layouts = self.read_layouts()?;
        if from != to && layouts.iter().any(|l| l.name == to) {
            return Err(CommandError::Failed { reason: LocalizedText::new("window.layout.exists").arg("name", to) });
        }
        let l = layouts
            .iter_mut()
            .find(|l| l.name == from)
            .ok_or_else(|| CommandError::invalid("name", "window.layout.unknown"))?;
        l.name = to.to_string();
        self.write_layouts(layouts)
    }

    pub(crate) fn layout_rename(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let from = inv.str_arg("name").unwrap_or_default().to_string();
        let to = valid_name(inv.str_arg("to"), "to")?;
        self.rename_layout(&from, &to)?;
        let me = self.clone();
        let text = LocalizedText::new("window.layout.renamed").arg("name", &to);
        Ok(Done::ok()
            .feedback(Feedback::success("icon.window.layout-save", text))
            .undo(Undo::new("window.layout.undo_rename", move || async move { me.rename_layout(&to, &from) })))
    }

    pub(crate) fn layout_list(&self) -> CmdResult {
        let layouts = self.read_layouts()?;
        let names: Vec<_> = layouts.iter().map(|l| l.name.as_str()).collect();
        let text = if names.is_empty() {
            LocalizedText::new("window.layout.list_empty")
        } else {
            LocalizedText::new("window.layout.list").arg("names", names.join(", "))
        };
        let result: Vec<_> = layouts.iter().map(|l| json!({ "name": l.name, "windows": l.windows.len() })).collect();
        Ok(Done::ok().result(json!(result)).feedback(Feedback::info("icon.window.layout-apply", text)))
    }

    /// 설정 화면의 "저장한 배치" 구획 (FR-WIN-077).
    pub(crate) fn publish_layouts(&self) {
        let l = &self.ctx.env.localizer;
        let layouts = self.read_layouts().unwrap_or_default();
        let rows: Vec<_> = layouts
            .iter()
            .map(|s| SettingRowVm {
                key: format!("module:{MODULE_ID}:layout:{}", s.name),
                label: s.name.clone(),
                description: l.render(&LocalizedText::new("window.layout.row").arg("count", s.windows.len())),
                control: ControlVm::Text { value: s.name.clone() },
                modified: false,
                source: "layouts.toml".into(),
                show_key: false,
                disabled_reason: None,
                pro: false,
                ..Default::default()
            })
            .collect();
        let sections = if rows.is_empty() {
            vec![]
        } else {
            vec![SettingSectionVm { title: l.text("window.layout.section"), rows }]
        };
        self.ctx.env.bus.set("ui.settings.window", serde_json::to_value(sections).unwrap_or_default());
    }

    /// 설정 화면에서 이름을 고쳤다. 비우면 삭제다.
    pub(crate) fn settings_intent(&self, intent: &serde_json::Value) {
        let text = |k: &str| intent.get(k).and_then(|v| v.as_str());
        let Some(name) = text("key").and_then(|k| k.strip_prefix("layout:")) else { return };
        let to = text("value").unwrap_or(name).trim();
        let r = if to.is_empty() {
            self.read_layouts().and_then(|mut l| {
                l.retain(|l| l.name != name);
                self.write_layouts(l)
            })
        } else {
            valid_name(Some(to), "to").and_then(|to| self.rename_layout(name, &to))
        };
        if let Err(e) = r {
            tracing::warn!(error = %e, "설정 화면의 배치 변경을 적용하지 못함");
            self.publish_layouts();
        }
    }

    // ── 디스플레이 구성별 자동 기억 (FR-WIN-076) ──

    async fn capture_auto(&self) {
        if !self.cfg.read().remember_per_display {
            self.auto.lock().current = None;
            return;
        }
        let Ok((sig, windows)) = self.capture().await else { return };
        let mut a = self.auto.lock();
        // 구성이 바뀌는 도중이면 앞 구성의 기록을 새 자리로 덮지 않는다.
        if a.current.as_ref().is_none_or(|(s, _)| *s == sig) && !windows.is_empty() {
            a.current = Some((sig, windows));
        }
    }

    pub(crate) fn on_displays_changed(&self) {
        self.commit_auto();
        self.changed.notify_one();
    }

    fn auto_entries(&self) -> BTreeMap<String, AutoEntry> {
        let v = self.ctx.env.state.get(MODULE_ID, AUTO_KEY);
        let mut m: BTreeMap<String, AutoEntry> = v.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        let oldest = x_core::unix_now() - AUTO_KEEP_DAYS * 86_400;
        m.retain(|_, e| e.used_at >= oldest);
        m
    }

    /// 지금까지의 배치를 떠나는 구성의 기억으로 저장한다.
    pub(crate) fn commit_auto(&self) {
        let Some((sig, windows)) = self.auto.lock().current.take() else { return };
        let mut m = self.auto_entries();
        m.insert(sig, AutoEntry { windows, used_at: x_core::unix_now() });
        self.ctx.env.state.set(MODULE_ID, AUTO_KEY, json!(m));
    }

    fn auto_entry(&self, sig: &str) -> Option<Vec<SavedWindow>> {
        let mut m = self.auto_entries();
        let e = m.get_mut(sig)?;
        e.used_at = x_core::unix_now();
        let windows = e.windows.clone();
        self.ctx.env.state.set(MODULE_ID, AUTO_KEY, json!(m));
        Some(windows)
    }
}

fn valid_name(name: Option<&str>, arg: &str) -> Result<String, CommandError> {
    let n = name.unwrap_or_default().trim();
    if n.is_empty() || n == AUTO || n.chars().count() > 64 || n.chars().any(char::is_control) {
        return Err(CommandError::invalid(arg, "window.layout.bad_name"));
    }
    Ok(n.to_string())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use x_pal::DisplayId;

    use super::*;

    fn win(id: u64, app: &str, title: &str) -> WindowInfo {
        WindowInfo {
            id: WindowId(id),
            app_id: app.into(),
            pid: 1,
            frame: Rect::new(0, 0, 10, 10),
            fullscreen: false,
            movable: true,
            resizable: true,
            is_dialog: false,
            title: Some(title.into()),
        }
    }

    fn saved(app: &str, title: Option<&str>, order: usize) -> SavedWindow {
        SavedWindow {
            app: app.into(),
            title: title.map(String::from),
            order,
            frame: [0.0, 0.0, 1.0, 1.0],
            display: SavedDisplay::default(),
            position: None,
        }
    }

    /// FR-WIN-072: 제목 패턴이 먼저, 나머지는 저장 순서. 맞는 창이 없으면 건너뛴다.
    #[test]
    fn fr_win_072_matches_title_then_order() {
        let w = [win(1, "a", "일반"), win(2, "a", "로그 1"), win(3, "b", "x")];
        let s = [saved("a", None, 1), saved("a", None, 0), saved("a", Some("로그*"), 2), saved("c", None, 0)];
        assert_eq!(match_windows(&s, &w), [None, Some(0), Some(1), None]);
        assert_eq!(match_windows(&[saved("a", Some("없음"), 0)], &w), [None], "패턴이 틀리면 순서로 대신하지 않는다");
    }

    /// FR-WIN-073: 식별자 → 역할 → 주 디스플레이.
    #[test]
    fn fr_win_073_display_lookup_order() {
        let d = |id: &str, primary, builtin| Display {
            id: DisplayId(id.into()),
            frame: Rect::default(),
            work_area: Rect::default(),
            scale: 1.0,
            primary,
            builtin,
        };
        let ds = [d("ext", true, false), d("lap", false, true)];
        let s = |id: &str, primary, builtin| SavedDisplay { id: id.into(), primary, builtin };
        assert_eq!(find_display(&ds, &s("lap", true, false)).unwrap().id.0, "lap");
        assert_eq!(find_display(&ds, &s("gone", false, true)).unwrap().id.0, "lap");
        assert_eq!(find_display(&ds, &s("gone", false, false)).unwrap().id.0, "ext");
        assert!(find_display(&[], &s("x", true, true)).is_none());
    }

    #[test]
    fn layout_file_roundtrips() {
        let mut w = saved("com.a", Some("패턴*"), 2);
        w.position = Some(Position::Grid(crate::geom::GridSpan::new(2, 1, 0, 0, 1, 1)));
        let f = LayoutFile { layouts: vec![SavedLayout { name: "집".into(), windows: vec![w, saved("b", None, 0)] }] };
        let s = toml::to_string(&f).unwrap();
        assert_eq!(toml::from_str::<LayoutFile>(&s).unwrap().layouts, f.layouts, "{s}");
    }

    proptest! {
        /// 비율로 저장했다 되돌리면 같은 작업 영역에서 1 px 안이고, 어떤 값이든 대상 안에 놓인다.
        #[test]
        fn ratio_roundtrip(wx in -3000i32..3000, wy in -3000i32..3000, ww in 200i32..6000, wh in 200i32..4000,
            a in 0.0f64..1.0, b in 0.0f64..1.0, c in 0.05f64..1.0, d in 0.05f64..1.0,
            junk in prop::array::uniform4(prop::num::f64::ANY)) {
            let work = Rect::new(wx, wy, ww, wh);
            let (w, h) = (((ww as f64 * c) as i32).max(1), ((wh as f64 * d) as i32).max(1));
            let f = Rect::new(wx + ((ww - w) as f64 * a) as i32, wy + ((wh - h) as f64 * b) as i32, w, h);
            prop_assert!(from_ratio(to_ratio(f, work), work).approx_eq(&f, 1));
            prop_assert!(work.contains(&from_ratio(junk, work)));
        }

        /// 한 창이 두 항목에 쓰이지 않고 앱이 항상 맞는다.
        #[test]
        fn matching_is_injective(s in prop::collection::vec((0u8..3, any::<bool>(), 0usize..4), 0..8),
            w in prop::collection::vec(0u8..3, 0..8)) {
            let s: Vec<_> = s.iter().map(|(a, t, o)| saved(&a.to_string(), t.then_some("t*"), *o)).collect();
            let w: Vec<_> = w.iter().enumerate().map(|(i, a)| win(i as u64, &a.to_string(), "t1")).collect();
            let m = match_windows(&s, &w);
            let mut seen = HashSet::new();
            for (i, hit) in m.iter().enumerate() {
                if let Some(n) = hit {
                    prop_assert!(seen.insert(*n));
                    prop_assert_eq!(&w[*n].app_id, &s[i].app);
                }
            }
        }
    }
}
