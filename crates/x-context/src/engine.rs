//! 엔진 (specs/09 §8). 신호 → 평가 → 규칙 상태 기계 → 가드 → 디스패처.
//!
//! 상태는 잠금 하나([`Core`]) 안에 있고 구동 태스크 하나만 평가한다. 바깥에서 온 일은 우편함에
//! 넣고 태스크를 깨운다. 신호가 바뀌지 않으면 깨어나지 않는다. 액션은 규칙마다의 태스크가 차례로
//! 실행하므로 평가를 막지 않는다 (FR-CTX-069, [`crate::exec`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value as Json;
use tokio::sync::{Notify, broadcast};
use tokio::time::Instant;
use x_core::bus::{Bounds, CoreEvent, SignalBus};
use x_core::command::{CommandError, Tier};
use x_i18n::LocalizedText;
use x_pal::{Capability, Permission, Platform, Remedy, SystemEvent};

use crate::catalog;
use crate::clock::{Clock, next_boundary};
use crate::eval::{Snapshot, TestState};
use crate::exec::{Hold, Job, JobKind};
use crate::host::*;
use crate::profiles::{self, Activation, Active, Owner, Profile};
use crate::rules::{Action, Issue, Rule, RuleKind, RuleSet};
use crate::sources::{Group, OnGroups, Sources, group_of};
use crate::store::{Change, SignalStore};
use crate::value::Value;

/// Free에서 켤 수 있는 규칙 수 (FR-CTX-036).
pub const FREE_RULES: usize = 5;

/// `[context]` 설정.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub dry_run: bool,
    pub startup_settle: Duration,
    pub wake_settle: Duration,
    pub action_timeout: Duration,
    pub chain_depth: usize,
    pub rate_count: usize,
    pub rate_window: Duration,
    pub causal_window: Duration,
    /// 신호별 안정화 시간 덮어쓰기 (밀리초).
    pub settle: BTreeMap<String, u64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dry_run: false,
            startup_settle: Duration::from_secs(5),
            wake_settle: Duration::from_secs(3),
            action_timeout: Duration::from_secs(10),
            chain_depth: 4,
            rate_count: 5,
            rate_window: Duration::from_secs(60),
            causal_window: Duration::from_secs(2),
            settle: BTreeMap::new(),
        }
    }
}

impl Settings {
    /// 유효 설정의 `[context]` 구획. 틀린 값은 기본값으로 두고 범위를 벗어나면 끝값으로 맞춘다.
    pub fn from_toml(t: &toml::Value) -> Self {
        let d = Self::default();
        let secs = |v: Option<&toml::Value>, d: Duration, max: u64| {
            v.and_then(|v| v.as_str()).and_then(crate::rules::seconds).map_or(d, |s| Duration::from_secs(s.min(max)))
        };
        let limits = t.get("limits");
        let limit = |k: &str| limits.and_then(|l| l.get(k));
        let count = |k: &str, d: usize, lo: i64, hi: i64| {
            limit(k).and_then(toml::Value::as_integer).map_or(d, |n| n.clamp(lo, hi) as usize)
        };
        let settle = t.get("settle").and_then(toml::Value::as_table).into_iter().flatten();
        Self {
            dry_run: t.get("dry_run").and_then(toml::Value::as_bool).unwrap_or(false),
            startup_settle: secs(t.get("startup_settle"), d.startup_settle, 60),
            wake_settle: secs(t.get("wake_settle"), d.wake_settle, 30),
            action_timeout: secs(t.get("action_timeout"), d.action_timeout, 600).max(Duration::from_secs(1)),
            chain_depth: count("chain_depth", d.chain_depth, 2, 8),
            rate_count: count("rate_count", d.rate_count, 1, 1000),
            rate_window: secs(limit("rate_window"), d.rate_window, 3600),
            causal_window: secs(limit("causal_window"), d.causal_window, 60),
            settle: settle.filter_map(|(k, v)| Some((k.clone(), crate::rules::seconds(v.as_str()?)? * 1000))).collect(),
        }
    }
}

/// 규칙의 상태 (FR-CTX-029).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleState {
    Idle,
    Applied,
    Off,
    NeedsApproval,
    SignalUnavailable,
    ModuleOff,
    TierLimit,
    LoopPaused,
    Error,
}

/// 규칙에서 부르려면 Pro인가. 규칙으로 메뉴바 표시를 바꾸는 것도 Pro다 (FR-CTX-048).
fn needs_pro(run: &str, spec: &x_core::CommandSpec) -> bool {
    spec.rule_tier.unwrap_or(spec.tier) == Tier::Pro || run.starts_with("menubar.")
}

/// 비활성을 푸는 방법.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Fix {
    Permission(Permission),
    EnableModule(String),
    Approve,
    Resume,
    Upgrade,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Status {
    pub state: RuleState,
    pub reason: Option<LocalizedText>,
    pub fix: Option<Fix>,
}

impl Status {
    fn of(state: RuleState) -> Self {
        Self { state, reason: None, fix: None }
    }
    fn why(state: RuleState, reason: LocalizedText, fix: Option<Fix>) -> Self {
        Self { state, reason: Some(reason), fix }
    }
    /// 조건은 계속 보고, 실행했을 순간에 이유를 남긴다 (FR-CTX-071).
    fn is_shadowed(&self) -> bool {
        matches!(self.state, RuleState::NeedsApproval | RuleState::TierLimit | RuleState::LoopPaused)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Phase {
    #[default]
    Idle,
    Entering,
    /// 상태 규칙은 적용 중, 이벤트 규칙은 이미 실행함(거짓이 되기를 기다림).
    Applied,
    Leaving,
}

#[derive(Debug, Default)]
pub(crate) struct Runtime {
    phase: Phase,
    due: Option<u64>,
    cause: (Cause, Vec<String>),
    trigger: TestState,
    guard: TestState,
    last: Option<bool>,
    /// 아직 한 번도 평가하지 않음.
    fresh: bool,
    block: Option<Status>,
    last_fire: Option<u64>,
    runs: VecDeque<u64>,
    pub(crate) last_run: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Boot {
    /// 첫 값을 기다리는 마감.
    Waiting(u64),
    Ready,
}

pub(crate) struct Core {
    pub(crate) rules: Vec<Arc<Rule>>,
    pub(crate) set: RuleSet,
    pub(crate) rt: HashMap<String, Runtime>,
    pub(crate) store: SignalStore,
    pub(crate) holds: Vec<Hold>,
    pub(crate) settings: Settings,
    pub(crate) profiles: Vec<Profile>,
    pub(crate) activations: Vec<Activation>,
    pub(crate) seq: u64,
    /// 규칙이 막 실행한 일: (이 시각까지, 사슬).
    pub(crate) windows: VecDeque<(u64, Vec<String>)>,
    pub(crate) queues: HashMap<String, tokio::sync::mpsc::UnboundedSender<Job>>,
    /// 실패를 이미 알린 규칙.
    pub(crate) failing: BTreeSet<String>,
    paused: Option<Option<i64>>,
    safe_mode: bool,
    /// 기간을 두고 끈 규칙과 다시 켤 때.
    disabled: BTreeMap<String, i64>,
    loop_paused: BTreeMap<String, Vec<String>>,
    asked: BTreeSet<Permission2>,
    boot: Boot,
    /// 잠들었거나 깨어난 직후. 끝날 시각을 모르면 `u64::MAX`.
    frozen: Option<u64>,
    recheck: bool,
    resumed: bool,
    observers: usize,
    idle_armed: bool,
    pub(crate) evaluations: u64,
    wakeups: u64,
}

/// `Permission`에는 순서가 없으므로 ID로 기억한다.
type Permission2 = &'static str;

#[derive(Default)]
struct Inbox {
    groups: BTreeSet<Group>,
    signals: BTreeMap<String, Json>,
    /// 사용자 표면에서 실행된 커맨드.
    user_commands: Vec<String>,
    sleep: Option<bool>,
    recheck: bool,
}

/// 평가가 낳은 일. 잠금을 푼 뒤에 처리한다.
pub(crate) enum Effect {
    Log(Record),
    Notify(Notice),
    Save(String, Json),
    Ask(Permission, String),
    Profiles,
    Changed,
    Emit(String, Json),
}

pub struct Engine {
    pub(crate) core: Mutex<Core>,
    pub(crate) host: Arc<dyn Host>,
    pub(crate) sources: Sources,
    pub(crate) bus: SignalBus,
    platform: Platform,
    inbox: Arc<Mutex<Inbox>>,
    wake: Arc<Notify>,
    epoch: Instant,
    apply_lock: Mutex<()>,
    pub(crate) group_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    pub(crate) runtime: tokio::runtime::Handle,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}

/// 저장해 둔 상태 (specs/09 §8.8 `context_state`).
#[derive(Clone, Debug, Default)]
pub struct Saved(pub BTreeMap<String, Json>);

const K_PROFILES: &str = "profiles";
const K_DISABLED: &str = "disabled";
const K_LOOP: &str = "loop_paused";
const K_PAUSED: &str = "paused";
const K_ASKED: &str = "asked";

/// 커맨드의 대상 그룹: 마지막 마디를 뺀 전체 (specs/09 §14).
pub fn target_group(command: &str) -> &str {
    command.rsplit_once('.').map_or(command, |(g, _)| g)
}

impl Engine {
    pub fn new(
        host: Arc<dyn Host>,
        platform: Platform,
        bus: SignalBus,
        clock: Arc<dyn Clock>,
        runtime: tokio::runtime::Handle,
        saved: &Saved,
        safe_mode: bool,
    ) -> Arc<Self> {
        let get = |k: &str| saved.0.get(k).cloned().unwrap_or(Json::Null);
        let activations: Vec<Activation> = serde_json::from_value(get(K_PROFILES)).unwrap_or_default();
        let asked: Vec<String> = serde_json::from_value(get(K_ASKED)).unwrap_or_default();
        let core = Core {
            rules: vec![],
            set: RuleSet::default(),
            rt: HashMap::new(),
            store: SignalStore::default(),
            holds: vec![],
            settings: Settings::default(),
            profiles: vec![],
            seq: activations.iter().map(|a| a.seq).max().unwrap_or(0),
            activations,
            windows: VecDeque::new(),
            queues: HashMap::new(),
            failing: BTreeSet::new(),
            paused: serde_json::from_value::<Option<PausedAs>>(get(K_PAUSED)).ok().flatten().map(|p| p.until),
            safe_mode,
            disabled: serde_json::from_value(get(K_DISABLED)).unwrap_or_default(),
            loop_paused: serde_json::from_value(get(K_LOOP)).unwrap_or_default(),
            asked: [Permission::Location, Permission::Accessibility]
                .iter()
                .map(|p| p.id())
                .filter(|p| asked.iter().any(|a| a == p))
                .collect(),
            boot: Boot::Waiting(0),
            frozen: None,
            recheck: true,
            resumed: false,
            observers: 0,
            idle_armed: false,
            evaluations: 0,
            wakeups: 0,
        };
        Arc::new(Self {
            core: Mutex::new(core),
            host,
            sources: Sources::new(platform.clone(), clock),
            bus,
            platform,
            inbox: Arc::default(),
            wake: Arc::new(Notify::new()),
            epoch: Instant::now(),
            apply_lock: Mutex::new(()),
            group_locks: Mutex::default(),
            tasks: Mutex::default(),
            runtime,
        })
    }

    pub(crate) fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    pub(crate) fn unix(&self) -> i64 {
        self.sources.clock.unix()
    }

    fn post(&self, f: impl FnOnce(&mut Inbox)) {
        f(&mut self.inbox.lock());
        self.wake.notify_one();
    }

    // ───────────────────────────── 시작과 끝 ─────────────────────────────

    /// 구동을 시작한다. 규칙·프로필·설정은 그 전에 넣는다.
    pub fn start(self: &Arc<Self>) {
        let now = self.now();
        {
            let mut c = self.core.lock();
            c.boot = Boot::Waiting(now + c.settings.startup_settle.as_millis() as u64);
        }
        let (inbox, wake) = (self.inbox.clone(), self.wake.clone());
        self.platform.system_state.watch(Box::new(move |ev| {
            let mut i = inbox.lock();
            match ev {
                SystemEvent::PowerSourceChanged { .. } => i.groups.extend([Group::Power, Group::Battery]),
                SystemEvent::LidChanged { .. } => {
                    i.groups.insert(Group::Lid);
                }
                SystemEvent::ScreenLocked(_) => i.groups.extend([Group::Session, Group::Idle]),
                SystemEvent::WillSleep => i.sleep = Some(true),
                SystemEvent::DidWake => i.sleep = Some(false),
                SystemEvent::DisplaysAsleep(_) | SystemEvent::LowPowerMode(_) => return,
            }
            drop(i);
            wake.notify_one();
        }));
        self.push_profiles();
        let me = Arc::downgrade(self);
        let wake = self.wake.clone();
        let driver = self.runtime.spawn(async move {
            loop {
                let Some(e) = me.upgrade() else { return };
                let next = e.step();
                drop(e);
                match next {
                    Some(d) => {
                        tokio::select! {
                            _ = tokio::time::sleep(d) => {}
                            _ = wake.notified() => {}
                        }
                    }
                    None => wake.notified().await,
                }
            }
        });
        let me = Arc::downgrade(self);
        let mut rx = self.bus.subscribe();
        let listener = self.runtime.spawn(async move {
            loop {
                let ev = rx.recv().await;
                let Some(e) = me.upgrade() else { return };
                match ev {
                    Ok(ev) => e.on_event(ev),
                    // 놓친 이벤트가 있으면 지금 값으로 맞춘다.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let all = e.bus.list("");
                        e.post(|i| {
                            i.signals.extend(all);
                            i.recheck = true;
                        });
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        self.tasks.lock().extend([driver, listener]);
    }

    pub fn stop(&self) {
        self.tasks.lock().drain(..).for_each(|t| t.abort());
        self.core.lock().queues.clear();
    }

    fn on_event(&self, ev: CoreEvent) {
        match ev {
            CoreEvent::Signal { id, value } => {
                if !id.starts_with("context.") || self.core.lock().store.contains(&id) {
                    self.post(|i| {
                        i.signals.insert(id, value);
                    });
                }
            }
            CoreEvent::ModuleState { .. } => self.recheck(),
            // 프리셋·매크로·반복은 디스패처가 안쪽 커맨드로 풀어 알린다 (FR-CTX-067).
            CoreEvent::UserChanged { command } => {
                self.post(|i| i.user_commands.push(command));
            }
            _ => {}
        }
    }

    /// 규칙의 사용 가능 여부를 다시 본다 (모듈·승인·티어·레지스트리가 바뀌었을 때).
    pub fn recheck(&self) {
        self.post(|i| i.recheck = true);
    }

    // ───────────────────────────── 바깥에서 바꾸는 것 ─────────────────────────────

    pub fn set_settings(&self, s: Settings) {
        let mut c = self.core.lock();
        c.store.set_settle(s.settle.clone());
        c.settings = s;
        drop(c);
        self.wake.notify_one();
    }

    /// 새 규칙 파일을 적용한다. 바뀐 규칙만 종료 처리하고 다시 평가한다 (specs/09 §11).
    pub fn set_rules(self: &Arc<Self>, set: RuleSet) {
        let mut c = self.core.lock();
        let old = std::mem::take(&mut c.rules);
        c.rules = set.rules.iter().cloned().map(Arc::new).collect();
        c.set = set;
        let keep: BTreeSet<String> =
            old.iter().filter(|o| c.rules.iter().any(|n| n.id == o.id && n.same_as(o))).map(|r| r.id.clone()).collect();
        for r in &old {
            if !keep.contains(&r.id) {
                self.leave(&mut c, r, LocalizedText::new("context.exit.edited"), false);
                c.rt.remove(&r.id);
            }
        }
        for r in c.rules.clone() {
            c.rt.entry(r.id.clone()).or_insert_with(|| Runtime { fresh: true, ..Default::default() });
        }
        let ids: BTreeSet<String> = c.rules.iter().map(|r| r.id.clone()).collect();
        let before = c.loop_paused.len() + c.disabled.len();
        c.loop_paused.retain(|id, _| ids.contains(id));
        c.disabled.retain(|id, _| ids.contains(id));
        let pruned = before != c.loop_paused.len() + c.disabled.len();
        c.recheck = true;
        drop(c);
        if pruned {
            self.save_rule_states();
        }
        self.wake.notify_one();
    }

    pub fn set_profiles(&self, profiles: Vec<Profile>) {
        self.core.lock().profiles = profiles;
        self.push_profiles();
    }

    /// 규칙 켜기: 기간을 둔 끔과 루프 보호를 푼다 (FR-CTX-027). 파일의 `enabled`는 부르는 쪽이 쓴다.
    pub fn resume_rule(&self, id: &str) -> bool {
        let mut c = self.core.lock();
        let hit = c.loop_paused.remove(id).is_some() | c.disabled.remove(id).is_some();
        if hit {
            if let Some(rt) = c.rt.get_mut(id) {
                rt.runs.clear();
            }
            c.recheck = true;
        }
        drop(c);
        if hit {
            self.save_rule_states();
            self.wake.notify_one();
        }
        hit
    }

    /// 기간을 두고 끈다. 지나면 저절로 켜진다.
    pub fn disable_rule_for(&self, id: &str, secs: i64) {
        let until = self.unix() + secs.max(1);
        let mut c = self.core.lock();
        c.disabled.insert(id.to_string(), until);
        c.recheck = true;
        drop(c);
        self.save_rule_states();
        self.wake.notify_one();
    }

    fn save_rule_states(&self) {
        let (d, l) = {
            let c = self.core.lock();
            (serde_json::json!(c.disabled), serde_json::json!(c.loop_paused))
        };
        self.host.save(K_DISABLED, d);
        self.host.save(K_LOOP, l);
    }

    /// 모든 규칙을 멈추거나 다시 시작한다 (FR-CTX-068). 지금 멈춰 있는지 돌려준다.
    pub fn toggle_pause(&self, secs: Option<i64>) -> bool {
        let mut c = self.core.lock();
        // 기간을 새로 주면 언제나 멈춘다.
        let pause = c.paused.is_none() || secs.is_some();
        c.paused = pause.then(|| secs.map(|s| self.unix() + s));
        c.resumed |= !pause;
        let saved = serde_json::json!(c.paused.map(|until| PausedAs { until }));
        drop(c);
        self.host.save(K_PAUSED, saved);
        self.bus.set("context.engine.paused", Json::Bool(pause));
        self.host.changed();
        self.wake.notify_one();
        pause
    }

    pub fn is_paused(&self) -> bool {
        self.core.lock().paused.is_some()
    }

    /// 시뮬레이터가 열려 있는 동안 모든 신호를 본다.
    pub fn observe_all(&self, on: bool) {
        let mut c = self.core.lock();
        c.observers = if on { c.observers + 1 } else { c.observers.saturating_sub(1) };
        c.recheck = true;
        drop(c);
        self.wake.notify_one();
    }

    // ───────────────────────────── 프로필 ─────────────────────────────

    /// 프로필을 켠다. 켠 사람(사용자 또는 규칙)마다 한 건이다. 없는 프로필이면 `None`.
    pub fn activate_profile(&self, name: &str, owner: Owner, secs: Option<i64>) -> Option<Activation> {
        let until = secs.map(|s| self.unix() + s.max(1));
        let mut c = self.core.lock();
        let profile = profiles::find(&c.profiles, name)?.id.clone();
        c.seq += 1;
        let a = Activation { profile, owner, seq: c.seq, until };
        c.activations.retain(|x| !(x.profile == a.profile && x.owner == a.owner));
        c.activations.push(a.clone());
        drop(c);
        self.profiles_changed();
        Some(a)
    }

    /// 조건에 맞는 켜짐을 끄고 끈 것을 돌려준다.
    pub fn deactivate(&self, f: impl Fn(&Activation) -> bool) -> Vec<Activation> {
        let mut c = self.core.lock();
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut c.activations).into_iter().partition(|a| f(a));
        c.activations = kept;
        drop(c);
        if !gone.is_empty() {
            self.profiles_changed();
        }
        gone
    }

    /// 끈 것을 다시 켠다 (되돌리기).
    pub fn restore_activations(&self, list: Vec<Activation>) {
        let mut c = self.core.lock();
        for a in list {
            if !c.activations.iter().any(|x| x.profile == a.profile && x.owner == a.owner) {
                c.activations.push(a);
            }
        }
        drop(c);
        self.profiles_changed();
    }

    pub fn active_profiles(&self) -> Vec<Active> {
        let c = self.core.lock();
        profiles::resolve(&c.profiles, &c.activations)
    }

    pub fn activations(&self) -> Vec<Activation> {
        self.core.lock().activations.clone()
    }

    pub fn profiles(&self) -> Vec<Profile> {
        self.core.lock().profiles.clone()
    }

    fn profiles_changed(&self) {
        // 규칙이 켠 것은 저장하지 않는다. 다시 시작하면 규칙이 다시 켠다 (specs/09 §8.4).
        let manual: Vec<Activation> = {
            let c = self.core.lock();
            c.activations.iter().filter(|a| a.owner == Owner::Manual).cloned().collect()
        };
        self.host.save(K_PROFILES, serde_json::json!(manual));
        self.push_profiles();
        self.wake.notify_one();
    }

    fn push_profiles(&self) {
        let _g = self.apply_lock.lock();
        let (layers, ids) = {
            let c = self.core.lock();
            let active = if c.safe_mode { vec![] } else { profiles::resolve(&c.profiles, &c.activations) };
            let layers: Vec<Layer> = active
                .iter()
                .rev()
                .filter(|a| a.hidden_by.is_none())
                .filter_map(|a| {
                    let p = c.profiles.iter().find(|p| p.id == a.id)?;
                    Some(Layer { id: p.id.clone(), name: p.name.clone(), set: p.set.clone() })
                })
                .collect();
            let mut ids: Vec<String> = active.into_iter().map(|a| a.id).collect();
            ids.sort();
            (layers, ids)
        };
        self.host.apply_profiles(layers);
        self.bus.set("context.profile.active", serde_json::json!(ids));
        self.host.changed();
    }

    // ───────────────────────────── 조회 ─────────────────────────────

    pub fn rules(&self) -> Vec<Arc<Rule>> {
        self.core.lock().rules.clone()
    }

    pub fn rule_set(&self) -> RuleSet {
        self.core.lock().set.clone()
    }

    pub fn rule(&self, id: &str) -> Option<Arc<Rule>> {
        self.core.lock().rules.iter().find(|r| r.id == id).cloned()
    }

    pub fn status(&self, id: &str) -> Status {
        let c = self.core.lock();
        c.status(id)
    }

    pub fn last_run(&self, id: &str) -> Option<i64> {
        self.core.lock().rt.get(id).and_then(|r| r.last_run)
    }

    /// 재시작 전의 마지막 실행 시각을 채운다 (활동 기록에서 읽는다).
    pub fn seed_last_run(&self, runs: &BTreeMap<String, i64>) {
        let mut c = self.core.lock();
        for (id, ts) in runs {
            if let Some(rt) = c.rt.get_mut(id) {
                rt.last_run.get_or_insert(*ts);
            }
        }
    }

    /// 신호의 지금 값. 참조하지 않는 환경 신호는 그 자리에서 한 번 읽는다 (FR-CTX-009).
    pub fn read_signal(&self, id: &str) -> Result<Option<Value>, Capability> {
        {
            let c = self.core.lock();
            if let Some(e) = c.store.get(id) {
                return if e.capability.is_available() { Ok(e.value.clone()) } else { Err(e.capability.clone()) };
            }
        }
        if catalog::is_env(id) {
            return self.sources.read(id);
        }
        let Some(spec) = catalog::find(id) else { return Err(Capability::unsupported("context.signal.unknown")) };
        if !self.host.module_available(spec.module()) {
            return Err(Capability::unsupported("context.signal.module_off"));
        }
        Ok(self.bus.get(id).and_then(|v| Value::from_json(spec.ty, &v)))
    }

    /// 신호의 마지막 변경 시각. 보고 있지 않으면 `None`.
    pub fn signal_changed_at(&self, id: &str) -> Option<i64> {
        self.core.lock().store.get(id).map(|e| e.changed_at).filter(|t| *t > 0)
    }

    /// "지금 실행"을 막는 이유. 꺼 둔 규칙은 시험 삼아 실행할 수 있지만 엔진 정지와 티어는 넘지 못한다.
    pub fn run_blocked(&self, id: &str) -> Option<LocalizedText> {
        let c = self.core.lock();
        if c.safe_mode {
            return Some(LocalizedText::new("context.run.safe_mode"));
        }
        if c.paused.is_some() {
            return Some(LocalizedText::new("context.run.paused"));
        }
        let status = c.status(id);
        if status.state == RuleState::TierLimit {
            return status.reason;
        }
        let r = c.rules.iter().find(|r| r.id == id).filter(|_| !self.host.pro())?;
        if r.signals().iter().filter_map(|s| catalog::find(s)).any(|s| s.pro) {
            return Some(LocalizedText::new("context.block.pro_signal"));
        }
        let pro = |a: &Action| self.host.command(&a.run).is_some_and(|i| needs_pro(&a.run, &i.spec));
        r.actions.iter().any(pro).then(|| LocalizedText::new("context.block.pro_command"))
    }

    /// 켜면 Free 한도를 넘는가 (FR-CTX-036).
    pub fn over_limit_if_enabled(&self, id: &str) -> bool {
        let c = self.core.lock();
        !self.host.pro() && c.rules.iter().filter(|r| r.enabled && r.id != id).count() >= FREE_RULES
    }

    pub fn watched_groups(&self) -> BTreeSet<Group> {
        self.sources.watched()
    }

    pub fn evaluations(&self) -> u64 {
        self.core.lock().evaluations
    }

    /// 구동 태스크가 깨어난 횟수 (specs/09 §10의 예산 확인용).
    pub fn wakeups(&self) -> u64 {
        self.core.lock().wakeups
    }

    // ───────────────────────────── 구동 ─────────────────────────────

    pub(crate) fn run_effects(&self, effects: Vec<Effect>) {
        let mut changed = false;
        for e in effects {
            match e {
                Effect::Log(r) => self.host.log(r),
                Effect::Notify(n) => self.host.notify(n),
                Effect::Save(k, v) => self.host.save(&k, v),
                Effect::Ask(p, name) => self.host.request_permission(p, &name),
                Effect::Profiles => self.profiles_changed(),
                Effect::Emit(id, v) => self.bus.set(&id, v),
                Effect::Changed => changed = true,
            }
        }
        if changed {
            self.host.changed();
        }
    }

    /// 밀린 일을 처리하고 다음에 깨어날 때까지의 시간을 돌려준다.
    fn step(self: &Arc<Self>) -> Option<Duration> {
        let mut fx = Vec::new();
        let wait = loop {
            let mail = std::mem::take(&mut *self.inbox.lock());
            let mut c = self.core.lock();
            let wait = self.advance(&mut c, mail, &mut fx);
            let more = {
                let i = self.inbox.lock();
                // 동결 중에 미룬 재검사로는 다시 돌지 않는다. 깨어날 때 한다.
                (c.recheck && c.frozen.is_none()) || i.recheck || !i.groups.is_empty() || !i.signals.is_empty()
            };
            drop(c);
            if !more {
                break wait;
            }
        };
        self.run_effects(fx);
        wait
    }

    fn advance(self: &Arc<Self>, c: &mut Core, mail: Inbox, fx: &mut Vec<Effect>) -> Option<Duration> {
        let (now, unix) = (self.now(), self.unix());
        c.wakeups += 1;
        c.expire(unix, fx);
        let mut woke = false;
        match mail.sleep {
            Some(true) => c.frozen = Some(u64::MAX),
            Some(false) => c.frozen = Some(now + c.settings.wake_settle.as_millis() as u64),
            None => {}
        }
        if c.frozen.is_some_and(|t| t <= now) {
            c.frozen = None;
            woke = true;
        }
        for cmd in &mail.user_commands {
            c.yield_to_user(cmd, unix, fx);
        }
        let mut groups = mail.groups;
        c.recheck |= mail.recheck;
        // 잠든 동안의 재검사는 규칙을 내릴 수 있어 미룬다. 깨어나면 먼저 다시 읽고 나서 본다 (FR-CTX-066).
        if c.recheck && c.frozen.is_none() && !woke {
            c.recheck = false;
            self.recheck_rules(c, fx);
        }
        if woke {
            groups.extend(self.sources.watched());
        }
        // 시각과 유휴 시간은 통지가 없다. 경계에서 깨어났을 때를 포함해 깨어난 김에 읽는다.
        groups.extend([Group::Clock, Group::Idle]);
        self.read_groups(c, &groups, now, unix);
        for (id, v) in mail.signals {
            if let Some(spec) = catalog::find(&id).filter(|_| c.store.contains(&id) && !catalog::is_env(&id)) {
                let chain = c.causal_chain(now);
                c.store.offer(&id, Value::from_json(spec.ty, &v), now, unix, &chain);
            }
        }
        if c.recheck && c.frozen.is_none() {
            // 읽다가 사용 가능 상태가 바뀌었다. 평가하기 전에 규칙의 처지부터 맞춘다.
            c.recheck = false;
            self.recheck_rules(c, fx);
        }
        // 잠든 동안과 깨어난 직후에는 확정도 종료도 하지 않는다 (FR-CTX-066).
        if let Some(until) = c.frozen {
            return (until != u64::MAX).then(|| Duration::from_millis(until - now));
        }
        let mut changes = c.store.flush(now, unix, woke);
        // 제어 API의 구독자가 환경 신호의 변화를 받는다 (FR-CTX-009).
        for ch in changes.iter().filter(|ch| catalog::is_env(&ch.id)) {
            fx.push(Effect::Emit(ch.id.clone(), ch.to.as_ref().map_or(Json::Null, Value::to_json)));
        }
        if let Boot::Waiting(deadline) = c.boot {
            if c.store.waiting_first() && now < deadline {
                return Some(Duration::from_millis(deadline - now));
            }
            c.boot = Boot::Ready;
            changes.clear();
            self.evaluate(c, &changes, true, now, unix, fx);
        } else {
            self.evaluate(c, &changes, false, now, unix, fx);
        }
        self.next_wake(c, now, unix)
    }

    /// 묶음에 든 신호를 읽어 저장소에 넣는다.
    fn read_groups(&self, c: &mut Core, groups: &BTreeSet<Group>, now: u64, unix: i64) {
        let ids: Vec<String> = c
            .store
            .iter()
            .map(|(id, _)| id.clone())
            .filter(|id| group_of(id).is_some_and(|g| groups.contains(&g)))
            .collect();
        self.read_ids(c, &ids, now, unix);
    }

    fn read_ids(&self, c: &mut Core, ids: &[String], now: u64, unix: i64) {
        let chain = c.causal_chain(now);
        for id in ids {
            let (value, cap) = match self.sources.read(id) {
                Ok(v) => (v, Capability::available()),
                Err(cap) => (None, cap),
            };
            c.recheck |= c.store.set_capability(id, cap.clone());
            if cap.is_available() {
                if id == "env.idle.duration" && value.as_ref().and_then(Value::num).is_some_and(|v| v < 1.0) {
                    c.idle_armed = false;
                }
                c.store.offer(id, value, now, unix, &chain);
            }
        }
    }

    /// 참조하는 신호, 구독, 규칙마다의 막힌 이유를 다시 정한다.
    fn recheck_rules(self: &Arc<Self>, c: &mut Core, fx: &mut Vec<Effect>) {
        let (now, unix) = (self.now(), self.unix());
        let mut refs: BTreeMap<String, Bounds> = BTreeMap::new();
        for r in &c.rules {
            if c.is_on(r) && r.issues.is_empty() {
                for (id, b) in r.boundaries() {
                    match refs.get_mut(&id) {
                        Some(x) => x.merge(b),
                        None => {
                            refs.insert(id, b);
                        }
                    }
                }
            }
        }
        // 버스의 모듈에게는 규칙이 실제로 쓰는 경계만 알린다.
        for s in x_core::signal::MODULE_SIGNALS {
            self.bus.set_boundaries(s.id, refs.get(s.id).cloned());
        }
        if c.observers > 0 {
            for s in catalog::all() {
                // 흐르는 값은 규칙의 경계에서만 본다. 나머지는 모든 변화를 보인다.
                let all = if catalog::is_continuous(s.id) { Bounds::At(vec![]) } else { Bounds::All };
                match refs.get_mut(s.id) {
                    Some(b) => b.merge(all),
                    None => {
                        refs.insert(s.id.to_string(), all);
                    }
                }
            }
        }
        let added = c.store.set_refs(&refs);
        let (env, module): (Vec<_>, Vec<_>) = added.into_iter().partition(|id| catalog::is_env(id));
        let (inbox, wake) = (self.inbox.clone(), self.wake.clone());
        let notify: OnGroups = Arc::new(move |g| {
            inbox.lock().groups.extend(g);
            wake.notify_one();
        });
        for id in &env {
            if let Some(g) = group_of(id) {
                self.sources.watch(g, &notify);
            }
        }
        self.read_ids(c, &env, now, unix);
        for id in &module {
            let value = self.bus.get(id).and_then(|v| Value::from_json(catalog::find(id)?.ty, &v));
            // 값을 아직 내지 않은 모듈은 첫 값을 기다리지 않는다. 나중에 오면 보통의 변화다.
            c.store.offer(id, value, now, unix, &[]);
        }
        c.recheck = false;

        let pro = self.host.pro();
        let mut on = 0;
        for r in c.rules.clone() {
            on += usize::from(r.enabled);
            let over = r.enabled && !pro && on > FREE_RULES;
            let block = self.block_of(c, &r, over, pro);
            let Some(rt) = c.rt.get_mut(&r.id) else { continue };
            if rt.block == block {
                continue;
            }
            let was = rt.block.take();
            rt.block = block.clone();
            fx.push(Effect::Changed);
            match &block {
                Some(b) => {
                    if was.is_none() {
                        let reason = b.reason.clone().unwrap_or_else(|| LocalizedText::new("context.exit.off"));
                        self.leave(c, &r, reason, false);
                    }
                    if b.state == RuleState::NeedsApproval && was.is_none_or(|w| w.state != RuleState::NeedsApproval) {
                        fx.push(Effect::Notify(Notice::NeedsApproval { rule: r.id.clone(), name: r.name.clone() }));
                    }
                    if let Some(Fix::Permission(p)) = &b.fix
                        && c.asked.insert(p.id())
                    {
                        fx.push(Effect::Save(K_ASKED.into(), serde_json::json!(c.asked)));
                        fx.push(Effect::Ask(*p, r.name.clone()));
                    }
                    if let Some(rt) = c.rt.get_mut(&r.id) {
                        *rt = Runtime { block, last_run: rt.last_run, fresh: true, ..Default::default() };
                    }
                }
                None => {
                    if let Some(rt) = c.rt.get_mut(&r.id) {
                        *rt = Runtime { last_run: rt.last_run, fresh: true, ..Default::default() };
                    }
                }
            }
        }
    }

    /// 규칙이 지금 움직일 수 없는 이유. 앞에 있는 것이 먼저다.
    fn block_of(&self, c: &Core, r: &Rule, over: bool, pro: bool) -> Option<Status> {
        if !c.is_on(r) {
            return Some(Status::of(RuleState::Off));
        }
        if let Some(i) = r.issues.first().cloned().or_else(|| self.action_issue(r)) {
            return Some(Status::why(RuleState::Error, i.text, None));
        }
        if let Some(chain) = c.loop_paused.get(&r.id) {
            let names: Vec<String> = chain.iter().map(|id| c.name_of(id)).collect();
            let text = LocalizedText::new("context.block.loop").arg("rules", names.join(" → "));
            return Some(Status::why(RuleState::LoopPaused, text, Some(Fix::Resume)));
        }
        let tier = |key: &str| Status::why(RuleState::TierLimit, LocalizedText::new(key), Some(Fix::Upgrade));
        if over {
            return Some(tier("context.block.limit"));
        }
        let off = |m: &str| {
            let text = LocalizedText::new("context.block.module_off").arg("module", m);
            Status::why(RuleState::ModuleOff, text, Some(Fix::EnableModule(m.to_string())))
        };
        for id in r.signals() {
            let Some(spec) = catalog::find(&id) else { continue };
            let required = r.required_signals().contains(&id);
            if spec.pro && !pro {
                return Some(tier("context.block.pro_signal"));
            }
            if !catalog::is_env(&id) {
                if required && !self.host.module_available(spec.module()) {
                    return Some(off(spec.module()));
                }
                continue;
            }
            let Some(e) = c.store.get(&id).filter(|_| required) else { continue };
            match &e.capability {
                Capability::Available(()) => {}
                Capability::Blocked { reason, remedy } => {
                    let fix = if let Remedy::GrantPermission(p) = remedy { Some(Fix::Permission(*p)) } else { None };
                    return Some(Status::why(RuleState::SignalUnavailable, reason.clone(), fix));
                }
                Capability::Unsupported { reason } => {
                    return Some(Status::why(RuleState::SignalUnavailable, reason.clone(), None));
                }
            }
        }
        let mut waiting = None;
        for a in r.actions.iter().chain(&r.exits) {
            let Some(info) = self.host.command(&a.run) else { continue };
            if needs_pro(&a.run, &info.spec) && !pro {
                return Some(tier("context.block.pro_command"));
            }
            match info.error {
                None => {}
                Some(CommandError::ModuleDisabled { module }) => return Some(off(&module)),
                Some(CommandError::ProRequired) => return Some(tier("context.block.pro_command")),
                Some(CommandError::Unavailable { reason, capability }) => {
                    let fix = match capability {
                        Capability::Blocked { remedy: Remedy::GrantPermission(p), .. } => Some(Fix::Permission(p)),
                        _ => None,
                    };
                    return Some(Status::why(RuleState::SignalUnavailable, reason, fix));
                }
                Some(e) => return Some(Status::why(RuleState::Error, e.message(), None)),
            }
            if !self.host.unapproved(&r.id, &a.run, &a.args).is_empty() {
                waiting = Some(Status::why(
                    RuleState::NeedsApproval,
                    LocalizedText::new("context.block.approval"),
                    Some(Fix::Approve),
                ));
            }
        }
        waiting
    }

    /// 없는 커맨드나 틀린 인자.
    pub fn action_issue(&self, r: &Rule) -> Option<Issue> {
        for (key, list) in [("do", &r.actions), ("exit", &r.exits)] {
            for (i, a) in list.iter().enumerate() {
                let field = format!("{key}.{}", i + 1);
                let Some(info) = self.host.command(&a.run) else {
                    let text = LocalizedText::new("context.rule.issue.unknown_command").arg("command", &a.run);
                    return Some(Issue { field: format!("{field}.run"), pos: None, text });
                };
                if let Err(e) = x_core::args::validate(&info.spec.args, &mut a.args.clone()) {
                    let arg = if let CommandError::InvalidArg { name, .. } = &e { name.clone() } else { String::new() };
                    return Some(Issue { field: format!("{field}.args.{arg}"), pos: None, text: e.message() });
                }
            }
        }
        None
    }

    /// 영향받은 규칙만 평가한다. 종료를 진입보다 먼저 처리한다 (specs/09 §8.3).
    fn evaluate(
        self: &Arc<Self>,
        c: &mut Core,
        changes: &[Change],
        booting: bool,
        now: u64,
        unix: i64,
        fx: &mut Vec<Effect>,
    ) {
        let resumed = std::mem::take(&mut c.resumed);
        let mut order = c.rules.clone();
        order.sort_by_key(|r| (std::cmp::Reverse(r.priority), r.index));
        let mut starts = Vec::new();
        for r in order {
            let Some(rt) = c.rt.get(&r.id) else { continue };
            let blocked = rt.block.as_ref();
            if blocked.is_some_and(|b| !b.is_shadowed()) {
                continue;
            }
            let touched = !changes.is_empty() && {
                let refs = r.signals();
                changes.iter().any(|ch| refs.contains(&ch.id))
            };
            if !(rt.fresh || touched || resumed || rt.due.is_some_and(|d| d <= now)) {
                continue;
            }
            c.evaluations += 1;
            match c.advance_rule(&r, changes, booting, now) {
                None => {}
                Some(Step::Leave) => {
                    let reason = LocalizedText::new("context.exit.condition");
                    self.leave(c, &r, reason, true);
                }
                Some(Step::Start) => starts.push(r),
            }
        }
        for r in starts {
            self.begin(c, &r, now, unix, fx);
        }
    }

    /// 가드를 통과하면 실행을 맡긴다.
    fn begin(self: &Arc<Self>, c: &mut Core, r: &Arc<Rule>, now: u64, unix: i64, fx: &mut Vec<Effect>) {
        let snap = c.values(r);
        let engine_off = c.safe_mode || c.paused.is_some();
        let limits = c.settings.clone();
        let Some(rt) = c.rt.get_mut(&r.id) else { return };
        let (cause, mut chain) = rt.cause.clone();
        let record = |event, reason| Record {
            ts: unix,
            rule: r.id.clone(),
            name: r.name.clone(),
            event,
            reason,
            cause: cause.clone(),
            values: snap.clone(),
            actions: vec![],
        };
        let mut skip = |reason: LocalizedText| fx.push(Effect::Log(record(EventKind::Skipped, Some(reason))));
        if let Some(b) = &rt.block {
            return skip(b.reason.clone().unwrap_or_else(|| LocalizedText::new("context.skip.blocked")));
        }
        if engine_off {
            return skip(LocalizedText::new("context.skip.engine_paused"));
        }
        if r.kind == RuleKind::Event
            && let Some(last) = rt.last_fire
            && now < last + r.cooldown * 1000
        {
            return skip(LocalizedText::new("context.skip.cooldown"));
        }
        chain.push(r.id.clone());
        let window = limits.rate_window.as_millis() as u64;
        while rt.runs.front().is_some_and(|t| t + window <= now) {
            rt.runs.pop_front();
        }
        let too_deep = chain.len() > limits.chain_depth;
        let too_often = rt.runs.len() >= limits.rate_count;
        if too_deep || too_often {
            let mut involved: Vec<String> = Vec::new();
            for id in if too_deep { chain.clone() } else { vec![r.id.clone()] } {
                if !involved.contains(&id) {
                    involved.push(id);
                }
            }
            let names: Vec<String> = involved.iter().map(|id| c.name_of(id)).collect();
            let key = if too_deep { "context.skip.loop_depth" } else { "context.skip.loop_rate" };
            let text = LocalizedText::new(key).arg("rules", names.join(" → "));
            fx.push(Effect::Log(record(EventKind::LoopPaused, Some(text))));
            for id in &involved {
                c.loop_paused.insert(id.clone(), involved.clone());
                // 보유를 되돌린 뒤 멈춘다 (specs/09 §11).
                if let Some(rule) = c.rules.iter().find(|x| x.id == *id).cloned() {
                    self.leave(c, &rule, LocalizedText::new("context.exit.loop"), false);
                }
            }
            fx.push(Effect::Save(K_LOOP.into(), serde_json::json!(c.loop_paused)));
            fx.push(Effect::Notify(Notice::LoopPaused { names }));
            c.recheck = true;
            return;
        }
        rt.runs.push_back(now);
        rt.last_fire = Some(now);
        rt.last_run = Some(unix);
        if r.kind == RuleKind::State {
            rt.phase = Phase::Applied;
        }
        let kind = if r.kind == RuleKind::State { JobKind::Enter } else { JobKind::Fire };
        let dry = r.dry_run || limits.dry_run;
        self.submit(c, Job { rule: r.clone(), kind, record: record(event_of(r), None), chain, dry, reply: None });
        fx.push(Effect::Changed);
        if r.notify && !dry {
            fx.push(Effect::Notify(Notice::Ran { name: r.name.clone() }));
        }
    }

    /// 진입한 상태 규칙의 종료 처리. 조건이 거짓이 됐든, 끄거나 막았든 같은 일을 한다 (FR-CTX-025, 027).
    /// `by_condition`이면 조건을 바꾼 신호를 원인으로 적는다.
    fn leave(self: &Arc<Self>, c: &mut Core, r: &Arc<Rule>, reason: LocalizedText, by_condition: bool) {
        let values = c.values(r);
        let dry = r.dry_run || c.settings.dry_run;
        let Some(rt) = c.rt.get_mut(&r.id) else { return };
        let applied = matches!(rt.phase, Phase::Applied | Phase::Leaving);
        rt.phase = Phase::Idle;
        rt.due = None;
        if !applied || r.kind != RuleKind::State {
            return;
        }
        let (cause, mut chain) = if by_condition { rt.cause.clone() } else { Default::default() };
        chain.push(r.id.clone());
        let record = Record {
            ts: self.unix(),
            rule: r.id.clone(),
            name: r.name.clone(),
            event: EventKind::Exited,
            reason: Some(reason),
            cause,
            values,
            actions: vec![],
        };
        self.submit(c, Job { rule: r.clone(), kind: JobKind::Exit, record, chain, dry, reply: None });
    }

    /// 다음에 스스로 깨어나야 하는 때. 없으면 신호가 올 때까지 잔다.
    fn next_wake(self: &Arc<Self>, c: &mut Core, now: u64, unix: i64) -> Option<Duration> {
        let mono = c.store.next_due().into_iter().chain(c.rt.values().filter_map(|r| r.due)).min();
        let mut waits: Vec<Duration> = mono.map(|t| Duration::from_millis(t.saturating_sub(now))).into_iter().collect();
        let mut wall: Vec<i64> = c.disabled.values().copied().collect();
        wall.extend(c.paused.flatten());
        wall.extend(c.activations.iter().filter_map(|a| a.until));
        let mut marks: BTreeSet<u16> = BTreeSet::new();
        if let Some(Bounds::At(v)) = c.store.bounds("env.time.clock") {
            marks.extend(v.iter().map(|m| *m as u16));
        }
        if c.store.contains("env.time.weekday") {
            marks.insert(0);
        }
        if !marks.is_empty()
            && let Some(t) = next_boundary(&*self.sources.clock, &marks.into_iter().collect::<Vec<_>>())
        {
            wall.push(t);
        }
        if let Some(t) = wall.into_iter().min() {
            waits.push(Duration::from_secs(t.saturating_sub(unix).max(1) as u64));
        }
        if let Some(Bounds::At(v)) = c.store.bounds("env.idle.duration").cloned() {
            let idle = c.store.value("env.idle.duration").and_then(|v| v.num()).unwrap_or(0.0);
            let next = v.iter().copied().filter(|b| *b > idle).min_by(f64::total_cmp);
            if let Some(b) = next {
                waits.push(Duration::from_secs_f64((b - idle).max(1.0)));
            }
            // 첫 경계를 넘었으면 입력이 돌아오는 순간을 기다린다.
            if v.first().is_some_and(|b| *b <= idle) && !c.idle_armed {
                let (inbox, wake) = (self.inbox.clone(), self.wake.clone());
                c.idle_armed = self.sources.on_next_activity(Box::new(move || {
                    inbox.lock().groups.insert(Group::Idle);
                    wake.notify_one();
                }));
            }
        }
        waits.into_iter().min()
    }
}

/// 규칙이 해야 할 일.
enum Step {
    Start,
    Leave,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PausedAs {
    until: Option<i64>,
}

fn event_of(r: &Rule) -> EventKind {
    if r.kind == RuleKind::State { EventKind::Entered } else { EventKind::Fired }
}

impl Core {
    /// 파일에서 켜져 있고 기간을 두고 끄지도 않았는가.
    pub(crate) fn is_on(&self, r: &Rule) -> bool {
        r.enabled && !self.disabled.contains_key(&r.id)
    }

    pub(crate) fn name_of(&self, id: &str) -> String {
        self.rules.iter().find(|r| r.id == id).map_or_else(|| id.to_string(), |r| r.name.clone())
    }

    /// 조건에 쓰인 신호의 지금 값.
    pub(crate) fn values(&self, r: &Rule) -> Vec<(String, Option<String>)> {
        r.signals().into_iter().map(|id| (id.clone(), self.store.value(&id).map(|v| v.to_string()))).collect()
    }

    pub(crate) fn status(&self, id: &str) -> Status {
        let Some(rt) = self.rt.get(id) else { return Status::of(RuleState::Error) };
        if let Some(b) = &rt.block {
            return b.clone();
        }
        let state_rule = self.rules.iter().any(|r| r.id == id && r.kind == RuleKind::State);
        let applied = state_rule && matches!(rt.phase, Phase::Applied | Phase::Leaving);
        Status::of(if applied { RuleState::Applied } else { RuleState::Idle })
    }

    pub(crate) fn trigger_state(&self, id: &str) -> TestState {
        self.rt.get(id).map(|r| r.trigger.clone()).unwrap_or_default()
    }

    /// 지금 일어난 변화의 원인으로 볼 규칙 사슬. 겹치면 가장 긴 것 (FR-CTX-062).
    fn causal_chain(&mut self, now: u64) -> Vec<String> {
        self.windows.retain(|(until, _)| *until >= now);
        self.windows.iter().map(|w| &w.1).max_by_key(|c| c.len()).cloned().unwrap_or_default()
    }

    /// 기간이 끝난 것들.
    fn expire(&mut self, unix: i64, fx: &mut Vec<Effect>) {
        let before = self.disabled.len();
        self.disabled.retain(|_, until| *until > unix);
        if self.disabled.len() != before {
            self.recheck = true;
            fx.push(Effect::Save(K_DISABLED.into(), serde_json::json!(self.disabled)));
        }
        if matches!(self.paused, Some(Some(until)) if until <= unix) {
            self.paused = None;
            self.resumed = true;
            fx.push(Effect::Save(K_PAUSED.into(), Json::Null));
            fx.push(Effect::Emit("context.engine.paused".into(), Json::Bool(false)));
            fx.push(Effect::Changed);
        }
        let before = self.activations.len();
        self.activations.retain(|a| a.until.is_none_or(|u| u > unix));
        if self.activations.len() != before {
            fx.push(Effect::Profiles);
        }
    }

    /// 규칙 하나의 상태 기계를 한 걸음 진행한다 (specs/09 §8.3의 그림).
    fn advance_rule(&mut self, r: &Rule, changes: &[Change], booting: bool, now: u64) -> Option<Step> {
        let engine_off = self.safe_mode || self.paused.is_some();
        let Core { store, rt, .. } = self;
        let rt = rt.get_mut(&r.id)?;
        let off = engine_off || rt.block.is_some();
        let first = std::mem::take(&mut rt.fresh);
        let margin = |id: &str| r.margin(id);
        let refs = r.signals();
        let relevant: Vec<&Change> = changes.iter().filter(|c| refs.contains(&c.id)).collect();
        let cause = relevant.first().map(|c| {
            let text = |v: &Option<Value>| v.as_ref().map(ToString::to_string);
            let cause = Cause { signal: Some(c.id.clone()), from: text(&c.from), to: text(&c.to) };
            let chain = relevant.iter().map(|c| &c.chain).max_by_key(|c| c.len()).cloned().unwrap_or_default();
            (cause, chain)
        });
        let settle = r.settle * 1000;
        let due = rt.due.is_some_and(|d| d <= now);

        if r.kind == RuleKind::State {
            let truth = r.hold.as_ref()?.expr.eval(store, &margin, &mut rt.trigger) == Some(true);
            let rising = truth && rt.last != Some(true);
            rt.last = Some(truth);
            if rising || (!truth && rt.phase == Phase::Applied) {
                rt.cause = cause.unwrap_or_default();
            }
            if off {
                return (rising && rt.phase == Phase::Idle).then_some(Step::Start);
            }
            return match (rt.phase, truth) {
                (Phase::Idle, true) if settle > 0 => {
                    (rt.phase, rt.due) = (Phase::Entering, Some(now + settle));
                    None
                }
                (Phase::Idle, true) => Some(Step::Start),
                (Phase::Entering, false) => {
                    (rt.phase, rt.due) = (Phase::Idle, None);
                    None
                }
                (Phase::Entering, true) if due => {
                    (rt.phase, rt.due) = (Phase::Idle, None);
                    Some(Step::Start)
                }
                (Phase::Applied, false) if settle > 0 => {
                    (rt.phase, rt.due) = (Phase::Leaving, Some(now + settle));
                    None
                }
                (Phase::Applied, false) => Some(Step::Leave),
                (Phase::Leaving, true) => {
                    (rt.phase, rt.due) = (Phase::Applied, None);
                    None
                }
                (Phase::Leaving, false) if due => Some(Step::Leave),
                _ => None,
            };
        }

        let triggered = if let Some(id) = &r.on_change {
            // 처음 받은 값은 변화가 아니다.
            relevant.iter().any(|c| c.id == *id && c.from.is_some())
        } else {
            let res = r.on.as_ref()?.expr.eval(store, &margin, &mut rt.trigger);
            let rising = res == Some(true) && (rt.last == Some(false) || (first && booting && r.at_startup));
            if res.is_some() {
                rt.last = res;
            }
            if res != Some(true) {
                (rt.phase, rt.due) = (Phase::Idle, None);
            }
            rising
        };
        let mut fire = false;
        if triggered {
            rt.cause = cause.unwrap_or_default();
            if settle > 0 && !off {
                (rt.phase, rt.due) = (Phase::Entering, Some(now + settle));
            } else {
                fire = true;
            }
        } else if due && rt.phase == Phase::Entering {
            fire = true;
        }
        if !fire {
            return None;
        }
        (rt.phase, rt.due) = (Phase::Applied, None);
        // 추가 조건은 이 순간에만 본다 (FR-CTX-020).
        let pass = r.guard.as_ref().is_none_or(|g| g.expr.eval(store, &margin, &mut rt.guard) == Some(true));
        pass.then_some(Step::Start)
    }
}
