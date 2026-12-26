//! 동작 중인 입력 모듈.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use x_core::bus::CoreEvent;
use x_core::input_store::DeviceRecord;
use x_core::{ArgValue, Origin, Undo};
use x_core::{CmdResult, CommandError, Done, Feedback, Invocation, ModuleContext, ModuleError, ModuleInstance};
use x_i18n::LocalizedText;
use x_pal::input::{Chord, HookMsg, Key, Mods, ScrollDirection};
use x_pal::{DeviceClass, Display, InputDevice, OsKind, PalResult, SystemEvent, WindowEvent};
use x_viewmodel::{ActionVm, HudKind, HudVm};

use crate::action::{Action, ButtonValue, PressMode, assignable, validate_buttons};
use crate::config::{Fullscreen, InputConfig, Invalid, Overlay, Skipped};
use crate::pointer::{PointerPlan, apply_pointer, restore_pointer};
use crate::scheme::{Bucket, DEFAULT_SCHEME, Environment, Registry, Situation, compile, pointer_values, resolve};
use crate::synth::{Synth, SynthMsg};
use crate::write::{self, Edit};
use crate::{MODULE_ID, SIGNAL_MOUSE, SIGNAL_STATE, STATE_OVERLAY, STATE_SAFETY};

/// 같은 이벤트를 바꾸는 앱 (§11).
const OTHER_TOOLS: &[&str] = &["com.lujjjh.LinearMouse", "com.caldis.Mos"];
/// 자동 차단을 풀고 이 안에 또 걸리면 진단을 권한다 (§8.5).
const TRIP_AGAIN: Duration = Duration::from_secs(600);

/// 안전 상태 (FR-INP-063, 064).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafetyState {
    Normal,
    /// 비상 해제가 걸렸다. `input.transform.resume`까지 유지.
    Bypassed,
    /// 훅이 반복해서 끊겨 자동 차단했다. 재시작을 넘어 유지.
    Tripped,
}

impl SafetyState {
    fn persisted(self) -> Option<&'static str> {
        match self {
            SafetyState::Normal => None,
            SafetyState::Bypassed => Some("bypassed"),
            SafetyState::Tripped => Some("tripped"),
        }
    }
}

enum Event {
    Bypassed,
    Reinstalled,
    AppActivated,
    /// 활성 창이 바뀌거나 움직였다. 전체 화면 여부를 다시 본다.
    WindowChanged,
    DevicesChanged,
    DisplaysChanged,
    NaturalScrollChanged,
    PointerDisplay(u16),
    Woke,
    /// 버튼·제스처에 배정한 커맨드 (FR-INP-052, 055).
    Command {
        action: Action,
        down: bool,
        up: bool,
    },
}

struct State {
    base: InputConfig,
    /// `base`를 읽어 낸 설정 구획. 커맨드가 고칠 값을 여기서 찾는다.
    raw: toml::Value,
    skipped: Vec<Skipped>,
    /// 예전 판이 상태 저장소에 둔 값. 설정 파일로 옮기면 비운다.
    overlay: Overlay,
    /// `input.transform.toggle`의 실행 상태. 설정 파일과 무관하다.
    enabled: bool,
    safety: SafetyState,
    reinstalls: VecDeque<Instant>,
    /// 자동 차단을 푼 시각.
    untripped_at: Option<Instant>,
    blocked: bool,
    pointer_by_app: bool,
    pointer_by_display: bool,
    any_transform: bool,
    devices: Vec<InputDevice>,
    displays: Vec<Display>,
    /// 포인터가 있는 디스플레이 (`displays`의 칸, 0은 모름).
    pointer_display: u16,
    os_natural: bool,
    /// 적용하지 못한 포인터 설정의 이유 (문자열 키).
    pointer_notes: Vec<String>,
}

impl State {
    fn effective(&self) -> (InputConfig, Vec<String>) {
        let eff = self.overlay.apply(&self.base);
        let ex = eff.exceptions(&self.overlay);
        (eff, ex)
    }
}

struct Inner {
    ctx: ModuleContext,
    state: Mutex<State>,
    synth: Synth,
    registry: Mutex<Registry>,
    active_app: Mutex<Option<String>>,
    alive: AtomicBool,
    /// 다시 컴파일하고 적용하는 일을 한 번에 하나만 한다.
    gate: tokio::sync::Mutex<()>,
    /// 설정을 읽고 고쳐 쓰는 일을 한 번에 하나만 한다. `gate`보다 먼저 잡는다.
    writes: tokio::sync::Mutex<()>,
}

pub(crate) struct InputInstance {
    inner: Arc<Inner>,
}

impl InputInstance {
    pub(crate) async fn start(ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        let os = ctx.platform().os;
        let (base, skipped) = InputConfig::parse(&ctx.config, os).unwrap_or_else(|reason| {
            tracing::warn!(field = %reason.field, "입력 설정 오류. 기본값으로 시작");
            (InputConfig::default(), vec![Skipped { scheme: DEFAULT_SCHEME.into(), reason }])
        });
        let overlay: Overlay = ctx
            .env
            .state
            .get(MODULE_ID, STATE_OVERLAY)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let persisted = ctx.env.state.get(MODULE_ID, STATE_SAFETY);
        let safety = match persisted.as_ref().and_then(Value::as_str) {
            Some("tripped") => SafetyState::Tripped,
            Some("bypassed") => SafetyState::Bypassed,
            _ if ctx.env.input.bypassed() => SafetyState::Bypassed,
            _ => SafetyState::Normal,
        };
        if safety != SafetyState::Normal {
            // 재시작 뒤에도 해제·차단 상태로 뜬다 (§8.5).
            ctx.env.input.force_bypass();
        }
        if let Err(e) = ctx.env.input.set_emergency_combo(base.safety.bypass) {
            tracing::warn!(error = %e, "비상 해제 조합 설정 실패");
        }

        let synth = Synth::spawn(ctx.platform().input.clone(), ctx.env.input.shared().clone())
            .map_err(|e| ModuleError::Start(e.to_string()))?;
        let (tx, rx) = mpsc::unbounded_channel::<Event>();

        let inner = Arc::new(Inner {
            state: Mutex::new(State {
                os_natural: base.os_natural(os),
                base,
                raw: ctx.config.clone(),
                skipped,
                overlay,
                enabled: true,
                safety,
                reinstalls: VecDeque::new(),
                untripped_at: None,
                blocked: false,
                pointer_by_app: false,
                pointer_by_display: false,
                any_transform: false,
                devices: Vec::new(),
                displays: Vec::new(),
                pointer_display: 0,
                pointer_notes: Vec::new(),
            }),
            synth,
            registry: Mutex::default(),
            active_app: Mutex::new(None),
            alive: AtomicBool::new(true),
            gate: tokio::sync::Mutex::new(()),
            writes: tokio::sync::Mutex::new(()),
            ctx,
        });

        // 훅 메시지 구독. 소비 스레드에서 불리므로 채널로만 넘긴다.
        {
            let weak: Weak<Inner> = Arc::downgrade(&inner);
            let tx = tx.clone();
            inner.ctx.env.input.subscribe(Arc::new(move |msg| {
                let Some(me) = weak.upgrade() else { return };
                if !me.alive.load(Ordering::Acquire) {
                    return;
                }
                me.on_hook(msg, &tx);
            }));
        }
        // 코어가 부르는 감시 콜백. 모듈이 내려가면 아무것도 하지 않는다.
        let watch = |f: fn(&Inner, &mpsc::UnboundedSender<Event>)| {
            let weak = Arc::downgrade(&inner);
            let tx = tx.clone();
            move || {
                if let Some(me) = weak.upgrade().filter(|m| m.alive.load(Ordering::Acquire)) {
                    f(&me, &tx);
                }
            }
        };
        let p = inner.ctx.platform().clone();
        // 활성 앱 변화: 보간 취소(FR-INP-029), 앱별 포인터(FR-INP-043). 컨텍스트 워드는 코어가 갱신한다.
        {
            let weak = Arc::downgrade(&inner);
            let tx = tx.clone();
            p.windows.watch(Box::new(move |ev| {
                let Some(me) = weak.upgrade().filter(|m| m.alive.load(Ordering::Acquire)) else { return };
                match ev {
                    WindowEvent::AppActivated(id) => {
                        *me.active_app.lock() = Some(id);
                        me.synth.send(SynthMsg::Cancel);
                        let _ = tx.send(Event::AppActivated);
                    }
                    WindowEvent::Focused(_) | WindowEvent::Moved(_)
                        if me.state.lock().base.fullscreen == Fullscreen::Off =>
                    {
                        let _ = tx.send(Event::WindowChanged);
                    }
                    _ => {}
                }
            }));
        }
        let f = watch(|_, tx| drop(tx.send(Event::DevicesChanged)));
        p.devices.watch(Box::new(move |()| f()));
        let f = watch(|_, tx| drop(tx.send(Event::DisplaysChanged)));
        p.displays.watch(Box::new(move |()| f()));
        let f = watch(|_, tx| drop(tx.send(Event::NaturalScrollChanged)));
        p.pointer.watch_natural_scroll(Box::new(move |()| f()));
        let f = watch(|_, tx| drop(tx.send(Event::Woke)));
        p.system_state.watch(Box::new(move |ev| {
            if ev == SystemEvent::DidWake {
                f();
            }
        }));
        {
            let weak = Arc::downgrade(&inner);
            let mut rx = rx;
            inner.ctx.tasks.spawn(async move {
                while let Some(ev) = rx.recv().await {
                    let Some(me) = weak.upgrade() else { break };
                    // 창을 끌면 이동 알림이 쏟아진다. 이미 와 있는 것은 한 번만 처리한다.
                    let mut batch = vec![ev];
                    while let Ok(e) = rx.try_recv() {
                        let repeated = matches!(e, Event::WindowChanged)
                            && batch.last().is_some_and(|l| matches!(l, Event::WindowChanged));
                        if !repeated {
                            batch.push(e);
                        }
                    }
                    for ev in batch {
                        me.on_event(ev).await;
                    }
                }
            });
        }

        if let Ok(Some(w)) = inner.ctx.blocking(|p| p.windows.focused()).await {
            *inner.active_app.lock() = Some(w.app_id);
        }
        inner.check_fullscreen().await;
        if let Err(e) = inner.rebuild().await {
            tracing::warn!(error = %e, "입력 변환을 적용하지 못함");
        }
        inner.warn_skipped();
        inner.warn_other_tools().await;
        if inner.state.lock().overlay != Overlay::default() {
            // 시작이 끝나야 설정 변경 알림을 받을 수 있으므로 기다리지 않는다.
            let me = inner.clone();
            inner.ctx.tasks.spawn(async move {
                let _writing = me.writes.lock().await;
                if let Err(e) = me.migrate_overlay().await {
                    tracing::warn!(error = %e, "예전 입력 설정을 설정 파일로 옮기지 못함");
                }
            });
        }
        Ok(Arc::new(InputInstance { inner }))
    }
}

impl Inner {
    /// 훅 메시지. 소비 스레드에서 불리므로 합성 스레드나 채널로 넘기기만 한다.
    fn on_hook(&self, msg: HookMsg, tx: &mpsc::UnboundedSender<Event>) {
        let action = |id| self.registry.lock().action(id).cloned();
        let command = |action, down, up| drop(tx.send(Event::Command { action, down, up }));
        match msg {
            HookMsg::SmoothScroll { dx, dy, at_us, profile, mods } => {
                let params = self.registry.lock().profile(profile);
                self.synth.send(SynthMsg::Input { dx, dy, at_us, params, mods });
            }
            HookMsg::CancelSmooth => self.synth.send(SynthMsg::Cancel),
            HookMsg::Bypassed => {
                self.synth.send(SynthMsg::Cancel);
                self.synth.send(SynthMsg::Release);
                let _ = tx.send(Event::Bypassed);
            }
            HookMsg::ReleaseHeld => self.synth.send(SynthMsg::Release),
            HookMsg::HookReinstalled => drop(tx.send(Event::Reinstalled)),
            HookMsg::DisplayChanged { slot } => drop(tx.send(Event::PointerDisplay(slot))),
            HookMsg::ButtonAct { id, down } => match action(id) {
                Some(Action::Keys(chord)) => self.synth.send(SynthMsg::Chord { chord, down }),
                Some(a) => command(a, down, !down),
                None => {}
            },
            HookMsg::ButtonTap { id } => match action(id) {
                Some(Action::Keys(chord)) => self.synth.send(SynthMsg::Tap { chord, times: 1 }),
                Some(a) => command(a, true, true),
                None => {}
            },
            HookMsg::ButtonClick { button } => self.synth.send(SynthMsg::Click { button }),
            HookMsg::Zoom { steps } => {
                // 확대·축소는 표준 앱이 받는 ⌘+·⌘-로 낸다 (§14).
                let mods = if self.ctx.platform().os == OsKind::Macos { Mods::CMD } else { Mods::CTRL };
                let key = if steps > 0 { Key::Equal } else { Key::Minus };
                self.synth.send(SynthMsg::Tap { chord: Chord { mods, key }, times: steps.unsigned_abs() });
            }
            HookMsg::Hotkey { .. }
            | HookMsg::HotkeyReleased { .. }
            | HookMsg::SequenceStart { .. }
            | HookMsg::ObservedKey { .. }
            | HookMsg::ObservedClick
            | HookMsg::Drag(_)
            | HookMsg::Key { .. }
            | HookMsg::KeyReset => {}
        }
    }

    async fn on_event(self: &Arc<Self>, ev: Event) {
        match ev {
            Event::Bypassed => self.on_bypassed().await,
            Event::Reinstalled => self.on_reinstalled().await,
            Event::Command { action, down, up } => self.run_action(action, down, up),
            Event::AppActivated => {
                let by_app = self.state.lock().pointer_by_app;
                if by_app && let Err(e) = self.apply_pointer_now().await {
                    tracing::debug!(error = %e, "앱별 포인터 설정 실패");
                }
                self.check_fullscreen().await;
                // 시스템 설정에서 방향을 바꾸고 돌아온 경우. 알림을 놓쳐도 여기서 따라잡는다.
                self.check_natural_scroll().await;
            }
            Event::WindowChanged => self.check_fullscreen().await,
            Event::NaturalScrollChanged => self.check_natural_scroll().await,
            Event::PointerDisplay(slot) => {
                self.state.lock().pointer_display = slot;
                if let Err(e) = self.apply_pointer_now().await {
                    tracing::debug!(error = %e, "디스플레이별 포인터 설정 실패");
                }
            }
            Event::DevicesChanged => {
                let before = self.state.lock().devices.clone();
                // 테이블을 다시 만든다 (§11).
                let _ = self.rebuild().await;
                let gone = before.iter().any(|d| !self.state.lock().devices.iter().any(|n| n.id == d.id));
                if gone {
                    // 장치 분리: 보간을 버리고 눌린 합성 입력을 뗀다 (FR-INP-029, 069).
                    self.synth.send(SynthMsg::Cancel);
                    self.synth.send(SynthMsg::Release);
                }
            }
            Event::DisplaysChanged => drop(self.rebuild().await),
            Event::Woke => {
                if let Err(e) = self.ctx.env.input.check_alive() {
                    tracing::warn!(error = %e, "깨어난 뒤 훅을 다시 설치하지 못함");
                }
                let _ = self.rebuild().await;
            }
        }
    }

    /// 버튼에 배정한 커맨드. 정책 검사는 커맨드 시스템이 한다 (§12).
    fn run_action(&self, action: Action, down: bool, up: bool) {
        let Action::Command { id, args, mode } = action else { return };
        if down {
            let mut inv = Invocation::new(id.clone(), Origin::Hotkey);
            inv.args = args;
            let invoker = self.ctx.env.invoker.clone();
            self.ctx.tasks.spawn(async move {
                let _ = invoker.invoke(inv).await;
            });
        }
        if up && mode == PressMode::Hold {
            self.ctx.env.bus.emit(CoreEvent::CommandReleased { command: id.0 });
        }
    }

    /// 전체 화면 앱에서는 변환을 멈춘다 (`fullscreen = "off"`, FR-INP-034).
    async fn check_fullscreen(&self) {
        let suspend = self.state.lock().base.fullscreen == Fullscreen::Off
            && matches!(self.ctx.blocking(|p| p.windows.focused()).await, Ok(Some(w)) if w.fullscreen);
        self.ctx.env.input.set_suspended(suspend);
        if suspend {
            self.synth.send(SynthMsg::Cancel);
        }
    }

    /// OS의 스크롤 방향이 바뀌었으면 표를 다시 만든다 (FR-INP-023).
    async fn check_natural_scroll(&self) {
        if self.state.lock().base.os_natural.is_some() {
            return;
        }
        let known = self.state.lock().os_natural;
        if let Ok(Some(now)) = self.ctx.blocking(|p| p.pointer.natural_scroll()).await
            && now != known
        {
            let _ = self.rebuild().await;
        }
    }

    fn set_safety(&self, safety: SafetyState) {
        self.state.lock().safety = safety;
        match safety.persisted() {
            Some(v) => self.ctx.env.state.set(MODULE_ID, STATE_SAFETY, json!(v)),
            None => self.ctx.env.state.remove(MODULE_ID, STATE_SAFETY),
        }
    }

    /// 비상 해제 뒤처리 (§8.5): 보간 중지, 포인터 원래대로, 상태 기록, HUD.
    async fn on_bypassed(&self) {
        if self.state.lock().safety != SafetyState::Normal {
            return;
        }
        self.set_safety(SafetyState::Bypassed);
        let ledger = self.ctx.env.ledger.clone();
        if let Err(e) = self.ctx.blocking(move |p| restore_pointer(p, ledger.as_ref())).await {
            tracing::warn!(error = %e, "포인터 설정 복원 실패");
        }
        self.publish_state();
        self.ctx.env.bus.emit(CoreEvent::InputBypassed);
        self.hud("input.hud.bypassed");
    }

    /// FR-INP-062, 063: 창 안에 재설치가 `trip_count`번이면 자동 차단.
    async fn on_reinstalled(&self) {
        let (trip, again) = {
            let mut s = self.state.lock();
            let now = Instant::now();
            let window = Duration::from_secs(s.base.safety.trip_window_s);
            s.reinstalls.push_back(now);
            while s.reinstalls.front().is_some_and(|t| now.duration_since(*t) > window) {
                s.reinstalls.pop_front();
            }
            let trip = s.reinstalls.len() as u32 >= s.base.safety.trip_count && s.safety != SafetyState::Tripped;
            (trip, s.untripped_at.is_some_and(|t| now.duration_since(t) < TRIP_AGAIN))
        };
        if !trip {
            return;
        }
        tracing::warn!("입력 훅이 반복해서 끊겨 변환을 멈춤");
        self.set_safety(SafetyState::Tripped);
        // 비상 해제와 같은 경로로 단축키 가로채기와 창 드래그까지 모두 멈춘다 (§8.5).
        self.ctx.env.input.force_bypass();
        if let Err(e) = self.rebuild().await {
            tracing::debug!(error = %e, "자동 차단 후 재구성 실패");
        }
        self.hud(if again { "input.hud.tripped_again" } else { "input.hud.tripped" });
    }

    /// 건너뛴 스킴과 이유를 알린다 (§11).
    fn warn_skipped(&self) {
        let first = self.state.lock().skipped.first().cloned();
        let Some(Skipped { scheme, reason }) = first else { return };
        tracing::warn!(field = %reason.field, "잘못된 입력 설정을 건너뜀");
        let loc = &self.ctx.env.localizer;
        let text = LocalizedText::new("input.hud.invalid")
            .arg("scheme", scheme)
            .arg("field", &reason.field)
            .arg("reason", loc.text(reason.key));
        self.ctx.env.shell.hud(HudVm {
            kind: HudKind::Warning,
            icon: "icon.warning".into(),
            text: loc.render(&text),
            action: None,
            secondary: None,
            duration_ms: 6_000,
            progress: None,
        });
    }

    /// 이중 변환이 생기는 앱이 돌고 있으면 끄라고 안내한다.
    async fn warn_other_tools(&self) {
        if !self.state.lock().any_transform {
            return;
        }
        let Ok(apps) = self.ctx.blocking(|p| p.apps.list()).await else { return };
        let Some(app) = apps.into_iter().find(|a| a.running && OTHER_TOOLS.contains(&a.id.as_str())) else { return };
        self.ctx.env.shell.hud(HudVm {
            kind: HudKind::Warning,
            icon: "icon.warning".into(),
            text: self.ctx.env.localizer.render(&LocalizedText::new("input.hud.other_tool").arg("app", app.name)),
            action: None,
            secondary: None,
            duration_ms: 6_000,
            progress: None,
        });
    }

    fn hud(&self, key: &str) {
        let loc = &self.ctx.env.localizer;
        self.ctx.env.shell.hud(HudVm {
            kind: HudKind::Warning,
            icon: "icon.input.bypassed".into(),
            text: loc.text(key),
            action: Some(ActionVm {
                label: loc.text("input.hud.resume"),
                command: "input.transform.resume".into(),
                args_json: "{}".into(),
            }),
            secondary: None,
            duration_ms: 10_000,
            progress: None,
        });
    }

    fn publish_state(&self) {
        let (state, transforming) = {
            let s = self.state.lock();
            (label(&s), s.transforming())
        };
        self.ctx.env.bus.set(SIGNAL_STATE, json!(state));
        self.ctx.env.bus.set(crate::SIGNAL_TRANSFORMING, json!(transforming));
    }

    /// 본 장치를 저장소에 적고 마우스 연결 신호를 낸다 (FR-INP-012).
    fn note_devices(&self, list: &[InputDevice]) {
        let any = list.iter().any(|d| matches!(d.class, DeviceClass::Mouse | DeviceClass::Trackball) && !d.builtin);
        self.ctx.env.bus.set(SIGNAL_MOUSE, json!(any));
        let Some(store) = self.ctx.env.state.input_devices() else { return };
        for d in list {
            let r = store.device_seen(&DeviceRecord {
                key: d.key(),
                name: d.name.clone(),
                class: class_name(d.class).into(),
                alias: None,
                last_seen: x_core::unix_now(),
            });
            if let Err(e) = r {
                tracing::warn!(error = %e, "입력 장치 기록 실패");
            }
        }
    }

    /// 판정 테이블을 다시 컴파일해 원자적으로 교체하고 포인터 설정을 맞춘다 (FR-INP-061).
    async fn rebuild(&self) -> PalResult<()> {
        let _one = self.gate.lock().await;
        let (devices, displays, natural) =
            self.ctx.blocking(|p| (p.devices.list(), p.displays.displays(), p.pointer.natural_scroll())).await;
        let os = self.ctx.platform().os;
        let (compiled, active, devices_now) = {
            let mut s = self.state.lock();
            // 읽지 못하면 마지막으로 안 값을 쓴다.
            if let Ok(d) = devices {
                s.devices = d;
            }
            if let Ok(d) = displays {
                s.displays = d;
            }
            // 설정으로 못 박지 않았으면 OS의 실제 값을 쓴다 (FR-INP-023).
            s.os_natural = match (s.base.os_natural, natural) {
                (Some(v), _) | (None, Ok(Some(v))) => v,
                _ => s.base.os_natural(os),
            };
            let (eff, exceptions) = s.effective();
            let env = Environment {
                exceptions: &exceptions,
                os_natural: s.os_natural,
                os,
                devices: &s.devices,
                displays: &s.displays,
            };
            let compiled = compile(&eff, &env, &mut self.registry.lock());
            let active = s.enabled && s.safety != SafetyState::Tripped;
            (compiled, active, s.devices.clone())
        };
        self.note_devices(&devices_now);
        let transform = active && compiled.any_transform;
        let track = active && compiled.pointer_by_display;
        if !transform {
            self.synth.send(SynthMsg::Cancel);
            self.synth.send(SynthMsg::Release);
        }
        let input = &self.ctx.env.input;
        let table = (transform || track).then_some(compiled.table);
        let res = input.set_input_active(active).and(input.set_transform(table, compiled.apps, track));
        {
            let mut s = self.state.lock();
            s.blocked = res.is_err();
            s.pointer_by_app = compiled.pointer_by_app;
            s.pointer_by_display = compiled.pointer_by_display;
            s.any_transform = compiled.any_transform;
        }
        let pres = self.apply_pointer_now().await;
        self.publish_state();
        res.and(pres)
    }

    /// 지금 상황에 맞는 포인터 설정을 OS에 적용한다 (FR-INP-040–045).
    async fn apply_pointer_now(&self) -> PalResult<()> {
        let plan = {
            let s = self.state.lock();
            if s.enabled && s.safety == SafetyState::Normal && !self.ctx.env.input.bypassed() {
                let (eff, _) = s.effective();
                let app = self.active_app.lock().clone();
                let display = (s.pointer_display as usize).checked_sub(1).and_then(|i| s.displays.get(i));
                let at = |bucket, device| Situation { bucket, device, app: app.as_deref(), display };
                let global = resolve(&eff, &at(Bucket::Other, None)).pointer;
                let values = pointer_values(&global);
                let devices = s
                    .devices
                    .iter()
                    .filter(|d| Bucket::of(d.class) != Bucket::Other)
                    .map(|d| (d.id.clone(), pointer_values(&resolve(&eff, &at(Bucket::of(d.class), Some(d))).pointer)))
                    .filter(|(_, v)| *v != values)
                    .collect();
                PointerPlan { global: values, devices, curve: global.curve_points().map(<[_]>::to_vec) }
            } else {
                PointerPlan::default()
            }
        };
        let ledger = self.ctx.env.ledger.clone();
        let notes = self.ctx.blocking(move |p| apply_pointer(p, ledger.as_ref(), &plan)).await?;
        self.state.lock().pointer_notes = notes;
        Ok(())
    }

    /// 설정 파일에 적는다. 코어가 `on_config_changed`로 다시 알린다.
    async fn write_config(&self, key: &[String], value: &toml::Value) -> Result<(), CommandError> {
        let inv = Invocation::new("settings.config.set", Origin::Internal)
            .with_arg("key", ArgValue::Str(format!("{MODULE_ID}.{}", key.join("."))))
            .with_arg("value", ArgValue::Str(value.to_string()));
        self.ctx.env.invoker.invoke(inv).await.map(|_| ())
    }

    /// 고칠 것을 설정 파일에 적고 되돌리는 일을 낸다. 적거나 적용하지 못하면 원래 값으로 돌려놓는다.
    async fn commit(&self, edits: &[Edit]) -> Result<Vec<Edit>, CommandError> {
        let before = self.state.lock().raw.clone();
        let mut after = before.clone();
        let (undo, keys) = write::apply(&mut after, edits);
        let mut res = Ok(());
        let mut done = Vec::new();
        for key in &keys {
            res = self.write_config(key, &write::value_at(&after, key)).await;
            if res.is_err() {
                break;
            }
            done.push(key);
        }
        if res.is_ok() {
            res = self.rebuild().await.map_err(CommandError::from);
        }
        if let Err(e) = res {
            for key in done {
                let _ = self.write_config(key, &write::value_at(&before, key)).await;
            }
            return Err(e);
        }
        Ok(undo)
    }

    /// 상태 저장소에 남은 옛 값을 설정 파일로 옮긴다. 남겨 두면 설정 창에서 바꾼 값을 계속 덮는다. `writes`를 잡고 부른다.
    async fn migrate_overlay(&self) -> Result<(), CommandError> {
        let (edits, before) = {
            let s = self.state.lock();
            if s.overlay == Overlay::default() {
                return Ok(());
            }
            (write::migrate(&s.raw, &s.base, &s.overlay), s.raw.clone())
        };
        self.commit(&edits).await?;
        {
            let mut s = self.state.lock();
            // 시작하는 중이면 변경 알림이 오지 않는다. 적은 값을 직접 반영한다.
            if s.raw == before {
                write::apply(&mut s.raw, &edits);
                if let Ok((base, _)) = InputConfig::parse(&s.raw, self.ctx.platform().os) {
                    s.base = base;
                }
            }
            s.overlay = Overlay::default();
        }
        self.ctx.env.state.remove(MODULE_ID, STATE_OVERLAY);
        Ok(())
    }

    /// 커맨드로 설정을 바꾸고 되돌리기를 만든다.
    async fn change_config(
        self: &Arc<Self>,
        f: impl FnOnce(&State) -> Result<Vec<Edit>, CommandError>,
        feedback: Feedback,
    ) -> CmdResult {
        let _writing = self.writes.lock().await;
        self.migrate_overlay().await?;
        let edits = f(&self.state.lock())?;
        let undo = self.commit(&edits).await?;
        let me = self.clone();
        Ok(Done::ok().feedback(feedback).undo(Undo::new("input.undo.settings", move || async move {
            let _writing = me.writes.lock().await;
            me.commit(&undo).await.map(|_| ())
        })))
    }

    fn check_scheme(&self, scheme: Option<&str>) -> Result<Option<String>, CommandError> {
        match scheme {
            None => Ok(None),
            Some(n) if n == DEFAULT_SCHEME => Ok(None),
            Some(n) => {
                if self.state.lock().base.scheme.iter().any(|s| s.name == n) {
                    Ok(Some(n.to_string()))
                } else {
                    Err(CommandError::invalid("scheme", "input.error.unknown_scheme"))
                }
            }
        }
    }

    fn current_app(&self, inv: &Invocation) -> Option<String> {
        inv.str_arg("app")
            .map(str::to_string)
            .or_else(|| inv.context.active_app.clone())
            .or_else(|| self.active_app.lock().clone())
    }

    async fn handle(self: &Arc<Self>, inv: Invocation) -> CmdResult {
        match inv.command.as_str() {
            "input.transform.toggle" => {
                let (prev, on) = {
                    let mut s = self.state.lock();
                    let prev = s.enabled;
                    s.enabled = inv.bool_arg("on").unwrap_or(!prev);
                    (prev, s.enabled)
                };
                self.rebuild().await?;
                let key = if on { "input.feedback.transform_on" } else { "input.feedback.transform_off" };
                let me = self.clone();
                Ok(Done::ok().feedback(Feedback::success("icon.input.transform", key)).undo(Undo::new(
                    "input.undo.transform",
                    move || async move {
                        me.state.lock().enabled = prev;
                        me.rebuild().await.map_err(CommandError::from)
                    },
                )))
            }
            "input.transform.resume" => {
                self.ctx.env.input.resume();
                {
                    let mut s = self.state.lock();
                    s.reinstalls.clear();
                    if s.safety == SafetyState::Tripped {
                        s.untripped_at = Some(Instant::now());
                    }
                }
                self.set_safety(SafetyState::Normal);
                self.ctx.env.bus.emit(CoreEvent::InputResumed);
                self.rebuild().await?;
                Ok(Done::ok().feedback(Feedback::success("icon.input.resume", "input.feedback.resumed")))
            }
            "input.smooth.toggle" => {
                let scheme = self.check_scheme(inv.str_arg("scheme"))?;
                let on = inv.bool_arg("on");
                let current = {
                    let s = self.state.lock();
                    let (eff, _) = s.effective();
                    let own = match &scheme {
                        None => eff.default.scroll.smooth,
                        Some(n) => eff.scheme.iter().rev().find(|x| &x.name == n).and_then(|x| x.scroll.smooth),
                    };
                    own.unwrap_or_else(|| resolve(&eff, &Situation::class(Bucket::Mouse)).scroll.smooth)
                };
                let new = on.unwrap_or(!current);
                let key = if new { "input.feedback.smooth_on" } else { "input.feedback.smooth_off" };
                self.change_config(
                    move |_| Ok(vec![Edit::new(scheme.as_deref(), &["scroll", "smooth"], new.into())]),
                    Feedback::success("icon.input.smooth", key),
                )
                .await
            }
            "input.direction.set" => {
                let scheme = self.check_scheme(inv.str_arg("scheme"))?;
                let raw = inv.str_arg("direction").unwrap_or("system");
                serde_json::from_value::<ScrollDirection>(json!(raw))
                    .map_err(|_| CommandError::invalid("direction", "error.arg.type"))?;
                let edit = Edit::new(scheme.as_deref(), &["scroll", "direction"], raw.into());
                self.change_config(
                    move |_| Ok(vec![edit]),
                    Feedback::success("icon.input.direction", "input.feedback.direction_set"),
                )
                .await
            }
            "input.pointer.set" => {
                let scheme = self.check_scheme(inv.str_arg("scheme"))?;
                let speed = inv.f64_arg("speed");
                let accel = inv.bool_arg("acceleration");
                if speed.is_none() && accel.is_none() {
                    return Err(CommandError::invalid("speed", "input.error.nothing_to_set"));
                }
                self.change_config(
                    move |_| {
                        let set = |k, v| Edit::new(scheme.as_deref(), &["pointer", k], v);
                        let speed = speed.map(|v| set("speed", v.clamp(0.0, 1.0).into()));
                        let accel = accel.map(|a| set("acceleration", if a { "on" } else { "off" }.into()));
                        Ok(speed.into_iter().chain(accel).collect())
                    },
                    Feedback::success("icon.input.pointer", "input.feedback.pointer_set"),
                )
                .await
            }
            "input.scheme.toggle" => {
                let name = inv.str_arg("name").unwrap_or_default().to_string();
                let on = inv.bool_arg("on");
                let current = {
                    let s = self.state.lock();
                    let (eff, _) = s.effective();
                    eff.scheme.iter().find(|x| x.name == name).map(|x| x.enabled)
                };
                let Some(current) = current else {
                    return Err(CommandError::invalid("name", "input.error.unknown_scheme"));
                };
                let new = on.unwrap_or(!current);
                let key = if new { "input.feedback.scheme_on" } else { "input.feedback.scheme_off" };
                let text = LocalizedText::new(key).arg("name", &name);
                self.change_config(
                    move |s| Ok(vec![write::scheme_enabled(&s.raw, &name, new)]),
                    Feedback::success("icon.input.scheme", text),
                )
                .await
            }
            "input.exception.toggle" => {
                let Some(app) = self.current_app(&inv) else {
                    return Err(CommandError::invalid("app", "input.error.no_app"));
                };
                let excepted = {
                    let s = self.state.lock();
                    s.effective().1.contains(&app)
                };
                let key = if excepted { "input.feedback.exception_removed" } else { "input.feedback.exception_added" };
                let text = LocalizedText::new(key).arg("app", &app);
                self.change_config(
                    move |s| Ok(write::exceptions(&s.base, &[(app, !excepted)].into())),
                    Feedback::success("icon.input.exception", text),
                )
                .await
            }
            "input.scheme.show" => Ok(Done::ok().result(self.scheme_report())),
            "input.device.list" => {
                let list = self.ctx.blocking(|p| p.devices.list()).await?;
                self.note_devices(&list);
                self.state.lock().devices = list;
                Ok(Done::ok().result(json!({ "devices": self.device_report() })))
            }
            "input.device.alias" => {
                let key = inv.str_arg("device").unwrap_or_default().to_string();
                let alias = inv.str_arg("alias").map(str::trim).filter(|a| !a.is_empty()).map(String::from);
                let before = self.known_devices().into_iter().find(|d| d.key == key).and_then(|d| d.alias);
                self.set_alias(&key, alias.as_deref())?;
                let me = self.clone();
                Ok(Done::ok().feedback(Feedback::success("icon.input.device", "input.feedback.alias_set")).undo(
                    Undo::new("input.undo.settings", move || async move { me.set_alias(&key, before.as_deref()) }),
                ))
            }
            "input.device.forget" => {
                let key = inv.str_arg("device").unwrap_or_default();
                let store = self.ctx.env.state.input_devices();
                let removed = store.map_or(Ok(false), |s| s.forget_device(key)).map_err(x_pal::PalError::Os)?;
                if !removed {
                    return Err(CommandError::invalid("device", "input.error.unknown_device"));
                }
                Ok(Done::ok().feedback(Feedback::success("icon.input.device", "input.feedback.device_forgotten")))
            }
            "input.button.set" => {
                let scheme = self.check_scheme(inv.str_arg("scheme"))?;
                let button = inv.str_arg("button").unwrap_or_default().to_string();
                let value = ButtonValue::parse_text(inv.str_arg("action").unwrap_or("default"));
                let os = self.ctx.platform().os;
                // 주 클릭 보호, 순환, 읽을 수 없는 값은 저장하지 않는다 (FR-INP-054).
                let reject = |arg: &str, e: Invalid| CommandError::invalid(arg, e.key);
                assignable(&button).map_err(|e| reject("button", e))?;
                self.change_config(
                    move |s| {
                        let own = match &scheme {
                            None => Some(&s.base.default.buttons),
                            Some(n) => s.base.scheme.iter().find(|s| &s.name == n).map(|s| &s.buttons),
                        };
                        let mut merged = own.cloned().unwrap_or_default();
                        merged.insert(button.clone(), value.clone());
                        validate_buttons(&merged, os).map_err(|e| reject("action", e))?;
                        let v = toml::Value::try_from(&value)
                            .map_err(|_| CommandError::invalid("action", "input.invalid.action"))?;
                        Ok(vec![Edit::new(scheme.as_deref(), &["buttons", &button], v)])
                    },
                    Feedback::success("icon.input", "input.feedback.button_set"),
                )
                .await
            }
            other => Err(CommandError::UnknownCommand(other.to_string())),
        }
    }

    fn known_devices(&self) -> Vec<DeviceRecord> {
        self.ctx.env.state.input_devices().map(|s| s.devices()).unwrap_or_default()
    }

    fn set_alias(&self, key: &str, alias: Option<&str>) -> Result<(), CommandError> {
        let store = self.ctx.env.state.input_devices();
        if store.map_or(Ok(false), |s| s.set_device_alias(key, alias)).map_err(x_pal::PalError::Os)? {
            Ok(())
        } else {
            Err(CommandError::invalid("device", "input.error.unknown_device"))
        }
    }

    /// 연결된 장치와 전에 본 장치 (FR-INP-012). `ambiguous`는 같은 모델이 둘인데 일련번호가 없어
    /// 스킴 조건으로 구분할 수 없다는 뜻이다 (§11).
    fn device_report(&self) -> Vec<Value> {
        let live = self.state.lock().devices.clone();
        let known = self.known_devices();
        let alias = |key: &str| known.iter().find(|k| k.key == key).and_then(|k| k.alias.clone());
        let mut out: Vec<Value> = live
            .iter()
            .map(|d| {
                let key = d.key();
                json!({
                    "id": d.id, "key": key, "name": d.name, "class": class_name(d.class), "builtin": d.builtin,
                    "alias": alias(&key), "connected": true,
                    "ambiguous": live.iter().filter(|o| o.key() == key).count() > 1,
                })
            })
            .collect();
        out.extend(known.iter().filter(|k| !live.iter().any(|d| d.key() == k.key)).map(|k| {
            json!({
                "id": null, "key": k.key, "name": k.name, "class": k.class, "builtin": false,
                "alias": k.alias, "connected": false, "ambiguous": false,
            })
        }));
        out
    }

    /// FR-INP-009: 지금 맞는 스킴과 항목별 출처. 종류마다, 그리고 연결된 장치마다 따로 푼다.
    fn scheme_report(&self) -> Value {
        let s = self.state.lock();
        let (eff, ex) = s.effective();
        let app = self.active_app.lock().clone();
        let exception = app.as_ref().is_some_and(|a| ex.contains(a));
        let display = (s.pointer_display as usize).checked_sub(1).and_then(|i| s.displays.get(i));
        let report = |bucket, device| {
            let r = resolve(&eff, &Situation { bucket, device, app: app.as_deref(), display });
            let origins: serde_json::Map<String, Value> =
                r.origins.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            json!({
                "matched": r.matched, "exception": exception, "settings": r.scroll, "pointer": r.pointer,
                "buttons": r.buttons, "gesture": r.gesture, "origins": origins,
            })
        };
        let buckets: serde_json::Map<String, Value> =
            [("mouse", Bucket::Mouse), ("trackpad", Bucket::Trackpad), ("other", Bucket::Other)]
                .into_iter()
                .map(|(k, b)| (k.to_string(), report(b, None)))
                .collect();
        let devices: serde_json::Map<String, Value> =
            s.devices.iter().map(|d| (d.id.clone(), report(Bucket::of(d.class), Some(d)))).collect();
        let global = resolve(&eff, &Situation { bucket: Bucket::Other, device: None, app: app.as_deref(), display });
        let schemes: Vec<Value> = eff
            .scheme
            .iter()
            .map(|c| json!({ "name": c.name, "enabled": c.enabled, "origin": c.origin.as_deref().unwrap_or("user") }))
            .collect();
        json!({
            "app": app,
            "state": label(&s),
            "scroll": buckets,
            "devices": devices,
            "schemes": schemes,
            "pointer": { "matched": global.matched, "settings": global.pointer, "notes": s.pointer_notes },
            "emergency": s.base.safety.bypass,
        })
    }
}

fn class_name(c: DeviceClass) -> &'static str {
    match c {
        DeviceClass::Mouse => "mouse",
        DeviceClass::Trackpad => "trackpad",
        DeviceClass::Trackball => "trackball",
        DeviceClass::Keyboard => "keyboard",
        DeviceClass::Unknown => "unknown",
    }
}

impl State {
    /// 스크롤이나 포인터를 실제로 바꾸고 있다.
    fn transforming(&self) -> bool {
        self.any_transform && self.enabled && self.safety == SafetyState::Normal
    }
}

fn label(s: &State) -> &'static str {
    match (s.safety, s.enabled, s.blocked) {
        (SafetyState::Tripped, _, _) => "tripped",
        (SafetyState::Bypassed, _, _) => "bypassed",
        (_, false, _) => "off",
        (_, _, true) => "blocked",
        _ => "on",
    }
}

#[async_trait]
impl ModuleInstance for InputInstance {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        self.inner.handle(inv).await
    }

    async fn on_config_changed(&self, config: &toml::Value) -> Result<(), ModuleError> {
        // 검증에 실패하면 이전 판정 테이블을 그대로 쓴다 (§6).
        let (cfg, skipped) = match InputConfig::parse(config, self.inner.ctx.platform().os) {
            Ok(r) => r,
            Err(reason) => {
                let field = reason.field.clone();
                self.inner.state.lock().skipped = vec![Skipped { scheme: DEFAULT_SCHEME.into(), reason }];
                self.inner.warn_skipped();
                return Err(ModuleError::Other(field));
            }
        };
        let combo = cfg.safety.bypass;
        {
            let mut s = self.inner.state.lock();
            s.base = cfg;
            s.raw = config.clone();
            s.skipped = skipped;
        }
        self.inner.warn_skipped();
        self.inner.check_fullscreen().await;
        if let Err(e) = self.inner.ctx.env.input.set_emergency_combo(combo) {
            tracing::warn!(error = %e, "비상 해제 조합 설정 실패");
        }
        if let Err(e) = self.inner.rebuild().await {
            tracing::warn!(error = %e, "입력 변환을 적용하지 못함");
        }
        Ok(())
    }

    async fn stop(&self) {
        let inner = &self.inner;
        inner.alive.store(false, Ordering::Release);
        // 합성 스레드는 끝나면서 눌린 합성 입력을 뗀다 (FR-INP-069).
        inner.synth.stop();
        let input = &inner.ctx.env.input;
        input.set_suspended(false);
        let _ = input.set_input_active(false);
        let _ = input.set_transform(None, Vec::new(), false);
        inner.ctx.env.bus.set(SIGNAL_STATE, json!("off"));
        inner.ctx.env.bus.set(crate::SIGNAL_TRANSFORMING, json!(false));
    }

    fn status(&self) -> Value {
        let inner = &self.inner;
        let (devices, schemes) = (inner.device_report(), inner.scheme_report());
        let s = inner.state.lock();
        json!({
            "state": label(&s),
            "transforming": s.transforming(),
            "reinstalls_in_window": s.reinstalls.len(),
            "hook": inner.ctx.env.input.stats(),
            "devices": devices,
            "applied": schemes,
            "invalid": s.skipped.iter().map(|k| json!({
                "scheme": k.scheme, "field": k.reason.field, "reason": k.reason.key,
            })).collect::<Vec<_>>(),
        })
    }
}
