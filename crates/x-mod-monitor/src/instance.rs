//! 동작 중인 모니터 모듈: 수요 집계, 표본 처리, 위젯·신호·기록·알림 발행.
//! 커맨드와 화면 의도는 `actions.rs`에 있다.

use std::collections::BTreeSet;
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;
use x_core::bus::CoreEvent;
use x_core::metrics::{Point, Sample};
use x_core::module::{SIGNAL_ARGS_WANTED, SIGNAL_PRO};
use x_core::sampler::{Batch, Demand, Group, Groups, SharedSampler, SubscriptionId};
use x_core::scheduler::TimerId;
use x_core::{CmdResult, Invocation, ModuleContext, ModuleError, ModuleInstance, PowerHint};
use x_i18n::LocalizedText;
use x_pal::{Capability, Notification, OsKind, Platform, SensorGroup, SystemEvent};
use x_viewmodel::sheet::{ACTIONS_KIND, ActionsVm, RUNNER_KIND, RunnerVm, SHEET_KIND, SheetVm};
use x_viewmodel::{CycleVm, HudKind, HudVm};

use crate::alerts::{self, AlertDef, Alerts, Change};
use crate::config::{Layout, Metric, MonitorConfig, Overlay};
use crate::history::{History, Range, merge, retention};
use crate::metrics::{Hub, ProcInfo, ProcSort, sig2, top_processes};
use crate::receipt::{Snapshots, rows};
use crate::runner::{Conditions, Steps, view as runner_view};
use crate::sheets::{self, Confirm, Ctx, Open};
use crate::widgets::{Access, AccessMap, Rings, Text, menus, percent, status_items, tiles, visible};
use crate::{MODULE_ID, STATE_OVERLAY};

/// 한 번 읽기에서 속도 계산용 두 표본 사이 간격.
const ONE_SHOT_GAP: Duration = Duration::from_millis(500);
/// 이보다 오래된 표본은 한 번 읽기에서 쓰지 않는다.
const FRESH: Duration = Duration::from_secs(10);
/// 볼륨 용량과 배터리 (FR-MON-025).
const SLOW: Duration = Duration::from_secs(30);
/// 24시간·30일 그래프를 저장소에서 다시 읽는 간격.
const CHART_TTL: Duration = Duration::from_secs(60);

pub const BUS_STATUS: &str = "ui.status.monitor";
pub const BUS_TILES: &str = "ui.tiles.monitor";
/// X 아이콘이 차례로 보일 지표의 이름들 (FR-MNB-007). 코어가 정하고 모니터가 값을 낸다.
pub const CYCLE_WANTED: &str = "ui.cycle.wanted";
pub const BUS_CYCLE: &str = "ui.cycle.monitor";
pub const SIGNAL_ALERTS: &str = "monitor.alert.active";
/// 팔레트의 프로세스 인자 후보 (FR-MON-074).
pub const ARGS_PROCESS: &str = "ui.args.monitor.process";
/// 후보로 낼 프로세스 수.
const CANDIDATES: usize = 200;
const SIGNAL_PANEL: &str = "ui.panel.visible";
/// 메뉴바에서 접힌 상태 항목 ID 목록 (메뉴바 모듈이 올린다).
const SIGNAL_COLLAPSED: &str = "menubar.own.collapsed";
/// X 아이콘 자리에 기본 아이콘이 보이는가. 없으면 보인다고 본다.
const SIGNAL_ICON: &str = "ui.icon.idle";
/// 규칙이 구독한 신호 ID 목록 (컨텍스트 엔진이 올린다).
const SIGNAL_WANTED: &str = "context.signals.wanted";

pub(crate) fn groups_of(m: Metric) -> &'static [Group] {
    match m {
        Metric::Cpu => &[Group::Cpu],
        Metric::Memory => &[Group::Memory],
        Metric::Network => &[Group::Network],
        Metric::Disk => &[Group::DiskIo, Group::DiskSpace],
        Metric::Battery => &[Group::Battery],
        Metric::Gpu => &[Group::Gpu],
        Metric::Temperature | Metric::Fan => &[Group::Thermal],
        // 배터리 방전 전력은 배터리 표본에 있다.
        Metric::Power => &[Group::Thermal, Group::Battery],
    }
}

/// 신호 하나를 내는 데 필요한 그룹.
fn signal_group(id: &str) -> Option<Group> {
    Some(match id {
        "monitor.cpu.percent" => Group::Cpu,
        "monitor.memory.percent" | "monitor.memory.pressure" => Group::Memory,
        "monitor.disk.free-percent" => Group::DiskSpace,
        "monitor.network.down-rate" | "monitor.network.up-rate" => Group::Network,
        "monitor.gpu.percent" => Group::Gpu,
        "monitor.temp.cpu" | "monitor.temp.gpu" | "monitor.fan.rpm" | "monitor.power.watts" => Group::Thermal,
        _ => return None,
    })
}

/// 그래프 선: 이름과 점들.
type Lines = Vec<(String, Vec<Point>)>;

pub(crate) struct State {
    pub base: MonitorConfig,
    pub overlay: Overlay,
    pub panel_open: bool,
    pub paused: bool,
    pub pause_timer: Option<TimerId>,
    pub alert_timer: Option<TimerId>,
    pub on_battery: bool,
    low_power: bool,
    displays_asleep: bool,
    locked: bool,
    pro: bool,
    /// X 위젯을 모두 접었다 (FR-MNB-003).
    collapsed: bool,
    icon_shown: bool,
    wanted: Groups,
    cycle: Vec<Metric>,
    /// 팔레트가 프로세스 인자를 받는 중이다.
    picking: bool,
    pub access: AccessMap,
    pub hub: Hub,
    rings: Rings,
    last_status: Option<Value>,
    pub history: History,
    pub alerts: Alerts,
    steps: Steps,
    last_runner: Option<RunnerVm>,
    snapshots: Snapshots,
    /// 열려 있는 시트와 확인을 기다리는 일.
    pub open: Option<Open>,
    pub confirm: Option<Confirm>,
    /// 열려 있는 파일 찾기 창. 닫으면 목록도 버린다.
    pub files: Option<crate::browse::Browse>,
    chart: Option<(Instant, Metric, Range, Lines)>,
    last_menus: Vec<ActionsVm>,
    /// 시트를 그리는 순서. 늦게 끝난 옛 그림이 새 그림을 덮지 않게 한다.
    drawn: u64,
    shown: u64,
}

impl State {
    pub fn cfg(&self) -> MonitorConfig {
        self.overlay.apply(&self.base)
    }

    pub fn alerts_paused(&self, now: i64) -> bool {
        self.overlay.alerts_paused_until.is_some_and(|t| t > now)
    }

    /// 더는 판정하지 않는 알림의 상태를 버린다: 끄기, 지우기, 이름 변경, Pro 종료, 일시 중지 (FR-MON-064, §11).
    /// 발동 중이던 것의 이름을 돌려준다. 신호에 남으면 규칙이 끝난 조건을 계속 붙잡는다.
    fn drop_alerts(&mut self, now: i64) -> Vec<String> {
        let judged = self.pro && !self.paused && !self.alerts_paused(now);
        let defs = if judged { self.cfg().alerts } else { Vec::new() };
        self.alerts.keep(&defs)
    }

    fn has(&self, m: Metric) -> bool {
        matches!(self.access.get(&m), None | Some(Access::Ok))
    }

    /// 수요 집계 (FR-MON-021–025). 비어 있으면 샘플링이 없다.
    fn demand(&self, now: i64) -> Demand {
        let mut d = Demand::new();
        if self.paused {
            return d;
        }
        let cfg = self.cfg();
        let mut want = |g: Group, p: Duration| {
            let p = if matches!(g, Group::DiskSpace | Group::Battery) { p.max(SLOW) } else { p };
            d.entry(g).and_modify(|x| *x = p.min(*x)).or_insert(p);
        };
        // 배터리 배수와 저전력 하한은 여기서 한 번만 적용한다. 패널은 예외다 (FR-MON-023).
        let relaxed = |p: Duration| {
            let p = if self.on_battery { p * cfg.battery_factor } else { p };
            if self.low_power { p.max(Duration::from_secs(5)) } else { p }
        };
        let dark = self.displays_asleep || self.locked;
        if !dark {
            for m in visible(&cfg, &self.access) {
                // 접힌 위젯은 구독하지 않는다 (FR-MON-037).
                if self.collapsed || !self.has(m) {
                    continue;
                }
                groups_of(m).iter().for_each(|g| want(*g, relaxed(cfg.interval)));
            }
            if cfg.runner.enabled && self.icon_shown {
                groups_of(cfg.runner.source).iter().for_each(|g| want(*g, relaxed(Duration::from_secs(2))));
            }
            // 메뉴바에 도는 값은 눈으로 훑는 것이라 천천히 잰다.
            for m in self.cycle.iter().filter(|m| self.has(**m) && self.icon_shown) {
                groups_of(*m).iter().for_each(|g| want(*g, relaxed(Duration::from_secs(5))));
            }
            if self.panel_open {
                for m in cfg.tiles.order.iter().filter(|m| !cfg.tiles.hidden.contains(m) && self.has(**m)) {
                    groups_of(*m).iter().for_each(|g| want(*g, cfg.panel_interval));
                }
                want(Group::Processes, cfg.panel_interval);
            }
            if self.picking {
                want(Group::Processes, cfg.panel_interval);
            }
            match &self.open {
                Some(Open::Detail { metric, .. }) => {
                    groups_of(*metric).iter().for_each(|g| want(*g, cfg.panel_interval));
                    if matches!(metric, Metric::Cpu | Metric::Memory) {
                        want(Group::Processes, cfg.panel_interval);
                    }
                }
                Some(Open::Processes { .. }) => want(Group::Processes, cfg.panel_interval),
                // 영수증을 보는 비용이 수치를 흐리지 않게 한다 (FR-MON-093).
                Some(Open::Receipt { .. }) => want(Group::Processes, Duration::from_secs(5)),
                Some(Open::Alerts { .. }) | None => {}
            }
        }
        let background = |p: Duration| if dark { relaxed(p).max(SLOW) } else { relaxed(p) };
        if self.pro {
            if !self.alerts_paused(now) {
                for a in cfg.alerts.iter().filter(|a| a.enabled) {
                    want(alerts::group(&a.metric), background(Duration::from_secs(5)));
                }
            }
            for m in &cfg.always_record {
                groups_of(*m).iter().for_each(|g| want(*g, background(Duration::from_secs(10))));
            }
        }
        for g in &self.wanted {
            want(*g, background(Duration::from_secs(5)));
        }
        d
    }
}

enum Event {
    System(SystemEvent),
    Signal(String, Value),
}

pub(crate) struct Inner {
    pub ctx: ModuleContext,
    pub s: Mutex<State>,
    sampler: SharedSampler,
    sub: Mutex<Option<SubscriptionId>>,
    /// 벽시계 기준점. 시험에서는 멈춘 시계를 따라간다.
    base: (i64, Instant),
    me: Weak<Inner>,
}

pub(crate) struct MonitorInstance {
    inner: Arc<Inner>,
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// 지표마다 얻을 수 있는지, 없으면 왜인지.
fn read_access(p: &Platform) -> AccessMap {
    let of = |g| match p.sensors.capabilities(g) {
        Capability::Available(()) => Access::Ok,
        Capability::Blocked { reason, .. } | Capability::Unsupported { reason } => {
            if reason.key == "pal.sensors.no_hardware" { Access::Absent } else { Access::Blocked(reason) }
        }
    };
    let battery = p.battery.capabilities().is_available() && p.battery.read().is_ok_and(|b| b.present);
    let mut m: AccessMap = [
        (Metric::Gpu, of(SensorGroup::Gpu)),
        (Metric::Temperature, of(SensorGroup::Temperature)),
        (Metric::Fan, of(SensorGroup::Fan)),
        (Metric::Power, of(SensorGroup::Power)),
    ]
    .into();
    m.insert(Metric::Battery, if battery { Access::Ok } else { Access::Absent });
    m
}

impl MonitorInstance {
    pub(crate) async fn start(ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        let base = match MonitorConfig::parse(&ctx.config) {
            Ok(c) => c,
            Err(field) => {
                tracing::warn!(%field, "모니터 설정 오류. 기본값으로 시작");
                MonitorConfig::default()
            }
        };
        let overlay: Overlay = ctx
            .env
            .state
            .get(MODULE_ID, STATE_OVERLAY)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let (ac, low_power, access) = ctx
            .blocking(|p| {
                let ac = p.system_state.on_ac_power().ok().flatten().or_else(|| p.battery.read().ok()?.on_ac);
                (ac, p.system_state.low_power_mode().ok().flatten().unwrap_or(false), read_access(p))
            })
            .await;
        let sampler = ctx.env.sampler();
        let bus = ctx.env.bus.clone();
        let pro = ctx.env.pro();
        let inner = Arc::new_cyclic(|me: &Weak<Inner>| Inner {
            s: Mutex::new(State {
                base,
                overlay,
                panel_open: bus.get(SIGNAL_PANEL) == Some(json!(true)),
                paused: false,
                pause_timer: None,
                alert_timer: None,
                on_battery: ac == Some(false),
                low_power,
                displays_asleep: false,
                locked: false,
                pro,
                collapsed: bus.get(SIGNAL_COLLAPSED) == Some(json!(true)),
                icon_shown: bus.get(SIGNAL_ICON) != Some(json!(false)),
                picking: bus.get(SIGNAL_ARGS_WANTED).is_some_and(picking),
                wanted: bus.get(SIGNAL_WANTED).map(wanted).unwrap_or_default(),
                cycle: bus.get(CYCLE_WANTED).map(cycle).unwrap_or_default(),
                access,
                hub: Hub::default(),
                rings: Rings::default(),
                last_status: None,
                history: History::default(),
                alerts: Alerts::default(),
                steps: Steps::default(),
                last_runner: None,
                snapshots: Snapshots::default(),
                open: None,
                confirm: None,
                files: None,
                chart: None,
                last_menus: Vec::new(),
                drawn: 0,
                shown: 0,
            }),
            sampler,
            sub: Mutex::new(None),
            base: (unix_now(), Instant::now()),
            me: me.clone(),
            ctx,
        });
        let weak = Arc::downgrade(&inner);
        let id = inner.sampler.subscribe(
            inner.ctx.tasks.clone(),
            inner.ctx.account.clone(),
            Arc::new(move |b| {
                if let Some(me) = weak.upgrade() {
                    me.ingest(&b);
                }
            }),
        );
        *inner.sub.lock() = Some(id);

        // 전원·화면 상태와 버스 신호. 알림만 받고 폴링하지 않는다.
        let (tx, mut rx) = mpsc::unbounded_channel::<Event>();
        let sys = tx.clone();
        inner.ctx.platform().system_state.watch(Box::new(move |ev| {
            let _ = sys.send(Event::System(ev));
        }));
        let mut bus_rx = bus.subscribe();
        inner.ctx.tasks.spawn(async move {
            loop {
                match bus_rx.recv().await {
                    Ok(CoreEvent::Signal { id, value })
                        if [
                            SIGNAL_PANEL,
                            SIGNAL_COLLAPSED,
                            SIGNAL_ICON,
                            SIGNAL_WANTED,
                            SIGNAL_PRO,
                            SIGNAL_ARGS_WANTED,
                            CYCLE_WANTED,
                        ]
                        .contains(&id.as_str()) =>
                    {
                        if tx.send(Event::Signal(id, value)).is_err() {
                            break;
                        }
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        let weak = Arc::downgrade(&inner);
        inner.ctx.tasks.spawn(async move {
            while let Some(ev) = rx.recv().await {
                let Some(me) = weak.upgrade() else { break };
                me.on_event(ev).await;
            }
        });

        inner.arm_alert_timer();
        inner.reschedule().await;
        inner.publish();
        inner.update_runner(false);
        Ok(Arc::new(MonitorInstance { inner }))
    }
}

fn strings(v: Value) -> BTreeSet<String> {
    serde_json::from_value(v).unwrap_or_default()
}

fn picking(v: Value) -> bool {
    v.as_str().is_some_and(|v| ARGS_PROCESS.strip_prefix("ui.args.") == Some(v))
}

fn cycle(v: Value) -> Vec<Metric> {
    let ids: Vec<String> = serde_json::from_value(v).unwrap_or_default();
    ids.iter().filter_map(|i| Metric::ALL.into_iter().find(|m| m.id() == i)).collect()
}

fn wanted(v: Value) -> Groups {
    strings(v).iter().filter_map(|s| signal_group(s)).collect()
}

impl Inner {
    pub fn arc(&self) -> Arc<Inner> {
        self.me.upgrade().expect("인스턴스가 살아 있다")
    }

    /// 유닉스 초. 잠든 시간은 벽시계가, 시험의 멈춘 시계는 단조 시계가 채운다.
    pub fn now(&self) -> i64 {
        unix_now().max(self.base.0 + self.base.1.elapsed().as_secs() as i64)
    }

    /// 패널용 구독을 켜거나 끈다 (FR-MON-022, 044).
    pub async fn set_panel(&self, open: bool) {
        if std::mem::replace(&mut self.s.lock().panel_open, open) == open {
            return;
        }
        if open {
            // 센서 상태는 패널을 열 때 다시 확인한다.
            let access = self.ctx.blocking(read_access).await;
            self.s.lock().access = access;
        } else {
            // 패널 안에 펼친 시트도 함께 닫힌다.
            let was = {
                let mut s = self.s.lock();
                s.confirm = None;
                s.drawn += 1;
                s.shown = s.drawn;
                s.open.take().is_some()
            };
            if was {
                self.show(SheetVm::hidden(sheets::SHEET));
            }
        }
        self.reschedule().await;
        self.publish();
    }

    async fn on_event(&self, ev: Event) {
        match ev {
            Event::Signal(id, v) => {
                if id == SIGNAL_PANEL {
                    return self.set_panel(v == json!(true)).await;
                }
                let mut s = self.s.lock();
                match id.as_str() {
                    SIGNAL_COLLAPSED => s.collapsed = v == json!(true),
                    SIGNAL_ICON => s.icon_shown = v != json!(false),
                    SIGNAL_WANTED => s.wanted = wanted(v),
                    CYCLE_WANTED => s.cycle = cycle(v),
                    SIGNAL_ARGS_WANTED => {
                        let was = std::mem::replace(&mut s.picking, picking(v));
                        if was && !s.picking {
                            self.ctx.env.bus.set(ARGS_PROCESS, json!([]));
                        }
                    }
                    _ => s.pro = v == json!(true),
                }
            }
            Event::System(ev) => {
                match ev {
                    SystemEvent::PowerSourceChanged { .. } => self.sampler.refresh(Group::Battery).await,
                    SystemEvent::WillSleep => return self.flush(true).await,
                    SystemEvent::LidChanged { .. } => return,
                    _ => {}
                }
                let mut s = self.s.lock();
                match ev {
                    SystemEvent::PowerSourceChanged { on_ac } => s.on_battery = !on_ac,
                    SystemEvent::DisplaysAsleep(v) => s.displays_asleep = v,
                    SystemEvent::ScreenLocked(v) => s.locked = v,
                    SystemEvent::LowPowerMode(v) => s.low_power = v,
                    SystemEvent::DidWake => {
                        s.hub.reset_rates();
                        s.alerts.restart();
                    }
                    _ => {}
                }
            }
        }
        self.update_runner(false);
        self.reschedule().await;
    }

    /// 수요를 공유 샘플러에 알린다. 새로 필요해진 그룹은 곧바로 읽어 반영한다.
    pub async fn reschedule(&self) {
        let (demand, dropped) = {
            let mut s = self.s.lock();
            let now = self.now();
            s.pro = self.ctx.env.pro();
            (s.demand(now), s.drop_alerts(now))
        };
        if !dropped.is_empty() {
            self.publish_alerts();
            self.withdraw(dropped);
        }
        let idle = demand.is_empty();
        let Some(id) = *self.sub.lock() else { return };
        if let Some(b) = self.sampler.set_demand(id, demand).await {
            self.ingest(&b);
        }
        if idle {
            // 더 올 표본이 없으니 남은 기록을 내린다.
            self.flush(true).await;
        }
    }

    /// 표본 한 묶음을 모든 소비자에게 흘린다.
    fn ingest(&self, b: &Batch) {
        let ts = self.now();
        let groups = read_groups(b);
        let (fired, dropped, redraw) = {
            let mut s = self.s.lock();
            let cfg = s.cfg();
            let s = &mut *s;
            s.hub.ingest(b, &cfg.exclude_interfaces);
            s.rings.record(&s.hub);
            // 이미 읽은 값만 받아 적는다 (FR-MON-054).
            s.history.record(ts, s.hub.series(b), cfg.history);
            let dropped = s.drop_alerts(ts);
            let fired = if s.pro && !s.alerts_paused(ts) {
                s.alerts.evaluate(&cfg.alerts, &s.hub, |g| groups.contains(&g), b.at)
            } else {
                Vec::new()
            };
            let acc = &self.ctx.env.accounting;
            s.snapshots.note(Instant::now(), || acc.snapshot());
            let redraw = match &s.open {
                Some(Open::Detail { metric, .. }) => groups_of(*metric).iter().any(|g| groups.contains(g)),
                Some(Open::Processes { .. } | Open::Receipt { .. }) => groups.contains(&Group::Processes),
                _ => false,
            };
            (fired, dropped, redraw)
        };
        self.publish_signals(&groups);
        self.publish_candidates(&groups);
        self.publish();
        if !fired.is_empty() || !dropped.is_empty() {
            self.publish_alerts();
            self.withdraw(dropped);
            for (def, change, v) in fired {
                let me = self.arc();
                self.ctx.tasks.spawn(async move { me.on_alert(def, change, v).await });
            }
        }
        self.update_runner(true);
        if redraw {
            self.redraw();
        }
        let due = self.s.lock().history.take(ts, false);
        if let Some(batch) = due {
            let me = self.arc();
            self.ctx.tasks.spawn(async move { me.write(batch, ts).await });
        }
    }

    pub async fn flush(&self, force: bool) {
        let ts = self.now();
        let batch = self.s.lock().history.take(ts, force);
        if let Some(b) = batch {
            self.write(b, ts).await;
        }
    }

    /// 한 트랜잭션으로 쓴다 (FR-MON-056). 실패하면 기록만 멈추고 나머지는 계속한다.
    async fn write(&self, batch: Vec<Sample>, ts: i64) {
        let keep = {
            let s = self.s.lock();
            retention(s.cfg().retention_s, s.pro)
        };
        let db = self.ctx.env.state.clone();
        let r = self
            .ctx
            .blocking(move |_| {
                let Some(m) = db.metrics() else { return Ok(()) };
                // 손상이면 기록 테이블만 새로 만들고 한 번 더 쓴다.
                m.write(&batch, ts, keep).or_else(|_| m.rebuild().and_then(|_| m.write(&batch, ts, keep)))
            })
            .await;
        if let Err(e) = r {
            tracing::warn!(error = %e, "지표 기록 실패. 기록을 멈춤");
            self.s.lock().history.failed = true;
            self.ctx.env.state.log_activity(
                "monitor.history.show",
                "internal",
                "error",
                Some("monitor.history.failed"),
            );
            self.hud(HudKind::Warning, "icon.warning", self.ctx.env.localizer.text("monitor.history.failed"));
        }
    }

    pub fn hud(&self, kind: HudKind, icon: &str, text: String) {
        self.ctx.env.shell.hud(HudVm {
            kind,
            icon: icon.into(),
            text,
            action: None,
            secondary: None,
            duration_ms: 4000,
            progress: None,
        });
    }

    /// 지표 신호 (specs/05 §9). 양자화한 값이 바뀔 때만 버스가 알린다. 티어 판단은 컨텍스트 엔진이 한다.
    fn publish_signals(&self, groups: &Groups) {
        use crate::sensors::SensorClass;
        let bus = &self.ctx.env.bus;
        let mut out: Vec<(&str, Value)> = Vec::new();
        {
            let s = self.s.lock();
            let h = &s.hub;
            let int = |v: Option<f64>| v.map(|v| json!(v.round() as i64)).unwrap_or(Value::Null);
            let q = |v: Option<f64>| v.map(|v| json!(sig2(v))).unwrap_or(Value::Null);
            if groups.contains(&Group::Cpu) {
                out.push(("monitor.cpu.percent", int(percent(Metric::Cpu, h))));
            }
            if groups.contains(&Group::Memory) {
                out.push(("monitor.memory.percent", int(percent(Metric::Memory, h))));
                let p = h.memory.as_ref().and_then(|m| m.pressure).map(|p| json!(p)).unwrap_or(Value::Null);
                out.push(("monitor.memory.pressure", p));
            }
            if groups.contains(&Group::DiskSpace) {
                out.push(("monitor.disk.free-percent", int(h.system_volume().and_then(|v| v.free_percent))));
            }
            if groups.contains(&Group::Network) {
                let (d, u) = h.network.as_ref().map(|n| (n.down, n.up)).unwrap_or((None, None));
                out.push(("monitor.network.down-rate", q(d)));
                out.push(("monitor.network.up-rate", q(u)));
            }
            if groups.contains(&Group::Gpu) {
                out.push(("monitor.gpu.percent", int(percent(Metric::Gpu, h))));
            }
            if groups.contains(&Group::Thermal) {
                out.push(("monitor.temp.cpu", int(h.temperature(SensorClass::Cpu))));
                out.push(("monitor.temp.gpu", int(h.temperature(SensorClass::Gpu))));
                out.push(("monitor.fan.rpm", int(h.fan().map(|v| (v / 100.0).round() * 100.0))));
                out.push(("monitor.power.watts", int(h.power().first().map(|(_, w)| *w))));
            }
        }
        for (k, v) in out {
            bus.set(k, v);
        }
    }

    /// 종료할 프로세스 후보. 팔레트가 묻는 동안에만 낸다 (FR-MON-074).
    /// 값은 PID와 시작 시각이라 고르는 사이 PID가 재사용돼도 다른 프로세스를 끝내지 않는다.
    fn publish_candidates(&self, groups: &Groups) {
        let (list, cfg) = {
            let s = self.s.lock();
            if !s.picking || !groups.contains(&Group::Processes) {
                return;
            }
            let all = s.hub.processes.as_deref().unwrap_or_default();
            let cfg = s.cfg();
            (top_processes(all, ProcSort::Cpu, usize::MAX, cfg.group_by_app), cfg)
        };
        let text = Text { loc: &self.ctx.env.localizer, cfg: &cfg };
        let list: Vec<Value> = list
            .iter()
            .filter(|p| p.killable)
            .take(CANDIDATES)
            .map(|p| {
                let cpu = p.cpu_percent.map(|v| format!("{v:.1}% · ")).unwrap_or_default();
                json!({
                    "value": format!("{}@{}", p.pid, p.started_us),
                    "label": p.name,
                    "detail": format!("{cpu}{}", p.resident_bytes.map(|b| text.size(b)).unwrap_or_default()),
                })
            })
            .collect();
        self.ctx.env.bus.set(ARGS_PROCESS, json!(list));
    }

    /// 판정을 그만둔 알림의 OS 알림을 내린다.
    fn withdraw(&self, names: Vec<String>) {
        for name in names {
            self.ctx.env.state.log_activity("monitor.alert.edit", "internal", "cleared", Some(&name));
            let me = self.arc();
            self.ctx.tasks.spawn(async move {
                let id = format!("monitor.alert.{name}");
                let _ = me.ctx.blocking(move |p| p.notifications.remove(&id)).await;
            });
        }
    }

    pub fn publish_alerts(&self) {
        let v = json!(self.s.lock().alerts.active());
        self.ctx.env.bus.set(SIGNAL_ALERTS, v);
    }

    /// 위젯은 표시 값이 바뀔 때만 다시 보낸다 (FR-MON-032).
    pub fn publish(&self) {
        let loc = &self.ctx.env.localizer;
        let (status, tiles, changed, cycle) = {
            let mut s = self.s.lock();
            let cfg = s.cfg();
            let all = menus(&cfg, loc, &s.access);
            let changed: Vec<ActionsVm> = all.iter().filter(|m| !s.last_menus.contains(m)).cloned().collect();
            s.last_menus = all;
            let items = status_items(&cfg, &s.hub, &s.rings, loc, &s.access);
            let v = serde_json::to_value(items).unwrap_or(Value::Null);
            let status = (s.last_status.as_ref() != Some(&v)).then(|| {
                s.last_status = Some(v.clone());
                v
            });
            let tiles = s
                .panel_open
                .then(|| serde_json::to_value(tiles(&cfg, &s.hub, &s.rings, loc, &s.access)).unwrap_or(Value::Null));
            let cycle: Vec<CycleVm> = s
                .cycle
                .iter()
                .filter(|m| s.has(**m))
                .filter_map(|m| crate::widgets::cycle(&cfg, &s.hub, loc, *m))
                .collect();
            (status, tiles, changed, serde_json::to_value(cycle).unwrap_or(Value::Null))
        };
        if self.ctx.env.bus.get(BUS_CYCLE).as_ref() != Some(&cycle) {
            self.ctx.env.bus.set(BUS_CYCLE, cycle);
        }
        for m in changed {
            self.ctx.env.shell.view(ACTIONS_KIND, serde_json::to_value(m).unwrap_or(Value::Null));
        }
        if let Some(v) = status {
            self.ctx.env.bus.set(BUS_STATUS, v);
        }
        if let Some(v) = tiles {
            self.ctx.env.bus.set(BUS_TILES, v);
        }
    }

    // ───────────────────────────── 알림 ─────────────────────────────

    async fn on_alert(&self, def: AlertDef, change: Change, v: Option<f64>) {
        let status = if change == Change::Fired { "fired" } else { "cleared" };
        self.ctx.env.state.log_activity("monitor.alert.edit", "internal", status, Some(&def.name));
        let id = format!("monitor.alert.{}", def.name);
        if change == Change::Cleared {
            let _ = self.ctx.blocking(move |p| p.notifications.remove(&id)).await;
            return;
        }
        // 발동 시점의 상위 프로세스 셋 (FR-MON-062).
        let sort = match def.metric.split('.').next() {
            Some("cpu") => Some(ProcSort::Cpu),
            Some("memory") => Some(ProcSort::Memory),
            _ => None,
        };
        let top = match sort {
            Some(s) => self.processes(s, 3).await,
            None => Vec::new(),
        };
        let n = self.with_ctx(|c| {
            let mut line = format!(
                "{} {}",
                c.alert_metric(&def.metric),
                v.map(|v| c.alert_value(&def.metric, v)).unwrap_or_default()
            );
            if def.for_s > 0 {
                line = format!("{line} · {}", c.duration(def.for_s));
            }
            // 값을 모르는 프로세스는 싣지 않는다.
            let list = top.iter().filter_map(|p| match sort {
                Some(ProcSort::Memory) => {
                    Some(format!("{} {}", p.name, crate::metrics::human_bytes(p.resident_bytes? as f64, false)))
                }
                _ => Some(format!("{} {}%", p.name, p.cpu_percent?.round() as i64)),
            });
            let list = list.collect::<Vec<_>>().join(", ");
            Notification {
                id,
                title: c.alert_name(&def.name),
                body: if list.is_empty() { line } else { format!("{line}\n{list}") },
                command: "monitor.detail.show".into(),
                args_json: json!({ "metric": alerts::metric_of(&def.metric) }).to_string(),
            }
        });
        let post = n.clone();
        if self.ctx.blocking(move |p| p.notifications.post(&post)).await.is_err() {
            // 알림을 보낼 수 없으면 화면에라도 알린다.
            self.hud(HudKind::Warning, "icon.monitor.alert", format!("{} — {}", n.title, n.body.replace('\n', " · ")));
        }
    }

    /// 멈춘 알림이 스스로 풀릴 때를 맞춘다 (FR-MON-065).
    pub fn arm_alert_timer(&self) {
        let mut s = self.s.lock();
        if let Some(id) = s.alert_timer.take() {
            self.ctx.env.scheduler.cancel(id);
        }
        let now = self.now();
        let Some(until) = s.overlay.alerts_paused_until.filter(|t| *t > now && *t != i64::MAX) else { return };
        let weak = self.me.clone();
        let tasks = self.ctx.tasks.clone();
        s.alert_timer = Some(self.ctx.env.scheduler.after(
            Duration::from_secs((until - now) as u64),
            Some(self.ctx.account.clone()),
            Arc::new(move || {
                if let Some(me) = weak.upgrade() {
                    tasks.spawn(async move {
                        {
                            let mut s = me.s.lock();
                            s.overlay.alerts_paused_until = None;
                            s.alert_timer = None;
                        }
                        me.persist_overlay();
                        me.reschedule().await;
                        me.redraw();
                    });
                }
            }),
        ));
    }

    // ───────────────────────────── 애니메이션 아이콘 ─────────────────────────────

    /// 그릴 내용이 바뀔 때만 셸에 보낸다. 프레임은 셸의 합성기가 돌린다 (FR-MON-080–085).
    pub fn update_runner(&self, sampled: bool) {
        let enabled = self.s.lock().cfg().runner.enabled;
        let reduce_motion = enabled && self.ctx.platform().system_state.reduce_motion().ok().flatten().unwrap_or(false);
        let vm = {
            let mut s = self.s.lock();
            let cfg = s.cfg().runner;
            let vm = if cfg.enabled {
                let load = percent(cfg.source, &s.hub);
                if let Some(l) = load.filter(|_| sampled) {
                    s.steps.update(l);
                }
                let c = Conditions {
                    hidden: s.displays_asleep || s.locked || !s.icon_shown,
                    saving: s.on_battery || s.low_power,
                    reduce_motion,
                };
                runner_view(cfg.character, s.steps.step, load, cfg.max_fps, self.os(), c)
            } else if s.last_runner.as_ref().is_some_and(|r| r.active) {
                off()
            } else {
                return;
            };
            if s.last_runner.as_ref() == Some(&vm) {
                return;
            }
            s.last_runner = Some(vm.clone());
            vm
        };
        self.ctx.env.shell.view(RUNNER_KIND, serde_json::to_value(vm).unwrap_or(Value::Null));
    }

    fn os(&self) -> OsKind {
        self.ctx.platform().os
    }

    // ───────────────────────────── 시트 ─────────────────────────────

    pub fn with_ctx<T>(&self, f: impl FnOnce(&Ctx) -> T) -> T {
        let s = self.s.lock();
        f(&Ctx { loc: &self.ctx.env.localizer, cfg: &s.cfg(), hub: &s.hub, pro: s.pro, confirm: s.confirm.as_ref() })
    }

    pub async fn open_sheet(&self, open: Open) {
        {
            let mut s = self.s.lock();
            s.open = Some(open);
            s.confirm = None;
        }
        self.reschedule().await;
        self.draw().await;
    }

    pub async fn close_sheet(&self) {
        {
            let mut s = self.s.lock();
            s.open = None;
            s.confirm = None;
            s.chart = None;
            s.drawn += 1;
            s.shown = s.drawn;
        }
        self.show(SheetVm::hidden(sheets::SHEET));
        self.reschedule().await;
    }

    pub fn show(&self, vm: SheetVm) {
        self.ctx.env.shell.view(SHEET_KIND, serde_json::to_value(vm).unwrap_or(Value::Null));
    }

    pub fn redraw(&self) {
        if self.s.lock().open.is_none() {
            return;
        }
        let me = self.arc();
        self.ctx.tasks.spawn(async move { me.draw().await });
    }

    /// 지금 열려 있는 시트를 그려 보낸다.
    pub async fn draw(&self) {
        let (open, turn) = {
            let mut s = self.s.lock();
            let Some(o) = s.open.clone() else { return };
            s.drawn += 1;
            (o, s.drawn)
        };
        let to = self.now();
        let mut vm = match &open {
            Open::Detail { metric, range } => {
                let data = self.chart_data(*metric, *range, to).await;
                self.with_ctx(|c| c.detail(*metric, *range, &data, to))
            }
            Open::Processes { sort, query } => self.with_ctx(|c| c.processes(*sort, query)),
            Open::Alerts { editing } => {
                let (paused, active, states) = {
                    let s = self.s.lock();
                    (s.alerts_paused(to), s.alerts.active(), s.alerts.states.clone())
                };
                self.with_ctx(|c| {
                    c.alerts(editing.as_deref(), paused, &active, |n| states.get(n).is_some_and(|s| s.undecidable))
                })
            }
            Open::Receipt { hour } => self.receipt(*hour),
        };
        let mut s = self.s.lock();
        // 그리는 동안 닫혔거나 더 새 그림이 나갔다.
        if s.shown > turn || s.open.is_none() {
            return;
        }
        vm.anchor = anchor(&s, &open);
        s.shown = turn;
        drop(s);
        self.show(vm);
    }

    fn receipt(&self, hour: bool) -> SheetVm {
        let now = self.ctx.env.accounting.snapshot();
        let at = Instant::now();
        let rows = {
            let s = self.s.lock();
            match s.snapshots.hour_ago(at).filter(|_| hour) {
                Some((base, elapsed)) => rows(&now, Some(base), Some(elapsed)),
                None => {
                    // 세션 = 에이전트 프로세스가 뜬 뒤.
                    let me = std::process::id() as i32;
                    let started = s.hub.processes.iter().flatten().find(|p| p.pid == me).map(|p| p.started_us);
                    let up = started.filter(|t| *t > 0).map(|t| self.now() - (t / 1_000_000) as i64);
                    rows(&now, None, up.map(|s| Duration::from_secs(s.max(0) as u64)))
                }
            }
        };
        let tracked = x_core::accounting::memory_tracking();
        self.with_ctx(|c| c.receipt(hour, &rows, tracked, &["command", "settings", "core"]))
    }

    /// 그래프 자료: 링 버퍼 + 저장소. 긴 범위는 1분에 한 번만 다시 읽는다.
    async fn chart_data(&self, m: Metric, range: Range, to: i64) -> Vec<(String, Vec<Point>)> {
        let from = to - range.seconds();
        let names = {
            let s = self.s.lock();
            if let Some((at, cm, cr, data)) = &s.chart
                && (*cm, *cr) == (m, range)
                && range.pro()
                && at.elapsed() < CHART_TTL
            {
                return data.clone();
            }
            sheets::chart_series(m, s.history.names())
        };
        let data = self.load(names, range, from, to).await;
        if range.pro() {
            self.s.lock().chart = Some((Instant::now(), m, range, data.clone()));
        }
        data
    }

    pub async fn load(&self, names: Vec<String>, range: Range, from: i64, to: i64) -> Vec<(String, Vec<Point>)> {
        let db = self.ctx.env.state.clone();
        let layer = range.layer();
        let stored = self
            .ctx
            .blocking(move |_| {
                let q = |n: &String| db.metrics().and_then(|m| m.query(n, layer, from, to).ok()).unwrap_or_default();
                names.into_iter().map(|n| (q(&n), n)).collect::<Vec<_>>()
            })
            .await;
        let s = self.s.lock();
        stored
            .into_iter()
            .map(|(p, n)| {
                let mem = s.history.points(&n, from);
                (n, merge(p, mem))
            })
            .collect()
    }

    // ───────────────────────────── 한 번 읽기 ─────────────────────────────

    /// 한 번 읽기 (`monitor.snapshot.get`). 구독을 만들지 않는다. 속도 값은 짧은 간격으로 두 번 읽어 계산한다.
    pub async fn one_shot(&self, groups: Groups) -> Hub {
        let exclude = self.s.lock().cfg().exclude_interfaces;
        let mut local = Hub::default();
        let rated: Groups = groups
            .iter()
            .copied()
            .filter(|g| matches!(g, Group::Cpu | Group::Network | Group::DiskIo | Group::Processes))
            .collect();
        if !rated.is_empty() {
            local.ingest(&*self.sampler.read_once(rated).await, &exclude);
            tokio::time::sleep(ONE_SHOT_GAP).await;
        }
        local.ingest(&*self.sampler.read_once(groups).await, &exclude);
        local
    }

    /// 최근 공유 표본이 모든 그룹에 있으면 그것을, 아니면 한 번 읽기.
    pub async fn current(&self, groups: Groups) -> Hub {
        {
            let s = self.s.lock();
            let now = Instant::now();
            // 속도 값은 표본이 둘 있어야 나온다.
            let rated = |g: &Group| match g {
                Group::Cpu => s.hub.cpu.is_some(),
                Group::Processes => s.hub.processes.iter().flatten().any(|p| p.cpu_percent.is_some()),
                _ => true,
            };
            let fresh = |g: &Group| s.hub.last(*g).is_some_and(|t| now.duration_since(t) < FRESH) && rated(g);
            if groups.iter().all(fresh) {
                return s.hub.values();
            }
        }
        self.one_shot(groups).await
    }

    pub async fn processes(&self, sort: ProcSort, n: usize) -> Vec<ProcInfo> {
        let by_app = self.s.lock().cfg().group_by_app;
        let h = self.current(Groups::from([Group::Processes])).await;
        top_processes(h.processes.as_deref().unwrap_or_default(), sort, n, by_app)
    }

    pub fn persist_overlay(&self) {
        let v = serde_json::to_value(&self.s.lock().overlay).unwrap_or(Value::Null);
        self.ctx.env.state.set(MODULE_ID, STATE_OVERLAY, v);
    }

    /// 설정이나 오버레이가 바뀐 뒤 화면과 구독을 다시 맞춘다.
    pub async fn refresh_all(&self) {
        self.s.lock().last_status = None;
        self.publish();
        self.reschedule().await;
        self.update_runner(false);
        self.redraw();
        self.redraw_files();
    }

    fn status_json(&self) -> Value {
        let s = self.s.lock();
        let demand = s.demand(self.now());
        let cfg = s.cfg();
        let mut metrics = serde_json::Map::new();
        for m in Metric::ALL {
            metrics.insert(m.id().into(), metric_json(m, &s.hub));
        }
        json!({
            "panel_open": s.panel_open,
            "paused": s.paused,
            "on_battery": s.on_battery,
            "interval_ms": demand.values().min().map(|p| p.as_millis() as u64),
            "groups": demand.keys().collect::<Vec<_>>(),
            "alerts": s.alerts.active(),
            "metrics": metrics,
            "processes": s.hub.processes.as_ref().map(|p| {
                top_processes(p, ProcSort::Cpu, cfg.top_processes, cfg.group_by_app)
            }),
        })
    }
}

fn off() -> RunnerVm {
    RunnerVm { active: false, character: String::new(), fps: 0.0, still: false, load: 0.0 }
}

/// 시트를 붙일 곳: 열린 패널 안, 그 지표의 위젯 아래, 아니면 독립 창.
fn anchor(s: &State, open: &Open) -> String {
    if s.panel_open {
        return "panel".into();
    }
    let Open::Detail { metric, .. } = open else { return String::new() };
    let cfg = s.cfg();
    if s.collapsed || !visible(&cfg, &s.access).contains(metric) {
        return String::new();
    }
    match cfg.layout {
        Layout::Combined => "monitor.combined".to_string(),
        Layout::Separate => format!("monitor.{}", metric.id()),
    }
}

fn read_groups(b: &Batch) -> Groups {
    [
        (Group::Cpu, b.cpu.is_some()),
        (Group::Memory, b.memory.is_some()),
        (Group::Network, b.network.is_some()),
        (Group::DiskIo, b.disk_io.is_some()),
        (Group::DiskSpace, b.volumes.is_some()),
        (Group::Battery, b.battery.is_some()),
        (Group::Gpu, b.gpu.is_some()),
        (Group::Thermal, b.thermal.is_some()),
        (Group::Processes, b.processes.is_some()),
    ]
    .into_iter()
    .filter_map(|(g, on)| on.then_some(g))
    .collect()
}

/// 지표 하나의 JSON (한 번 읽기, 상태). 값 없음은 `null` (FR-MON-018).
pub fn metric_json(m: Metric, s: &Hub) -> Value {
    use x_pal::SensorKind;
    match m {
        Metric::Cpu => match &s.cpu {
            Some(c) => json!({
                "percent": c.total.percent, "user": c.total.user, "system": c.total.system,
                "idle": c.total.idle, "cores": c.cores,
                "performance": c.performance, "efficiency": c.efficiency,
            }),
            None => json!({ "percent": null }),
        },
        Metric::Memory => match &s.memory {
            Some(r) => json!(r),
            None => json!({ "used_percent": null }),
        },
        Metric::Disk => json!({
            "read": s.disk.as_ref().and_then(|d| d.read),
            "write": s.disk.as_ref().and_then(|d| d.write),
            "volumes": s.volumes,
        }),
        Metric::Network => match &s.network {
            Some(n) => json!(n),
            None => json!({ "down": null, "up": null }),
        },
        Metric::Battery => json!({ "present": s.battery.is_some(), "state": s.battery }),
        Metric::Gpu => match &s.gpu {
            Some(g) => json!(g),
            None => json!({ "percent": null }),
        },
        Metric::Temperature | Metric::Fan => {
            let kind = if m == Metric::Fan { SensorKind::Fan } else { SensorKind::Temperature };
            let list = s
                .readings(kind)
                .map(|r| json!({ "id": r.id, "class": crate::sensors::classify(&r.id).id(), "value": r.value }));
            json!({ "sensors": s.sensors.is_some().then(|| list.collect::<Vec<_>>()) })
        }
        Metric::Power => {
            let list = s.power().into_iter().map(|(id, w)| json!({ "id": id, "watts": w }));
            json!({ "sources": list.collect::<Vec<_>>() })
        }
    }
}

/// 능력 값의 이유를 그대로 돌려준다 (§7.3).
pub(crate) fn unavailable(p: &Platform, m: Metric) -> Option<Capability> {
    let g = match m {
        Metric::Gpu => SensorGroup::Gpu,
        Metric::Temperature => SensorGroup::Temperature,
        Metric::Fan => SensorGroup::Fan,
        Metric::Power => SensorGroup::Power,
        Metric::Battery if !p.battery.read().is_ok_and(|b| b.present) => {
            return Some(Capability::Unsupported { reason: LocalizedText::new("pal.sensors.no_hardware") });
        }
        _ => return None,
    };
    Some(p.sensors.capabilities(g)).filter(|c| !c.is_available())
}

#[async_trait]
impl ModuleInstance for MonitorInstance {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        self.inner.handle(inv).await
    }

    async fn pin(&self, inv: &mut Invocation) {
        if matches!(inv.command.as_str(), "monitor.process.quit" | "monitor.process.force-quit") {
            self.inner.pin_process(inv).await;
        }
    }

    async fn on_config_changed(&self, config: &toml::Value) -> Result<(), ModuleError> {
        let cfg = MonitorConfig::parse(config).map_err(ModuleError::Other)?;
        // 호환 표가 바뀌면 코어가 이 경로로 다시 알린다.
        let access = self.inner.ctx.blocking(read_access).await;
        {
            let mut s = self.inner.s.lock();
            // 설정에서 주기를 고치면 커맨드로 정한 주기보다 그것이 먼저다.
            if cfg.interval != s.base.interval {
                s.overlay.interval_s = None;
            }
            s.base = cfg;
            s.access = access;
        }
        self.inner.persist_overlay();
        self.inner.refresh_all().await;
        Ok(())
    }

    async fn on_power_hint(&self, hint: PowerHint) {
        {
            let mut s = self.inner.s.lock();
            match hint {
                PowerHint::LowPower => s.low_power = true,
                PowerHint::Normal => {
                    s.low_power = false;
                    s.displays_asleep = false;
                }
                PowerHint::DisplaysAsleep => s.displays_asleep = true,
            }
        }
        self.inner.update_runner(false);
        self.inner.reschedule().await;
    }

    async fn stop(&self) {
        let me = &self.inner;
        if let Some(id) = me.sub.lock().take() {
            me.sampler.unsubscribe(id);
        }
        {
            let mut s = me.s.lock();
            for id in [s.pause_timer.take(), s.alert_timer.take()].into_iter().flatten() {
                me.ctx.env.scheduler.cancel(id);
            }
            s.alerts = Alerts::default();
        }
        me.flush(true).await;
        me.close_sheet().await;
        me.close_files();
        if me.s.lock().last_runner.as_ref().is_some_and(|r| r.active) {
            me.ctx.env.shell.view(RUNNER_KIND, serde_json::to_value(off()).unwrap_or(Value::Null));
        }
        let bus = &me.ctx.env.bus;
        bus.set(BUS_STATUS, json!([]));
        bus.set(BUS_TILES, json!([]));
        bus.set(BUS_CYCLE, json!([]));
        bus.set(ARGS_PROCESS, json!([]));
        // 꺼진 모듈의 신호는 값이 없다 (specs/05 §9).
        for id in crate::SIGNALS {
            if bus.get(id).is_some() {
                bus.set(id, Value::Null);
            }
        }
    }

    fn status(&self) -> Value {
        self.inner.status_json()
    }
}
