//! 창 관리 모듈 (specs/02). M1 범위: 단축키 스냅·순환·되돌리기, 디스플레이 이동, 제외 목록.
//!
//! 구성 (§8.1):
//! - [`geom`]: 순수 기하 함수 (`snap_rect`, `cycle_index`, `transfer`)
//! - 배치 계획기: 순환 판정, 자유 프레임 기록, 되돌리기 정보 (이 파일의 `Planner*`)
//! - 실행기: PAL 호출, 검증, 보정 재시도 (`execute`)
//!
//! 창 제목은 읽지도 로그에 남기지도 않는다 (§12).
#![forbid(unsafe_code)]
// `CommandError`(x-core)의 `Unavailable`이 `Capability`를 그대로 담아 커서 생기는 경고다.
// 코어 타입을 바꾸기 전까지 이 크레이트에서는 허용한다.
#![allow(clippy::result_large_err)]

pub mod commands;
pub mod config;
pub mod geom;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use serde_json::json;
use x_core::{
    CmdResult, CommandError, Done, Feedback, Invocation, LoadPolicy, ModuleContext, ModuleError,
    ModuleFactory, ModuleInstance, ModuleManifest, Undo,
};
use x_i18n::LocalizedText;
use x_pal::{
    Capability, Display, PalError, PalResult, Permission, Platform, Rect, WindowEvent, WindowId,
    WindowInfo,
};

use crate::commands::{SnapKind, snap_kind};
use crate::config::{Quirk, WindowConfig};
use crate::geom::{
    Edge, Placement, Position, align, anchor, cycle_index, inner_area, push_inside, snap_rect,
    transfer,
};

/// 모듈 ID.
pub const MODULE_ID: &str = "window";
/// "연달아"의 판정 허용 오차 (FR-WIN-008).
pub const CYCLE_TOL: i32 = 2;
/// 검증 허용 오차 (§13: ±1 px).
pub const VERIFY_TOL: i32 = 1;
/// PAL 요청당 시한 (§8.1).
pub const PAL_TIMEOUT: Duration = Duration::from_millis(500);

/// 창 관리 모듈 팩토리.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowModule;

#[async_trait]
impl ModuleFactory for WindowModule {
    fn manifest(&self) -> ModuleManifest {
        let mut m = ModuleManifest::new(MODULE_ID, "icon.module.window");
        m.commands = commands::all();
        m.permissions = vec![Permission::Accessibility];
        m.signals = vec![
            "window.layout.active",
            "window.drag.active",
            "window.ignore.apps",
        ];
        // 드래그 스냅은 M1에 없으므로 첫 호출 시 로드한다 (§8.1).
        m.load = LoadPolicy::OnDemand;
        m
    }

    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        let cfg = WindowConfig::from_toml(&ctx.config);
        let (added, removed) = load_ignore_overrides(&ctx);
        let inner = Arc::new(Inner {
            cfg: RwLock::new(cfg),
            state: Mutex::new(State {
                ignore_added: added,
                ignore_removed: removed,
                ..Default::default()
            }),
            place_lock: tokio::sync::Mutex::new(()),
            ctx,
        });
        // 창이 닫히면 그 창의 기억(자유 프레임, 직전 배치)을 버린다 (§8.7).
        let weak: Weak<Inner> = Arc::downgrade(&inner);
        inner.ctx.env.platform.windows.watch(Box::new(move |ev| {
            if let WindowEvent::Closed(id) = ev
                && let Some(i) = weak.upgrade()
            {
                i.state.lock().mem.remove(&id);
            }
        }));
        inner.publish_ignore();
        Ok(Arc::new(WindowInstance(inner)))
    }
}

fn load_ignore_overrides(ctx: &ModuleContext) -> (BTreeSet<String>, BTreeSet<String>) {
    let read = |key: &str| -> BTreeSet<String> {
        ctx.env
            .state
            .get(MODULE_ID, key)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    };
    (read("ignore_added"), read("ignore_removed"))
}

/// 창별 기억. 메모리에만 두고 창이 닫히면 버린다.
#[derive(Clone, Debug, Default, PartialEq)]
struct WinMem {
    /// 자유 프레임: X가 처음 배치하기 직전의 프레임.
    free: Option<Rect>,
    last: Option<Placement>,
}

#[derive(Debug, Default)]
struct State {
    mem: HashMap<WindowId, WinMem>,
    /// "부분 적용" HUD를 이미 보인 앱 (세션당 한 번, FR-WIN-013).
    warned_partial: HashSet<String>,
    /// `window.ignore.toggle`로 더하거나 뺀 앱. 설정 파일 목록 위에 얹는다.
    ignore_added: BTreeSet<String>,
    ignore_removed: BTreeSet<String>,
}

struct Inner {
    ctx: ModuleContext,
    cfg: RwLock<WindowConfig>,
    state: Mutex<State>,
    /// 배치는 한 번에 하나씩 (같은 창에 대한 순환 판정이 섞이지 않게).
    place_lock: tokio::sync::Mutex<()>,
}

struct WindowInstance(Arc<Inner>);

#[derive(Clone, Copy, Debug)]
struct Applied {
    actual: Rect,
    partial: bool,
}

fn fail_with(key: &str, app: &str) -> CommandError {
    CommandError::Failed {
        reason: LocalizedText::new(key).arg("app", app),
    }
}

fn not_in_this_version() -> CommandError {
    CommandError::Unavailable {
        reason: LocalizedText::new("window.not_in_this_version"),
        capability: Capability::unsupported("window.not_in_this_version"),
    }
}

/// 창과 가장 많이 겹치는 디스플레이. 겹치지 않으면 주 디스플레이.
pub fn best_display(displays: &[Display], frame: Rect) -> Option<&Display> {
    displays
        .iter()
        .max_by_key(|d| (d.work_area.intersection_area(&frame), d.primary))
        .filter(|d| d.work_area.intersects(&frame))
        .or_else(|| displays.iter().find(|d| d.primary))
        .or_else(|| displays.first())
}

/// 물리 배치 순서: 왼쪽 → 오른쪽, 같은 열이면 위 → 아래 (FR-WIN-020).
pub fn display_order(displays: &[Display]) -> Vec<Display> {
    let mut v = displays.to_vec();
    v.sort_by_key(|d| (d.frame.x, d.frame.y));
    v
}

impl Inner {
    async fn pal<T, F>(&self, f: F) -> Result<T, CommandError>
    where
        F: FnOnce(&Platform) -> PalResult<T> + Send + 'static,
        T: Send + 'static,
    {
        match tokio::time::timeout(PAL_TIMEOUT, self.ctx.blocking(f)).await {
            Ok(r) => r.map_err(CommandError::from),
            Err(_) => Err(CommandError::failed("error.pal.timeout")),
        }
    }

    fn is_ignored(&self, app: &str) -> bool {
        let st = self.state.lock();
        if st.ignore_added.contains(app) {
            return true;
        }
        !st.ignore_removed.contains(app) && self.cfg.read().ignore.contains(app)
    }

    fn effective_ignore(&self) -> Vec<String> {
        let st = self.state.lock();
        self.effective_ignore_locked(&st)
    }

    /// 단축키 계층이 제외 앱에서 스냅 단축키를 통과시키도록 신호로 알린다 (FR-WIN-012).
    fn publish_ignore(&self) {
        self.ctx
            .env
            .bus
            .set("window.ignore.apps", json!(self.effective_ignore()));
    }

    fn persist_ignore(&self) {
        let st = self.state.lock();
        self.ctx
            .env
            .state
            .set(MODULE_ID, "ignore_added", json!(st.ignore_added));
        self.ctx
            .env
            .state
            .set(MODULE_ID, "ignore_removed", json!(st.ignore_removed));
    }

    /// 대상 창을 찾고 배치할 수 있는지 판정한다 (FR-WIN-011, 012, 015).
    async fn target_window(&self, inv: &Invocation) -> Result<WindowInfo, CommandError> {
        let arg = inv.str_arg("window").map(str::to_string);
        let found = self
            .pal(move |p| -> PalResult<Option<WindowInfo>> {
                p.windows.capabilities().require()?;
                match arg {
                    None => p.windows.focused(),
                    Some(a) => {
                        if let Some(app) = a.strip_prefix("app:") {
                            if let Some(f) = p.windows.focused()?.filter(|w| w.app_id == app) {
                                return Ok(Some(f));
                            }
                            Ok(p.windows.list()?.into_iter().find(|w| w.app_id == app))
                        } else {
                            match a.trim().parse::<u64>() {
                                Ok(id) => match p.windows.get(WindowId(id)) {
                                    Ok(w) => Ok(Some(w)),
                                    Err(PalError::NotFound) => Ok(None),
                                    Err(e) => Err(e),
                                },
                                Err(_) => Ok(None),
                            }
                        }
                    }
                }
            })
            .await?;
        let win = found.ok_or_else(|| CommandError::failed("window.no_window"))?;
        if self.is_ignored(&win.app_id) {
            return Err(fail_with("window.ignored", &win.app_id));
        }
        if win.fullscreen {
            return Err(CommandError::failed("window.refuse.fullscreen"));
        }
        if win.is_dialog {
            return Err(CommandError::failed("window.refuse.dialog"));
        }
        if !win.movable {
            return Err(CommandError::failed("window.refuse.not_movable"));
        }
        Ok(win)
    }

    async fn displays(&self) -> Result<Vec<Display>, CommandError> {
        let d = self.pal(|p| p.displays.displays()).await?;
        if d.is_empty() {
            return Err(CommandError::failed("window.display.none"));
        }
        Ok(d)
    }

    async fn set_and_read(
        &self,
        id: WindowId,
        r: Rect,
        settle_ms: u64,
    ) -> Result<Rect, CommandError> {
        self.pal(move |p| p.windows.set_frame(id, r)).await?;
        if settle_ms > 0 {
            tokio::time::sleep(Duration::from_millis(settle_ms)).await;
        }
        Ok(self.pal(move |p| p.windows.get(id)).await?.frame)
    }

    /// 실행기 (FR-WIN-013): 쓰고, 다시 읽고, 다르면 한 번 더 쓰고(`size-twice`),
    /// 그래도 다르면 기준 변을 맞춰 받아들이고 "부분 적용"으로 표시한다.
    async fn execute(
        &self,
        win: &WindowInfo,
        target: Rect,
        anchor: (Edge, Edge),
        area: Rect,
        quirk: Quirk,
    ) -> Result<Applied, CommandError> {
        let req = if quirk.no_resize || !win.resizable {
            push_inside(align(target, win.frame.w, win.frame.h, anchor), area)
        } else {
            target
        };
        let mut got = self.set_and_read(win.id, req, quirk.settle_ms).await?;
        if !got.approx_eq(&req, VERIFY_TOL) {
            got = self.set_and_read(win.id, req, quirk.settle_ms).await?;
        }
        let size_kept = quirk.no_resize || !win.resizable;
        if got.approx_eq(&req, VERIFY_TOL) {
            return Ok(Applied {
                actual: got,
                partial: size_kept && !req.approx_eq(&target, VERIFY_TOL),
            });
        }
        let fixed = push_inside(align(target, got.w, got.h, anchor), area);
        if !fixed.approx_eq(&got, VERIFY_TOL) {
            got = self.set_and_read(win.id, fixed, quirk.settle_ms).await?;
        }
        Ok(Applied {
            actual: got,
            partial: true,
        })
    }

    fn partial_feedback(&self, app: &str) -> Option<Feedback> {
        let first = self.state.lock().warned_partial.insert(app.to_string());
        first
            .then(|| Feedback::warning("icon.window.partial", LocalizedText::new("window.partial")))
    }

    fn quirk(&self, app: &str) -> Quirk {
        self.cfg.read().quirks.get(app).copied().unwrap_or_default()
    }

    /// 배치 한 건의 결과를 만든다. 되돌리기는 이전 프레임과 이전 기억을 복원한다 (FR-WIN-014).
    fn done(self: &Arc<Self>, win: &WindowInfo, prev: WinMem, applied: Applied) -> Done {
        let mut done = Done::ok().result(json!({
            "window": win.id.0,
            "frame": applied.actual,
            "partial": applied.partial,
        }));
        if applied.partial
            && let Some(f) = self.partial_feedback(&win.app_id)
        {
            done = done.feedback(f);
        }
        let me = self.clone();
        let id = win.id;
        let before = win.frame;
        done.undo(Undo::new(
            LocalizedText::new("window.undo.label"),
            move || async move { me.undo_frame(id, before, prev).await },
        ))
    }

    async fn undo_frame(
        self: Arc<Self>,
        id: WindowId,
        before: Rect,
        prev: WinMem,
    ) -> Result<(), CommandError> {
        let _g = self.place_lock.lock().await;
        let win = match self.pal(move |p| p.windows.get(id)).await {
            Ok(w) => w,
            Err(CommandError::Failed { reason }) if reason.key == "error.pal.not_found" => {
                return Err(CommandError::failed("window.undo.closed"));
            }
            Err(e) => return Err(e),
        };
        let displays = self.displays().await?;
        let area = best_display(&displays, before)
            .map(|d| d.work_area)
            .unwrap_or(before);
        let quirk = self.quirk(&win.app_id);
        self.execute(&win, before, (Edge::Start, Edge::Start), area, quirk)
            .await?;
        self.state.lock().mem.insert(id, prev);
        Ok(())
    }

    async fn snap(self: &Arc<Self>, inv: &Invocation, kind: SnapKind) -> CmdResult {
        let _g = self.place_lock.lock().await;
        let win = self.target_window(inv).await?;
        let displays = self.displays().await?;
        let disp = best_display(&displays, win.frame)
            .cloned()
            .ok_or_else(|| CommandError::failed("window.display.none"))?;
        let cfg = self.cfg.read().clone();
        let work = disp.work_area;
        let prev = self
            .state
            .lock()
            .mem
            .get(&win.id)
            .cloned()
            .unwrap_or_default();
        let quirk = self.quirk(&win.app_id);
        let cmd = inv.command.as_str().to_string();

        if kind == SnapKind::Restore {
            let free = prev
                .free
                .ok_or_else(|| CommandError::failed("window.restore.no_free_frame"))?;
            let area = best_display(&displays, free)
                .map(|d| d.work_area)
                .unwrap_or(work);
            let target = push_inside(free, area);
            let applied = self
                .execute(&win, target, (Edge::Start, Edge::Start), area, quirk)
                .await?;
            self.state.lock().mem.insert(
                win.id,
                WinMem {
                    free: prev.free,
                    last: None,
                },
            );
            return Ok(self.done(&win, prev, applied));
        }

        // 순환: 같은 창에 같은 커맨드를 연달아 실행했을 때만 (FR-WIN-008).
        let last_same = prev.last.as_ref().filter(|p| p.command == cmd);
        let (pos, cycle) = match kind {
            SnapKind::Cycled(shape) => {
                if cfg.cycle.is_empty() {
                    (shape.position((1, 2)), 0)
                } else {
                    let i = cycle_index(cfg.cycle.len(), last_same, win.frame, CYCLE_TOL);
                    (shape.position(cfg.cycle[i]), i)
                }
            }
            SnapKind::Fixed(p) => (p, 0),
            SnapKind::Thirds { start, span } => (commands::thirds(work, start, span), 0),
            SnapKind::AlmostMaximize => (
                Position::Centered {
                    ratio: cfg.almost_maximize,
                },
                0,
            ),
            SnapKind::Restore => unreachable!("위에서 처리했다"),
        };
        let target = snap_rect(work, cfg.gaps, pos, win.frame);
        let applied = self
            .execute(
                &win,
                target,
                anchor(&pos),
                inner_area(work, cfg.gaps),
                quirk,
            )
            .await?;
        let snapped = prev
            .last
            .as_ref()
            .is_some_and(|p| p.result.approx_eq(&win.frame, CYCLE_TOL));
        let mem = WinMem {
            free: if snapped && prev.free.is_some() {
                prev.free
            } else {
                Some(win.frame)
            },
            last: Some(Placement {
                command: cmd,
                position: pos,
                result: applied.actual,
                cycle,
            }),
        };
        self.state.lock().mem.insert(win.id, mem);
        Ok(self.done(&win, prev, applied))
    }

    async fn move_display(self: &Arc<Self>, inv: &Invocation, forward: bool) -> CmdResult {
        let _g = self.place_lock.lock().await;
        let win = self.target_window(inv).await?;
        let displays = display_order(&self.displays().await?);
        if displays.len() < 2 {
            return Err(CommandError::failed("window.display.only_one"));
        }
        let from = best_display(&displays, win.frame)
            .cloned()
            .ok_or_else(|| CommandError::failed("window.display.none"))?;
        let i = displays.iter().position(|d| d.id == from.id).unwrap_or(0);
        let n = displays.len();
        let to = displays[if forward {
            (i + 1) % n
        } else {
            (i + n - 1) % n
        }]
        .clone();
        let cfg = self.cfg.read().clone();
        let prev = self
            .state
            .lock()
            .mem
            .get(&win.id)
            .cloned()
            .unwrap_or_default();
        let quirk = self.quirk(&win.app_id);
        // 스냅된 창은 같은 스냅 위치를 대상 디스플레이에서 다시 계산한다 (FR-WIN-021).
        let snapped = prev
            .last
            .clone()
            .filter(|p| p.result.approx_eq(&win.frame, CYCLE_TOL));
        let (target, anc, area) = match &snapped {
            Some(p) => (
                snap_rect(to.work_area, cfg.gaps, p.position, win.frame),
                anchor(&p.position),
                inner_area(to.work_area, cfg.gaps),
            ),
            None => (
                transfer(win.frame, from.work_area, to.work_area),
                (Edge::Start, Edge::Start),
                to.work_area,
            ),
        };
        let applied = self.execute(&win, target, anc, area, quirk).await?;
        let mem = WinMem {
            free: prev.free.or(Some(win.frame)),
            last: snapped.map(|p| Placement {
                result: applied.actual,
                ..p
            }),
        };
        self.state.lock().mem.insert(win.id, mem);
        Ok(self.done(&win, prev, applied))
    }

    async fn toggle_ignore(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let app = match inv.str_arg("app") {
            Some(a) => Some(a.to_string()),
            None => {
                let focused = self
                    .pal(|p| p.windows.focused())
                    .await
                    .ok()
                    .flatten()
                    .map(|w| w.app_id);
                focused.or_else(|| inv.context.active_app.clone())
            }
        };
        let app = app.ok_or_else(|| CommandError::invalid("app", "window.ignore.no_app"))?;
        let was = self.is_ignored(&app);
        let snapshot = {
            let st = self.state.lock();
            (st.ignore_added.clone(), st.ignore_removed.clone())
        };
        self.set_ignored(&app, !was);
        let key = if was {
            "window.ignore.removed"
        } else {
            "window.ignore.added"
        };
        let me = self.clone();
        Ok(Done::ok()
            .result(json!({ "app": app, "ignored": !was }))
            .feedback(Feedback::success(
                "icon.window.ignore",
                LocalizedText::new(key).arg("app", &app),
            ))
            .undo(Undo::new(
                LocalizedText::new("window.ignore.undo"),
                move || async move {
                    {
                        let mut st = me.state.lock();
                        st.ignore_added = snapshot.0;
                        st.ignore_removed = snapshot.1;
                    }
                    me.persist_ignore();
                    me.publish_ignore();
                    Ok(())
                },
            )))
    }

    fn set_ignored(&self, app: &str, ignored: bool) {
        let in_config = self.cfg.read().ignore.contains(app);
        {
            let mut st = self.state.lock();
            if ignored {
                st.ignore_removed.remove(app);
                if !in_config {
                    st.ignore_added.insert(app.to_string());
                }
            } else {
                st.ignore_added.remove(app);
                if in_config {
                    st.ignore_removed.insert(app.to_string());
                }
            }
        }
        self.persist_ignore();
        self.publish_ignore();
    }
}

#[async_trait]
impl ModuleInstance for WindowInstance {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        let cmd = inv.command.as_str();
        // 키 자동 반복은 무시한다 (§5).
        let placement = cmd.starts_with("window.snap.") || cmd.starts_with("window.display.");
        if placement && inv.context.repeat {
            return Ok(Done::ok().result(json!({ "ignored": "repeat" })));
        }
        if let Some(kind) = snap_kind(cmd) {
            return self.0.snap(&inv, kind).await;
        }
        match cmd {
            "window.display.next" => self.0.move_display(&inv, true).await,
            "window.display.previous" => self.0.move_display(&inv, false).await,
            "window.ignore.toggle" => self.0.toggle_ignore(&inv).await,
            c if commands::not_in_this_version(c) => Err(not_in_this_version()),
            c => Err(CommandError::UnknownCommand(c.to_string())),
        }
    }

    async fn on_config_changed(&self, config: &toml::Value) -> Result<(), ModuleError> {
        *self.0.cfg.write() = WindowConfig::from_toml(config);
        self.0.publish_ignore();
        Ok(())
    }

    async fn stop(&self) {
        // OS 자원을 잡고 있지 않다. 기억은 메모리에서 버린다.
        self.0.state.lock().mem.clear();
    }

    fn status(&self) -> serde_json::Value {
        let st = self.0.state.lock();
        json!({
            "remembered_windows": st.mem.len(),
            "ignore": self.0.effective_ignore_locked(&st),
        })
    }
}

impl Inner {
    fn effective_ignore_locked(&self, st: &State) -> Vec<String> {
        let cfg = self.cfg.read();
        let mut set: BTreeSet<String> = cfg
            .ignore
            .iter()
            .filter(|a| !st.ignore_removed.contains(*a))
            .cloned()
            .collect();
        set.extend(st.ignore_added.iter().cloned());
        set.into_iter().collect()
    }
}
