//! 동작 중인 입력 모듈.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use x_core::bus::CoreEvent;
use x_core::store::Ledger;
use x_core::{
    CmdResult, CommandError, Done, Feedback, Invocation, ModuleContext, ModuleError,
    ModuleInstance, Undo,
};
use x_i18n::LocalizedText;
use x_pal::input::{HookMsg, ScrollDirection, ScrollRule};
use x_pal::{DeviceClass, PalError, PalResult, Platform, PointerValues, WindowEvent};
use x_viewmodel::{ActionVm, HudKind, HudVm};

use crate::config::{Acceleration, InputConfig, Overlay, PointerPatch, PointerSpeed, ScrollPatch};
use crate::scheme::{
    Bucket, DEFAULT_SCHEME, SmoothLookup, compile, pointer_values, resolve_pointer, resolve_scroll,
};
use crate::synth::{Synth, SynthMsg};
use crate::{LEDGER_POINTER, MODULE_ID, SIGNAL_MOUSE, SIGNAL_STATE, STATE_OVERLAY, STATE_SAFETY};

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
    Hook(HookMsg),
    AppActivated,
    DevicesChanged,
}

struct State {
    base: InputConfig,
    overlay: Overlay,
    /// `input.transform.toggle`의 실행 상태. 설정 파일과 무관하다.
    enabled: bool,
    safety: SafetyState,
    reinstalls: VecDeque<Instant>,
    blocked: bool,
    pointer_by_app: bool,
    any_transform: bool,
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
    lookup: Arc<Mutex<SmoothLookup>>,
    active_app: Arc<Mutex<Option<String>>>,
    alive: Arc<AtomicBool>,
}

pub(crate) struct InputInstance {
    inner: Arc<Inner>,
}

fn ledger_original(ledger: &dyn Ledger) -> Option<PointerValues> {
    ledger
        .entries(MODULE_ID)
        .into_iter()
        .find(|e| e.kind == LEDGER_POINTER)
        .and_then(|e| serde_json::from_value(e.original).ok())
}

/// 장부의 원래 포인터 값으로 되돌리고 장부를 지운다 (FR-INP-045). 장부가 없으면 아무것도 안 한다.
pub fn restore_pointer(p: &Platform, ledger: &dyn Ledger) -> PalResult<()> {
    let Some(orig) = ledger_original(ledger) else {
        return Ok(());
    };
    p.pointer.set(orig)?;
    ledger.clear(MODULE_ID, LEDGER_POINTER);
    Ok(())
}

/// 포인터 설정을 적용한다. 처음 바꾸기 전에 원래 값을 장부에 적는다.
fn apply_pointer(p: &Platform, ledger: &dyn Ledger, target: PointerValues) -> PalResult<()> {
    if target.speed.is_none() && target.acceleration.is_none() {
        return restore_pointer(p, ledger);
    }
    p.pointer.capabilities().require()?;
    let current = p.pointer.get()?;
    let original = match ledger_original(ledger) {
        Some(o) => o,
        None => {
            let v = serde_json::to_value(current).map_err(|e| PalError::Os(e.to_string()))?;
            ledger
                .record(MODULE_ID, LEDGER_POINTER, v)
                .map_err(PalError::Os)?;
            current
        }
    };
    let want = PointerValues {
        speed: target.speed.or(original.speed),
        acceleration: target.acceleration.or(original.acceleration),
    };
    if want != current {
        p.pointer.set(want)?;
    }
    Ok(())
}

impl InputInstance {
    pub(crate) async fn start(ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        let base = match InputConfig::parse(&ctx.config) {
            Ok((cfg, skipped)) => {
                if !skipped.is_empty() {
                    tracing::warn!(count = skipped.len(), "잘못된 입력 스킴을 건너뜀");
                }
                cfg
            }
            Err(field) => {
                tracing::warn!(%field, "입력 설정 오류. 기본값으로 시작");
                InputConfig::default()
            }
        };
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
        if safety == SafetyState::Bypassed {
            // 재시작 뒤에도 해제 상태로 뜬다 (§8.5).
            ctx.env.input.force_bypass();
        }
        if let Err(e) = ctx.env.input.set_emergency_combo(base.safety.bypass) {
            tracing::warn!(error = %e, "비상 해제 조합 설정 실패");
        }

        let lookup: Arc<Mutex<SmoothLookup>> = Arc::default();
        let active_app: Arc<Mutex<Option<String>>> = Arc::default();
        let synth = Synth::spawn(
            ctx.platform().input.clone(),
            lookup.clone(),
            active_app.clone(),
        )
        .map_err(|e| ModuleError::Start(e.to_string()))?;
        let alive = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::unbounded_channel::<Event>();

        let inner = Arc::new(Inner {
            state: Mutex::new(State {
                base,
                overlay,
                enabled: true,
                safety,
                reinstalls: VecDeque::new(),
                blocked: false,
                pointer_by_app: false,
                any_transform: false,
            }),
            synth,
            lookup,
            active_app,
            alive,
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
                match msg {
                    HookMsg::SmoothScroll {
                        dx,
                        dy,
                        at_us,
                        device,
                    } => me.synth.send(SynthMsg::Input {
                        dx,
                        dy,
                        at_us,
                        device,
                    }),
                    HookMsg::CancelSmooth => me.synth.send(SynthMsg::Cancel),
                    HookMsg::Bypassed => {
                        me.synth.send(SynthMsg::Cancel);
                        let _ = tx.send(Event::Hook(msg));
                    }
                    HookMsg::HookReinstalled => {
                        let _ = tx.send(Event::Hook(msg));
                    }
                    HookMsg::Hotkey { .. } => {}
                }
            }));
        }
        // 활성 앱 변화: 컨텍스트 워드 갱신(콜백은 OS에 묻지 않는다), 보간 취소(FR-INP-029).
        {
            let input = inner.ctx.env.input.clone();
            let app = inner.active_app.clone();
            let alive = inner.alive.clone();
            let tx = tx.clone();
            inner.ctx.platform().windows.watch(Box::new(move |ev| {
                if !alive.load(Ordering::Acquire) {
                    return;
                }
                if let WindowEvent::AppActivated(id) = ev {
                    input.set_active_app(&id);
                    *app.lock() = Some(id);
                    let _ = tx.send(Event::AppActivated);
                }
            }));
        }
        {
            let alive = inner.alive.clone();
            let tx = tx.clone();
            inner.ctx.platform().devices.watch(Box::new(move |()| {
                if alive.load(Ordering::Acquire) {
                    let _ = tx.send(Event::DevicesChanged);
                }
            }));
        }
        {
            let weak = Arc::downgrade(&inner);
            let mut rx = rx;
            inner.ctx.tasks.spawn(async move {
                while let Some(ev) = rx.recv().await {
                    let Some(me) = weak.upgrade() else { break };
                    me.on_event(ev).await;
                }
            });
        }

        if let Ok(Some(w)) = inner.ctx.blocking(|p| p.windows.focused()).await {
            inner.ctx.env.input.set_active_app(&w.app_id);
            *inner.active_app.lock() = Some(w.app_id);
        }
        inner.publish_mouse().await;
        if let Err(e) = inner.rebuild().await {
            tracing::warn!(error = %e, "입력 변환을 적용하지 못함");
        }
        Ok(Arc::new(InputInstance { inner }))
    }
}

impl Inner {
    async fn on_event(self: &Arc<Self>, ev: Event) {
        match ev {
            Event::Hook(HookMsg::Bypassed) => self.on_bypassed().await,
            Event::Hook(HookMsg::HookReinstalled) => self.on_reinstalled().await,
            Event::Hook(_) => {}
            Event::AppActivated => {
                self.synth.send(SynthMsg::Cancel);
                let by_app = self.state.lock().pointer_by_app;
                if by_app && let Err(e) = self.apply_pointer_now().await {
                    tracing::debug!(error = %e, "앱별 포인터 설정 실패");
                }
            }
            Event::DevicesChanged => {
                // 장치 분리: 보간을 버리고 테이블을 다시 만든다 (§11).
                self.synth.send(SynthMsg::Cancel);
                self.publish_mouse().await;
                let _ = self.rebuild().await;
            }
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
        self.synth.send(SynthMsg::Cancel);
        let ledger = self.ctx.env.ledger.clone();
        if let Err(e) = self
            .ctx
            .blocking(move |p| restore_pointer(p, ledger.as_ref()))
            .await
        {
            tracing::warn!(error = %e, "포인터 설정 복원 실패");
        }
        self.publish_state();
        self.ctx.env.bus.emit(CoreEvent::InputBypassed);
        self.hud("input.hud.bypassed");
    }

    /// FR-INP-062, 063: 창 안에 재설치가 `trip_count`번이면 자동 차단.
    async fn on_reinstalled(&self) {
        let trip = {
            let mut s = self.state.lock();
            let now = Instant::now();
            let window = Duration::from_secs(s.base.safety.trip_window_s);
            s.reinstalls.push_back(now);
            while s
                .reinstalls
                .front()
                .is_some_and(|t| now.duration_since(*t) > window)
            {
                s.reinstalls.pop_front();
            }
            s.reinstalls.len() as u32 >= s.base.safety.trip_count
                && s.safety != SafetyState::Tripped
        };
        if !trip {
            return;
        }
        tracing::warn!("입력 훅이 반복해서 끊겨 변환을 멈춤");
        self.set_safety(SafetyState::Tripped);
        if let Err(e) = self.rebuild().await {
            tracing::debug!(error = %e, "자동 차단 후 재구성 실패");
        }
        self.hud("input.hud.tripped");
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
            duration_ms: 10_000,
            progress: None,
        });
    }

    fn state_label(&self) -> &'static str {
        let s = self.state.lock();
        match (s.safety, s.enabled, s.blocked) {
            (SafetyState::Tripped, _, _) => "tripped",
            (SafetyState::Bypassed, _, _) => "bypassed",
            (_, false, _) => "off",
            (_, _, true) => "blocked",
            _ => "on",
        }
    }

    fn publish_state(&self) {
        self.ctx
            .env
            .bus
            .set(SIGNAL_STATE, json!(self.state_label()));
    }

    async fn publish_mouse(&self) {
        if let Ok(list) = self.ctx.blocking(|p| p.devices.list()).await {
            let any = list.iter().any(|d| {
                matches!(d.class, DeviceClass::Mouse | DeviceClass::Trackball) && !d.builtin
            });
            self.ctx.env.bus.set(SIGNAL_MOUSE, json!(any));
        }
    }

    /// 판정 테이블을 다시 컴파일해 원자적으로 교체하고 포인터 설정을 맞춘다 (FR-INP-061).
    async fn rebuild(&self) -> PalResult<()> {
        let (eff, exceptions, enabled, safety) = {
            let s = self.state.lock();
            let (eff, ex) = s.effective();
            (eff, ex, s.enabled, s.safety)
        };
        let os_natural = eff.os_natural(self.ctx.platform().os);
        let compiled = compile(&eff, &exceptions, os_natural);
        *self.lookup.lock() = compiled.smooth.clone();
        let scroll_on = enabled && safety != SafetyState::Tripped && compiled.any_transform;
        let input = &self.ctx.env.input;
        let res = if scroll_on {
            input.set_scroll(true, compiled.default, compiled.by_app.clone())
        } else {
            self.synth.send(SynthMsg::Cancel);
            input.set_scroll(false, ScrollRule::default(), HashMap::new())
        };
        {
            let mut s = self.state.lock();
            s.blocked = res.is_err();
            s.pointer_by_app = compiled.pointer_by_app;
            s.any_transform = compiled.any_transform;
        }
        let pres = self.apply_pointer_now().await;
        self.publish_state();
        res.and(pres)
    }

    async fn apply_pointer_now(&self) -> PalResult<()> {
        let target = {
            let s = self.state.lock();
            if s.enabled && s.safety == SafetyState::Normal && !self.ctx.env.input.bypassed() {
                let (eff, _) = s.effective();
                let app = self.active_app.lock().clone();
                pointer_values(&resolve_pointer(&eff, app.as_deref()).0)
            } else {
                PointerValues::default()
            }
        };
        let ledger = self.ctx.env.ledger.clone();
        self.ctx
            .blocking(move |p| apply_pointer(p, ledger.as_ref(), target))
            .await
    }

    fn persist_overlay(&self) {
        let v = serde_json::to_value(&self.state.lock().overlay).unwrap_or(Value::Null);
        self.ctx.env.state.set(MODULE_ID, STATE_OVERLAY, v);
    }

    /// 커맨드로 설정을 바꾸고 되돌리기를 만든다.
    async fn change_overlay(
        self: &Arc<Self>,
        f: impl FnOnce(&mut Overlay, &InputConfig) -> Result<(), CommandError>,
        feedback: Feedback,
    ) -> CmdResult {
        let prev = {
            let mut s = self.state.lock();
            let (eff, _) = s.effective();
            let mut ov = s.overlay.clone();
            f(&mut ov, &eff)?;
            std::mem::replace(&mut s.overlay, ov)
        };
        self.persist_overlay();
        self.rebuild().await?;
        let me = self.clone();
        Ok(Done::ok().feedback(feedback).undo(Undo::new(
            "input.undo.settings",
            move || async move {
                me.state.lock().overlay = prev;
                me.persist_overlay();
                me.rebuild().await.map_err(CommandError::from)
            },
        )))
    }

    fn check_scheme(&self, scheme: Option<&str>) -> Result<Option<String>, CommandError> {
        match scheme {
            None => Ok(None),
            Some(n) if n == DEFAULT_SCHEME => Ok(None),
            Some(n) => {
                if self.state.lock().base.scheme.iter().any(|s| s.name == n) {
                    Ok(Some(n.to_string()))
                } else {
                    Err(CommandError::invalid(
                        "scheme",
                        "input.error.unknown_scheme",
                    ))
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
                let key = if on {
                    "input.feedback.transform_on"
                } else {
                    "input.feedback.transform_off"
                };
                let me = self.clone();
                Ok(Done::ok()
                    .feedback(Feedback::success("icon.input.transform", key))
                    .undo(Undo::new("input.undo.transform", move || async move {
                        me.state.lock().enabled = prev;
                        me.rebuild().await.map_err(CommandError::from)
                    })))
            }
            "input.transform.resume" => {
                self.ctx.env.input.resume();
                self.state.lock().reinstalls.clear();
                self.set_safety(SafetyState::Normal);
                self.ctx.env.bus.emit(CoreEvent::InputResumed);
                self.rebuild().await?;
                Ok(Done::ok().feedback(Feedback::success(
                    "icon.input.resume",
                    "input.feedback.resumed",
                )))
            }
            "input.smooth.toggle" => {
                let scheme = self.check_scheme(inv.str_arg("scheme"))?;
                let on = inv.bool_arg("on");
                let current = {
                    let s = self.state.lock();
                    let (eff, ex) = s.effective();
                    let own = match &scheme {
                        None => eff.default.scroll.smooth,
                        Some(n) => eff
                            .scheme
                            .iter()
                            .rev()
                            .find(|x| &x.name == n)
                            .and_then(|x| x.scroll.smooth),
                    };
                    own.unwrap_or_else(|| {
                        resolve_scroll(&eff, &ex, Bucket::Mouse, None)
                            .settings
                            .smooth
                    })
                };
                let new = on.unwrap_or(!current);
                let key = if new {
                    "input.feedback.smooth_on"
                } else {
                    "input.feedback.smooth_off"
                };
                self.change_overlay(
                    move |ov, _| {
                        scroll_patch(ov, scheme).smooth = Some(new);
                        Ok(())
                    },
                    Feedback::success("icon.input.smooth", key),
                )
                .await
            }
            "input.direction.set" => {
                let scheme = self.check_scheme(inv.str_arg("scheme"))?;
                let raw = inv.str_arg("direction").unwrap_or("system");
                let dir: ScrollDirection = serde_json::from_value(json!(raw))
                    .map_err(|_| CommandError::invalid("direction", "error.arg.type"))?;
                self.change_overlay(
                    move |ov, _| {
                        scroll_patch(ov, scheme).direction = Some(dir);
                        Ok(())
                    },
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
                self.change_overlay(
                    move |ov, _| {
                        let p = pointer_patch(ov, scheme);
                        if let Some(v) = speed {
                            p.speed = Some(PointerSpeed::Value(v.clamp(0.0, 1.0)));
                        }
                        if let Some(a) = accel {
                            p.acceleration = Some(if a {
                                Acceleration::On
                            } else {
                                Acceleration::Off
                            });
                        }
                        Ok(())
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
                    eff.scheme
                        .iter()
                        .find(|x| x.name == name)
                        .map(|x| x.enabled)
                };
                let Some(current) = current else {
                    return Err(CommandError::invalid("name", "input.error.unknown_scheme"));
                };
                let new = on.unwrap_or(!current);
                let key = if new {
                    "input.feedback.scheme_on"
                } else {
                    "input.feedback.scheme_off"
                };
                let text = LocalizedText::new(key).arg("name", &name);
                self.change_overlay(
                    move |ov, _| {
                        ov.scheme_enabled.insert(name, new);
                        Ok(())
                    },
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
                let key = if excepted {
                    "input.feedback.exception_removed"
                } else {
                    "input.feedback.exception_added"
                };
                let text = LocalizedText::new(key).arg("app", &app);
                self.change_overlay(
                    move |ov, _| {
                        ov.exceptions.insert(app, !excepted);
                        Ok(())
                    },
                    Feedback::success("icon.input.exception", text),
                )
                .await
            }
            "input.scheme.show" => Ok(Done::ok().result(self.scheme_report())),
            "input.device.list" => {
                let list = self.ctx.blocking(|p| p.devices.list()).await?;
                Ok(Done::ok().result(json!({ "devices": list })))
            }
            other => Err(CommandError::UnknownCommand(other.to_string())),
        }
    }

    /// FR-INP-009: 지금 맞는 스킴과 항목별 출처.
    fn scheme_report(&self) -> Value {
        let s = self.state.lock();
        let (eff, ex) = s.effective();
        let app = self.active_app.lock().clone();
        let mut buckets = serde_json::Map::new();
        for b in Bucket::ALL {
            let r = resolve_scroll(&eff, &ex, b, app.as_deref());
            let origins: serde_json::Map<String, Value> = r
                .origins
                .iter()
                .map(|(k, v)| (k.to_string(), json!(v)))
                .collect();
            let key = serde_json::to_value(b)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            buckets.insert(
                key,
                json!({
                    "matched": r.matched,
                    "exception": r.exception,
                    "settings": r.settings,
                    "origins": origins,
                }),
            );
        }
        let (pointer, pmatched) = resolve_pointer(&eff, app.as_deref());
        json!({
            "app": app,
            "state": match s.safety { SafetyState::Tripped => "tripped", SafetyState::Bypassed => "bypassed", _ if !s.enabled => "off", _ => "on" },
            "scroll": buckets,
            "pointer": { "matched": pmatched, "settings": pointer },
            "emergency": s.base.safety.bypass,
        })
    }
}

fn scroll_patch(ov: &mut Overlay, scheme: Option<String>) -> &mut ScrollPatch {
    match scheme {
        None => &mut ov.default_scroll,
        Some(n) => ov.scheme_scroll.entry(n).or_default(),
    }
}

fn pointer_patch(ov: &mut Overlay, scheme: Option<String>) -> &mut PointerPatch {
    match scheme {
        None => &mut ov.default_pointer,
        Some(n) => ov.scheme_pointer.entry(n).or_default(),
    }
}

#[async_trait]
impl ModuleInstance for InputInstance {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        self.inner.handle(inv).await
    }

    async fn on_config_changed(&self, config: &toml::Value) -> Result<(), ModuleError> {
        // 검증에 실패하면 이전 판정 테이블을 그대로 쓴다 (§6).
        let (cfg, skipped) = InputConfig::parse(config).map_err(ModuleError::Other)?;
        if !skipped.is_empty() {
            tracing::warn!(count = skipped.len(), "잘못된 입력 스킴을 건너뜀");
        }
        let combo = cfg.safety.bypass;
        self.inner.state.lock().base = cfg;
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
        inner.synth.send(SynthMsg::Cancel);
        inner.synth.stop();
        // 변환을 멈추면 허브가 훅을 제거하고 눌린 합성 입력을 뗀다 (FR-INP-069).
        let _ = inner
            .ctx
            .env
            .input
            .set_scroll(false, ScrollRule::default(), HashMap::new());
        inner.ctx.env.bus.set(SIGNAL_STATE, json!("off"));
    }

    fn status(&self) -> Value {
        let inner = &self.inner;
        let s = inner.state.lock();
        json!({
            "state": match (s.safety, s.enabled, s.blocked) {
                (SafetyState::Tripped, _, _) => "tripped",
                (SafetyState::Bypassed, _, _) => "bypassed",
                (_, false, _) => "off",
                (_, _, true) => "blocked",
                _ => "on",
            },
            "transforming": s.any_transform && s.enabled && s.safety == SafetyState::Normal,
            "reinstalls_in_window": s.reinstalls.len(),
            "hook": inner.ctx.env.input.stats(),
        })
    }
}
