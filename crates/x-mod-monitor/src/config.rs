//! `[monitor]` 설정 (specs/05 §6).

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use x_viewmodel::WidgetStyle;

use crate::alerts::{self, AlertDef, DEFAULT_COOLDOWN_S, When, default_clear, templates};

/// 지표 (specs/05 §5 `metric` 값).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Metric {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
    Battery,
    Temperature,
    Fan,
    Power,
}

impl Metric {
    pub const ALL: [Metric; 9] = [
        Metric::Cpu,
        Metric::Memory,
        Metric::Disk,
        Metric::Network,
        Metric::Gpu,
        Metric::Battery,
        Metric::Temperature,
        Metric::Fan,
        Metric::Power,
    ];
    pub fn id(self) -> &'static str {
        match self {
            Metric::Cpu => "cpu",
            Metric::Memory => "memory",
            Metric::Disk => "disk",
            Metric::Network => "network",
            Metric::Gpu => "gpu",
            Metric::Battery => "battery",
            Metric::Temperature => "temperature",
            Metric::Fan => "fan",
            Metric::Power => "power",
        }
    }

    pub fn parse(s: &str) -> Option<Metric> {
        Metric::ALL.into_iter().find(|m| m.id().eq_ignore_ascii_case(s))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    #[default]
    Combined,
    Separate,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetUnit {
    #[default]
    Bytes,
    Bits,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemUnit {
    #[default]
    Percent,
    Size,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TempUnit {
    #[default]
    Celsius,
    Fahrenheit,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Units {
    pub network: NetUnit,
    pub memory: MemUnit,
    pub temperature: TempUnit,
}

/// `[monitor.widgets.<metric>]`. 빈 항목은 지표별 기본값.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct WidgetConfig {
    pub enabled: Option<bool>,
    pub style: Option<WidgetStyle>,
    pub warn: Option<f64>,
    pub critical: Option<f64>,
}

/// 기본값을 채운 위젯 설정.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Widget {
    pub enabled: bool,
    pub style: WidgetStyle,
    /// 0이면 끔.
    pub warn: f64,
    pub critical: f64,
}

fn widget_default(m: Metric) -> Widget {
    match m {
        Metric::Cpu => Widget { enabled: true, style: WidgetStyle::Sparkline, warn: 70.0, critical: 90.0 },
        Metric::Memory => Widget { enabled: true, style: WidgetStyle::Bar, warn: 80.0, critical: 90.0 },
        Metric::Network => Widget { enabled: true, style: WidgetStyle::Text, warn: 0.0, critical: 0.0 },
        Metric::Disk => Widget { enabled: false, style: WidgetStyle::Text, warn: 85.0, critical: 95.0 },
        Metric::Gpu => Widget { enabled: false, style: WidgetStyle::Bar, warn: 0.0, critical: 0.0 },
        Metric::Temperature => Widget { enabled: false, style: WidgetStyle::Text, warn: 85.0, critical: 95.0 },
        _ => Widget { enabled: false, style: WidgetStyle::Text, warn: 0.0, critical: 0.0 },
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Widgets {
    pub layout: Layout,
    pub order: Vec<Metric>,
    #[serde(flatten)]
    pub per_metric: BTreeMap<String, toml::Value>,
}

impl Default for Widgets {
    fn default() -> Self {
        Self {
            layout: Layout::Combined,
            order: vec![Metric::Cpu, Metric::Memory, Metric::Network],
            per_metric: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    /// 합계에서 뺄 인터페이스 (`*`, `?` 글롭).
    pub exclude_interfaces: Vec<String>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            exclude_interfaces: ["utun*", "lo*", "awdl*", "llw*", "bridge*", "anpi*", "ap*"].map(String::from).to_vec(),
        }
    }
}

/// `[monitor.tiles]` (FR-MON-042).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Tiles {
    pub order: Vec<Metric>,
    pub hidden: Vec<Metric>,
    /// 값을 얻을 수 없는 지표의 타일에 이유를 보일지, 숨길지.
    pub show_unavailable: bool,
}

impl Default for Tiles {
    fn default() -> Self {
        Self {
            order: vec![
                Metric::Cpu,
                Metric::Memory,
                Metric::Disk,
                Metric::Network,
                Metric::Gpu,
                Metric::Battery,
                Metric::Temperature,
                Metric::Fan,
                Metric::Power,
            ],
            hidden: Vec::new(),
            show_unavailable: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
struct RawHistory {
    enabled: bool,
    retention: String,
    always_record: Vec<Metric>,
}

impl Default for RawHistory {
    fn default() -> Self {
        Self { enabled: true, retention: "30d".into(), always_record: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
struct RawRunner {
    enabled: bool,
    character: String,
    source: Metric,
    max_fps: u32,
}

impl Default for RawRunner {
    fn default() -> Self {
        Self { enabled: false, character: "default".into(), source: Metric::Cpu, max_fps: 20 }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
struct RawAlert {
    name: String,
    metric: String,
    #[serde(default)]
    when: When,
    threshold: f64,
    clear: Option<f64>,
    #[serde(rename = "for")]
    hold: Option<String>,
    cooldown: Option<String>,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

impl RawAlert {
    fn check(self) -> Result<AlertDef, String> {
        let bad = |f: &str| format!("alerts.{}.{f}", self.name);
        if self.name.trim().is_empty() || self.name.len() > 64 {
            return Err("alerts.name".into());
        }
        if !alerts::known(&self.metric) {
            return Err(bad("metric"));
        }
        if !self.threshold.is_finite() {
            return Err(bad("threshold"));
        }
        let clear = self.clear.unwrap_or_else(|| default_clear(self.when, self.threshold));
        let inside = match self.when {
            When::Above => clear <= self.threshold,
            When::Below => clear >= self.threshold,
        };
        if !inside {
            return Err(bad("clear"));
        }
        let dur = |v: &Option<String>, d: u64, f: &str| match v {
            None => Ok(d),
            Some(s) => x_core::args::parse_duration(s)
                .filter(|v| (0..=86_400).contains(v))
                .map(|v| v as u64)
                .ok_or_else(|| bad(f)),
        };
        Ok(AlertDef {
            for_s: dur(&self.hold, 0, "for")?,
            cooldown_s: dur(&self.cooldown, DEFAULT_COOLDOWN_S, "cooldown")?,
            when: self.when,
            threshold: self.threshold,
            enabled: self.enabled,
            clear,
            name: self.name,
            metric: self.metric,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunnerConfig {
    pub enabled: bool,
    pub character: &'static str,
    /// CPU, 메모리, GPU 중 하나 (FR-MON-085).
    pub source: Metric,
    pub max_fps: u32,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
struct Raw {
    interval: String,
    panel_interval: String,
    battery_factor: u32,
    top_processes: usize,
    group_by_app: bool,
    units: Units,
    widgets: Widgets,
    network: NetworkConfig,
    tiles: Tiles,
    history: RawHistory,
    alerts: Vec<RawAlert>,
    runner: RawRunner,
}

impl Default for Raw {
    fn default() -> Self {
        Self {
            interval: "2s".into(),
            panel_interval: "1s".into(),
            battery_factor: 2,
            top_processes: 5,
            group_by_app: true,
            units: Units::default(),
            widgets: Widgets::default(),
            network: NetworkConfig::default(),
            tiles: Tiles::default(),
            history: RawHistory::default(),
            alerts: Vec::new(),
            runner: RawRunner::default(),
        }
    }
}

/// 검증을 마친 설정.
#[derive(Clone, Debug, PartialEq)]
pub struct MonitorConfig {
    pub interval: Duration,
    pub panel_interval: Duration,
    pub battery_factor: u32,
    pub top_processes: usize,
    pub group_by_app: bool,
    pub units: Units,
    pub layout: Layout,
    pub order: Vec<Metric>,
    pub widgets: BTreeMap<Metric, Widget>,
    pub exclude_interfaces: Vec<String>,
    pub tiles: Tiles,
    pub history: bool,
    /// 보존 기간(초), 1시간–30일.
    pub retention_s: i64,
    /// Pro (FR-MON-053).
    pub always_record: Vec<Metric>,
    /// 템플릿과 설정 파일의 알림. 이름이 같으면 설정 파일이 이긴다.
    pub alerts: Vec<AlertDef>,
    pub runner: RunnerConfig,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self::parse(&toml::Value::Table(Default::default())).expect("기본 설정은 유효하다")
    }
}

fn secs(name: &str, s: &str, allowed: &[i64]) -> Result<Duration, String> {
    let v = x_core::args::parse_duration(s).ok_or_else(|| name.to_string())?;
    if !allowed.contains(&v) {
        return Err(name.to_string());
    }
    Ok(Duration::from_secs(v as u64))
}

impl MonitorConfig {
    pub fn parse(v: &toml::Value) -> Result<Self, String> {
        let raw: Raw = v.clone().try_into().map_err(|e: toml::de::Error| e.message().to_string())?;
        let interval = secs("interval", &raw.interval, &[1, 2, 5, 10])?;
        let panel_interval = secs("panel_interval", &raw.panel_interval, &[1, 2])?;
        if !(1..=5).contains(&raw.battery_factor) {
            return Err("battery_factor".into());
        }
        if !(1..=20).contains(&raw.top_processes) {
            return Err("top_processes".into());
        }
        let mut widgets = BTreeMap::new();
        for m in Metric::ALL {
            let mut w = widget_default(m);
            if let Some(t) = raw.widgets.per_metric.get(m.id()) {
                let c: WidgetConfig = t.clone().try_into().map_err(|_| format!("widgets.{}", m.id()))?;
                if let Some(e) = c.enabled {
                    w.enabled = e;
                }
                if let Some(s) = c.style {
                    w.style = s;
                }
                if let Some(x) = c.warn {
                    w.warn = x;
                }
                if let Some(x) = c.critical {
                    w.critical = x;
                }
            }
            widgets.insert(m, w);
        }
        let mut order = raw.widgets.order.clone();
        for m in Metric::ALL {
            if !order.contains(&m) {
                order.push(m);
            }
        }
        let retention_s = x_core::args::parse_duration(&raw.history.retention)
            .filter(|s| (3600..=30 * 86_400).contains(s))
            .ok_or("history.retention")?;
        let mut alerts = templates();
        for a in raw.alerts {
            let a = a.check()?;
            match alerts.iter_mut().find(|x| x.name == a.name) {
                Some(x) => *x = a,
                None => alerts.push(a),
            }
        }
        let r = &raw.runner;
        if !matches!(r.source, Metric::Cpu | Metric::Memory | Metric::Gpu) {
            return Err("runner.source".into());
        }
        if !(4..=20).contains(&r.max_fps) {
            return Err("runner.max_fps".into());
        }
        let runner = RunnerConfig {
            enabled: r.enabled,
            character: crate::runner::character(&r.character).ok_or("runner.character")?,
            source: r.source,
            max_fps: r.max_fps,
        };
        let mut tiles = raw.tiles;
        for m in Metric::ALL {
            if !tiles.order.contains(&m) {
                tiles.order.push(m);
            }
        }
        Ok(Self {
            tiles,
            history: raw.history.enabled,
            retention_s,
            always_record: raw.history.always_record,
            alerts,
            runner,
            interval,
            panel_interval,
            battery_factor: raw.battery_factor,
            top_processes: raw.top_processes,
            group_by_app: raw.group_by_app,
            units: raw.units,
            layout: raw.widgets.layout,
            order,
            widgets,
            exclude_interfaces: raw.network.exclude_interfaces,
        })
    }

    pub fn widget(&self, m: Metric) -> Widget {
        self.widgets.get(&m).copied().unwrap_or_else(|| widget_default(m))
    }

    /// 시작할 때 바로 로드해야 하는가: 위젯, 활성 알림, "항상 기록", 애니메이션.
    pub fn needs_eager(&self) -> bool {
        self.widgets.values().any(|w| w.enabled)
            || self.alerts.iter().any(|a| a.enabled)
            || !self.always_record.is_empty()
            || self.runner.enabled
    }

    /// 표시 순서대로 켜진 위젯.
    pub fn enabled_widgets(&self) -> Vec<Metric> {
        self.order.iter().copied().filter(|m| self.widget(*m).enabled).collect()
    }
}

/// 커맨드로 바꾼 값. 설정 파일 쓰기 경로가 생기기 전까지 상태 저장소에 둔다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overlay {
    pub enabled: BTreeMap<Metric, bool>,
    pub style: BTreeMap<Metric, WidgetStyle>,
    pub interval_s: Option<u64>,
    pub runner: Option<bool>,
    /// 알림 설정 화면에서 고친 정의. `None`은 지운 것이다.
    pub alerts: BTreeMap<String, Option<AlertDef>>,
    /// 알림을 멈춘 끝 시각(유닉스 초). `i64::MAX`면 다시 켤 때까지.
    pub alerts_paused_until: Option<i64>,
}

impl Overlay {
    pub fn apply(&self, base: &MonitorConfig) -> MonitorConfig {
        let mut c = base.clone();
        for (m, e) in &self.enabled {
            if let Some(w) = c.widgets.get_mut(m) {
                w.enabled = *e;
            }
        }
        for (m, s) in &self.style {
            if let Some(w) = c.widgets.get_mut(m) {
                w.style = *s;
            }
        }
        if let Some(s) = self.interval_s {
            c.interval = Duration::from_secs(s);
        }
        if let Some(r) = self.runner {
            c.runner.enabled = r;
        }
        for (name, def) in &self.alerts {
            let at = c.alerts.iter().position(|a| a.name == *name);
            match (at, def) {
                (Some(i), Some(d)) => c.alerts[i] = d.clone(),
                (Some(i), None) => {
                    c.alerts.remove(i);
                }
                (None, Some(d)) => c.alerts.push(d.clone()),
                (None, None) => {}
            }
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 내장 기본값 파일과 코드의 기본값이 갈라지지 않는다.
    #[test]
    fn defaults_match_builtin_file() {
        let all: toml::Table = toml::from_str(include_str!("../../x-agent-core/src/defaults.toml")).unwrap();
        assert_eq!(MonitorConfig::parse(&all["monitor"]).unwrap(), MonitorConfig::default());
    }

    #[test]
    fn defaults_follow_spec() {
        let c = MonitorConfig::default();
        assert_eq!(c.interval, Duration::from_secs(2));
        assert_eq!(c.panel_interval, Duration::from_secs(1));
        assert_eq!(c.battery_factor, 2);
        assert_eq!(c.widget(Metric::Cpu).style, WidgetStyle::Sparkline);
        assert_eq!(c.widget(Metric::Memory).style, WidgetStyle::Bar);
        assert_eq!(c.widget(Metric::Network).style, WidgetStyle::Text);
        assert_eq!(c.enabled_widgets(), vec![Metric::Cpu, Metric::Memory, Metric::Network]);
        assert_eq!(c.layout, Layout::Combined);
    }

    #[test]
    fn parses_widget_tables_and_rejects_ranges() {
        let v: toml::Value = toml::from_str(
            "interval = \"5s\"\n[widgets]\nlayout = \"separate\"\n[widgets.cpu]\nenabled = false\n[widgets.temperature]\nenabled = true",
        )
        .unwrap();
        let c = MonitorConfig::parse(&v).unwrap();
        assert_eq!(c.interval, Duration::from_secs(5));
        assert!(!c.widget(Metric::Cpu).enabled);
        assert!(c.widget(Metric::Temperature).enabled);
        assert_eq!(c.layout, Layout::Separate);
        let bad: toml::Value = toml::from_str("interval = \"3s\"").unwrap();
        assert!(MonitorConfig::parse(&bad).is_err());
        let bad: toml::Value = toml::from_str("battery_factor = 9").unwrap();
        assert!(MonitorConfig::parse(&bad).is_err());
    }

    #[test]
    fn fr_mon_060_alert_tables() {
        let c = |t: &str| MonitorConfig::parse(&toml::from_str(t).unwrap());
        let ok = c(
            "[[alerts]]\nname = \"cpu-hot\"\nmetric = \"temperature.cpu\"\nthreshold = 90\nclear = 85\nfor = \"5m\"\n",
        )
        .unwrap();
        let a = ok.alerts.iter().find(|a| a.name == "cpu-hot").unwrap();
        assert_eq!((a.threshold, a.clear, a.for_s, a.cooldown_s, a.enabled), (90.0, 85.0, 300, 600, true));
        assert_eq!(ok.alerts.len(), 4, "같은 이름의 템플릿을 바꾼다");
        assert!(ok.needs_eager());
        for bad in [
            "[[alerts]]\nname = \"a\"\nmetric = \"nope\"\nthreshold = 1\n",
            "[[alerts]]\nname = \"a\"\nmetric = \"cpu\"\nthreshold = 80\nclear = 90\n",
            "[[alerts]]\nname = \"a\"\nmetric = \"cpu\"\nthreshold = 80\nfor = \"9d\"\n",
            "[history]\nretention = \"60d\"\n",
            "[runner]\nsource = \"disk\"\n",
            "[runner]\nmax_fps = 60\n",
            "[runner]\ncharacter = \"cat\"\n",
        ] {
            assert!(c(bad).is_err(), "{bad}");
        }
    }
}
