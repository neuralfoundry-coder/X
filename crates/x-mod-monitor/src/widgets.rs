//! 메뉴바 위젯과 패널 타일 (specs/05 §4.3, §7). 문자열은 사전에서 렌더링한다.

use std::collections::{BTreeMap, VecDeque};

use x_core::Localizer;
use x_i18n::LocalizedText;
use x_viewmodel::{Level, StatusItemVm, TileState, TileVm, WidgetStyle};

use crate::config::{Layout, MemUnit, Metric, MonitorConfig, NetUnit, Widget};
use crate::metrics::{Sampler, human_bytes};

/// 스파크라인 점 수.
pub const SERIES_LEN: usize = 60;

/// 지표별 링 버퍼 (반올림한 비율 0–1).
#[derive(Debug, Default)]
pub struct Rings {
    rings: BTreeMap<Metric, VecDeque<f32>>,
}

impl Rings {
    pub fn push(&mut self, m: Metric, v: Option<f64>) {
        // 값 없음은 0으로 채우지 않는다 (FR-MON-018).
        let Some(v) = v else { return };
        let r = self.rings.entry(m).or_default();
        if r.len() == SERIES_LEN {
            r.pop_front();
        }
        r.push_back((v.round() / 100.0).clamp(0.0, 1.0) as f32);
    }

    pub fn series(&self, m: Metric) -> Vec<f32> {
        self.rings
            .get(&m)
            .map(|r| r.iter().copied().collect())
            .unwrap_or_default()
    }

    /// 표본마다 비율 지표를 쌓는다. 형태를 바꿔도 곧바로 그릴 수 있게 늘 쌓는다.
    pub fn record(&mut self, s: &Sampler) {
        for m in [Metric::Cpu, Metric::Memory, Metric::Disk, Metric::Battery] {
            if let Some(v) = percent(m, s) {
                self.push(m, Some(v));
            }
        }
    }
}

/// 비율로 나타낼 수 있는 지표의 현재 값.
pub fn percent(m: Metric, s: &Sampler) -> Option<f64> {
    match m {
        Metric::Cpu => s.cpu.as_ref().map(|c| c.total.percent),
        Metric::Memory => s.memory.as_ref().and_then(|m| m.used_percent),
        Metric::Disk => s
            .system_volume()
            .and_then(|v| v.free_percent)
            .map(|f| 100.0 - f),
        Metric::Battery => s.battery.as_ref().and_then(|b| b.percent.map(f64::from)),
        _ => None,
    }
}

pub fn level(v: Option<f64>, w: &Widget) -> Level {
    match v {
        Some(v) if w.critical > 0.0 && v >= w.critical => Level::Critical,
        Some(v) if w.warn > 0.0 && v >= w.warn => Level::Warning,
        _ => Level::Normal,
    }
}

struct Text<'a> {
    loc: &'a Localizer,
    cfg: &'a MonitorConfig,
}

impl Text<'_> {
    fn missing(&self) -> String {
        self.loc.text("monitor.widget.missing")
    }

    /// 고정폭: 숫자 세 자리 (FR-MON-033).
    fn pct(&self, v: Option<f64>) -> String {
        match v {
            Some(v) => self.loc.render(
                &LocalizedText::new("monitor.widget.value.percent")
                    .arg("value", format!("{:>3}", v.round() as i64)),
            ),
            None => format!("{:>4}", self.missing()),
        }
    }

    fn rate(&self, v: Option<f64>) -> String {
        match v {
            Some(v) => format!(
                "{:>5}",
                human_bytes(v, self.cfg.units.network == NetUnit::Bits)
            ),
            None => format!("{:>5}", self.missing()),
        }
    }

    fn value(&self, m: Metric, s: &Sampler) -> String {
        if m == Metric::Memory
            && self.cfg.units.memory == MemUnit::Size
            && let Some(mem) = &s.memory
        {
            return format!("{:>5}", human_bytes(mem.used_bytes as f64, false));
        }
        self.pct(percent(m, s))
    }

    fn net(&self, s: &Sampler) -> (String, String) {
        let (d, u) = s
            .network
            .as_ref()
            .map(|n| (n.down, n.up))
            .unwrap_or((None, None));
        (
            self.loc.render(
                &LocalizedText::new("monitor.widget.value.down").arg("value", self.rate(d)),
            ),
            self.loc
                .render(&LocalizedText::new("monitor.widget.value.up").arg("value", self.rate(u))),
        )
    }

    fn tooltip(&self, m: Metric, s: &Sampler) -> String {
        if m == Metric::Network {
            let (d, u) = self.net(s);
            return self.loc.render(
                &LocalizedText::new("monitor.widget.tooltip.network")
                    .arg("down", d.trim())
                    .arg("up", u.trim()),
            );
        }
        let key = format!("monitor.widget.tooltip.{}", m.id());
        self.loc
            .render(&LocalizedText::new(key).arg("value", self.value(m, s).trim()))
    }
}

/// 표시할 위젯이 있는 지표 (배터리가 없는 기기에서는 배터리 위젯을 숨긴다).
pub fn visible(cfg: &MonitorConfig, s: &Sampler) -> Vec<Metric> {
    cfg.enabled_widgets()
        .into_iter()
        .filter(|m| *m != Metric::Battery || s.battery.is_some())
        .collect()
}

/// 상태 항목 뷰 모델 (FR-MON-030, 031).
pub fn status_items(
    cfg: &MonitorConfig,
    s: &Sampler,
    rings: &Rings,
    loc: &Localizer,
) -> Vec<StatusItemVm> {
    let t = Text { loc, cfg };
    let metrics = visible(cfg, s);
    if metrics.is_empty() {
        return Vec::new();
    }
    if cfg.layout == Layout::Combined {
        return vec![combined(&t, &metrics, s)];
    }
    metrics
        .into_iter()
        .map(|m| {
            let w = cfg.widget(m);
            let pct = percent(m, s);
            let (text, text2) = if m == Metric::Network {
                t.net(s)
            } else {
                (t.value(m, s), String::new())
            };
            let style = if m == Metric::Network {
                WidgetStyle::Text
            } else {
                w.style
            };
            StatusItemVm {
                id: format!("monitor.{}", m.id()),
                style,
                icon: format!("icon.monitor.{}", m.id()),
                text,
                text2,
                fraction: (style == WidgetStyle::Bar)
                    .then(|| pct.map(|p| (p.round() / 100.0) as f32))
                    .flatten(),
                series: if style == WidgetStyle::Sparkline {
                    rings.series(m)
                } else {
                    Vec::new()
                },
                level: level(pct, &w),
                tooltip: t.tooltip(m, s),
                command: "monitor.detail.show".into(),
            }
        })
        .collect()
}

/// 결합 위젯: 두 줄에 나눠 담는다. 네트워크는 두 줄을 모두 쓴다(↓ 위, ↑ 아래).
fn combined(t: &Text, metrics: &[Metric], s: &Sampler) -> StatusItemVm {
    let mut lines = [Vec::new(), Vec::new()];
    let mut next = 0;
    let mut worst = Level::Normal;
    let mut tips = Vec::new();
    for m in metrics {
        tips.push(t.tooltip(*m, s));
        if *m == Metric::Network {
            let (d, u) = t.net(s);
            lines[0].push(d);
            lines[1].push(u);
            continue;
        }
        let key = format!("monitor.widget.short.{}", m.id());
        lines[next].push(
            t.loc
                .render(&LocalizedText::new(key).arg("value", t.value(*m, s))),
        );
        next = 1 - next;
        let l = level(percent(*m, s), &t.cfg.widget(*m));
        if l == Level::Critical || (l == Level::Warning && worst == Level::Normal) {
            worst = l;
        }
    }
    StatusItemVm {
        id: "monitor.combined".into(),
        style: WidgetStyle::Text,
        icon: "icon.monitor".into(),
        text: lines[0].join("  "),
        text2: lines[1].join("  "),
        fraction: None,
        series: Vec::new(),
        level: worst,
        tooltip: tips.join("\n"),
        command: "monitor.panel.toggle".into(),
    }
}

/// 대시보드 타일 (FR-MON-041). 값을 얻을 수 없는 지표는 이유를 보인다 (§7.3).
pub fn tiles(
    cfg: &MonitorConfig,
    s: &Sampler,
    loc: &Localizer,
    unavailable: &[(Metric, LocalizedText)],
) -> Vec<TileVm> {
    let t = Text { loc, cfg };
    let mut out = Vec::new();
    for m in [
        Metric::Cpu,
        Metric::Memory,
        Metric::Disk,
        Metric::Network,
        Metric::Battery,
    ] {
        if m == Metric::Battery && s.battery.is_none() {
            continue;
        }
        let subtitle = if m == Metric::Network {
            let (d, u) = t.net(s);
            format!("{}  {}", d.trim(), u.trim())
        } else {
            t.value(m, s).trim().to_string()
        };
        let lvl = level(percent(m, s), &cfg.widget(m));
        out.push(TileVm {
            id: format!("monitor.{}", m.id()),
            title: loc.text(&format!("monitor.metric.{}", m.id())),
            subtitle,
            icon: format!("icon.monitor.{}", m.id()),
            state: if lvl == Level::Normal {
                TileState::On
            } else {
                TileState::Attention
            },
            command: "monitor.detail.show".into(),
            cols: 1,
            rows: 1,
        });
    }
    for (m, reason) in unavailable {
        out.push(TileVm {
            id: format!("monitor.{}", m.id()),
            title: loc.text(&format!("monitor.metric.{}", m.id())),
            subtitle: loc.render(reason),
            icon: format!("icon.monitor.{}", m.id()),
            state: TileState::Unavailable,
            command: "monitor.detail.show".into(),
            cols: 1,
            rows: 1,
        });
    }
    out
}
