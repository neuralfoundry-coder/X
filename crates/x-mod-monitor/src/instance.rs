//! 동작 중인 모니터 모듈: 수요 집계, 샘플링, 위젯 발행, 커맨드.

use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;
use x_core::scheduler::TimerId;
use x_core::{
    CmdResult, CommandError, Done, Feedback, Invocation, ModuleContext, ModuleError,
    ModuleInstance, PowerHint, Undo,
};
use x_i18n::LocalizedText;
use x_pal::{Capability, Platform, SensorGroup, SystemEvent};
use x_viewmodel::WidgetStyle;

use crate::config::{Metric, MonitorConfig, Overlay};
use crate::metrics::{Group, Groups, ProcSort, Raw, Sampler, sig2, top_processes};
use crate::widgets::{Rings, status_items, tiles};
use crate::{MODULE_ID, STATE_OVERLAY, not_in_this_version};

/// 볼륨 용량·배터리는 30초 이상 간격 (FR-MON-025). 주기 흔들림을 감안해 조금 일찍 허용한다.
const SLOW_GROUP: Duration = Duration::from_millis(29_500);
/// 프로세스 목록은 2초 이상 간격.
const PROCESS_GROUP: Duration = Duration::from_millis(1_900);
/// 한 번 읽기에서 속도 계산용 두 표본 사이 간격.
const ONE_SHOT_GAP: Duration = Duration::from_millis(500);
/// 이보다 오래된 표본은 한 번 읽기에서 쓰지 않는다.
const FRESH: Duration = Duration::from_secs(10);

pub const BUS_STATUS: &str = "ui.status.monitor";
pub const BUS_TILES: &str = "ui.tiles.monitor";
pub const BUS_DETAIL: &str = "ui.monitor.detail";

fn group_of(m: Metric) -> &'static [Group] {
    match m {
        Metric::Cpu => &[Group::Cpu],
        Metric::Memory => &[Group::Memory],
        Metric::Network => &[Group::Network],
        Metric::Disk => &[Group::DiskIo, Group::DiskSpace],
        Metric::Battery => &[Group::Battery],
        _ => &[],
    }
}

fn sensor_group(m: Metric) -> Option<SensorGroup> {
    match m {
        Metric::Gpu => Some(SensorGroup::Gpu),
        Metric::Temperature | Metric::Power => Some(SensorGroup::Temperature),
        Metric::Fan => Some(SensorGroup::Fan),
        _ => None,
    }
}

struct State {
    base: MonitorConfig,
    overlay: Overlay,
    panel_open: bool,
    paused: bool,
    pause_timer: Option<TimerId>,
    on_battery: bool,
    low_power: bool,
    display_off: bool,
    timer: Option<(TimerId, Duration)>,
    sampler: Sampler,
    rings: Rings,
    last_status: Option<Value>,
    sampling: bool,
}

impl State {
    fn cfg(&self) -> MonitorConfig {
        self.overlay.apply(&self.base)
    }

    /// 수요 집계 (FR-MON-021–023). 수요가 없으면 `None`.
    fn demand(&self) -> (Groups, Option<Duration>) {
        let mut groups = Groups::new();
        if self.paused {
            return (groups, None);
        }
        let cfg = self.cfg();
        // 화면이 꺼지거나 잠기면 표시용 구독을 멈춘다 (FR-MON-024).
        if !self.display_off {
            for m in cfg.enabled_widgets() {
                groups.extend(group_of(m));
            }
        }
        if self.panel_open {
            groups.extend([
                Group::Cpu,
                Group::Memory,
                Group::Network,
                Group::DiskIo,
                Group::DiskSpace,
                Group::Battery,
                Group::Processes,
            ]);
        }
        if groups.is_empty() {
            return (groups, None);
        }
        let period = if self.panel_open {
            // 패널이 열려 있는 동안은 배수 예외 (FR-MON-023).
            cfg.panel_interval
        } else {
            let mut p = cfg.interval;
            if self.on_battery {
                p *= cfg.battery_factor;
            }
            if self.low_power {
                p = p.max(Duration::from_secs(5));
            }
            p
        };
        (groups, Some(period))
    }
}

enum Event {
    System(SystemEvent),
}

struct Inner {
    ctx: ModuleContext,
    s: Mutex<State>,
    me: Weak<Inner>,
}

pub(crate) struct MonitorInstance {
    inner: Arc<Inner>,
}

/// PAL 읽기 (블로킹 풀에서 부른다). 같은 주기에 같은 값을 두 번 읽지 않는다 (FR-MON-020).
fn read(p: &Platform, groups: &Groups) -> Raw {
    let has = |g| groups.contains(&g);
    Raw {
        cpu: has(Group::Cpu).then(|| p.sensors.cpu()),
        memory: has(Group::Memory).then(|| p.sensors.memory()),
        network: has(Group::Network).then(|| p.sensors.network()),
        disk_io: has(Group::DiskIo).then(|| p.sensors.disk_io()),
        volumes: has(Group::DiskSpace).then(|| p.sensors.volumes()),
        battery: has(Group::Battery).then(|| {
            p.battery.capabilities().require()?;
            p.battery.read()
        }),
        processes: has(Group::Processes).then(|| {
            p.processes.capabilities().require()?;
            p.processes.list()
        }),
    }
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
        let on_battery = ctx
            .blocking(|p| {
                p.system_state
                    .on_ac_power()
                    .ok()
                    .flatten()
                    .or_else(|| p.battery.read().ok()?.on_ac)
            })
            .await
            == Some(false);
        let inner = Arc::new_cyclic(|me| Inner {
            ctx,
            me: me.clone(),
            s: Mutex::new(State {
                base,
                overlay,
                panel_open: false,
                paused: false,
                pause_timer: None,
                on_battery,
                low_power: false,
                display_off: false,
                timer: None,
                sampler: Sampler::default(),
                rings: Rings::default(),
                last_status: None,
                sampling: false,
            }),
        });

        // 전원·화면 상태. 알림만 받고 폴링하지 않는다.
        let (tx, mut rx) = mpsc::unbounded_channel::<Event>();
        inner.ctx.platform().system_state.watch(Box::new(move |ev| {
            let _ = tx.send(Event::System(ev));
        }));
        let weak = Arc::downgrade(&inner);
        inner.ctx.tasks.spawn(async move {
            while let Some(ev) = rx.recv().await {
                let Some(me) = weak.upgrade() else { break };
                me.on_event(ev).await;
            }
        });

        inner.publish();
        inner.reschedule().await;
        Ok(Arc::new(MonitorInstance { inner }))
    }
}

impl Inner {
    fn arc(&self) -> Arc<Inner> {
        self.me.upgrade().expect("인스턴스가 살아 있다")
    }

    async fn on_event(&self, ev: Event) {
        let Event::System(ev) = ev;
        {
            let mut s = self.s.lock();
            match ev {
                SystemEvent::PowerSourceChanged { on_ac } => s.on_battery = !on_ac,
                SystemEvent::DisplaysAsleep(v) | SystemEvent::ScreenLocked(v) => s.display_off = v,
                SystemEvent::DidWake => s.sampler.reset_rates(),
                SystemEvent::WillSleep | SystemEvent::LidChanged { .. } => return,
            }
        }
        self.reschedule().await;
    }

    /// 수요가 바뀌면 타이머를 만들거나 없앤다. 수요가 새로 생기면 곧바로 한 번 읽는다.
    /// 새로 읽었으면 `true`.
    async fn reschedule(&self) -> bool {
        let started = {
            let mut s = self.s.lock();
            let (_, period) = s.demand();
            match (period, s.timer) {
                (None, None) => false,
                (None, Some((id, _))) => {
                    self.ctx.env.scheduler.cancel(id);
                    s.timer = None;
                    false
                }
                (Some(p), Some((_, cur))) if p == cur => false,
                (Some(p), old) => {
                    if let Some((id, _)) = old {
                        self.ctx.env.scheduler.cancel(id);
                    }
                    let weak = self.me.clone();
                    let tasks = self.ctx.tasks.clone();
                    let id = self.ctx.env.scheduler.every(
                        p,
                        Some(self.ctx.account.clone()),
                        Arc::new(move || {
                            if let Some(me) = weak.upgrade() {
                                tasks.spawn(async move { me.sample().await });
                            }
                        }),
                    );
                    s.timer = Some((id, p));
                    old.is_none()
                }
            }
        };
        if started {
            self.sample().await;
        }
        started
    }

    async fn sample(&self) {
        let (groups, exclude) = {
            let mut s = self.s.lock();
            if s.sampling {
                return;
            }
            let (mut groups, period) = s.demand();
            if period.is_none() {
                return;
            }
            let now = Instant::now();
            let due = |g: Group, gap: Duration| {
                s.sampler
                    .last(g)
                    .is_none_or(|t| now.duration_since(t) >= gap)
            };
            if !due(Group::DiskSpace, SLOW_GROUP) {
                groups.remove(&Group::DiskSpace);
            }
            if !due(Group::Battery, SLOW_GROUP) {
                groups.remove(&Group::Battery);
            }
            if !due(Group::Processes, PROCESS_GROUP) {
                groups.remove(&Group::Processes);
            }
            s.sampling = true;
            (groups, s.cfg().exclude_interfaces)
        };
        let g2 = groups.clone();
        let raw = self.ctx.blocking(move |p| read(p, &g2)).await;
        {
            let mut s = self.s.lock();
            s.sampling = false;
            s.sampler.ingest(raw, Instant::now(), &exclude);
            let st = &mut *s;
            st.rings.record(&st.sampler);
        }
        self.publish_signals(&groups);
        self.publish();
    }

    /// 지표 신호 (specs/05 §9). 바뀐 경우에만 버스가 알린다. 티어 판단은 컨텍스트 엔진이 한다.
    fn publish_signals(&self, groups: &Groups) {
        let bus = &self.ctx.env.bus;
        let s = self.s.lock();
        let sm = &s.sampler;
        let int = |v: Option<f64>| v.map(|v| json!(v.round() as i64)).unwrap_or(Value::Null);
        if groups.contains(&Group::Cpu) {
            bus.set(
                "monitor.cpu.percent",
                int(sm.cpu.as_ref().map(|c| c.total.percent)),
            );
        }
        if groups.contains(&Group::Memory) {
            bus.set(
                "monitor.memory.percent",
                int(sm.memory.as_ref().and_then(|m| m.used_percent)),
            );
            let p = sm
                .memory
                .as_ref()
                .and_then(|m| m.pressure)
                .map(|p| json!(p))
                .unwrap_or(Value::Null);
            bus.set("monitor.memory.pressure", p);
        }
        if groups.contains(&Group::DiskSpace) {
            bus.set(
                "monitor.disk.free-percent",
                int(sm.system_volume().and_then(|v| v.free_percent)),
            );
        }
        if groups.contains(&Group::Network) {
            let (d, u) = sm
                .network
                .as_ref()
                .map(|n| (n.down, n.up))
                .unwrap_or((None, None));
            let q = |v: Option<f64>| v.map(|v| json!(sig2(v))).unwrap_or(Value::Null);
            bus.set("monitor.network.down-rate", q(d));
            bus.set("monitor.network.up-rate", q(u));
        }
    }

    fn unavailable(&self) -> Vec<(Metric, LocalizedText)> {
        let sensors = &self.ctx.platform().sensors;
        [Metric::Gpu, Metric::Temperature, Metric::Fan]
            .into_iter()
            .map(|m| {
                let reason = match sensors.capabilities(sensor_group(m).expect("센서 지표")) {
                    Capability::Blocked { reason, .. } | Capability::Unsupported { reason } => {
                        reason
                    }
                    Capability::Available(()) => LocalizedText::new("monitor.not_in_this_version"),
                };
                (m, reason)
            })
            .collect()
    }

    /// 위젯은 표시 값이 바뀔 때만 다시 보낸다 (FR-MON-032).
    fn publish(&self) {
        let loc = &self.ctx.env.localizer;
        let unavailable = self.unavailable();
        let (status, tiles) = {
            let mut s = self.s.lock();
            let cfg = s.cfg();
            let items = status_items(&cfg, &s.sampler, &s.rings, loc);
            let v = serde_json::to_value(items).unwrap_or(Value::Null);
            let status = if s.last_status.as_ref() != Some(&v) {
                s.last_status = Some(v.clone());
                Some(v)
            } else {
                None
            };
            let tiles = s.panel_open.then(|| {
                serde_json::to_value(tiles(&cfg, &s.sampler, loc, &unavailable))
                    .unwrap_or(Value::Null)
            });
            (status, tiles)
        };
        if let Some(v) = status {
            self.ctx.env.bus.set(BUS_STATUS, v);
        }
        if let Some(v) = tiles {
            self.ctx.env.bus.set(BUS_TILES, v);
        }
    }

    fn persist_overlay(&self) {
        let v = serde_json::to_value(&self.s.lock().overlay).unwrap_or(Value::Null);
        self.ctx.env.state.set(MODULE_ID, STATE_OVERLAY, v);
    }

    async fn change_overlay(&self, f: impl FnOnce(&mut Overlay), feedback: Feedback) -> CmdResult {
        let prev = {
            let mut s = self.s.lock();
            let prev = s.overlay.clone();
            f(&mut s.overlay);
            s.last_status = None;
            prev
        };
        self.persist_overlay();
        self.publish();
        self.reschedule().await;
        let me = self.arc();
        Ok(Done::ok().feedback(feedback).undo(Undo::new(
            "monitor.undo.settings",
            move || async move {
                {
                    let mut s = me.s.lock();
                    s.overlay = prev;
                    s.last_status = None;
                }
                me.persist_overlay();
                me.publish();
                me.reschedule().await;
                Ok(())
            },
        )))
    }

    fn metric_arg(&self, inv: &Invocation) -> Result<Metric, CommandError> {
        let raw = inv
            .str_arg("metric")
            .ok_or_else(|| CommandError::invalid("metric", "error.arg.missing"))?;
        Metric::parse(raw).ok_or_else(|| CommandError::invalid("metric", "error.arg.type"))
    }

    /// 값을 읽지 않는 지표는 능력 값의 이유를 그대로 돌려준다 (§7.3).
    fn require_core(&self, m: Metric) -> Result<(), CommandError> {
        if m.is_core() {
            return Ok(());
        }
        let cap = self
            .ctx
            .platform()
            .sensors
            .capabilities(sensor_group(m).expect("센서 지표"));
        Err(match cap {
            Capability::Available(()) => not_in_this_version(),
            other => {
                let reason = match &other {
                    Capability::Blocked { reason, .. } | Capability::Unsupported { reason } => {
                        reason.clone()
                    }
                    Capability::Available(()) => unreachable!(),
                };
                CommandError::Unavailable {
                    reason,
                    capability: other,
                }
            }
        })
    }

    /// 한 번 읽기 (`monitor.snapshot.get`). 구독을 만들지 않는다. 속도 값은 최근 표본이 없으면
    /// 짧은 간격으로 두 번 읽어 계산한다.
    async fn one_shot(&self, groups: Groups) -> Sampler {
        let exclude = self.s.lock().cfg().exclude_interfaces;
        let mut local = Sampler::default();
        let rated: Groups = groups
            .iter()
            .copied()
            .filter(|g| {
                matches!(
                    g,
                    Group::Cpu | Group::Network | Group::DiskIo | Group::Processes
                )
            })
            .collect();
        if !rated.is_empty() {
            let r = rated.clone();
            let raw = self.ctx.blocking(move |p| read(p, &r)).await;
            local.ingest(raw, Instant::now(), &exclude);
            tokio::time::sleep(ONE_SHOT_GAP).await;
        }
        let g = groups.clone();
        let raw = self.ctx.blocking(move |p| read(p, &g)).await;
        local.ingest(raw, Instant::now(), &exclude);
        local
    }

    /// 최근 공유 표본이 모든 그룹에 있으면 그것을, 아니면 한 번 읽기.
    async fn current(&self, groups: Groups) -> Sampler {
        let fresh = {
            let s = self.s.lock();
            let now = Instant::now();
            groups.iter().all(|g| {
                s.sampler
                    .last(*g)
                    .is_some_and(|t| now.duration_since(t) < FRESH)
            })
        };
        if fresh {
            let s = self.s.lock();
            return s.sampler.values();
        }
        self.one_shot(groups).await
    }

    async fn processes(&self, sort: ProcSort) -> Vec<crate::metrics::ProcInfo> {
        let (n, by_app) = {
            let c = self.s.lock().cfg();
            (c.top_processes, c.group_by_app)
        };
        let s = self.current([Group::Processes].into_iter().collect()).await;
        top_processes(s.processes.as_deref().unwrap_or_default(), sort, n, by_app)
    }

    async fn terminate(&self, inv: &Invocation, force: bool) -> CmdResult {
        let target = inv
            .str_arg("process")
            .ok_or_else(|| CommandError::invalid("process", "error.arg.missing"))?;
        let list = self.ctx.blocking(|p| p.processes.list()).await?;
        let found: Vec<_> = match target.parse::<i32>() {
            Ok(pid) => list.iter().filter(|p| p.pid == pid).collect(),
            Err(_) => list
                .iter()
                .filter(|p| {
                    p.name.eq_ignore_ascii_case(target) || p.app_id.as_deref() == Some(target)
                })
                .collect(),
        };
        let proc_ = match found.as_slice() {
            [] => return Err(CommandError::failed("monitor.process.not_found")),
            [one] => (*one).clone(),
            _ => {
                return Err(CommandError::invalid(
                    "process",
                    "monitor.process.ambiguous",
                ));
            }
        };
        // X 자신과 OS 필수 프로세스는 뺀다 (FR-MON-073).
        // TODO(FR-MON-073): 다른 사용자의 프로세스 판별은 ProcessSample에 소유자가 생기면 넣는다.
        if proc_.pid <= 1 || proc_.pid == std::process::id() as i32 {
            return Err(CommandError::Denied {
                reason: LocalizedText::new("monitor.process.protected"),
            });
        }
        // 실행 직전에 다시 확인해 PID 재사용이면 중단한다 (FR-MON-072).
        let pid = proc_.pid;
        let name = proc_.name.clone();
        let again = self.ctx.blocking(|p| p.processes.list()).await?;
        if !again.iter().any(|p| p.pid == pid && p.name == name) {
            return Err(CommandError::failed("monitor.process.not_found"));
        }
        self.ctx
            .blocking(move |p| p.processes.terminate(pid, force))
            .await?;
        let key = if force {
            "monitor.feedback.force_quit"
        } else {
            "monitor.feedback.quit"
        };
        Ok(Done::ok()
            .feedback(Feedback::success(
                "icon.monitor.process",
                LocalizedText::new(key).arg("name", &name),
            ))
            .result(json!({ "pid": pid, "name": name, "force": force })))
    }

    async fn handle(&self, inv: Invocation) -> CmdResult {
        match inv.command.as_str() {
            "monitor.panel.toggle" => {
                let open = {
                    let mut s = self.s.lock();
                    s.panel_open = !s.panel_open;
                    s.panel_open
                };
                // 패널이 닫히면 곧바로 패널용 구독을 해지한다 (FR-MON-044).
                let sampled = self.reschedule().await;
                if open && !sampled {
                    // 패널은 곧바로 그린다. 타이머가 이미 있었으면 주기만 바뀌었다.
                    self.sample().await;
                }
                self.publish();
                Ok(Done::ok().result(json!({ "open": open })))
            }
            "monitor.detail.show" => {
                let m = self.metric_arg(&inv)?;
                self.require_core(m)?;
                let s = self.current(group_of(m).iter().copied().collect()).await;
                let mut detail = metric_json(m, &s);
                if matches!(m, Metric::Cpu | Metric::Memory) {
                    let sort = if m == Metric::Cpu {
                        ProcSort::Cpu
                    } else {
                        ProcSort::Memory
                    };
                    detail["top"] = json!(
                        self.processes(sort)
                            .await
                            .into_iter()
                            .take(5)
                            .collect::<Vec<_>>()
                    );
                }
                let v = json!({ "metric": m, "detail": detail });
                self.ctx.env.bus.set(BUS_DETAIL, v.clone());
                Ok(Done::ok().result(v))
            }
            "monitor.widget.toggle" => {
                let m = self.metric_arg(&inv)?;
                self.require_core(m)?;
                let now = !self.s.lock().cfg().widget(m).enabled;
                let key = if now {
                    "monitor.feedback.widget_on"
                } else {
                    "monitor.feedback.widget_off"
                };
                let text = LocalizedText::new(key).arg(
                    "metric",
                    self.ctx
                        .env
                        .localizer
                        .text(&format!("monitor.metric.{}", m.id())),
                );
                self.change_overlay(
                    move |o| {
                        o.enabled.insert(m, now);
                    },
                    Feedback::success("icon.monitor", text),
                )
                .await
            }
            "monitor.widget.set-style" => {
                let m = self.metric_arg(&inv)?;
                self.require_core(m)?;
                let style = match inv.str_arg("style") {
                    Some("text") => WidgetStyle::Text,
                    Some("bar") => WidgetStyle::Bar,
                    Some("sparkline") => WidgetStyle::Sparkline,
                    _ => return Err(CommandError::invalid("style", "error.arg.type")),
                };
                self.change_overlay(
                    move |o| {
                        o.style.insert(m, style);
                    },
                    Feedback::success("icon.monitor", "monitor.feedback.style_set"),
                )
                .await
            }
            "monitor.sampling.set-interval" => {
                let secs = inv
                    .i64_arg("interval")
                    .ok_or_else(|| CommandError::invalid("interval", "error.arg.missing"))?;
                if !(1..=3600).contains(&secs) {
                    return Err(CommandError::invalid("interval", "error.arg.range"));
                }
                self.change_overlay(
                    move |o| o.interval_s = Some(secs as u64),
                    Feedback::success("icon.monitor", "monitor.feedback.interval_set"),
                )
                .await
            }
            "monitor.sampling.pause" => {
                let duration = inv.i64_arg("duration").filter(|d| *d > 0);
                let paused = {
                    let mut s = self.s.lock();
                    if let Some(id) = s.pause_timer.take() {
                        self.ctx.env.scheduler.cancel(id);
                    }
                    s.paused = !s.paused;
                    if s.paused
                        && let Some(d) = duration
                    {
                        let weak = self.me.clone();
                        let tasks = self.ctx.tasks.clone();
                        s.pause_timer = Some(self.ctx.env.scheduler.after(
                            Duration::from_secs(d as u64),
                            Some(self.ctx.account.clone()),
                            Arc::new(move || {
                                if let Some(me) = weak.upgrade() {
                                    tasks.spawn(async move {
                                        {
                                            let mut s = me.s.lock();
                                            s.paused = false;
                                            s.pause_timer = None;
                                        }
                                        me.reschedule().await;
                                    });
                                }
                            }),
                        ));
                    }
                    s.paused
                };
                self.reschedule().await;
                let key = if paused {
                    "monitor.feedback.paused"
                } else {
                    "monitor.feedback.resumed"
                };
                Ok(Done::ok()
                    .feedback(Feedback::info("icon.monitor", key))
                    .result(json!({ "paused": paused })))
            }
            "monitor.snapshot.get" => {
                let metrics: Vec<Metric> =
                    match inv.args.get("metrics") {
                        Some(x_core::ArgValue::List(items)) => {
                            let mut v = Vec::new();
                            for i in items {
                                let m = i.as_str().and_then(Metric::parse).ok_or_else(|| {
                                    CommandError::invalid("metrics", "error.arg.type")
                                })?;
                                v.push(m);
                            }
                            v
                        }
                        Some(x_core::ArgValue::Str(s)) => {
                            vec![Metric::parse(s).ok_or_else(|| {
                                CommandError::invalid("metrics", "error.arg.type")
                            })?]
                        }
                        _ => Metric::ALL.to_vec(),
                    };
                let groups: Groups = metrics
                    .iter()
                    .flat_map(|m| group_of(*m).iter().copied())
                    .collect();
                let s = if groups.is_empty() {
                    Sampler::default()
                } else {
                    self.one_shot(groups).await
                };
                let mut out = serde_json::Map::new();
                for m in metrics {
                    let v = if m.is_core() {
                        metric_json(m, &s)
                    } else {
                        let cap = self
                            .ctx
                            .platform()
                            .sensors
                            .capabilities(sensor_group(m).expect("센서 지표"));
                        json!({ "available": false, "capability": cap })
                    };
                    out.insert(m.id().to_string(), v);
                }
                Ok(Done::ok().result(Value::Object(out)))
            }
            "monitor.process.show" => {
                let sort = match inv.str_arg("sort") {
                    Some("memory") => ProcSort::Memory,
                    _ => ProcSort::Cpu,
                };
                let top = self.processes(sort).await;
                Ok(Done::ok().result(json!({ "processes": top })))
            }
            "monitor.process.quit" => self.terminate(&inv, false).await,
            "monitor.process.force-quit" => self.terminate(&inv, true).await,
            c if crate::LATER.contains(&c) => Err(not_in_this_version()),
            other => Err(CommandError::UnknownCommand(other.to_string())),
        }
    }

    fn status_json(&self) -> Value {
        let s = self.s.lock();
        let (groups, period) = s.demand();
        let mut metrics = serde_json::Map::new();
        for m in Metric::CORE {
            metrics.insert(m.id().into(), metric_json(m, &s.sampler));
        }
        json!({
            "panel_open": s.panel_open,
            "paused": s.paused,
            "on_battery": s.on_battery,
            "interval_ms": period.map(|p| p.as_millis() as u64),
            "groups": groups,
            "metrics": metrics,
            "processes": s.sampler.processes.as_ref().map(|p| {
                let c = s.cfg();
                top_processes(p, ProcSort::Cpu, c.top_processes, c.group_by_app)
            }),
        })
    }
}

/// 지표 하나의 JSON (상세 패널, 한 번 읽기). 값 없음은 `null` (FR-MON-018).
pub fn metric_json(m: Metric, s: &Sampler) -> Value {
    match m {
        Metric::Cpu => match &s.cpu {
            Some(c) => json!({
                "percent": c.total.percent, "user": c.total.user, "system": c.total.system,
                "idle": c.total.idle, "cores": c.cores,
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
        _ => json!({ "available": false }),
    }
}

#[async_trait]
impl ModuleInstance for MonitorInstance {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        self.inner.handle(inv).await
    }

    async fn on_config_changed(&self, config: &toml::Value) -> Result<(), ModuleError> {
        let cfg = MonitorConfig::parse(config).map_err(ModuleError::Other)?;
        {
            let mut s = self.inner.s.lock();
            s.base = cfg;
            s.last_status = None;
        }
        self.inner.publish();
        self.inner.reschedule().await;
        Ok(())
    }

    async fn on_power_hint(&self, hint: PowerHint) {
        {
            let mut s = self.inner.s.lock();
            match hint {
                PowerHint::LowPower => s.low_power = true,
                PowerHint::Normal => {
                    s.low_power = false;
                    s.display_off = false;
                }
                PowerHint::DisplaysAsleep => s.display_off = true,
            }
        }
        self.inner.reschedule().await;
    }

    async fn stop(&self) {
        let mut s = self.inner.s.lock();
        if let Some((id, _)) = s.timer.take() {
            self.inner.ctx.env.scheduler.cancel(id);
        }
        if let Some(id) = s.pause_timer.take() {
            self.inner.ctx.env.scheduler.cancel(id);
        }
        drop(s);
        self.inner.ctx.env.bus.set(BUS_STATUS, json!([]));
    }

    fn status(&self) -> Value {
        self.inner.status_json()
    }
}
