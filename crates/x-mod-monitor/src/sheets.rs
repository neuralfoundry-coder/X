//! 상세 패널, 프로세스 목록, 알림 설정, 영수증의 뷰 모델 (specs/05 §7.2). 모두 공용 시트로 그린다.

use std::time::Duration;

use x_core::Localizer;
use x_core::metrics::Point;
use x_pal::{BatteryCondition, MemoryPressure, SensorKind};
use x_viewmodel::sheet::{ChartVm, SheetButtonVm, SheetRowVm, SheetSearchVm, SheetSectionVm, SheetTabVm, SheetVm};
use x_viewmodel::{ControlVm, Level};

use crate::alerts::{self, AlertDef, When};
use crate::config::{Metric, MonitorConfig};
use crate::history::{Range, lines};
use crate::metrics::{Hub, OWN_PROCESSES, ProcInfo, ProcSort, top_processes};
use crate::receipt;
use crate::sensors::{SensorClass, classify, label};
use crate::widgets::{Text, level, percent};

pub const SHEET: &str = "monitor";
pub const INTENT: &str = "monitor.view.intent";
/// 프로세스 목록에 보이는 최대 줄 수.
const MAX_ROWS: usize = 100;

/// 확인을 기다리는 일.
#[derive(Clone, Debug, PartialEq)]
pub enum Confirm {
    Kill { pid: i32, started_us: u64, name: String, app: Option<String>, force: bool },
    ClearHistory,
    DisableModule(String),
}

/// 열려 있는 시트.
#[derive(Clone, Debug, PartialEq)]
pub enum Open {
    Detail { metric: Metric, range: Range },
    Processes { sort: ProcSort, query: String },
    Alerts { editing: Option<String> },
    Receipt { hour: bool },
}

pub struct Ctx<'a> {
    pub loc: &'a Localizer,
    pub cfg: &'a MonitorConfig,
    pub hub: &'a Hub,
    pub pro: bool,
    pub confirm: Option<&'a Confirm>,
}

/// 기록 계열이 이 지표의 것인가.
pub fn belongs(m: Metric, series: &str) -> bool {
    series.strip_prefix(m.id()).is_some_and(|r| r.starts_with('.'))
}

/// 상세 그래프에 그릴 계열.
pub fn chart_series<'a>(m: Metric, names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let fixed: &[&str] = match m {
        Metric::Cpu => &["cpu.total"],
        Metric::Memory => &["memory.used"],
        Metric::Disk => &["disk.read", "disk.write"],
        Metric::Network => &["network.total.down", "network.total.up"],
        Metric::Gpu => &["gpu.total"],
        Metric::Battery => &["battery.percent"],
        _ => {
            let mut v: Vec<String> = names.filter(|n| belongs(m, n)).map(String::from).collect();
            v.sort();
            v.dedup();
            v.truncate(4);
            return v;
        }
    };
    fixed.iter().map(|s| s.to_string()).collect()
}

impl Ctx<'_> {
    fn t(&self) -> Text<'_> {
        Text { loc: self.loc, cfg: self.cfg }
    }

    fn tr(&self, key: &str) -> String {
        self.loc.text(key)
    }

    fn row(&self, id: &str, key: &str, value: String) -> SheetRowVm {
        SheetRowVm::new(id, self.tr(key), value.trim())
    }

    fn series_label(&self, name: &str) -> String {
        if let Some(n) = name.strip_prefix("fan.") {
            return self.t().tra("monitor.series.fan_n", &[("n", n)]);
        }
        let key = format!("monitor.series.{}", name.replace('.', "_"));
        if self.loc.catalog.has(self.loc.lang(), &key) { self.tr(&key) } else { name.to_string() }
    }

    fn scale(&self, m: Metric, v: f64) -> String {
        let t = self.t();
        match m {
            Metric::Disk | Metric::Network => t.rate(Some(v)),
            Metric::Temperature => t.temp(Some(v)),
            Metric::Fan => t.rpm(Some(v)),
            Metric::Power => t.watts(Some(v)),
            _ => t.pct(Some(v)),
        }
        .trim()
        .to_string()
    }

    pub fn chart(&self, m: Metric, range: Range, data: &[(String, Vec<Point>)], to: i64) -> Option<ChartVm> {
        if data.iter().all(|(_, p)| p.is_empty()) {
            return None;
        }
        let labelled: Vec<_> = data.iter().map(|(n, p)| (self.series_label(n), p.clone())).collect();
        let fixed = matches!(m, Metric::Cpu | Metric::Memory | Metric::Gpu | Metric::Battery).then_some(100.0);
        let (series, top) = lines(&labelled, range, to, fixed);
        // 보조 기술용 요약: 구간 최댓값.
        let summary: Vec<String> = labelled
            .iter()
            .filter_map(|(l, p)| {
                let max = p.iter().filter(|p| p.ts >= to - range.seconds()).map(|p| p.max).reduce(f64::max)?;
                Some(self.t().tra("monitor.chart.peak", &[("name", l), ("value", &self.scale(m, max))]))
            })
            .collect();
        Some(ChartVm {
            series,
            top: self.scale(m, top),
            bottom: self.scale(m, 0.0),
            start: self.tr(&format!("monitor.range.ago_{}", range.id())),
            end: self.tr("monitor.range.now"),
            summary: summary.join(", "),
        })
    }

    fn sheet(&self, icon: &str, title: String) -> SheetVm {
        SheetVm { icon: icon.into(), title, ..SheetVm::new(SHEET, INTENT) }
    }

    /// 확인 문구를 맨 위에 놓고 단추를 확인·취소로 바꾼다 (FR-MON-072).
    fn with_confirm(&self, mut vm: SheetVm) -> SheetVm {
        let Some(c) = self.confirm else { return vm };
        let t = self.t();
        let (text, detail, ok) = match c {
            Confirm::Kill { name, app, force, pid, .. } => {
                let key = if *force { "force" } else { "quit" };
                let owner = app.as_deref().filter(|a| *a != name).map(|a| format!("{a} · ")).unwrap_or_default();
                (
                    t.tra(&format!("monitor.confirm.{key}"), &[("name", name)]),
                    format!("{owner}PID {pid} · {}", self.tr("monitor.confirm.unsaved")),
                    self.tr(&format!("monitor.action.{key}")),
                )
            }
            Confirm::ClearHistory => (
                self.tr("monitor.confirm.clear"),
                self.tr("monitor.confirm.clear_detail"),
                self.tr("monitor.action.clear_history"),
            ),
            Confirm::DisableModule(m) => (
                t.tra("monitor.confirm.disable", &[("name", &self.module_title(m))]),
                self.tr("monitor.confirm.disable_detail"),
                self.tr("monitor.action.disable"),
            ),
        };
        let row = SheetRowVm { subtitle: detail, level: Level::Warning, ..SheetRowVm::new("confirm", text, "") };
        vm.sections = vec![SheetSectionVm { title: String::new(), rows: vec![row] }];
        vm.chart = None;
        vm.tabs.clear();
        vm.search = None;
        vm.buttons = vec![
            SheetButtonVm::new("confirm.cancel", self.tr("monitor.action.cancel")),
            SheetButtonVm::new("confirm.ok", ok).destructive(),
        ];
        vm
    }

    fn module_title(&self, m: &str) -> String {
        let key = format!("module.{m}.title");
        if self.loc.catalog.has(self.loc.lang(), &key) { self.tr(&key) } else { m.to_string() }
    }

    fn process_row(&self, p: &ProcInfo, sort: ProcSort) -> SheetRowVm {
        let cpu = p.cpu_percent.map(|v| format!("{v:.1}%")).unwrap_or_else(|| self.t().missing());
        let mem = p.resident_bytes.map(|b| self.t().size(b)).unwrap_or_else(|| self.t().missing());
        let mut r = SheetRowVm::new(format!("proc:{}", p.pid), &p.name, String::new());
        (r.value, r.subtitle) = match sort {
            ProcSort::Cpu => (cpu, mem),
            ProcSort::Memory => (mem, cpu),
        };
        if p.pids.len() > 1 {
            let n = p.pids.len().to_string();
            r.subtitle = format!("{} · {}", r.subtitle, self.t().tra("monitor.process.grouped", &[("n", &n)]));
        }
        if p.killable {
            let id = |k: &str| format!("{k}:{}:{}", p.pid, p.started_us);
            r.actions = vec![
                SheetButtonVm::new(id("quit"), self.tr("monitor.action.quit")),
                SheetButtonVm::new(id("force"), self.tr("monitor.action.force")).destructive(),
            ];
        }
        r
    }

    fn top(&self, sort: ProcSort) -> Option<SheetSectionVm> {
        let list = self.hub.processes.as_deref()?;
        let rows = top_processes(list, sort, 5, self.cfg.group_by_app);
        Some(SheetSectionVm {
            title: self.tr("monitor.detail.top"),
            rows: rows.iter().map(|p| self.process_row(p, sort)).collect(),
        })
    }

    pub fn range_tabs(&self, range: Range) -> Vec<SheetTabVm> {
        Range::ALL
            .into_iter()
            .map(|r| SheetTabVm {
                id: format!("range:{}", r.id()),
                group: "range".into(),
                label: self.tr(&format!("monitor.range.{}", r.id())),
                selected: r == range,
                locked: r.pro() && !self.pro,
            })
            .collect()
    }

    /// 상세 패널 (FR-MON-040): 현재 값, 그래프, 세부 분류, 상위 프로세스.
    pub fn detail(&self, m: Metric, range: Range, data: &[(String, Vec<Point>)], to: i64) -> SheetVm {
        let t = self.t();
        let mut vm = self.sheet(&format!("icon.monitor.{}", m.id()), t.metric(m));
        vm.value = if m == Metric::Network {
            let (d, u) = t.net(self.hub);
            format!("{}  {}", d.trim(), u.trim())
        } else {
            t.value(m, self.hub).trim().to_string()
        };
        vm.level = level(m, percent(m, self.hub), &self.cfg.widget(m));
        vm.tabs = self.range_tabs(range);
        vm.chart = self.chart(m, range, data, to);
        if vm.chart.is_none() {
            vm.note = self.tr("monitor.chart.empty");
        }
        vm.sections = self.breakdown(m);
        vm.sections.extend(match m {
            Metric::Cpu => self.top(ProcSort::Cpu),
            Metric::Memory => self.top(ProcSort::Memory),
            _ => None,
        });
        if self.pro {
            vm.buttons.push(SheetButtonVm {
                save_as: Some(format!("x-{}-{}.csv", m.id(), range.id())),
                ..SheetButtonVm::new("export", self.tr("monitor.action.export"))
            });
        }
        vm.buttons.push(SheetButtonVm::new("clear", self.tr("monitor.action.clear_history")).destructive());
        self.with_confirm(vm)
    }

    fn breakdown(&self, m: Metric) -> Vec<SheetSectionVm> {
        let t = self.t();
        let h = self.hub;
        let pct = |v: f64| format!("{v:.1}%");
        let bar = |mut r: SheetRowVm, v: f64| {
            r.fraction = Some((v / 100.0).clamp(0.0, 1.0) as f32);
            r
        };
        let section = |key: &str, rows: Vec<SheetRowVm>| SheetSectionVm { title: self.tr(key), rows };
        let mut out = Vec::new();
        match m {
            Metric::Cpu => {
                let Some(c) = &h.cpu else { return out };
                let mut rows = vec![
                    bar(self.row("user", "monitor.cpu.user", pct(c.total.user)), c.total.user),
                    bar(self.row("system", "monitor.cpu.system", pct(c.total.system)), c.total.system),
                    bar(self.row("idle", "monitor.cpu.idle", pct(c.total.idle)), c.total.idle),
                ];
                for (id, v) in [("performance", c.performance), ("efficiency", c.efficiency)] {
                    if let Some(v) = v {
                        rows.push(bar(self.row(id, &format!("monitor.cpu.{id}"), pct(v)), v));
                    }
                }
                out.push(section("monitor.detail.breakdown", rows));
                let cores = c.cores.iter().enumerate().map(|(i, v)| {
                    let title = t.tra("monitor.cpu.core", &[("n", &(i + 1).to_string())]);
                    let r = SheetRowVm::new(format!("core.{i}"), title, v.map(pct).unwrap_or_else(|| t.missing()));
                    v.map(|v| bar(r.clone(), v)).unwrap_or(r)
                });
                out.push(section("monitor.detail.cores", cores.collect()));
            }
            Metric::Memory => {
                let Some(r) = &h.memory else { return out };
                let mut rows: Vec<_> = r
                    .categories
                    .iter()
                    .map(|(k, b)| {
                        let key = format!("monitor.memory.{k}");
                        let title = if self.loc.catalog.has(self.loc.lang(), &key) { self.tr(&key) } else { k.clone() };
                        let row = SheetRowVm::new(k, title, t.size(*b));
                        if r.total_bytes > 0 { bar(row, *b as f64 / r.total_bytes as f64 * 100.0) } else { row }
                    })
                    .collect();
                if let Some(s) = r.swap_used_bytes {
                    rows.push(self.row("swap", "monitor.memory.swap", t.size(s)));
                }
                if let Some(p) = r.pressure {
                    let (k, l) = match p {
                        MemoryPressure::Normal => ("normal", Level::Normal),
                        MemoryPressure::Warning => ("warning", Level::Warning),
                        MemoryPressure::Critical => ("critical", Level::Critical),
                    };
                    let mut row =
                        self.row("pressure", "monitor.memory.pressure", self.tr(&format!("monitor.pressure.{k}")));
                    row.level = l;
                    rows.push(row);
                }
                rows.push(self.row("total", "monitor.memory.total", t.size(r.total_bytes)));
                out.push(section("monitor.detail.breakdown", rows));
            }
            Metric::Disk => {
                let (r, w) = h.disk.as_ref().map(|d| (d.read, d.write)).unwrap_or_default();
                out.push(section(
                    "monitor.detail.breakdown",
                    vec![
                        self.row("read", "monitor.series.disk_read", t.rate(r)),
                        self.row("write", "monitor.series.disk_write", t.rate(w)),
                    ],
                ));
                let vols = h.volumes.iter().flatten().map(|v| {
                    let used = v.total_bytes.saturating_sub(v.free_bytes);
                    let mut row = SheetRowVm::new(format!("volume:{}", v.id), &v.name, "");
                    row.control = Some(ControlVm::Button {
                        label: self.tr("monitor.files.open"),
                        command: None,
                        args_json: String::new(),
                        destructive: false,
                    });
                    row.value = t.tra("monitor.disk.free", &[("size", &t.size(v.free_bytes))]);
                    row.subtitle = format!("{} / {}", t.size(used), t.size(v.total_bytes));
                    match v.free_percent {
                        Some(f) => bar(row, 100.0 - f),
                        None => row,
                    }
                });
                out.push(section("monitor.detail.volumes", vols.collect()));
            }
            Metric::Network => {
                let rows = h.network.iter().flat_map(|n| &n.interfaces).filter(|i| i.rx_bytes + i.tx_bytes > 0);
                let rows = rows.map(|i| {
                    let mut r = SheetRowVm::new(&i.name, &i.name, "");
                    r.value = format!("↓{} ↑{}", t.rate(i.down).trim(), t.rate(i.up).trim());
                    let mut sub = i.addresses.clone();
                    sub.push(
                        t.tra("monitor.network.total", &[("down", &t.size(i.rx_bytes)), ("up", &t.size(i.tx_bytes))]),
                    );
                    if i.excluded {
                        sub.push(self.tr("monitor.network.excluded"));
                    }
                    r.subtitle = sub.join(" · ");
                    r
                });
                out.push(section("monitor.detail.interfaces", rows.collect()));
            }
            Metric::Gpu => {
                if let Some(b) = h.gpu.as_ref().and_then(|g| g.memory_used_bytes) {
                    let rows = vec![self.row("memory", "monitor.gpu.memory", t.size(b))];
                    out.push(section("monitor.detail.breakdown", rows));
                }
            }
            Metric::Battery => {
                let Some(b) = &h.battery else { return out };
                let state = match (b.charging, b.on_ac) {
                    (Some(true), _) => "charging",
                    (_, Some(true)) => "plugged",
                    (_, Some(false)) => "discharging",
                    _ => "unknown",
                };
                let mut rows =
                    vec![self.row("state", "monitor.battery.state", self.tr(&format!("monitor.battery.{state}")))];
                let mins = |v: u32| {
                    let (h, m) = (format!("{}", v / 60), format!("{:02}", v % 60));
                    t.tra("monitor.battery.duration", &[("h", &h), ("m", &m)])
                };
                if let Some(v) = b.time_to_empty_min.filter(|_| b.on_ac == Some(false)) {
                    rows.push(self.row("empty", "monitor.battery.to_empty", mins(v)));
                }
                if let Some(v) = b.time_to_full_min.filter(|_| b.charging == Some(true)) {
                    rows.push(self.row("full", "monitor.battery.to_full", mins(v)));
                }
                if let Some(v) = b.cycle_count {
                    rows.push(self.row("cycles", "monitor.battery.cycles", v.to_string()));
                }
                if let Some(v) = b.health_percent {
                    rows.push(self.row("health", "monitor.battery.health", format!("{v:.0}%")));
                }
                if let Some(c) = b.condition {
                    let k = if c == BatteryCondition::Normal { "normal" } else { "service" };
                    rows.push(self.row(
                        "condition",
                        "monitor.battery.condition",
                        self.tr(&format!("monitor.battery.condition_{k}")),
                    ));
                }
                out.push(section("monitor.detail.breakdown", rows));
            }
            Metric::Temperature => {
                let sensor = |id: &str, v: f32| {
                    let title = label(id).map(|l| self.loc.render(&l)).unwrap_or_else(|| id.to_string());
                    SheetRowVm::new(id, title, t.temp(Some(f64::from(v))).trim())
                };
                for c in SensorClass::NAMED.into_iter().chain([SensorClass::Other]) {
                    let mut rows: Vec<_> = h
                        .readings(SensorKind::Temperature)
                        .filter(|s| classify(&s.id) == c)
                        .map(|s| sensor(&s.id, s.value))
                        .collect();
                    if rows.is_empty() && c == SensorClass::Battery {
                        rows.extend(
                            h.temperature(c).map(|v| self.row("battery", "monitor.sensor.battery", t.temp(Some(v)))),
                        );
                    }
                    if !rows.is_empty() {
                        out.push(section(&format!("monitor.sensor.{}", c.id()), rows));
                    }
                }
            }
            Metric::Fan => {
                let rows = h
                    .readings(SensorKind::Fan)
                    .map(|s| SheetRowVm::new(&s.id, self.series_label(&s.id), t.fan(Some(f64::from(s.value)))));
                out.push(section("monitor.detail.breakdown", rows.collect()));
            }
            Metric::Power => {
                let rows = h.power().into_iter().map(|(id, w)| {
                    SheetRowVm::new(id, self.series_label(&format!("power.{id}")), t.watts(Some(w)).trim())
                });
                out.push(section("monitor.detail.breakdown", rows.collect()));
            }
        }
        out.retain(|s| !s.rows.is_empty());
        out
    }

    /// 프로세스 목록 (FR-MON-070).
    pub fn processes(&self, sort: ProcSort, query: &str) -> SheetVm {
        let mut vm = self.sheet("icon.monitor.process", self.tr("monitor.process.title"));
        for (id, s) in [("cpu", ProcSort::Cpu), ("memory", ProcSort::Memory)] {
            vm.tabs.push(SheetTabVm {
                id: format!("sort:{id}"),
                group: "sort".into(),
                label: self.tr(&format!("monitor.metric.{id}")),
                selected: s == sort,
                locked: false,
            });
        }
        vm.search = Some(SheetSearchVm {
            id: "search".into(),
            value: query.into(),
            placeholder: self.tr("monitor.process.search"),
        });
        let all = self.hub.processes.as_deref().unwrap_or_default();
        let list = filter_processes(all, sort, query, self.cfg.group_by_app);
        vm.subtitle = self.t().tra("monitor.process.count", &[("n", &list.len().to_string())]);
        let rows: Vec<_> = list.iter().take(MAX_ROWS).map(|p| self.process_row(p, sort)).collect();
        if rows.is_empty() {
            vm.note = self.tr(if query.is_empty() { "monitor.process.loading" } else { "monitor.process.no_match" });
        } else {
            vm.sections = vec![SheetSectionVm { title: String::new(), rows }];
        }
        self.with_confirm(vm)
    }

    /// 알림 설정 (FR-MON-060, 061, 065, 066).
    pub fn alerts(
        &self,
        editing: Option<&str>,
        paused: bool,
        active: &[String],
        undecidable: impl Fn(&str) -> bool,
    ) -> SheetVm {
        let mut vm = self.sheet("icon.monitor.alert", self.tr("monitor.alert.title"));
        vm.subtitle = self.tr(if paused { "monitor.alert.is_paused" } else { "monitor.alert.hint" });
        let mut rows = Vec::new();
        for a in &self.cfg.alerts {
            let mut r = SheetRowVm::new(format!("alert:{}", a.name), self.alert_name(&a.name), "");
            r.subtitle = self.alert_rule(a);
            if active.contains(&a.name) {
                r.level = Level::Warning;
                r.value = self.tr("monitor.alert.firing");
            } else if a.enabled && undecidable(&a.name) {
                r.value = self.tr("monitor.alert.undecidable");
            }
            r.control = Some(ControlVm::Toggle { on: a.enabled });
            r.actions = vec![
                SheetButtonVm::new(format!("alert-edit:{}", a.name), self.tr("monitor.action.edit")),
                SheetButtonVm::new(format!("alert-remove:{}", a.name), self.tr("monitor.action.remove")).destructive(),
            ];
            rows.push(r);
        }
        vm.sections.push(SheetSectionVm { title: String::new(), rows });
        if let Some(a) = editing.and_then(|n| self.cfg.alerts.iter().find(|a| a.name == n)) {
            vm.sections.push(self.alert_editor(a));
        }
        vm.buttons = vec![
            SheetButtonVm::new("alert-add", self.tr("monitor.action.add_alert")),
            SheetButtonVm::new(
                "alert-pause",
                self.tr(if paused { "monitor.action.resume_alerts" } else { "monitor.action.pause_alerts" }),
            ),
        ];
        vm
    }

    pub fn alert_name(&self, name: &str) -> String {
        let key = format!("monitor.alert.name.{name}");
        if self.loc.catalog.has(self.loc.lang(), &key) { self.tr(&key) } else { name.to_string() }
    }

    pub fn alert_metric(&self, key: &str) -> String {
        self.tr(&format!("monitor.alert.metric.{}", key.replace('.', "_")))
    }

    pub fn alert_value(&self, key: &str, v: f64) -> String {
        let t = self.t();
        match key {
            "memory.pressure" => self.tr(match v as i64 {
                2.. => "monitor.pressure.critical",
                1 => "monitor.pressure.warning",
                _ => "monitor.pressure.normal",
            }),
            "network.down" | "network.up" => t.rate(Some(v)).trim().to_string(),
            "fan" => t.fan(Some(v)),
            "power" => t.watts(Some(v)).trim().to_string(),
            k if k.starts_with("temperature") => t.temp(Some(v)).trim().to_string(),
            _ => t.pct(Some(v)).trim().to_string(),
        }
    }

    pub fn duration(&self, s: u64) -> String {
        let t = self.t();
        if s >= 60 && s.is_multiple_of(60) {
            t.tra("monitor.duration.minutes", &[("n", &(s / 60).to_string())])
        } else {
            t.tra("monitor.duration.seconds", &[("n", &s.to_string())])
        }
    }

    fn alert_rule(&self, a: &AlertDef) -> String {
        let when = if a.when == When::Above { "monitor.alert.above" } else { "monitor.alert.below" };
        let rule = self.t().tra(
            when,
            &[("metric", &self.alert_metric(&a.metric)), ("value", &self.alert_value(&a.metric, a.threshold))],
        );
        if a.for_s == 0 { rule } else { format!("{rule} · {}", self.duration(a.for_s)) }
    }

    fn alert_editor(&self, a: &AlertDef) -> SheetSectionVm {
        let row = |field: &str, control| {
            let title = self.tr(&format!("monitor.alert.field.{field}"));
            SheetRowVm { control: Some(control), ..SheetRowVm::new(format!("alert-set:{}:{field}", a.name), title, "") }
        };
        let number = |value: f64, max: f64, unit: &str| ControlVm::Number {
            value,
            min: 0.0,
            max,
            step: 1.0,
            unit: unit.to_string(),
        };
        let unit = match a.metric.split('.').next() {
            Some("network") => "B/s",
            Some("fan") => "rpm",
            Some("power") => "W",
            Some("temperature") => "°C",
            _ if a.metric == "memory.pressure" => "",
            _ => "%",
        };
        let max = match unit {
            "" => 2.0,
            "%" => 100.0,
            "°C" => 130.0,
            "B/s" => 1e11,
            _ => 20_000.0,
        };
        let seconds = self.tr("monitor.duration.unit");
        let metrics = alerts::KEYS.iter().map(|k| (k.to_string(), self.alert_metric(k))).collect();
        let whens = [When::Above, When::Below].map(|w| {
            let id = if w == When::Above { "above" } else { "below" };
            (id.to_string(), self.tr(&format!("monitor.alert.when.{id}")))
        });
        let when = if a.when == When::Above { "above" } else { "below" };
        SheetSectionVm {
            title: self.alert_name(&a.name),
            rows: vec![
                row("name", ControlVm::Text { value: a.name.clone() }),
                row("metric", ControlVm::Choice { value: a.metric.clone(), options: metrics }),
                row("when", ControlVm::Choice { value: when.into(), options: whens.to_vec() }),
                row("threshold", number(a.threshold, max, unit)),
                row("clear", number(a.clear, max, unit)),
                row("for", number(a.for_s as f64, 86_400.0, &seconds)),
                row("cooldown", number(a.cooldown_s as f64, 86_400.0, &seconds)),
            ],
        }
    }

    /// 리소스 영수증 (FR-MON-090–093).
    pub fn receipt(&self, hour: bool, rows: &[receipt::Row], tracked: bool, protected: &[&str]) -> SheetVm {
        let t = self.t();
        let mut vm = self.sheet("icon.monitor.receipt", self.tr("monitor.receipt.title"));
        vm.subtitle = self.tr("monitor.receipt.no_power");
        for (id, h) in [("session", false), ("hour", true)] {
            vm.tabs.push(SheetTabVm {
                id: format!("scope:{id}"),
                group: "scope".into(),
                label: self.tr(&format!("monitor.receipt.{id}")),
                selected: h == hour,
                locked: false,
            });
        }
        let memory = |b: u64| if tracked { t.size(b) } else { t.missing() };
        let seconds = |ns: u64| {
            let d = Duration::from_nanos(ns).as_secs_f64();
            if d >= 60.0 { format!("{}m {:02}s", d as u64 / 60, d as u64 % 60) } else { format!("{d:.2}s") }
        };
        let share = |p: Option<f64>| p.map(|p| format!("{p:.2}%")).unwrap_or_else(|| t.missing());
        let module_rows = rows.iter().map(|r| {
            let mut v = SheetRowVm::new(format!("module:{}", r.module), self.module_title(&r.module), "");
            v.value = format!("{} · {}", seconds(r.cpu_ns), share(r.cpu_percent));
            v.subtitle = t.tra(
                "monitor.receipt.line",
                &[("memory", &memory(r.memory_bytes)), ("wakeups", &r.wakeups.to_string())],
            );
            if r.over_budget {
                v.level = Level::Warning;
                v.subtitle = format!("{} · {}", v.subtitle, self.tr("monitor.receipt.over"));
            } else {
                v.subtitle = format!("{} · {}", v.subtitle, self.tr("monitor.receipt.within"));
            }
            if !protected.contains(&r.module.as_str()) {
                v.actions =
                    vec![SheetButtonVm::new(format!("disable:{}", r.module), self.tr("monitor.action.disable"))];
            }
            v
        });
        vm.sections.push(SheetSectionVm { title: self.tr("monitor.receipt.modules"), rows: module_rows.collect() });

        // 프로세스별: 모듈 합계와 OS가 보고하는 값을 나란히.
        let me = std::process::id() as i32;
        let (cpu, mem) = rows.iter().fold((0, 0), |a, r| (a.0 + r.cpu_ns, a.1 + r.memory_bytes));
        let own = self.hub.processes.iter().flatten();
        let own = own.filter(|p| p.pid == me || OWN_PROCESSES[1..].contains(&p.name.as_str())).map(|p| {
            let mut v = SheetRowVm::new(format!("process:{}", p.pid), &p.name, "");
            v.value = t.tra(
                "monitor.receipt.os",
                &[
                    ("cpu", &p.cpu_time_ns.map(seconds).unwrap_or_else(|| t.missing())),
                    ("share", &share(p.cpu_percent)),
                    ("memory", &p.resident_bytes.map(|b| t.size(b)).unwrap_or_else(|| t.missing())),
                ],
            );
            if p.pid == me {
                v.subtitle = t.tra("monitor.receipt.sum", &[("cpu", &seconds(cpu)), ("memory", &memory(mem))]);
            }
            v
        });
        vm.sections.push(SheetSectionVm { title: self.tr("monitor.receipt.processes"), rows: own.collect() });
        vm.note = self.tr("monitor.receipt.note");
        self.with_confirm(vm)
    }
}

/// 이름·앱으로 거른 정렬된 목록.
pub fn filter_processes(list: &[ProcInfo], sort: ProcSort, query: &str, by_app: bool) -> Vec<ProcInfo> {
    let q = query.trim().to_lowercase();
    let hit = |p: &ProcInfo| {
        p.name.to_lowercase().contains(&q)
            || p.app_id.as_ref().is_some_and(|a| a.to_lowercase().contains(&q))
            || p.pid.to_string() == q
    };
    if q.is_empty() {
        return top_processes(list, sort, usize::MAX, by_app);
    }
    // 찾을 때는 묶지 않는다. 묶인 보조 프로세스도 이름으로 찾을 수 있어야 한다.
    let hits: Vec<ProcInfo> = list.iter().filter(|p| hit(p)).cloned().collect();
    top_processes(&hits, sort, usize::MAX, false)
}
