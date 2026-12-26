//! 드래그 스냅과 수식키 드래그 (specs/02 §4.3, §4.5, §8.4).
//!
//! 훅·창 이벤트·디스플레이 알림을 한 작업에서 순서대로 처리한다. 프레임마다의 영역 판정은
//! 셸이 미리 받은 표로 하고, 코어는 시작과 놓음만 안다.

use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::json;
use tokio::sync::mpsc;
use x_core::manager::DragSpec;
use x_core::{CmdResult, CommandError, Done, Feedback, Invocation, Undo};
use x_i18n::LocalizedText;
use x_pal::drag::DragMsg;
use x_pal::input::{HookMsg, Mods};
use x_pal::{Display, FrameOrder, Point, Rect, WindowEvent, WindowId, WindowInfo};
use x_viewmodel::ShellRequest;
use x_viewmodel::overlay::{
    DragSessionVm, LayerVm, OverlayZoneVm, PromptChoiceVm, PromptVm, RectVm, SessionPhase, ZoneTableVm, kind,
};

use crate::config::NativeChoice;
use crate::geom::{detach, nearest_corner, resize_corner};
use crate::zones::{Layer, ZoneLabel, ZoneTable, build_zone_table};
use crate::{Inner, WinMem, refusal};

/// 수식키 드래그로 줄일 수 있는 가장 작은 크기.
const MIN_SIZE: i32 = 80;
/// 끌기 시작한 창이 스냅된 자리에 있던 것으로 보는 거리. 알림이 올 때쯤이면 몇 px 움직여 있다.
const DETACH_REACH: i32 = 64;

#[derive(Debug)]
pub(crate) enum Ev {
    Drag(DragMsg),
    Window(WindowEvent),
    Displays,
}

/// 창·디스플레이·훅 알림의 구독. 이들에는 해지가 없으므로 한 번만 걸고,
/// 모듈을 껐다 켜면 받는 곳만 바꾼다.
#[derive(Clone, Debug, Default)]
pub(crate) struct Relay(Arc<Mutex<Option<mpsc::UnboundedSender<Ev>>>>);

impl Relay {
    fn send(&self, ev: Ev) {
        if let Some(tx) = &*self.0.lock() {
            let _ = tx.send(ev);
        }
    }
}

#[derive(Debug, Default)]
enum Session {
    #[default]
    None,
    /// 후보: 창 프레임이 따라 움직이는지 본다 (FR-WIN-033).
    Watching { win: WindowInfo, at: Point },
    /// 창을 끄는 중이거나 놓고 나서 셸의 답을 기다린다. `win`은 끌기 전 상태다.
    Live { win: WindowInfo, prev: WinMem, released: bool },
    /// 수식키 드래그.
    Grab(Grab),
}

#[derive(Clone, Debug)]
struct Grab {
    win: WindowInfo,
    prev: WinMem,
    start: Point,
    /// 끌기 시작할 때의 프레임 (스냅을 풀었으면 푼 뒤).
    base: Rect,
    /// 크기 조절이면 잡은 모서리.
    corner: Option<(bool, bool)>,
    order: FrameOrder,
    /// 드래그 스냅 세션을 함께 열었다 (FR-WIN-058).
    snapping: bool,
}

#[derive(Debug, Default)]
pub(crate) struct DragState {
    table: ZoneTable,
    /// X의 드래그 스냅이 켜져 있다.
    on: bool,
    /// 사용자가 X를 골랐지만 OS 타일링이 아직 켜져 있다 (FR-WIN-039).
    waiting_os: bool,
    session: Session,
    asked: bool,
    /// 표를 만들 때의 디스플레이. Dock 크기 변경은 알림이 없어 끌기 시작할 때 견준다.
    displays: Vec<Display>,
    spec: DragSpec,
}

impl DragState {
    pub fn status(&self) -> &'static str {
        match (self.on, self.waiting_os) {
            (true, _) => "on",
            (false, true) => "waiting_for_os_setting",
            (false, false) => "off",
        }
    }
}

pub(crate) fn rect_vm(r: Rect) -> RectVm {
    RectVm { x: r.x, y: r.y, w: r.w, h: r.h }
}

fn mod_names(m: Mods) -> Vec<String> {
    [(Mods::SHIFT, "shift"), (Mods::CTRL, "ctrl"), (Mods::ALT, "alt"), (Mods::CMD, "cmd")]
        .into_iter()
        .filter(|(x, _)| m.contains(*x))
        .map(|(_, n)| n.to_string())
        .collect()
}

impl Inner {
    /// 이벤트 구독을 걸고 처리 작업을 띄운다. 작업은 모듈이 멈추면 함께 끝난다.
    pub(crate) fn start_events(self: &Arc<Self>, relay: &Relay) {
        let (tx, mut rx) = mpsc::unbounded_channel::<Ev>();
        let env = &self.ctx.env;
        if relay.0.lock().replace(tx).is_none() {
            let r = relay.clone();
            env.platform.windows.watch(Box::new(move |ev| r.send(Ev::Window(ev))));
            let r = relay.clone();
            env.platform.displays.watch(Box::new(move |_| r.send(Ev::Displays)));
            let r = relay.clone();
            env.input.subscribe(Arc::new(move |m| {
                let ev = match m {
                    HookMsg::Drag(d) => d,
                    // 비상 해제: 진행 중인 드래그를 멈춘다.
                    HookMsg::Bypassed => DragMsg::Cancel,
                    _ => return,
                };
                r.send(Ev::Drag(ev));
            }));
        }
        let weak: Weak<Inner> = Arc::downgrade(self);
        self.ctx.tasks.spawn(async move {
            let mut next = None;
            loop {
                let Some(ev) = (match next.take() {
                    Some(e) => Some(e),
                    None => rx.recv().await,
                }) else {
                    return;
                };
                // 밀린 이동은 마지막 것만 처리한다 (FR-WIN-057).
                if matches!(ev, Ev::Drag(DragMsg::Move { .. })) {
                    next = rx.try_recv().ok();
                    if matches!(next, Some(Ev::Drag(DragMsg::Move { .. }))) {
                        continue;
                    }
                }
                let Some(me) = weak.upgrade() else { return };
                me.on_event(ev).await;
            }
        });
        let weak = Arc::downgrade(self);
        self.ctx.tasks.spawn(crate::layout::auto_loop(weak));
    }

    async fn on_event(self: &Arc<Self>, ev: Ev) {
        match ev {
            Ev::Drag(m) => self.on_drag(m).await,
            Ev::Displays => {
                self.cancel_session();
                self.on_displays_changed();
                self.refresh_drag(true).await;
            }
            Ev::Window(WindowEvent::Closed(id)) => {
                self.state.lock().mem.remove(&id);
                self.changed.notify_one();
            }
            Ev::Window(WindowEvent::Moved(id)) => {
                self.on_moved(id).await;
                self.changed.notify_one();
            }
            Ev::Window(WindowEvent::Created(id)) => {
                self.created.notify_waiters();
                self.changed.notify_one();
                // 기다리는 일이 있어 드래그 처리를 막지 않도록 따로 돈다.
                let me = self.clone();
                self.ctx.tasks.spawn(async move { me.on_created(id).await });
            }
            // OS 타일링 설정과 권한은 알림이 없다. 시스템 설정에서 돌아오는 때가 앱 전환이다.
            Ev::Window(WindowEvent::AppActivated(_)) => {
                self.created.notify_waiters();
                self.refresh_drag(false).await;
            }
            Ev::Window(WindowEvent::Focused(_)) => {}
        }
    }

    /// 켜짐 여부를 다시 정하고, 바뀌었거나 `rebuild`이면 표와 훅 구독을 새로 만든다 (FR-WIN-024, 032).
    pub(crate) async fn refresh_drag(self: &Arc<Self>, rebuild: bool) {
        let cfg = self.cfg.read().clone();
        let read = self
            .pal(|p| {
                Ok((
                    p.windows.capabilities().is_available(),
                    p.windows.edge_tiling().unwrap_or_default(),
                    p.displays.displays()?,
                    p.displays.refresh_hz(),
                ))
            })
            .await;
        let (allowed, tiling, displays, hz) = match read {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "드래그 영역 표를 만들지 못함");
                return;
            }
        };
        let wanted = allowed && cfg.drag.enabled;
        let on = wanted
            && match cfg.drag.native {
                NativeChoice::Ask => tiling.enabled == Some(false),
                NativeChoice::X => tiling.enabled != Some(true),
                NativeChoice::Os => false,
            };
        let active = self.state.lock().active_sets.clone();
        let ask = {
            let mut d = self.drag.lock();
            let changed = d.on != on;
            // 켜져 있다가 OS 타일링 때문에 꺼지는 것이면 이미 답했어도 다시 묻는다 (§11).
            let lost = d.on && !on && wanted && cfg.drag.native != NativeChoice::Os;
            d.on = on;
            d.waiting_os = wanted && !on && cfg.drag.native == NativeChoice::X;
            if changed || rebuild {
                let zones = if on { build_zone_table(0, &displays, &cfg, &active).zones } else { Vec::new() };
                d.table = ZoneTable { generation: d.table.generation + 1, zones };
                let vm = self.table_vm(&d.table, &cfg);
                drop(d);
                self.cancel_session();
                self.view(kind::ZONES, &vm);
                d = self.drag.lock();
            }
            d.displays = displays;
            let ask = lost || (wanted && !on && cfg.drag.native == NativeChoice::Ask && !d.asked);
            d.asked |= ask;
            ask
        };
        // 기본으로 켜진 것은 알릴 일이 아니다. 사용자가 X를 고른 때만 상태로 보인다.
        let chosen = on && cfg.drag.native == NativeChoice::X;
        self.ctx.env.bus.set(crate::SIGNAL_DRAG_SNAP, serde_json::json!(chosen));
        if ask {
            self.ask_native(tiling.enabled.is_none());
        }
        let mut modifier_ignore = cfg.modifier_ignore.clone();
        modifier_ignore.extend(self.effective_ignore());
        self.subscribe_drag(DragSpec {
            candidate: on,
            modifier: cfg.modifier_drag.filter(|_| allowed),
            modifier_ignore,
            min_move_us: (1_000_000.0 / hz.clamp(30.0, 480.0)) as u64,
        })
        .await;
    }

    async fn subscribe_drag(&self, spec: DragSpec) {
        {
            let mut d = self.drag.lock();
            if d.spec == spec {
                return;
            }
            d.spec = spec.clone();
        }
        let input = self.ctx.env.input.clone();
        // 훅 설치는 스레드를 기다리므로 블로킹 풀에서 한다.
        if let Ok(Err(e)) = tokio::task::spawn_blocking(move || input.set_drag(spec)).await {
            tracing::warn!(error = %e, "드래그 이벤트를 구독하지 못함");
        }
    }

    pub(crate) fn stop_drag(&self) {
        self.cancel_session();
        self.drag.lock().spec = DragSpec::default();
        if let Err(e) = self.ctx.env.input.set_drag(DragSpec::default()) {
            tracing::warn!(error = %e, "드래그 구독을 풀지 못함");
        }
        self.view(kind::ZONES, &ZoneTableVm::default());
    }

    fn table_vm(&self, t: &ZoneTable, cfg: &crate::config::WindowConfig) -> ZoneTableVm {
        let l = &self.ctx.env.localizer;
        let zones = t
            .zones
            .iter()
            .map(|z| OverlayZoneVm {
                id: z.id,
                layer: match z.layer {
                    Layer::Edge => LayerVm::Base,
                    Layer::ZoneSet => LayerVm::Modifier,
                },
                trigger: rect_vm(z.trigger),
                preview: rect_vm(z.preview),
                dwell_ms: z.dwell_ms,
                outline: matches!(&z.label, ZoneLabel::Zones(n) if n.len() == 1),
                label: match &z.label {
                    ZoneLabel::Snap(n) => l.text(&format!("cmd.window.snap.{n}.title")),
                    ZoneLabel::Zones(n) => n.iter().map(usize::to_string).collect::<Vec<_>>().join(" + "),
                },
                command: match z.layer {
                    Layer::Edge => "window.drag.drop".into(),
                    Layer::ZoneSet => "window.zone.drop".into(),
                },
            })
            .collect();
        ZoneTableVm {
            generation: t.generation,
            zones,
            modifiers: mod_names(cfg.drag.zone_modifier),
            motion: cfg.motion.as_str().into(),
        }
    }

    fn send_session(&self, phase: SessionPhase) {
        let generation = self.drag.lock().table.generation;
        self.view(kind::SESSION, &DragSessionVm { generation, phase, command: "window.drag.drop".into() });
        self.ctx.env.bus.set("window.drag.active", json!(phase == SessionPhase::Begin));
    }

    fn cancel_session(&self) {
        let s = std::mem::take(&mut self.drag.lock().session);
        if matches!(s, Session::Live { released: false, .. } | Session::Grab(Grab { snapping: true, .. })) {
            self.send_session(SessionPhase::Cancel);
        }
    }

    /// 드래그로 배치할 수 있는 창인가.
    fn draggable(&self, w: &WindowInfo) -> bool {
        refusal(w).is_none() && !self.is_ignored(&w.app_id)
    }

    async fn window_at(&self, a: Point, b: Point) -> Option<WindowInfo> {
        self.pal(move |p| Ok(p.windows.window_at(a)?.or(p.windows.window_at(b)?))).await.ok().flatten()
    }

    async fn on_drag(self: &Arc<Self>, m: DragMsg) {
        match m {
            DragMsg::Candidate { start, at } => {
                self.cancel_session();
                if !self.drag.lock().on {
                    return;
                }
                // 그사이 OS 타일링이 켜졌으면 X의 미리보기를 내지 않는다 (FR-WIN-039).
                if let Ok((tiling, displays)) =
                    self.pal(|p| Ok((p.windows.edge_tiling().unwrap_or_default(), p.displays.displays()?))).await
                {
                    let stale = self.drag.lock().displays != displays;
                    if stale || tiling.enabled == Some(true) {
                        self.refresh_drag(stale).await;
                    }
                    if !self.drag.lock().on {
                        return;
                    }
                }
                let Some(win) = self.window_at(at, start).await else { return };
                if self.draggable(&win) && !self.quirk(&win.app_id).no_drag {
                    self.drag.lock().session = Session::Watching { win, at };
                }
            }
            DragMsg::Grab { button, at } => self.on_grab(button, at).await,
            DragMsg::Move { at } => self.on_grab_move(at).await,
            DragMsg::End { at } => {
                self.on_grab_move(at).await;
                let release = {
                    let mut d = self.drag.lock();
                    match std::mem::take(&mut d.session) {
                        Session::Live { win, prev, .. } => {
                            d.session = Session::Live { win, prev, released: true };
                            true
                        }
                        Session::Grab(g) if g.snapping => {
                            d.session = Session::Live { win: g.win, prev: g.prev, released: true };
                            true
                        }
                        _ => false,
                    }
                };
                if release {
                    self.send_session(SessionPhase::Release);
                }
            }
            DragMsg::Cancel => {
                let grab = match &self.drag.lock().session {
                    Session::Grab(g) => Some(g.clone()),
                    _ => None,
                };
                self.cancel_session();
                // 수식키 드래그의 Esc는 끌기 전 자리로 되돌린다.
                if let Some(g) = grab {
                    let _g = self.place_lock.lock().await;
                    if let Err(e) = self.undo_one(g.win.id, g.win.frame, g.prev).await {
                        tracing::debug!(error = %e, "취소한 드래그를 되돌리지 못함");
                    }
                }
            }
        }
    }

    /// 끌던 창이 실제로 움직였다. 크기는 그대로고 위치만 바뀌었을 때만 창 드래그다 (FR-WIN-033).
    async fn on_moved(self: &Arc<Self>, id: WindowId) {
        let (win, at) = match &self.drag.lock().session {
            Session::Watching { win, at } if win.id == id => (win.clone(), *at),
            _ => return,
        };
        let Ok(cur) = self.pal(move |p| p.windows.get(id)).await else { return };
        if cur.frame == win.frame {
            return;
        }
        if (cur.frame.w, cur.frame.h) != (win.frame.w, win.frame.h) {
            self.drag.lock().session = Session::None;
            return;
        }
        let pointer = Point { x: at.x + cur.frame.x - win.frame.x, y: at.y + cur.frame.y - win.frame.y };
        let prev = self.mem(id);
        self.drag.lock().session = Session::Live { win: win.clone(), prev: prev.clone(), released: false };
        self.send_session(SessionPhase::Begin);
        if let Some(r) = self.free_frame(&win, &prev, cur.frame, pointer) {
            let order = self.quirk(&win.app_id).order;
            if self.pal(move |p| p.windows.set_frame_ordered(id, r, order)).await.is_ok() {
                self.state.lock().mem.remove(&id);
            }
        }
    }

    /// 스냅된 창을 끌어낸 것이면 바꿀 프레임 (FR-WIN-036).
    fn free_frame(&self, win: &WindowInfo, prev: &WinMem, now: Rect, pointer: Point) -> Option<Rect> {
        if !self.cfg.read().restore_on_drag || !win.resizable || self.quirk(&win.app_id).no_resize {
            return None;
        }
        let (free, last) = (prev.free?, prev.last.as_ref()?.result);
        let was_snapped = (win.frame.w - last.w).abs() <= 2
            && (win.frame.h - last.h).abs() <= 2
            && (win.frame.x - last.x).abs() <= DETACH_REACH
            && (win.frame.y - last.y).abs() <= DETACH_REACH;
        (was_snapped && (free.w, free.h) != (now.w, now.h)).then(|| detach(now, free, pointer))
    }

    async fn on_grab(self: &Arc<Self>, button: u8, at: Point) {
        self.cancel_session();
        let Some(win) = self.window_at(at, at).await else { return };
        let quirk = self.quirk(&win.app_id);
        let resizing = button == 1;
        if !self.draggable(&win) || (resizing && (!win.resizable || quirk.no_resize)) {
            return;
        }
        let prev = self.mem(win.id);
        let base = if resizing { None } else { self.free_frame(&win, &prev, win.frame, at) };
        let snapping = !resizing && !quirk.no_drag && self.drag.lock().on;
        let grab = Grab {
            corner: resizing.then(|| nearest_corner(win.frame, at)),
            base: base.unwrap_or(win.frame),
            order: quirk.order,
            start: at,
            snapping,
            prev,
            win,
        };
        self.drag.lock().session = Session::Grab(grab);
        if snapping {
            self.send_session(SessionPhase::Begin);
        }
    }

    async fn on_grab_move(&self, at: Point) {
        let g = match &self.drag.lock().session {
            Session::Grab(g) => g.clone(),
            _ => return,
        };
        let (dx, dy) = (at.x - g.start.x, at.y - g.start.y);
        let r = match g.corner {
            Some(c) => resize_corner(g.base, c, dx, dy, MIN_SIZE),
            None => Rect::new(g.base.x + dx, g.base.y + dy, g.base.w, g.base.h),
        };
        if (dx, dy) == (0, 0) {
            return;
        }
        let id = g.win.id;
        match self.pal(move |p| p.windows.set_frame_ordered(id, r, g.order)).await {
            // 옮기거나 크기를 바꾸면 더는 스냅된 창이 아니다. 누르기만 한 것은 아직 아니다.
            Ok(()) => {
                self.state.lock().mem.remove(&id);
            }
            Err(e) => {
                tracing::debug!(error = %e, "수식키 드래그를 멈춘다");
                self.cancel_session();
            }
        }
    }

    /// 셸이 놓은 자리를 알려 왔다 (FR-WIN-030). 세대가 다르거나 끌던 창이 없으면 무시한다.
    pub(crate) async fn drop_window(self: &Arc<Self>, inv: &Invocation, layer: Layer) -> CmdResult {
        let ignored = |why: &str| Ok(Done::ok().result(json!({ "ignored": why })));
        let (win, prev, zone) = {
            let mut d = self.drag.lock();
            if inv.i64_arg("generation") != Some(d.table.generation as i64) {
                return ignored("generation");
            }
            if !matches!(d.session, Session::Live { released: true, .. }) {
                return ignored("session");
            }
            let Session::Live { win, prev, .. } = std::mem::take(&mut d.session) else { unreachable!() };
            let zone = inv
                .i64_arg("zone")
                .and_then(|z| u16::try_from(z).ok())
                .and_then(|z| d.table.get(z))
                .filter(|z| z.layer == layer)
                .cloned();
            (win, prev, zone)
        };
        let Some(zone) = zone else { return ignored("no_zone") };
        let _g = self.place_lock.lock().await;
        let id = win.id;
        let cur = self.pal(move |p| p.windows.get(id)).await?;
        let command = inv.command.as_str();
        let applied = self.place(&cur, win.frame, &prev, zone.work, command, zone.position, 0).await?;
        Ok(self.done(&win, prev, applied))
    }

    pub(crate) async fn toggle_drag(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let was = self.cfg.read().drag.enabled;
        let on = inv.bool_arg("on").unwrap_or(!was);
        self.set_drag_enabled(on).await?;
        let me = self.clone();
        let key = if on { "window.drag.enabled" } else { "window.drag.disabled" };
        Ok(Done::ok()
            .result(json!({ "on": on }))
            .feedback(Feedback::success("icon.window.drag", key))
            .undo(Undo::new("window.drag.undo", move || async move { me.set_drag_enabled(was).await })))
    }

    async fn set_drag_enabled(self: &Arc<Self>, on: bool) -> Result<(), CommandError> {
        self.write_config("window.drag.enabled", toml::Value::Boolean(on)).await?;
        self.cfg.write().drag.enabled = on;
        self.refresh_drag(true).await;
        Ok(())
    }

    /// OS 타일링과 X 중 무엇을 쓸지 묻는다 (FR-WIN-038).
    fn ask_native(&self, unreadable: bool) {
        let l = &self.ctx.env.localizer;
        let choice = |id: &str| PromptChoiceVm {
            label: l.text(&format!("window.native.{id}.label")),
            detail: l.text(&format!("window.native.{id}.detail")),
            command: "window.drag.native".into(),
            args_json: json!({ "choice": id }).to_string(),
        };
        self.view(
            kind::PROMPT,
            &PromptVm {
                visible: true,
                title: l.text("window.native.title"),
                body: l.text(if unreadable { "window.native.unreadable" } else { "window.native.body" }),
                choices: vec![choice("x"), choice("os")],
            },
        );
    }

    pub(crate) async fn answer_native(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let x = inv.str_arg("choice") == Some("x");
        self.write_config("window.drag.native", toml::Value::String(if x { "x" } else { "os" }.into())).await?;
        self.cfg.write().drag.native = if x { NativeChoice::X } else { NativeChoice::Os };
        self.refresh_drag(true).await;
        if !x {
            return Ok(Done::ok().feedback(Feedback::info("icon.window.drag", "window.native.os.done")));
        }
        if !self.drag.lock().waiting_os {
            return Ok(Done::ok().feedback(Feedback::success("icon.window.drag", "window.drag.enabled")));
        }
        // OS 설정은 대신 바꾸지 않는다. 화면을 열어 주고, 꺼지면 앱 전환 때 알아챈다.
        if let Ok(Some(url)) = self.pal(|p| Ok(p.windows.edge_tiling()?.settings_url)).await {
            self.ctx.env.shell.request(ShellRequest::OpenUrl { url });
        }
        Ok(Done::ok().feedback(Feedback::info("icon.window.drag", LocalizedText::new("window.native.x.turn_off"))))
    }

    /// 새 창에 앱별 규칙을 한 번 적용한다 (FR-WIN-065).
    async fn on_created(self: &Arc<Self>, id: WindowId) {
        if self.cfg.read().rules.is_empty() {
            return;
        }
        // 제목은 창이 열린 뒤에 정해지는 앱이 많다.
        if self.cfg.read().rules.iter().any(|r| r.title.is_some()) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.apply_rule_to_new(id).await;
    }
}
