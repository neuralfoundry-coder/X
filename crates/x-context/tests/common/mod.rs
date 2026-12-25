//! 가짜 PAL과 가짜 디스패처 위에서 엔진을 돌린다.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDateTime};
use parking_lot::Mutex;
use serde_json::Value as Json;
use x_context::clock::Clock;
use x_context::engine::{Engine, RuleState, Saved, Settings};
use x_context::host::*;
use x_context::profiles::{Owner, parse_profiles};
use x_context::rules::parse_rules;
use x_core::bus::{CoreEvent, SignalBus};
use x_core::command::*;
use x_pal::{OsKind, Permission};
use x_pal_fake::{Fake, Profile};

/// 2026-11-23 월요일 12:00:00 (UTC를 지역 시각으로 쓴다).
pub const NOON: i64 = 1_795_435_200;

/// tokio의 가상 시계를 따라가는 벽시계.
pub struct TestClock {
    base: Mutex<i64>,
    start: tokio::time::Instant,
}

impl TestClock {
    pub fn jump(&self, secs: i64) {
        *self.base.lock() += secs;
    }
}

impl Clock for TestClock {
    fn unix(&self) -> i64 {
        *self.base.lock() + self.start.elapsed().as_secs() as i64
    }
    fn local(&self, unix: i64) -> NaiveDateTime {
        DateTime::from_timestamp(unix, 0).unwrap().naive_utc()
    }
    fn at(&self, local: NaiveDateTime) -> Option<i64> {
        Some(local.and_utc().timestamp())
    }
}

/// `값 넣기` 커맨드의 대상. 되돌리면 이전 값으로 간다.
#[derive(Default)]
pub struct Log {
    /// 실행 순서대로 `규칙:커맨드(인자)`.
    pub ran: Vec<String>,
    pub values: BTreeMap<String, String>,
    /// 소유자 단위 요청.
    pub requests: BTreeSet<String>,
    pub records: Vec<Record>,
    pub notices: Vec<Notice>,
    pub layers: Vec<Vec<String>>,
    pub saved: BTreeMap<String, Json>,
    pub asked: Vec<Permission>,
    pub priorities: Vec<i32>,
}

pub struct FakeHost {
    pub log: Arc<Mutex<Log>>,
    pub bus: SignalBus,
    pub pro: Mutex<bool>,
    pub off_modules: Mutex<BTreeSet<String>>,
    pub approved: Mutex<BTreeSet<String>>,
    pub fail: Arc<Mutex<BTreeSet<String>>>,
    pub slow: Arc<Mutex<BTreeMap<String, Duration>>>,
    pub engine: Mutex<Option<std::sync::Weak<Engine>>>,
}

fn arg(args: &ArgValues) -> String {
    args.values().next().map(|v| v.to_json().to_string().trim_matches('"').to_string()).unwrap_or_default()
}

fn spec(id: &str) -> Option<CommandSpec> {
    let base = CommandSpec::new(id, "icon.command");
    let s = |n: &str| ArgSpec::new(n, ArgKind::String);
    Some(match id {
        "window.layout.apply" => base.arg(s("name").required()),
        "power.awake.start" => base.undoable().signals(&["power.awake.active"]),
        "power.awake.stop" => base.signals(&["power.awake.active"]),
        "power.charge.set-limit" => {
            base.arg(ArgSpec::new("limit", ArgKind::Percent).required()).risk(Risk::Privileged).undoable()
        }
        "context.profile.activate" => base.arg(s("name").required()).undoable(),
        "launcher.clipboard.pause" | "launcher.clipboard.resume" => base.signals(&["launcher.clipboard.paused"]),
        "input.pointer.set" => base.arg(s("value").required()).undoable(),
        "input.pointer.note" | "command.macro.run" => base.arg(s("value")),
        "monitor.report.make" => base.tier(Tier::Pro),
        "menubar.items.show" => base,
        _ => return None,
    })
}

#[async_trait]
impl Host for FakeHost {
    async fn run(&self, inv: Invocation) -> Result<Option<Undo>, CommandError> {
        let Origin::Rule(rule) = inv.origin.clone() else { panic!("규칙 기원이 아니다") };
        let (id, a) = (inv.command.to_string(), arg(&inv.args));
        let slow = self.slow.lock().get(&id).copied();
        if let Some(d) = slow {
            tokio::time::sleep(d).await;
        }
        if self.fail.lock().contains(&id) {
            return Err(CommandError::failed("test.failed"));
        }
        {
            let mut l = self.log.lock();
            l.ran.push(format!("{rule}:{id}({a})"));
            l.priorities.push(inv.context.rule_priority);
        }
        let log = self.log.clone();
        let undo = match id.as_str() {
            "power.awake.start" | "power.charge.set-limit" => {
                let key = format!("{rule}:{id}={a}");
                log.lock().requests.insert(key.clone());
                self.bus.set("power.awake.active", Json::Bool(true));
                let bus = self.bus.clone();
                Some(Undo::new("u", move || async move {
                    let mut l = log.lock();
                    l.requests.remove(&key);
                    l.ran.push(format!("undo {key}"));
                    bus.set("power.awake.active", Json::Bool(!l.requests.is_empty()));
                    Ok(())
                }))
            }
            "context.profile.activate" => {
                let e = self.engine.lock().as_ref().and_then(|w| w.upgrade()).unwrap();
                let owner = Owner::Rule(rule);
                let act = e.activate_profile(&a, owner, None).ok_or(CommandError::failed("no_profile"))?;
                Some(Undo::new("u", move || async move {
                    e.deactivate(|x| x.seq == act.seq);
                    Ok(())
                }))
            }
            "launcher.clipboard.pause" | "launcher.clipboard.resume" => {
                self.bus.set("launcher.clipboard.paused", Json::Bool(id.ends_with("pause")));
                None
            }
            "power.awake.stop" => {
                self.bus.set("power.awake.active", Json::Bool(false));
                None
            }
            "input.pointer.set" => {
                let old = log.lock().values.insert("pointer".into(), a);
                Some(Undo::new("u", move || async move {
                    let mut l = log.lock();
                    // 엔진 모르게 바뀐 값은 디스패처가 되돌리지 않는다.
                    if l.values.get("pointer").is_some_and(|v| v == "silent") {
                        return Err(CommandError::Ignored);
                    }
                    match old {
                        Some(o) => l.values.insert("pointer".into(), o),
                        None => l.values.remove("pointer"),
                    };
                    Ok(())
                }))
            }
            _ => None,
        };
        self.bus.emit(CoreEvent::CommandRun { command: id, origin: "rule".into(), ok: true });
        Ok(undo)
    }
    fn command(&self, id: &str) -> Option<CommandInfo> {
        let spec = spec(id)?;
        let module = id.split('.').next().unwrap().to_string();
        let error = self.off_modules.lock().contains(&module).then_some(CommandError::ModuleDisabled { module });
        Some(CommandInfo { spec, error })
    }
    fn unapproved(&self, rule: &str, run: &str, args: &ArgValues) -> Vec<String> {
        let risky = spec(run).is_some_and(|s| s.risk != Risk::Safe);
        let ok = self.approved.lock().contains(&format!("{rule}:{run}:{}", arg(args)));
        if risky && !ok { vec![run.to_string()] } else { vec![] }
    }
    fn module_available(&self, module: &str) -> bool {
        !self.off_modules.lock().contains(module)
    }
    fn pro(&self) -> bool {
        *self.pro.lock()
    }
    fn apply_profiles(&self, layers: Vec<Layer>) {
        self.log.lock().layers.push(layers.into_iter().map(|l| l.id).collect());
    }
    fn log(&self, record: Record) {
        self.log.lock().records.push(record);
    }
    fn notify(&self, n: Notice) {
        self.log.lock().notices.push(n);
    }
    fn save(&self, key: &str, value: Json) {
        self.log.lock().saved.insert(key.into(), value);
    }
    fn request_permission(&self, p: Permission, _: &str) {
        self.log.lock().asked.push(p);
    }
    fn changed(&self) {}
}

pub struct Rig {
    pub fake: Fake,
    pub host: Arc<FakeHost>,
    pub bus: SignalBus,
    pub clock: Arc<TestClock>,
    pub engine: Arc<Engine>,
}

pub struct Setup {
    pub rules: String,
    pub profiles: String,
    pub pro: bool,
    pub settings: Settings,
    pub saved: Saved,
    pub safe_mode: bool,
    pub approved: Vec<&'static str>,
    pub prepare: fn(&Fake),
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            rules: String::new(),
            profiles: String::new(),
            pro: false,
            settings: Settings::default(),
            saved: Saved::default(),
            safe_mode: false,
            approved: vec![],
            prepare: |_| {},
        }
    }
}

pub async fn rig(rules: &str) -> Rig {
    start(Setup { rules: rules.into(), ..Default::default() }).await
}

pub async fn start(s: Setup) -> Rig {
    let fake = Fake::new(Profile::Macos);
    fake.set_power(false);
    fake.with(|w| {
        w.battery.percent = Some(90.0);
        w.context.locked = Some(false);
    });
    (s.prepare)(&fake);
    let bus = SignalBus::new();
    let host = Arc::new(FakeHost {
        log: Arc::default(),
        bus: bus.clone(),
        pro: Mutex::new(s.pro),
        off_modules: Mutex::default(),
        approved: Mutex::new(s.approved.iter().map(|x| x.to_string()).collect()),
        fail: Arc::default(),
        slow: Arc::default(),
        engine: Mutex::new(None),
    });
    let clock = Arc::new(TestClock { base: Mutex::new(NOON), start: tokio::time::Instant::now() });
    let engine = Engine::new(
        host.clone(),
        fake.platform(),
        bus.clone(),
        clock.clone(),
        tokio::runtime::Handle::current(),
        &s.saved,
        s.safe_mode,
    );
    *host.engine.lock() = Some(Arc::downgrade(&engine));
    engine.set_settings(s.settings);
    engine.set_profiles(parse_profiles(&toml::from_str(&s.profiles).unwrap()));
    engine.set_rules(parse_rules(&toml::from_str(&s.rules).unwrap(), OsKind::Macos));
    engine.start();
    let r = Rig { fake, host, bus, clock, engine };
    r.ms(5).await;
    r
}

impl Rig {
    pub async fn ms(&self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }
    pub async fn secs(&self, s: u64) {
        self.ms(s * 1000).await;
    }
    pub fn reload(&self, rules: &str) {
        self.engine.set_rules(parse_rules(&toml::from_str(rules).unwrap(), OsKind::Macos));
    }
    pub fn ran(&self) -> Vec<String> {
        self.host.log.lock().ran.clone()
    }
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.host.log.lock().ran)
    }
    pub fn requests(&self) -> Vec<String> {
        self.host.log.lock().requests.iter().cloned().collect()
    }
    pub fn pointer(&self) -> Option<String> {
        self.host.log.lock().values.get("pointer").cloned()
    }
    pub fn records(&self) -> Vec<Record> {
        self.host.log.lock().records.clone()
    }
    pub fn notices(&self) -> Vec<Notice> {
        self.host.log.lock().notices.clone()
    }
    pub fn count(&self, event: EventKind) -> usize {
        self.records().iter().filter(|r| r.event == event).count()
    }
    pub fn reasons(&self, event: EventKind) -> Vec<String> {
        let rs = self.records();
        rs.iter().filter(|r| r.event == event).filter_map(|r| r.reason.as_ref().map(|t| t.key.clone())).collect()
    }
    pub fn state(&self, id: &str) -> RuleState {
        self.engine.status(id).state
    }
    pub fn user_runs(&self, command: &str) {
        self.bus.emit(CoreEvent::UserChanged { command: command.into() });
    }
}

/// `id`, `조건`, 나머지 키, 액션으로 상태 규칙을 적는다.
pub fn state(id: &str, cond: &str, extra: &str, run: &str) -> String {
    format!("[[rule]]\nid = \"{id}\"\nkind = \"state\"\nwhile = \"{cond}\"\n{extra}\ndo = [{run}]\n")
}

pub fn event(id: &str, on: &str, extra: &str, run: &str) -> String {
    format!("[[rule]]\nid = \"{id}\"\nkind = \"event\"\non = \"{on}\"\n{extra}\ndo = [{run}]\n")
}

pub const AWAKE: &str = "{ run = \"power.awake.start\" }";
pub const AC: &str = "env.power.source == 'ac'";
