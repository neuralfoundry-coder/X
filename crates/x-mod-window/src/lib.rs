//! 창 관리 모듈 (specs/02).
//!
//! 구성 (§8.1):
//! - [`geom`]: 순수 기하 함수 (`snap_rect`, `cycle_index`, `transfer`)
//! - 배치 계획기: 순환 판정, 자유 프레임 기록, 되돌리기 정보 (`snap`, `place`)
//! - 실행기: PAL 호출, 검증, 보정 재시도 (`execute`)
//! - [`zones`]: 드래그 영역 표, `drag`: 드래그 세션과 수식키 드래그
//! - `rules`: 앱별 규칙, `zone_sets`: 구역 세트, [`layout`]: 배치 저장·적용, `radial`: 방사형 메뉴
//!
//! 창 제목은 규칙과 배치의 패턴 대조에만 쓰고 저장하거나 로그에 남기지 않는다 (§12).
#![forbid(unsafe_code)]
// `CommandError`(x-core)의 `Unavailable`이 `Capability`를 그대로 담아 커서 생기는 경고다.
// 코어 타입을 바꾸기 전까지 이 크레이트에서는 허용한다.
#![allow(clippy::result_large_err)]

pub mod align;
pub mod commands;
pub mod config;
mod drag;
pub mod geom;
pub mod grid_edit;
pub mod layout;
mod radial;
mod rules;
mod zone_sets;
pub mod zones;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use serde_json::json;
use x_core::{
    ArgValue, CmdResult, CommandError, Done, Feedback, Invocation, LoadPolicy, ModuleContext, ModuleError,
    ModuleFactory, ModuleInstance, ModuleManifest, Origin, Undo,
};
use x_i18n::LocalizedText;
use x_pal::{Capability, Display, DisplayId, PalError, PalResult, Permission, Platform, Rect, WindowId, WindowInfo};

use crate::commands::{SnapKind, snap_kind};
use crate::config::{Quirk, WindowConfig};
use crate::geom::{
    Dir, Edge, Placement, Position, align, anchor, cycle_index, inner_area, lerp, nearest, push_inside, snap_rect,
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

/// 실제 호출로 본 앱별 제어 허용 `{app, ok}`.
pub const CONTROL_OBSERVED: &str = "window.control.observed";

/// 권한 전체가 아니라 이 앱만 허용되지 않은 실패.
fn app_blocked(e: &CommandError) -> bool {
    matches!(e, CommandError::Unavailable { capability: Capability::Blocked { reason, .. }, .. }
        if reason.key == x_pal::app_control::NOT_ALLOWED)
}

/// 창 관리 모듈 팩토리.
#[derive(Debug, Default, Clone)]
pub struct WindowModule {
    relay: drag::Relay,
}

#[async_trait]
impl ModuleFactory for WindowModule {
    fn manifest(&self) -> ModuleManifest {
        let mut m = ModuleManifest::new(MODULE_ID, "icon.module.window");
        m.commands = commands::all();
        m.permissions = vec![Permission::Accessibility];
        m.tiles = vec![
            x_core::TileSpec::new(align::TILE, "window.align.title", "icon.window.align", "window.align.grid")
                .size(2, 1),
        ];
        m.signals = vec!["window.layout.active", "window.drag.active", "window.ignore.apps", CONTROL_OBSERVED];
        // 드래그·규칙·배치 기억은 창 이벤트를 계속 봐야 한다. 모두 꺼져 있으면 첫 호출 때 로드한다 (§8.1).
        m.load = LoadPolicy::EagerIf(|cfg| WindowConfig::from_toml(cfg).needs_watch());
        m
    }

    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        let cfg = WindowConfig::with_quirks(&ctx.config, ctx.env.bus.get(config::QUIRKS_SIGNAL));
        let (added, removed) = load_ignore_overrides(&ctx);
        let zones_active = ctx
            .env
            .state
            .get(MODULE_ID, zone_sets::ACTIVE_KEY)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let inner = Arc::new(Inner {
            cfg: RwLock::new(cfg),
            state: Mutex::new(State {
                ignore_added: added,
                ignore_removed: removed,
                active_sets: zones_active,
                ..Default::default()
            }),
            place_lock: tokio::sync::Mutex::new(()),
            drag: Mutex::default(),
            radial: Mutex::default(),
            auto: Mutex::default(),
            align: Mutex::default(),
            created: tokio::sync::Notify::new(),
            changed: tokio::sync::Notify::new(),
            ctx,
        });
        inner.publish_ignore();
        inner.publish_layouts();
        inner.publish_align();
        inner.start_events(&self.relay);
        inner.refresh_drag(true).await;
        Ok(Arc::new(WindowInstance(inner)))
    }
}

fn load_ignore_overrides(ctx: &ModuleContext) -> (BTreeSet<String>, BTreeSet<String>) {
    let read = |key: &str| -> BTreeSet<String> {
        ctx.env.state.get(MODULE_ID, key).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    };
    (read("ignore_added"), read("ignore_removed"))
}

/// 창별 기억. 메모리에만 두고 창이 닫히면 버린다.
#[derive(Clone, Debug, Default, PartialEq)]
struct WinMem {
    /// 자유 프레임: X가 처음 배치하기 직전의 프레임.
    free: Option<Rect>,
    last: Option<Placement>,
    /// 스냅이 아닌 창을 X가 마지막으로 옮겨 놓은 자리. 그대로 있으면 자유 프레임을 바꾸지 않는다.
    moved: Option<Rect>,
}

#[derive(Debug, Default)]
struct State {
    mem: HashMap<WindowId, WinMem>,
    /// "부분 적용" HUD를 이미 보인 앱 (세션당 한 번, FR-WIN-013).
    warned_partial: HashSet<String>,
    /// `window.ignore.toggle`로 더하거나 뺀 앱. 설정 파일 목록 위에 얹는다.
    ignore_added: BTreeSet<String>,
    ignore_removed: BTreeSet<String>,
    /// 디스플레이별 활성 구역 세트 (FR-WIN-062).
    active_sets: HashMap<DisplayId, String>,
}

/// 잠금 규칙: `state`, `cfg`, `drag`, `radial`, `auto`는 하나씩 짧게 잡는다. 겹쳐 잡는 경우는
/// `state` → `cfg` 하나뿐이다. `drag`를 쥔 채 다른 것을 잡거나 `cfg`를 쥔 채 `state`를 잡으면 교착한다.
struct Inner {
    ctx: ModuleContext,
    cfg: RwLock<WindowConfig>,
    state: Mutex<State>,
    /// 배치는 한 번에 하나씩 (같은 창에 대한 순환 판정이 섞이지 않게).
    place_lock: tokio::sync::Mutex<()>,
    drag: Mutex<drag::DragState>,
    radial: Mutex<radial::RadialState>,
    auto: Mutex<layout::AutoState>,
    /// 마지막 정렬 (specs/02 §4.9).
    align: Mutex<align::AlignState>,
    /// 새 창이 열렸다 (배치 적용이 앱 실행을 기다릴 때).
    created: tokio::sync::Notify,
    /// 창 배치가 바뀌었다 (디스플레이 구성별 자동 기억).
    changed: tokio::sync::Notify,
}

struct WindowInstance(Arc<Inner>);

#[derive(Clone, Copy, Debug)]
struct Applied {
    actual: Rect,
    partial: bool,
}

fn fail_with(key: &str, app: &str) -> CommandError {
    CommandError::Failed { reason: LocalizedText::new(key).arg("app", app) }
}

fn unsupported() -> CommandError {
    CommandError::Unavailable {
        reason: LocalizedText::new("window.desktop.unsupported"),
        capability: Capability::unsupported("window.desktop.unsupported"),
    }
}

/// OS가 배치를 허용하지 않는 창이면 이유 (FR-WIN-015).
fn refusal(win: &WindowInfo) -> Option<&'static str> {
    if win.fullscreen {
        Some("window.refuse.fullscreen")
    } else if win.is_dialog {
        Some("window.refuse.dialog")
    } else if !win.movable {
        Some("window.refuse.not_movable")
    } else {
        None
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
        // 기다리는 쪽이 포기한 뒤에 시작하는 일은 하지 않는다. 실패로 알린 창이 뒤늦게 움직이면 안 된다.
        let deadline = std::time::Instant::now() + PAL_TIMEOUT;
        let f = move |p: &Platform| if std::time::Instant::now() < deadline { f(p) } else { Err(PalError::Timeout) };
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
        self.ctx.env.bus.set("window.ignore.apps", json!(self.effective_ignore()));
    }

    fn persist_ignore(&self) {
        let st = self.state.lock();
        self.ctx.env.state.set(MODULE_ID, "ignore_added", json!(st.ignore_added));
        self.ctx.env.state.set(MODULE_ID, "ignore_removed", json!(st.ignore_removed));
    }

    fn observed(&self, app: &str, ok: bool) {
        self.ctx.env.bus.set(CONTROL_OBSERVED, json!({ "app": app, "ok": ok }));
    }

    /// 대상 창을 찾고 배치할 수 있는지 판정한다 (FR-WIN-011, 012, 015).
    async fn target_window(&self, inv: &Invocation) -> Result<WindowInfo, CommandError> {
        let arg = inv.str_arg("window").map(str::to_string);
        let front = arg.is_none();
        let found = self
            .pal(move |p| -> PalResult<Option<WindowInfo>> {
                p.windows.capabilities().require()?;
                match arg {
                    None => p.windows.focused(),
                    Some(a) => {
                        if let Some(app) = a.strip_prefix("app:") {
                            if let Some(f) = p.windows.focused().ok().flatten().filter(|w| w.app_id == app) {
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
            .await;
        // 앞의 앱만 허용되지 않았으면 그 앱을 기록해 권한 화면에서 바로 허용할 수 있게 한다 (FR-WIN-084).
        if front
            && found.as_ref().is_err_and(app_blocked)
            && let Ok(Some(app)) = self.pal(|p| p.windows.frontmost_app()).await
        {
            self.observed(&app, false);
        }
        let win = found?.ok_or_else(|| CommandError::failed("window.no_window"))?;
        if self.is_ignored(&win.app_id) {
            return Err(fail_with("window.ignored", &win.app_id));
        }
        match refusal(&win) {
            Some(key) => Err(CommandError::failed(key)),
            None => Ok(win),
        }
    }

    async fn displays(&self) -> Result<Vec<Display>, CommandError> {
        let d = self.pal(|p| p.displays.displays()).await?;
        if d.is_empty() {
            return Err(CommandError::failed("window.display.none"));
        }
        Ok(d)
    }

    async fn set_and_read(&self, id: WindowId, r: Rect, quirk: Quirk) -> Result<Rect, CommandError> {
        self.pal(move |p| p.windows.set_frame_ordered(id, r, quirk.order)).await?;
        if quirk.settle_ms > 0 {
            tokio::time::sleep(Duration::from_millis(quirk.settle_ms)).await;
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
        self.animate(win, req, quirk).await;
        let first = self.set_and_read(win.id, req, quirk).await;
        // 앱마다 따로 허용하는 OS에서 이 앱을 제어할 수 있는지 알린다 (FR-SET-035).
        match &first {
            Ok(_) => self.observed(&win.app_id, true),
            Err(e) if app_blocked(e) => self.observed(&win.app_id, false),
            Err(_) => {}
        }
        let mut got = first?;
        if !got.approx_eq(&req, VERIFY_TOL) {
            got = self.set_and_read(win.id, req, quirk).await?;
        }
        let size_kept = quirk.no_resize || !win.resizable;
        if got.approx_eq(&req, VERIFY_TOL) {
            return Ok(Applied { actual: got, partial: size_kept && !req.approx_eq(&target, VERIFY_TOL) });
        }
        let fixed = push_inside(align(target, got.w, got.h, anchor), area);
        if !fixed.approx_eq(&got, VERIFY_TOL) {
            got = self.set_and_read(win.id, fixed, quirk).await?;
        }
        Ok(Applied { actual: got, partial: true })
    }

    /// 목표 직전까지 중간 프레임을 쓴다 (FR-WIN-016). 마지막 프레임과 검증은 실행기가 한다.
    async fn animate(&self, win: &WindowInfo, to: Rect, quirk: Quirk) {
        const FRAME: Duration = Duration::from_millis(16);
        let ms = {
            let c = self.cfg.read();
            if c.motion == config::MotionPref::Reduced { None } else { c.animation_ms }
        };
        let Some(ms) = ms.filter(|_| !win.frame.approx_eq(&to, VERIFY_TOL)) else { return };
        let (id, from) = (win.id, win.frame);
        let start = tokio::time::Instant::now();
        let total = Duration::from_millis(ms);
        loop {
            tokio::time::sleep(FRAME).await;
            let t = start.elapsed().as_secs_f32() / total.as_secs_f32();
            if t >= 1.0 {
                return;
            }
            let r = lerp(from, to, t);
            // 응답이 느린 앱이면 중간 프레임을 그만두고 바로 목표로 간다.
            if self.pal(move |p| p.windows.set_frame_ordered(id, r, quirk.order)).await.is_err() {
                return;
            }
        }
    }

    fn partial_feedback(&self, app: &str) -> Option<Feedback> {
        let first = self.state.lock().warned_partial.insert(app.to_string());
        first.then(|| Feedback::warning("icon.window.partial", LocalizedText::new("window.partial")))
    }

    fn quirk(&self, app: &str) -> Quirk {
        self.cfg.read().quirk(app)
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
        done.undo(Undo::new(LocalizedText::new("window.undo.label"), move || async move {
            me.undo_frame(id, before, prev).await
        }))
    }

    async fn undo_frame(self: Arc<Self>, id: WindowId, before: Rect, prev: WinMem) -> Result<(), CommandError> {
        let _g = self.place_lock.lock().await;
        self.undo_one(id, before, prev).await
    }

    /// `place_lock`을 잡고 부른다.
    async fn undo_one(&self, id: WindowId, before: Rect, prev: WinMem) -> Result<(), CommandError> {
        let win = match self.pal(move |p| p.windows.get(id)).await {
            Ok(w) => w,
            Err(CommandError::Failed { reason }) if reason.key == "error.pal.not_found" => {
                return Err(CommandError::failed("window.undo.closed"));
            }
            Err(e) => return Err(e),
        };
        let displays = self.displays().await?;
        let area = best_display(&displays, before).map(|d| d.work_area).unwrap_or(before);
        let quirk = self.quirk(&win.app_id);
        self.execute(&win, before, (Edge::Start, Edge::Start), area, quirk).await?;
        self.state.lock().mem.insert(id, prev);
        Ok(())
    }

    /// 여러 창을 옮긴 일을 한 번에 되돌린다 (FR-WIN-075). 그사이 닫힌 창은 건너뛴다.
    fn undo_all(self: &Arc<Self>, moved: Vec<(WindowId, Rect, WinMem)>) -> Undo {
        let me = self.clone();
        Undo::new(LocalizedText::new("window.undo.label"), move || async move {
            let _g = me.place_lock.lock().await;
            for (id, before, prev) in moved.into_iter().rev() {
                match me.undo_one(id, before, prev).await {
                    Err(e @ CommandError::Unavailable { .. }) => return Err(e),
                    Err(e) => tracing::debug!(error = %e, "되돌리지 못한 창을 건너뛴다"),
                    Ok(()) => {}
                }
            }
            Ok(())
        })
    }

    fn mem(&self, id: WindowId) -> WinMem {
        self.state.lock().mem.get(&id).cloned().unwrap_or_default()
    }

    /// 창을 위치에 놓고 기억한다. `before`는 되돌아갈 프레임이고, `place_lock`을 잡고 부른다.
    #[allow(clippy::too_many_arguments)]
    async fn place(
        &self,
        win: &WindowInfo,
        before: Rect,
        prev: &WinMem,
        work: Rect,
        command: &str,
        position: Position,
        cycle: usize,
    ) -> Result<Applied, CommandError> {
        let gaps = self.cfg.read().gaps;
        let target = snap_rect(work, gaps, position, win.frame);
        let quirk = self.quirk(&win.app_id);
        let applied = self.execute(win, target, anchor(&position), inner_area(work, gaps), quirk).await?;
        let snapped = prev.last.as_ref().is_some_and(|p| p.result.approx_eq(&before, CYCLE_TOL));
        let mem = WinMem {
            free: if snapped && prev.free.is_some() { prev.free } else { Some(before) },
            last: Some(Placement { command: command.into(), position, result: applied.actual, cycle }),
            moved: None,
        };
        self.state.lock().mem.insert(win.id, mem);
        Ok(applied)
    }

    async fn snap(self: &Arc<Self>, inv: &Invocation, kind: SnapKind) -> CmdResult {
        let _g = self.place_lock.lock().await;
        let win = self.target_window(inv).await?;
        let displays = self.displays().await?;
        let disp =
            best_display(&displays, win.frame).cloned().ok_or_else(|| CommandError::failed("window.display.none"))?;
        let cfg = self.cfg.read().clone();
        let work = disp.work_area;
        let prev = self.mem(win.id);
        let quirk = self.quirk(&win.app_id);
        let cmd = inv.command.as_str().to_string();

        if kind == SnapKind::Restore {
            let free = prev.free.ok_or_else(|| CommandError::failed("window.restore.no_free_frame"))?;
            let area = best_display(&displays, free).map(|d| d.work_area).unwrap_or(work);
            let target = push_inside(free, area);
            let applied = self.execute(&win, target, (Edge::Start, Edge::Start), area, quirk).await?;
            self.state.lock().mem.insert(win.id, WinMem { free: prev.free, last: None, moved: None });
            return Ok(self.done(&win, prev, applied));
        }

        // 순환: 같은 창에 같은 커맨드를 연달아 실행했을 때만 (FR-WIN-008).
        let last_same = prev.last.as_ref().filter(|p| p.command == cmd && p.result.approx_eq(&win.frame, CYCLE_TOL));
        let (work, pos, cycle) = match kind {
            SnapKind::Cycled(shape) => {
                let sizes = if cfg.cycle.is_empty() { &[(1, 2)][..] } else { &cfg.cycle[..] };
                let (dir, mirror) = shape.across();
                let mirrored = mirror.position(sizes[0]);
                // 옆 디스플레이로 막 넘어온 창은 그 디스플레이에서 처음부터 다시 돈다.
                let last = last_same.filter(|p| p.position != mirrored);
                let i = cycle_index(sizes.len(), last, win.frame, CYCLE_TOL);
                let wrapped = i == 0 && last.is_some();
                let frames: Vec<Rect> = displays.iter().map(|d| d.frame).collect();
                match nearest(disp.frame, &frames, dir, true).filter(|_| wrapped && cfg.cross_display) {
                    Some(n) => (displays[n].work_area, mirrored, 0),
                    None => (work, shape.position(sizes[i]), i),
                }
            }
            kind => {
                let pos = zones::first_position(kind, work, &cfg).expect("복원은 위에서 처리했다");
                (work, pos, 0)
            }
        };
        let applied = self.place(&win, win.frame, &prev, work, &cmd, pos, cycle).await?;
        Ok(self.done(&win, prev, applied))
    }

    /// 활성 창에서 그 방향으로 가장 가까운 창을 활성화한다.
    async fn focus_dir(&self, dir: Dir) -> CmdResult {
        if let Some(r) = self.focus_in_stack(dir).await {
            return r;
        }
        let (from, others) = self
            .pal(move |p| {
                p.windows.capabilities().require()?;
                let from = p.windows.focused()?;
                let id = from.as_ref().map(|w| w.id);
                let mut others = p.windows.list()?;
                others.retain(|w| Some(w.id) != id && p.windows.is_visible(w.id).unwrap_or(false));
                Ok((from, others))
            })
            .await?;
        let from = from.ok_or_else(|| CommandError::failed("window.no_window"))?;
        let frames: Vec<Rect> = others.iter().map(|w| w.frame).collect();
        let id = nearest(from.frame, &frames, dir, false)
            .map(|i| others[i].id)
            .ok_or_else(|| CommandError::failed("window.focus.none"))?;
        self.pal(move |p| p.windows.focus(id)).await?;
        Ok(Done::ok().result(json!({ "window": id.0 })))
    }

    /// 설정 파일에 쓴다. 모듈은 설정 저장소를 모르므로 코어 커맨드로 부탁한다.
    async fn write_config(&self, key: &str, value: toml::Value) -> Result<(), CommandError> {
        let inv = Invocation::new("settings.config.set", Origin::Internal)
            .with_arg("key", ArgValue::Str(key.into()))
            .with_arg("value", ArgValue::Str(value.to_string()));
        self.ctx.env.invoker.invoke(inv).await.map(|_| ())
    }

    fn view<T: serde::Serialize>(&self, kind: &str, vm: &T) {
        match serde_json::to_value(vm) {
            Ok(v) => self.ctx.env.shell.view(kind, v),
            Err(e) => tracing::error!(error = %e, kind, "뷰 모델을 만들지 못함"),
        }
    }

    async fn move_display(self: &Arc<Self>, inv: &Invocation, forward: bool) -> CmdResult {
        let _g = self.place_lock.lock().await;
        let win = self.target_window(inv).await?;
        let displays = display_order(&self.displays().await?);
        if displays.len() < 2 {
            return Err(CommandError::failed("window.display.only_one"));
        }
        let from =
            best_display(&displays, win.frame).cloned().ok_or_else(|| CommandError::failed("window.display.none"))?;
        let i = displays.iter().position(|d| d.id == from.id).unwrap_or(0);
        let n = displays.len();
        let to = displays[if forward { (i + 1) % n } else { (i + n - 1) % n }].clone();
        let cfg = self.cfg.read().clone();
        let prev = self.mem(win.id);
        let quirk = self.quirk(&win.app_id);
        // 스냅된 창은 같은 스냅 위치를 대상 디스플레이에서 다시 계산한다 (FR-WIN-021).
        let snapped = prev.last.clone().filter(|p| p.result.approx_eq(&win.frame, CYCLE_TOL));
        let (target, anc, area) = match &snapped {
            Some(p) => (
                snap_rect(to.work_area, cfg.gaps, p.position, win.frame),
                anchor(&p.position),
                inner_area(to.work_area, cfg.gaps),
            ),
            None => (transfer(win.frame, from.work_area, to.work_area), (Edge::Start, Edge::Start), to.work_area),
        };
        let applied = self.execute(&win, target, anc, area, quirk).await?;
        // X가 놓은 자리에 그대로 있을 때만 옛 자유 프레임을 잇는다. 사용자가 옮겼으면 지금 프레임이다.
        let kept = snapped.is_some() || prev.moved.is_some_and(|r| r.approx_eq(&win.frame, CYCLE_TOL));
        let mem = WinMem {
            free: prev.free.filter(|_| kept).or(Some(win.frame)),
            moved: snapped.is_none().then_some(applied.actual),
            last: snapped.map(|p| Placement { result: applied.actual, ..p }),
        };
        self.state.lock().mem.insert(win.id, mem);
        Ok(self.done(&win, prev, applied))
    }

    async fn toggle_ignore(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let app = match inv.str_arg("app") {
            Some(a) => Some(a.to_string()),
            None => {
                let focused = self.pal(|p| p.windows.focused()).await.ok().flatten().map(|w| w.app_id);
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
        self.refresh_drag(false).await;
        let key = if was { "window.ignore.removed" } else { "window.ignore.added" };
        let me = self.clone();
        Ok(Done::ok()
            .result(json!({ "app": app, "ignored": !was }))
            .feedback(Feedback::success("icon.window.ignore", LocalizedText::new(key).arg("app", &app)))
            .undo(Undo::new(LocalizedText::new("window.ignore.undo"), move || async move {
                {
                    let mut st = me.state.lock();
                    st.ignore_added = snapshot.0;
                    st.ignore_removed = snapshot.1;
                }
                me.persist_ignore();
                me.publish_ignore();
                me.refresh_drag(false).await;
                Ok(())
            })))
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
        let placement = ["window.snap.", "window.display.", "window.align."].iter().any(|p| cmd.starts_with(p));
        if placement && inv.context.repeat {
            return Ok(Done::ok().result(json!({ "ignored": "repeat" })));
        }
        if let Some(kind) = snap_kind(cmd) {
            return self.0.snap(&inv, kind).await;
        }
        if let Some(r) = self.0.window_word(&inv).await {
            return r;
        }
        match cmd {
            "window.display.next" => self.0.move_display(&inv, true).await,
            "window.display.previous" => self.0.move_display(&inv, false).await,
            "window.ignore.toggle" => self.0.toggle_ignore(&inv).await,
            "window.focus.left" => self.0.focus_dir(Dir::Left).await,
            "window.focus.right" => self.0.focus_dir(Dir::Right).await,
            "window.focus.up" => self.0.focus_dir(Dir::Up).await,
            "window.focus.down" => self.0.focus_dir(Dir::Down).await,
            "window.drag.toggle" => self.0.toggle_drag(&inv).await,
            "window.drag.native" => self.0.answer_native(&inv).await,
            "window.drag.drop" => self.0.drop_window(&inv, zones::Layer::Edge).await,
            "window.zone.drop" => self.0.drop_window(&inv, zones::Layer::ZoneSet).await,
            "window.zone.snap" => self.0.zone_snap(&inv).await,
            "window.zone.activate" => self.0.zone_activate(&inv).await,
            "window.zone.edit" => self.0.zone_edit(&inv).await,
            "window.zone.save" => self.0.zone_save(&inv).await,
            "window.rule.apply" => self.0.rule_apply(&inv).await,
            "window.layout.save" => self.0.layout_save(&inv).await,
            "window.layout.apply" => self.0.layout_apply(&inv).await,
            "window.layout.delete" => self.0.layout_delete(&inv),
            "window.layout.rename" => self.0.layout_rename(&inv),
            "window.layout.list" => self.0.layout_list(),
            "window.radial.show" => self.0.radial_show(&inv).await,
            "window.radial.choose" => self.0.radial_choose(&inv).await,
            "window.radial.size" => self.0.radial_size(&inv),
            c if commands::unsupported(c) => Err(unsupported()),
            c => Err(CommandError::UnknownCommand(c.to_string())),
        }
    }

    async fn on_config_changed(&self, config: &toml::Value) -> Result<(), ModuleError> {
        let remote = self.0.ctx.env.bus.get(config::QUIRKS_SIGNAL);
        *self.0.cfg.write() = WindowConfig::with_quirks(config, remote);
        self.0.publish_ignore();
        self.0.publish_align();
        self.0.refresh_drag(true).await;
        Ok(())
    }

    async fn on_intent(&self, surface: &str, intent: serde_json::Value) {
        if surface == "settings" {
            self.0.settings_intent(&intent);
        }
    }

    async fn stop(&self) {
        // 드래그 구독을 놓고, 지금 배치를 다음 실행을 위해 적는다. 창별 기억은 버린다.
        self.0.stop_drag();
        self.0.commit_auto();
        self.0.state.lock().mem.clear();
    }

    fn status(&self) -> serde_json::Value {
        let drag = self.0.drag.lock().status();
        let st = self.0.state.lock();
        json!({
            "remembered_windows": st.mem.len(),
            "ignore": self.0.effective_ignore_locked(&st),
            "active_zone_sets": st.active_sets,
            "drag_snap": drag,
        })
    }
}

impl Inner {
    fn effective_ignore_locked(&self, st: &State) -> Vec<String> {
        let cfg = self.cfg.read();
        let mut set: BTreeSet<String> =
            cfg.ignore.iter().filter(|a| !st.ignore_removed.contains(*a)).cloned().collect();
        set.extend(st.ignore_added.iter().cloned());
        set.into_iter().collect()
    }
}
