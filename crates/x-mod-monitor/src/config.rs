//! `[monitor]` 설정 (specs/05 §6).

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use x_viewmodel::WidgetStyle;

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
    /// M1에서 값을 읽는 지표.
    pub const CORE: [Metric; 5] = [
        Metric::Cpu,
        Metric::Memory,
        Metric::Disk,
        Metric::Network,
        Metric::Battery,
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
        Metric::ALL
            .into_iter()
            .find(|m| m.id().eq_ignore_ascii_case(s))
    }

    pub fn is_core(self) -> bool {
        Metric::CORE.contains(&self)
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

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Units {
    pub network: NetUnit,
    pub memory: MemUnit,
    /// 온도 위젯은 M1 범위 밖이라 읽기만 한다.
    pub temperature: Option<String>,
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
        Metric::Cpu => Widget {
            enabled: true,
            style: WidgetStyle::Sparkline,
            warn: 70.0,
            critical: 90.0,
        },
        Metric::Memory => Widget {
            enabled: true,
            style: WidgetStyle::Bar,
            warn: 80.0,
            critical: 90.0,
        },
        Metric::Network => Widget {
            enabled: true,
            style: WidgetStyle::Text,
            warn: 0.0,
            critical: 0.0,
        },
        Metric::Disk => Widget {
            enabled: false,
            style: WidgetStyle::Text,
            warn: 85.0,
            critical: 95.0,
        },
        _ => Widget {
            enabled: false,
            style: WidgetStyle::Text,
            warn: 0.0,
            critical: 0.0,
        },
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
            exclude_interfaces: vec!["utun*".into(), "lo*".into()],
        }
    }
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
        let raw: Raw = v
            .clone()
            .try_into()
            .map_err(|e: toml::de::Error| e.message().to_string())?;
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
                let c: WidgetConfig = t
                    .clone()
                    .try_into()
                    .map_err(|_| format!("widgets.{}", m.id()))?;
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
            if !m.is_core() {
                // 온도·팬·GPU·전력은 M1에서 값을 읽지 않는다.
                w.enabled = false;
            }
            widgets.insert(m, w);
        }
        let mut order = raw.widgets.order.clone();
        for m in Metric::CORE {
            if !order.contains(&m) {
                order.push(m);
            }
        }
        Ok(Self {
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
        self.widgets
            .get(&m)
            .copied()
            .unwrap_or_else(|| widget_default(m))
    }

    pub fn any_widget_enabled(&self) -> bool {
        self.widgets.values().any(|w| w.enabled)
    }

    /// 표시 순서대로 켜진 위젯.
    pub fn enabled_widgets(&self) -> Vec<Metric> {
        self.order
            .iter()
            .copied()
            .filter(|m| self.widget(*m).enabled)
            .collect()
    }
}

/// 커맨드로 바꾼 값. 설정 파일 쓰기 경로가 생기기 전까지 상태 저장소에 둔다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overlay {
    pub enabled: BTreeMap<Metric, bool>,
    pub style: BTreeMap<Metric, WidgetStyle>,
    pub interval_s: Option<u64>,
}

impl Overlay {
    pub fn apply(&self, base: &MonitorConfig) -> MonitorConfig {
        let mut c = base.clone();
        for (m, e) in &self.enabled {
            if let Some(w) = c.widgets.get_mut(m) {
                w.enabled = *e && m.is_core();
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
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_follow_spec() {
        let c = MonitorConfig::default();
        assert_eq!(c.interval, Duration::from_secs(2));
        assert_eq!(c.panel_interval, Duration::from_secs(1));
        assert_eq!(c.battery_factor, 2);
        assert_eq!(c.widget(Metric::Cpu).style, WidgetStyle::Sparkline);
        assert_eq!(c.widget(Metric::Memory).style, WidgetStyle::Bar);
        assert_eq!(c.widget(Metric::Network).style, WidgetStyle::Text);
        assert_eq!(
            c.enabled_widgets(),
            vec![Metric::Cpu, Metric::Memory, Metric::Network]
        );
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
        assert!(!c.widget(Metric::Temperature).enabled);
        assert_eq!(c.layout, Layout::Separate);
        let bad: toml::Value = toml::from_str("interval = \"3s\"").unwrap();
        assert!(MonitorConfig::parse(&bad).is_err());
        let bad: toml::Value = toml::from_str("battery_factor = 9").unwrap();
        assert!(MonitorConfig::parse(&bad).is_err());
    }
}
