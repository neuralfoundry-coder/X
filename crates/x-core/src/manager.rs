//! 모듈 관리자 (07 §5.2–5.4)와 입력 허브 서비스 (07 §6).

use std::collections::{BTreeMap, HashMap};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::FutureExt;
use parking_lot::Mutex;
use serde::Serialize;
use x_pal::input::{
    CLASS_SLOTS, Chord, EmergencyCombo, HookCore, HookMsg, HookShared, HookStats, HookTable, InputHub, InputTable,
    MouseChord, hook_queue,
};
use x_pal::touch::SwipeChord;
use x_pal::{Capability, PalResult};

use crate::bus::CoreEvent;
use crate::command::{CmdResult, CommandError, Invocation};
use crate::module::*;
use crate::tasks::{TaskSet, panic_message};

// ───────────────────────────── 모듈 관리자 ─────────────────────────────

/// 수명주기 상태 (07 §5.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModuleState {
    Disabled,
    Enabled,
    Loading,
    Active,
    Throttled,
    Faulted,
}

impl ModuleState {
    pub fn as_str(self) -> &'static str {
        match self {
            ModuleState::Disabled => "disabled",
            ModuleState::Enabled => "enabled",
            ModuleState::Loading => "loading",
            ModuleState::Active => "active",
            ModuleState::Throttled => "throttled",
            ModuleState::Faulted => "faulted",
        }
    }
}

/// 재시도 한도. 넘으면 끄고 알린다 (07 §10).
pub const MAX_RETRIES: u32 = 3;

/// 마지막으로 쓴 뒤 이만큼 지나면 언로드한다 (`unload_when_idle`인 모듈만, 07 §5.3).
pub const UNLOAD_AFTER: Duration = Duration::from_secs(300);

struct Slot {
    factory: Arc<dyn ModuleFactory>,
    manifest: ModuleManifest,
    state: ModuleState,
    instance: Option<Arc<dyn ModuleInstance>>,
    tasks: Option<TaskSet>,
    failures: u32,
    retry_at: Option<Instant>,
    last_error: Option<String>,
    load_lock: Arc<tokio::sync::Mutex<()>>,
    /// 마지막으로 반영한 `<모듈>.enabled`. 오류로 꺼진 모듈을 무관한 설정 변경이 되살리지 않게 한다.
    configured: bool,
    /// 안전 모드에서 사용자가 다시 켠 모듈 (FR-SET-103).
    safe_allowed: bool,
    /// 처리 중인 호출 수와 마지막으로 쓴 때. 유휴 언로드가 본다.
    in_flight: u32,
    used_at: tokio::time::Instant,
    unload_armed: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModuleStatus {
    pub id: String,
    pub state: ModuleState,
    pub system: bool,
    pub failures: u32,
    pub last_error: Option<String>,
    pub detail: serde_json::Value,
}

/// 설정 공급자: 모듈 ID → 유효 설정 구획.
pub type ConfigProvider = Arc<dyn Fn(&str) -> toml::Value + Send + Sync>;

/// 모듈 로드의 시작(`true`)과 끝(`false`)을 동기로 알린다. 로드 중 크래시한 모듈을 찾는 데 쓴다.
pub type LoadHook = Arc<dyn Fn(&str, bool) + Send + Sync>;

pub struct ModuleManager {
    env: ModuleEnv,
    config: ConfigProvider,
    slots: Mutex<BTreeMap<&'static str, Slot>>,
    safe_mode: AtomicBool,
    self_ref: Mutex<Option<std::sync::Weak<ModuleManager>>>,
    load_hook: Mutex<Option<LoadHook>>,
}

impl std::fmt::Debug for ModuleManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleManager").finish_non_exhaustive()
    }
}

impl ModuleManager {
    pub fn new(env: ModuleEnv, config: ConfigProvider, factories: Vec<Arc<dyn ModuleFactory>>) -> Arc<Self> {
        let mut slots = BTreeMap::new();
        for f in factories {
            let manifest = f.manifest();
            let enabled =
                config(manifest.id).get("enabled").and_then(|v| v.as_bool()).unwrap_or(manifest.enabled_by_default)
                    || manifest.system;
            slots.insert(
                manifest.id,
                Slot {
                    factory: f,
                    state: if enabled { ModuleState::Enabled } else { ModuleState::Disabled },
                    manifest,
                    instance: None,
                    tasks: None,
                    failures: 0,
                    retry_at: None,
                    last_error: None,
                    load_lock: Arc::default(),
                    configured: enabled,
                    safe_allowed: false,
                    in_flight: 0,
                    used_at: tokio::time::Instant::now(),
                    unload_armed: false,
                },
            );
        }
        let m = Arc::new(Self {
            env,
            config,
            slots: Mutex::new(slots),
            safe_mode: AtomicBool::new(false),
            self_ref: Mutex::new(None),
            load_hook: Mutex::new(None),
        });
        *m.self_ref.lock() = Some(Arc::downgrade(&m));
        m
    }

    pub fn env(&self) -> &ModuleEnv {
        &self.env
    }

    pub fn manifests(&self) -> Vec<ModuleManifest> {
        self.slots.lock().values().map(|s| s.manifest.clone()).collect()
    }

    pub fn manifest(&self, id: &str) -> Option<ModuleManifest> {
        self.slots.lock().get(id).map(|s| s.manifest.clone())
    }

    pub fn state(&self, id: &str) -> Option<ModuleState> {
        self.slots.lock().get(id).map(|s| s.state)
    }

    pub fn is_enabled(&self, id: &str) -> bool {
        !matches!(self.state(id), Some(ModuleState::Disabled) | None)
    }

    /// 지금 커맨드를 받을 수 있는가. 켜져 있어도 안전 모드가 막고 있으면 아니다.
    pub fn is_available(&self, id: &str) -> bool {
        self.slots.lock().get(id).is_some_and(|s| s.state != ModuleState::Disabled && !self.safe_blocked(s))
    }

    fn safe_blocked(&self, s: &Slot) -> bool {
        self.safe_mode() && !s.manifest.system && !s.safe_allowed
    }

    pub fn set_load_hook(&self, hook: LoadHook) {
        *self.load_hook.lock() = Some(hook);
    }

    /// 모듈의 `status()`는 자기 잠금을 잡으므로 `slots`를 놓은 뒤에 부른다. 한 모듈이 멈춰도 관리자는 돈다.
    pub fn statuses(&self) -> Vec<ModuleStatus> {
        let all: Vec<_> = self
            .slots
            .lock()
            .values()
            .map(|s| {
                let status = ModuleStatus {
                    id: s.manifest.id.to_string(),
                    state: s.state,
                    system: s.manifest.system,
                    failures: s.failures,
                    last_error: s.last_error.clone(),
                    detail: serde_json::Value::Null,
                };
                (status, s.instance.clone())
            })
            .collect();
        all.into_iter().map(|(s, i)| ModuleStatus { detail: i.map(|i| i.status()).unwrap_or_default(), ..s }).collect()
    }

    /// 안전 모드: 시스템 모듈만 켠다 (07 §10).
    pub fn set_safe_mode(&self, on: bool) {
        self.safe_mode.store(on, Ordering::SeqCst);
    }

    pub fn safe_mode(&self) -> bool {
        self.safe_mode.load(Ordering::SeqCst)
    }

    /// 시작 시 즉시 로드할 모듈을 올린다 (07 §5.3).
    pub async fn start_eager(&self) {
        let ids: Vec<&'static str> = {
            let slots = self.slots.lock();
            slots
                .values()
                .filter(|s| s.state == ModuleState::Enabled)
                .filter(|s| !self.safe_blocked(s))
                .filter(|s| match s.manifest.load {
                    LoadPolicy::Eager => true,
                    LoadPolicy::OnDemand => false,
                    LoadPolicy::EagerIf(f) => f(&(self.config)(s.manifest.id)),
                })
                .map(|s| s.manifest.id)
                .collect()
        };
        for id in ids {
            if let Err(e) = self.ensure_loaded(id).await {
                tracing::warn!(module = id, error = %e, "즉시 로드 실패");
            }
        }
    }

    /// 크래시 재시작 직후, 모듈 로드 전에 장부에 기록이 있는 모듈을 복구한다.
    pub async fn recover_all(&self, reason: RecoveryReason) -> Vec<String> {
        let modules: Vec<String> = {
            let mut m: Vec<String> = self.env.ledger.all().into_iter().map(|e| e.module).collect();
            m.dedup();
            m
        };
        let mut done = Vec::new();
        for module in modules {
            if self.recover(&module, reason).await.is_ok() {
                done.push(module);
            }
        }
        done
    }

    pub async fn recover(&self, id: &str, reason: RecoveryReason) -> Result<(), ModuleError> {
        let (factory, mid) = {
            let slots = self.slots.lock();
            let s = slots.get(id).ok_or_else(|| ModuleError::Other(format!("unknown module {id}")))?;
            (s.factory.clone(), s.manifest.id)
        };
        let ctx = RecoveryContext {
            module: mid,
            platform: self.env.platform.clone(),
            ledger: self.env.ledger.clone(),
            state: self.env.state.clone(),
        };
        let r = AssertUnwindSafe(factory.recover(ctx, reason)).catch_unwind().await;
        match r {
            Ok(r) => r,
            Err(p) => Err(ModuleError::Other(panic_message(p.as_ref()))),
        }
    }

    /// 모듈이 로드돼 있지 않으면 로드한다.
    pub async fn ensure_loaded(&self, id: &str) -> Result<Arc<dyn ModuleInstance>, CommandError> {
        let r = self.load(id).await;
        if r.is_ok() {
            self.used(id);
        }
        r
    }

    /// 방금 썼다. 언로드할 수 있는 모듈이면 유휴 타이머를 건다. 타이머는 모듈마다 하나고, 내려가 있으면 없다.
    fn used(&self, id: &str) {
        let mut slots = self.slots.lock();
        let Some(s) = slots.get_mut(id).filter(|s| s.manifest.unload_when_idle) else { return };
        s.used_at = tokio::time::Instant::now();
        if s.instance.is_some() && !s.unload_armed {
            s.unload_armed = true;
            self.arm_unload(s.manifest.id, UNLOAD_AFTER);
        }
    }

    fn arm_unload(&self, id: &'static str, after: Duration) {
        let weak = self.self_ref.lock().clone().expect("self_ref");
        let rt = self.env.runtime.clone();
        self.env.scheduler.after(
            after,
            None,
            Arc::new(move || {
                if let Some(m) = weak.upgrade() {
                    rt.spawn(async move { m.unload_idle(id).await });
                }
            }),
        );
    }

    /// 유휴 시간이 지났으면 내린다. 상태는 `Enabled`로 돌아가고 다음 호출이 다시 올린다.
    async fn unload_idle(&self, id: &'static str) {
        let lock = {
            let slots = self.slots.lock();
            slots[id].load_lock.clone()
        };
        // 내리는 동안 온 호출은 여기서 기다렸다가 새로 올린다.
        let _guard = lock.lock().await;
        let (instance, tasks) = {
            let mut slots = self.slots.lock();
            let s = slots.get_mut(id).expect("슬롯은 지워지지 않는다");
            let Some(i) = s.instance.clone() else {
                s.unload_armed = false;
                return;
            };
            let left = UNLOAD_AFTER.saturating_sub(s.used_at.elapsed());
            if !left.is_zero() || s.in_flight > 0 || !i.idle() {
                self.arm_unload(id, if left.is_zero() { UNLOAD_AFTER } else { left });
                return;
            }
            s.unload_armed = false;
            s.state = ModuleState::Enabled;
            (s.instance.take(), s.tasks.take())
        };
        if let Some(i) = instance
            && let Err(p) = AssertUnwindSafe(i.stop()).catch_unwind().await
        {
            tracing::error!(module = id, error = panic_message(p.as_ref()), "언로드 중 패닉");
        }
        if let Some(t) = tasks {
            t.abort_all();
        }
        self.env.bus.emit(CoreEvent::ModuleState { module: id.into(), state: "enabled".into() });
    }

    /// 호출이 끝날 때까지 언로드를 막는다.
    fn hold(&self, id: &str) -> InFlight<'_> {
        if let Some(s) = self.slots.lock().get_mut(id) {
            s.in_flight += 1;
        }
        InFlight { manager: self, id: id.to_string() }
    }

    async fn load(&self, id: &str) -> Result<Arc<dyn ModuleInstance>, CommandError> {
        let lock = {
            let mut slots = self.slots.lock();
            let s = slots.get_mut(id).ok_or_else(|| CommandError::UnknownCommand(id.to_string()))?;
            if let Some(i) = &s.instance {
                return Ok(i.clone());
            }
            match s.state {
                ModuleState::Disabled => return Err(CommandError::ModuleDisabled { module: id.into() }),
                ModuleState::Faulted if s.retry_at.is_some_and(|t| Instant::now() < t) => {
                    return Err(CommandError::ModuleFaulted { module: id.into() });
                }
                _ => {}
            }
            if self.safe_blocked(s) {
                return Err(CommandError::ModuleDisabled { module: id.into() });
            }
            s.load_lock.clone()
        };
        let _guard = lock.lock().await;
        // 기다리는 동안 다른 호출이 로드했을 수 있다.
        let (factory, mid) = {
            let mut slots = self.slots.lock();
            let s = slots.get_mut(id).expect("슬롯은 지워지지 않는다");
            if let Some(i) = &s.instance {
                return Ok(i.clone());
            }
            s.state = ModuleState::Loading;
            (s.factory.clone(), s.manifest.id)
        };
        self.env.bus.emit(CoreEvent::ModuleState { module: id.into(), state: "loading".into() });

        let account = self.env.accounting.account(mid);
        let weak = self.self_ref.lock().clone().expect("self_ref");
        let rt = self.env.runtime.clone();
        let on_panic: crate::tasks::PanicHook = Arc::new(move |module, msg| {
            if let Some(m) = weak.upgrade() {
                let module = module.to_string();
                rt.spawn(async move { m.fault(&module, msg).await });
            }
        });
        let tasks = TaskSet::new(mid, on_panic, account.clone(), self.env.runtime.clone());
        let ctx =
            ModuleContext { id: mid, env: self.env.clone(), config: (self.config)(mid), tasks: tasks.clone(), account };
        let hook = self.load_hook.lock().clone();
        if let Some(h) = &hook {
            h(id, true);
        }
        let started = AssertUnwindSafe(factory.start(ctx)).catch_unwind().await;
        if let Some(h) = &hook {
            h(id, false);
        }
        let result = match started {
            Ok(Ok(i)) => Ok(i),
            Ok(Err(e)) => Err(e.to_string()),
            Err(p) => Err(panic_message(p.as_ref())),
        };
        let mut slots = self.slots.lock();
        let s = slots.get_mut(id).expect("슬롯");
        match result {
            Ok(instance) => {
                s.instance = Some(instance.clone());
                s.tasks = Some(tasks);
                s.state = ModuleState::Active;
                s.last_error = None;
                drop(slots);
                self.env.bus.emit(CoreEvent::ModuleState { module: id.into(), state: "active".into() });
                Ok(instance)
            }
            Err(msg) => {
                tasks.abort_all();
                Self::mark_faulted(s, msg);
                let state = s.state;
                drop(slots);
                self.env.bus.emit(CoreEvent::ModuleState { module: id.into(), state: state.as_str().into() });
                Err(CommandError::ModuleFaulted { module: id.into() })
            }
        }
    }

    fn mark_faulted(s: &mut Slot, msg: String) {
        s.failures += 1;
        s.last_error = Some(msg);
        if s.failures > MAX_RETRIES {
            s.state = ModuleState::Disabled;
            s.retry_at = None;
        } else {
            s.state = ModuleState::Faulted;
            // 지수 백오프: 1, 2, 4초
            s.retry_at = Some(Instant::now() + Duration::from_secs(1 << (s.failures - 1)));
        }
    }

    /// 커맨드를 모듈에 넘긴다. 패닉은 여기서 잡아 해당 모듈만 Faulted로 보낸다.
    pub async fn invoke(&self, inv: Invocation) -> CmdResult {
        let module = inv.command.module().to_string();
        let _busy = self.hold(&module);
        let instance = self.ensure_loaded(&module).await?;
        let account = self.env.accounting.account(&module);
        let start = Instant::now();
        let r = AssertUnwindSafe(account.meter(instance.handle(inv))).catch_unwind().await;
        account.invocation(start.elapsed().as_nanos() as u64);
        match r {
            Ok(r) => r,
            Err(p) => {
                account.panic();
                self.fault(&module, panic_message(p.as_ref())).await;
                Err(CommandError::ModuleFaulted { module })
            }
        }
    }

    /// 확인을 묻기 전에 대상을 인자에 고정한다. 모듈을 올릴 수 없으면 그대로 둔다.
    pub async fn pin(&self, inv: &mut Invocation) {
        let module = inv.command.module().to_string();
        let Ok(instance) = self.ensure_loaded(&module).await else { return };
        if let Err(p) = AssertUnwindSafe(instance.pin(inv)).catch_unwind().await {
            self.fault(&module, panic_message(p.as_ref())).await;
        }
    }

    /// 화면 의도를 모듈에 넘긴다.
    pub async fn intent(&self, module: &str, surface: &str, intent: serde_json::Value) -> Result<(), CommandError> {
        let _busy = self.hold(module);
        let instance = self.ensure_loaded(module).await?;
        let r = AssertUnwindSafe(instance.on_intent(surface, intent)).catch_unwind().await;
        if let Err(p) = r {
            self.fault(module, panic_message(p.as_ref())).await;
            return Err(CommandError::ModuleFaulted { module: module.into() });
        }
        Ok(())
    }

    /// 로드돼 있으면 인스턴스를 돌려준다 (로드하지 않음).
    pub fn loaded(&self, id: &str) -> Option<Arc<dyn ModuleInstance>> {
        self.slots.lock().get(id).and_then(|s| s.instance.clone())
    }

    /// 모듈이 패닉했거나 반복 오류를 냈다.
    pub async fn fault(&self, id: &str, msg: String) {
        tracing::error!(module = id, "모듈 오류로 내려감");
        let (instance, tasks) = {
            let mut slots = self.slots.lock();
            let Some(s) = slots.get_mut(id) else { return };
            if s.state == ModuleState::Faulted || s.state == ModuleState::Disabled {
                return;
            }
            let i = s.instance.take();
            let t = s.tasks.take();
            Self::mark_faulted(s, msg);
            (i, t)
        };
        if let Some(t) = tasks {
            t.abort_all();
        }
        if let Some(i) = instance {
            let _ = AssertUnwindSafe(i.stop()).catch_unwind().await;
        }
        let _ = self.recover(id, RecoveryReason::Faulted).await;
        let state = self.state(id).map(|s| s.as_str()).unwrap_or("faulted");
        self.env.bus.emit(CoreEvent::ModuleState { module: id.into(), state: state.into() });
    }

    /// 사용자가 켜거나 끈다. 끄면 언로드하고 복구한다 (07 §5.1).
    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), CommandError> {
        let (instance, tasks) = {
            let mut slots = self.slots.lock();
            let s = slots.get_mut(id).ok_or_else(|| CommandError::UnknownCommand(id.into()))?;
            if s.manifest.system && !enabled {
                return Err(CommandError::Denied { reason: "error.module.system".into() });
            }
            s.configured = enabled;
            s.safe_allowed = enabled;
            if enabled {
                if s.state == ModuleState::Disabled || s.state == ModuleState::Faulted {
                    s.state = ModuleState::Enabled;
                    s.failures = 0;
                    s.retry_at = None;
                }
                (None, None)
            } else {
                s.state = ModuleState::Disabled;
                (s.instance.take(), s.tasks.take())
            }
        };
        if let Some(t) = tasks {
            t.abort_all();
        }
        if let Some(i) = instance {
            i.stop().await;
        }
        if !enabled {
            let _ = self.recover(id, RecoveryReason::Disabled).await;
        } else {
            let eager = self.manifest(id).map(|m| match m.load {
                LoadPolicy::Eager => true,
                LoadPolicy::OnDemand => false,
                LoadPolicy::EagerIf(f) => f(&(self.config)(id)),
            });
            if eager == Some(true) {
                self.ensure_loaded(id).await?;
            }
        }
        let state = self.state(id).map(|s| s.as_str()).unwrap_or("");
        self.env.bus.emit(CoreEvent::ModuleState { module: id.into(), state: state.into() });
        Ok(())
    }

    /// 설정 변경을 로드된 모듈에 알린다. 즉시 로드 조건이 새로 충족되면 로드한다.
    /// `<모듈>.enabled`가 바뀌었으면 켜거나 끄고 `true`를 돌려준다 (FR-SET-065).
    pub async fn config_changed(&self, id: &str) -> bool {
        let cfg = (self.config)(id);
        let toggled = {
            let slots = self.slots.lock();
            slots.get(id).filter(|s| !s.manifest.system).and_then(|s| {
                let want = cfg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(s.manifest.enabled_by_default);
                (want != s.configured).then_some(want)
            })
        };
        if let Some(want) = toggled {
            if let Err(e) = self.set_enabled(id, want).await {
                tracing::warn!(module = id, error = %e, "모듈 켜기·끄기 실패");
            }
            return true;
        }
        if let Some(i) = self.loaded(id) {
            if let Err(e) = i.on_config_changed(&cfg).await {
                tracing::warn!(module = id, error = %e, "설정 반영 실패");
            }
        } else if let Some(m) = self.manifest(id)
            && let LoadPolicy::EagerIf(f) = m.load
            && f(&cfg)
            && self.is_available(id)
        {
            let _ = self.ensure_loaded(id).await;
        }
        false
    }

    pub async fn power_hint(&self, hint: PowerHint) {
        let instances: Vec<_> = self.slots.lock().values().filter_map(|s| s.instance.clone()).collect();
        for i in instances {
            i.on_power_hint(hint).await;
        }
        let mut slots = self.slots.lock();
        for s in slots.values_mut() {
            match (hint, s.state) {
                (PowerHint::LowPower, ModuleState::Active) => s.state = ModuleState::Throttled,
                (PowerHint::Normal, ModuleState::Throttled) => s.state = ModuleState::Active,
                _ => {}
            }
        }
    }

    /// 모두 언로드 (종료).
    pub async fn shutdown(&self) {
        let all: Vec<_> = {
            let mut slots = self.slots.lock();
            slots.values_mut().map(|s| (s.instance.take(), s.tasks.take())).collect()
        };
        for (i, t) in all {
            if let Some(t) = t {
                t.abort_all();
            }
            if let Some(i) = i {
                i.stop().await;
            }
        }
    }
}

struct InFlight<'a> {
    manager: &'a ModuleManager,
    id: String,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if let Some(s) = self.manager.slots.lock().get_mut(self.id.as_str()) {
            s.in_flight -= 1;
            s.used_at = tokio::time::Instant::now();
        }
    }
}

// ───────────────────────────── 입력 허브 서비스 ─────────────────────────────

/// 훅 메시지 구독자. 소비 스레드에서 불리므로 빨리 돌아와야 한다(채널로 넘긴다).
pub type HookSubscriber = Arc<dyn Fn(HookMsg) + Send + Sync>;

#[derive(Default)]
struct Contrib {
    hotkeys: HashMap<Chord, u32>,
    sequences: Sequences,
    paused: bool,
    passthrough: Vec<(String, Option<Chord>)>,
    /// 키 사본을 받을 때의 제외 앱. `None`이면 사본을 만들지 않는다 (FR-LAU-096).
    key_copy: Option<Vec<String>>,
    mouse_hotkeys: HashMap<MouseChord, u32>,
    swipe_hotkeys: Arc<HashMap<SwipeChord, u32>>,
    swipe_error: Option<x_pal::PalError>,
    /// 입력 모듈이 켜져 있는가. 마우스 단축키는 그때만 동작한다 (FR-CMD-019).
    input_active: bool,
    input: Option<InputTable>,
    /// `input`의 앱 칸 1, 2, …에 해당하는 앱.
    input_apps: Vec<String>,
    drag: DragSpec,
}

/// 창 드래그 구독 (창 모듈, specs/02 §8.2).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DragSpec {
    /// 왼쪽 버튼 드래그 후보를 알린다.
    pub candidate: bool,
    /// 수식키 드래그의 조합.
    pub modifier: Option<x_pal::input::Mods>,
    pub modifier_ignore: Vec<String>,
    pub min_move_us: u64,
}

/// 순차 단축키 표 (FR-CMD-018).
#[derive(Clone, Debug, Default)]
pub struct Sequences {
    pub first: HashMap<Chord, u32>,
    pub next: HashMap<(u32, x_pal::input::Key), u32>,
    pub timeout_us: u64,
}

/// 전역 훅을 하나만 설치하고 구독자에게 분배한다 (07 §6).
pub struct InputService {
    hub: Arc<dyn InputHub>,
    shared: Arc<HookShared>,
    combo: Mutex<EmergencyCombo>,
    contrib: Mutex<Contrib>,
    /// 표 만들기·교체와 훅 설치·제거를 한 번에 하나만 한다. 겹치면 옛 표가 나중에 끼워진다 (FR-INP-061).
    /// 순서는 `gate` → `contrib` → `slots`. 훅 콜백은 이 잠금을 모르고 표만 읽는다.
    gate: Mutex<()>,
    subscribers: Arc<Mutex<Vec<HookSubscriber>>>,
    /// 키 사본을 받는 곳은 하나뿐이다. 다른 구독자에게는 넘기지 않는다.
    key_listener: Arc<Mutex<Option<HookSubscriber>>>,
    slots: Mutex<HashMap<String, u32>>,
    /// 바꿔 끼운 옛 판정 테이블. 훅이 쓰지 않는 것이 확인된 뒤 여기서 해제한다 (콜백에서 해제하지 않는다).
    retired: Mutex<Vec<Arc<HookTable>>>,
    drain: Mutex<Option<(std::thread::Thread, Arc<AtomicBool>)>>,
}

impl std::fmt::Debug for InputService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputService").field("installed", &self.hub.installed()).finish()
    }
}

impl InputService {
    pub fn new(hub: Arc<dyn InputHub>) -> Arc<Self> {
        Arc::new(Self {
            hub,
            shared: HookShared::new(HookTable::default()),
            combo: Mutex::new(EmergencyCombo::default()),
            contrib: Mutex::default(),
            gate: Mutex::default(),
            subscribers: Arc::default(),
            key_listener: Arc::default(),
            slots: Mutex::default(),
            retired: Mutex::default(),
            drain: Mutex::new(None),
        })
    }

    pub fn capabilities(&self) -> Capability {
        self.hub.capabilities()
    }

    pub fn subscribe(&self, s: HookSubscriber) {
        self.subscribers.lock().push(s);
    }

    pub fn set_emergency_combo(&self, combo: EmergencyCombo) -> PalResult<()> {
        let changed = {
            let mut c = self.combo.lock();
            let changed = *c != combo;
            *c = combo;
            changed
        };
        let _gate = self.gate.lock();
        if changed && self.hub.installed() {
            // 조합은 설치 시점에 굽는다. 다시 설치한다.
            self.reinstall()?;
        }
        Ok(())
    }

    /// 단축키 표를 바꾼다 (커맨드 시스템).
    pub fn set_hotkeys(
        &self,
        hotkeys: HashMap<Chord, u32>,
        passthrough: Vec<(String, Option<Chord>)>,
    ) -> PalResult<()> {
        {
            let mut c = self.contrib.lock();
            c.hotkeys = hotkeys;
            c.passthrough = passthrough;
        }
        self.apply()
    }

    /// 순차 단축키. 이어서 부르는 [`Self::set_hotkeys`]가 함께 반영한다.
    pub fn set_sequences(&self, s: Sequences) {
        self.contrib.lock().sequences = s;
    }

    pub fn set_hotkeys_paused(&self, paused: bool) -> PalResult<()> {
        self.contrib.lock().paused = paused;
        self.apply()
    }

    pub fn hotkeys_paused(&self) -> bool {
        self.contrib.lock().paused
    }

    /// 마우스 버튼 단축키 (커맨드 시스템, FR-INP-057·FR-CMD-019). 슬롯은 [`Self::set_hotkeys`]와 같은 번호 공간이고
    /// 같은 [`HookMsg::Hotkey`]로 온다. 가운데 버튼 이상만 받는다. 입력 모듈이 꺼져 있으면 동작하지 않는다.
    pub fn set_mouse_hotkeys(&self, hotkeys: HashMap<MouseChord, u32>) -> PalResult<()> {
        self.contrib.lock().mouse_hotkeys = hotkeys;
        self.apply()
    }

    /// 트랙패드 쓸기 단축키 (FR-CMD-019). 슬롯과 입력 모듈 조건은 [`Self::set_mouse_hotkeys`]와 같다.
    /// 배정이 없으면 듣지 않는다.
    pub fn set_swipe_hotkeys(&self, hotkeys: HashMap<SwipeChord, u32>) -> PalResult<()> {
        {
            let mut c = self.contrib.lock();
            // 앞서 실패했으면 배정이 같아도 다시 건다. 권한을 나중에 허용하는 경우다.
            if *c.swipe_hotkeys == hotkeys && c.swipe_error.is_none() {
                return Ok(());
            }
            c.swipe_hotkeys = Arc::new(hotkeys);
        }
        self.apply_swipes()
    }

    fn apply_swipes(&self) -> PalResult<()> {
        let map = {
            let c = self.contrib.lock();
            if c.input_active { c.swipe_hotkeys.clone() } else { Arc::default() }
        };
        if map.is_empty() {
            self.contrib.lock().swipe_error = None;
            return self.hub.watch_swipes(None);
        }
        let (subs, shared) = (self.subscribers.clone(), self.shared.clone());
        let r = self.hub.watch_swipes(Some(Box::new(move |chord| {
            let Some(&slot) = map.get(&chord) else { return };
            if shared.bypass.load(Ordering::Acquire) || shared.table.load().hotkeys_paused {
                return;
            }
            let list = subs.lock().clone();
            for s in &list {
                s(HookMsg::Hotkey { slot, repeat: false });
            }
        })));
        self.contrib.lock().swipe_error = r.as_ref().err().cloned();
        r
    }

    /// 배정한 쓸기를 들을 수 없는 이유. 입력 모듈이 나중에 켜질 때의 실패도 여기 남는다.
    pub fn swipe_error(&self) -> Option<x_pal::PalError> {
        self.contrib.lock().swipe_error.clone()
    }

    /// 키 사본 받기 (스니펫 자동 확장). `None`이면 구독을 해제하고, 다른 구독이 없으면 훅도 제거한다.
    pub fn set_key_listener(&self, listener: Option<HookSubscriber>, excluded_apps: Vec<String>) -> PalResult<()> {
        self.contrib.lock().key_copy = listener.is_some().then_some(excluded_apps);
        *self.key_listener.lock() = listener;
        self.apply()
    }

    /// 녹화 중 키·클릭 관찰을 켜고 끈다 (FR-CAP-060). 켜려면 훅 권한이 필요하다.
    pub fn set_observe(&self, on: bool) -> PalResult<()> {
        self.shared.observe.store(on, Ordering::Relaxed);
        let r = self.apply();
        if r.is_err() {
            self.shared.observe.store(false, Ordering::Relaxed);
        }
        r
    }

    /// 입력 변환 표 (입력 모듈). `apps[i]`는 표의 앱 칸 `i + 1`이다. `track_display`면 포인터가 있는
    /// 디스플레이가 바뀔 때 [`HookMsg::DisplayChanged`]를 보낸다. `None`이면 변환이 없다.
    pub fn set_transform(&self, table: Option<InputTable>, apps: Vec<String>, track_display: bool) -> PalResult<()> {
        let track_device = table.as_ref().is_some_and(|t| t.device_slots as usize > CLASS_SLOTS);
        let _gate = self.gate.lock();
        let release = {
            let mut c = self.contrib.lock();
            let release = c.input.is_some() && table.is_none();
            c.input = table;
            c.input_apps = apps;
            release
        };
        let display_changed = self.shared.track_display.swap(track_display, Ordering::AcqRel) != track_display;
        let device_changed = self.shared.track_device.swap(track_device, Ordering::AcqRel) != track_device;
        let reinstall = (display_changed || device_changed) && self.hub.installed();
        let needs_transform = self.contrib.lock().input.is_some();
        self.apply_locked()?;
        if needs_transform {
            self.hub.transform_capabilities().require()?;
        }
        if release {
            self.hub.release_synthesized();
        }
        // 포인터 이동 구독과 장치 판별은 설치할 때 정한다.
        if reinstall && self.hub.installed() {
            self.reinstall()?;
        }
        Ok(())
    }

    /// 창 드래그 구독 (창 모듈). 드래그 이벤트는 구독이 있을 때만 OS에서 받으므로,
    /// 구독이 생기거나 없어지면 훅을 다시 설치한다.
    pub fn set_drag(&self, drag: DragSpec) -> PalResult<()> {
        let _gate = self.gate.lock();
        let was = self.shared.table.load().drag.active();
        self.contrib.lock().drag = drag;
        let installed = self.hub.installed();
        self.apply_locked()?;
        if installed && self.hub.installed() && was != self.shared.table.load().drag.active() {
            self.reinstall()?;
        }
        Ok(())
    }

    /// 입력 모듈이 변환을 맡고 있는가. 꺼지면 마우스 단축키도 멈춘다.
    pub fn set_input_active(&self, active: bool) -> PalResult<()> {
        let changed = std::mem::replace(&mut self.contrib.lock().input_active, active) != active;
        if changed && let Err(e) = self.apply_swipes() {
            tracing::warn!(error = %e, "트랙패드 쓸기를 들을 수 없음");
        }
        self.apply()
    }

    /// 스크롤·버튼 변환만 잠시 멈춘다 (전체 화면 앱, FR-INP-034).
    pub fn set_suspended(&self, suspended: bool) {
        self.shared.suspended.store(suspended, Ordering::Release);
        self.hub.refresh();
    }

    /// 잠자기에서 깨어난 뒤 훅이 살아 있는지 한 번 확인하고, 끊겼으면 다시 설치한다 (specs/07 §11).
    pub fn check_alive(&self) -> PalResult<()> {
        let gate = self.gate.lock();
        if self.hub.installed() && !self.hub.alive() {
            self.shared.reinstall_count.fetch_add(1, Ordering::Relaxed);
            self.reinstall()?;
            // 구독자는 이 서비스를 다시 부를 수 있다.
            drop(gate);
            let list = self.subscribers.lock().clone();
            for s in &list {
                s(HookMsg::HookReinstalled);
            }
        }
        Ok(())
    }

    /// 활성 앱이 바뀜. 콜백은 OS에 묻지 않고 이 슬롯만 본다.
    pub fn set_active_app(&self, app_id: &str) {
        let slot = self.slot(app_id);
        self.shared.set_active_app_slot(slot);
        self.hub.refresh();
    }

    pub fn bypassed(&self) -> bool {
        self.shared.bypass.load(Ordering::Acquire)
    }

    /// 비상 해제를 푼다. 같은 조합으로는 켜지지 않고 이 경로로만 다시 켠다 (FR-INP-064).
    pub fn resume(&self) {
        self.shared.bypass.store(false, Ordering::Release);
        self.hub.refresh();
    }

    /// 재시작 후 "bypassed" 표식이 있으면 해제 상태로 시작한다.
    pub fn force_bypass(&self) {
        self.shared.bypass.store(true, Ordering::Release);
    }

    pub fn stats(&self) -> HookStats {
        self.shared.stats()
    }

    pub fn installed(&self) -> bool {
        self.hub.installed()
    }

    pub fn shared(&self) -> &Arc<HookShared> {
        &self.shared
    }

    fn slot(&self, app_id: &str) -> u32 {
        let mut s = self.slots.lock();
        let n = s.len() as u32 + 1;
        *s.entry(app_id.to_string()).or_insert(n)
    }

    fn build_table(&self) -> HookTable {
        let c = self.contrib.lock();
        let mut t = HookTable {
            hotkeys: c.hotkeys.clone(),
            sequences: c.sequences.first.clone(),
            sequence_next: c.sequences.next.clone(),
            sequence_timeout_us: c.sequences.timeout_us,
            hotkeys_paused: c.paused,
            mouse_hotkeys: if c.input_active { c.mouse_hotkeys.clone() } else { HashMap::new() },
            input: c.input.clone(),
            ..Default::default()
        };
        let passthrough = c.passthrough.clone();
        let key_copy = c.key_copy.clone();
        let input_apps = c.input_apps.clone();
        let drag = c.drag.clone();
        drop(c);
        t.drag = x_pal::drag::DragTable {
            candidate: drag.candidate,
            modifier: drag.modifier,
            modifier_ignore: drag.modifier_ignore.iter().map(|a| self.slot(a)).collect(),
            min_move_us: drag.min_move_us,
        };
        for (app, chord) in passthrough {
            t.passthrough.insert((self.slot(&app), chord));
        }
        if let Some(input) = &mut t.input {
            input.apps = input_apps.iter().zip(1u16..).map(|(app, i)| (self.slot(app), i)).collect();
        }
        if let Some(excluded) = key_copy {
            t.key_copy = true;
            t.key_copy_excluded = excluded.iter().map(|a| self.slot(a)).collect();
        }
        t
    }

    /// 판정 테이블을 새로 만들어 원자적으로 바꾸고, 필요하면 훅을 설치·제거한다.
    fn apply(&self) -> PalResult<()> {
        let _gate = self.gate.lock();
        self.apply_locked()
    }

    /// `gate`를 잡고 부른다.
    fn apply_locked(&self) -> PalResult<()> {
        let table = self.build_table();
        let needs = table.needs_hook() || self.shared.observe.load(Ordering::Relaxed);
        {
            let old = self.shared.table.swap(Arc::new(table));
            let mut retired = self.retired.lock();
            retired.push(old);
            retired.retain(|t| Arc::strong_count(t) > 1);
        }
        match (needs, self.hub.installed()) {
            (true, false) => self.install(),
            (false, true) => {
                self.uninstall();
                Ok(())
            }
            (true, true) => {
                self.hub.refresh();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn reinstall(&self) -> PalResult<()> {
        self.uninstall();
        self.install()
    }

    fn install(&self) -> PalResult<()> {
        self.hub.capabilities().require()?;
        let (producer, mut consumer) = hook_queue();
        let stop = Arc::new(AtomicBool::new(false));
        let subs = self.subscribers.clone();
        let keys = self.key_listener.clone();
        let shared = self.shared.clone();
        let hub = self.hub.clone();
        let stop2 = stop.clone();
        let handle = std::thread::Builder::new()
            .name("x-input-drain".into())
            .spawn(move || {
                while !stop2.load(Ordering::Acquire) {
                    // 훅 스레드가 넣으면 unpark로 깨운다. 폴링하지 않는다.
                    std::thread::park();
                    loop {
                        let mut any = false;
                        while let Ok(msg) = consumer.pop() {
                            any = true;
                            if matches!(msg, HookMsg::Key { .. } | HookMsg::KeyReset) {
                                let l = keys.lock().clone();
                                if let Some(l) = l {
                                    l(msg);
                                }
                                continue;
                            }
                            // 비상 해제: 입력 모듈이 없어도 눌린 합성 입력을 뗀다 (FR-INP-069).
                            if msg == HookMsg::Bypassed {
                                hub.release_synthesized();
                            }
                            let list = subs.lock().clone();
                            for s in &list {
                                s(msg);
                            }
                        }
                        shared.mark_drained(crate::monotonic_us());
                        if shared.release_needed.swap(false, Ordering::AcqRel) {
                            hub.release_synthesized();
                            let list = subs.lock().clone();
                            for s in &list {
                                s(HookMsg::ReleaseHeld);
                            }
                        }
                        // mark 직후 들어온 항목이 있으면 한 번 더 비운다.
                        if !any || consumer.is_empty() {
                            break;
                        }
                    }
                }
            })
            .map_err(|e| x_pal::PalError::Os(e.to_string()))?;
        let core = HookCore::new(self.shared.clone(), producer, *self.combo.lock()).with_waker(handle.thread().clone());
        if let Err(e) = self.hub.install(core) {
            stop.store(true, Ordering::Release);
            handle.thread().unpark();
            return Err(e);
        }
        *self.drain.lock() = Some((handle.thread().clone(), stop));
        Ok(())
    }

    fn uninstall(&self) {
        self.hub.uninstall();
        self.hub.release_synthesized();
        if let Some((t, stop)) = self.drain.lock().take() {
            stop.store(true, Ordering::Release);
            t.unpark();
        }
    }

    /// 감시 스레드가 메인 루프 무응답을 감지했을 때. 훅을 제거한다 (07 §10).
    /// 멈춘 쪽이 `gate`를 쥐고 있을 수 있으므로 기다리지 않는다.
    pub fn emergency_uninstall(&self) {
        self.uninstall();
    }
}
