//! 메뉴바 위젯과 패널 타일 (specs/05 §4.3, §7). 문자열은 사전에서 렌더링한다.

use std::collections::{BTreeMap, VecDeque};

use x_core::{Localizer, TileSpec};
use x_i18n::LocalizedText;
use x_viewmodel::sheet::{ActionVm, ActionsVm};
use x_viewmodel::{CycleVm, Level, StatusItemVm, TileMetricVm, TileState, TileUpdate, WidgetStyle};

use crate::config::{Layout, MemUnit, Metric, MonitorConfig, NetUnit, TempUnit, Widget};
use crate::metrics::{Hub, human_bytes};
use crate::sensors::SensorClass;

/// 스파크라인 점 수.
pub const SERIES_LEN: usize = 60;

/// 지표별 링 버퍼 (반올림한 비율 0–1).
#[derive(Debug, Default)]
pub struct Rings {
    rings: BTreeMap<Metric, VecDeque<f32>>,
    /// 비율이 아닌 지표의 최근 값 (단위 그대로).
    raw: BTreeMap<Metric, VecDeque<f64>>,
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
        self.rings.get(&m).map(|r| r.iter().copied().collect()).unwrap_or_default()
    }

    /// 표본마다 비율 지표를 쌓는다. 형태를 바꿔도 곧바로 그릴 수 있게 늘 쌓는다.
    pub fn record(&mut self, s: &Hub) {
        for m in [Metric::Cpu, Metric::Memory, Metric::Disk, Metric::Gpu, Metric::Battery, Metric::Temperature] {
            if let Some(v) = percent(m, s) {
                self.push(m, Some(v));
            }
        }
        for m in [Metric::Network, Metric::Fan, Metric::Power] {
            if let Some(v) = amount(m, s) {
                let r = self.raw.entry(m).or_default();
                if r.len() == SERIES_LEN {
                    r.pop_front();
                }
                r.push_back(v);
            }
        }
    }

    /// 타일의 작은 그래프. 비율이 아닌 값은 최근 최댓값에 맞춘다.
    pub fn trend(&self, m: Metric) -> Vec<f32> {
        let Some(r) = self.raw.get(&m) else { return self.series(m) };
        let top = r.iter().copied().fold(0.0, f64::max);
        r.iter().map(|v| if top > 0.0 { (v / top) as f32 } else { 0.0 }).collect()
    }
}

/// 비율로 나타낼 수 있는 지표의 현재 값.
pub fn percent(m: Metric, s: &Hub) -> Option<f64> {
    match m {
        Metric::Cpu => s.cpu.as_ref().map(|c| c.total.percent),
        Metric::Memory => s.memory.as_ref().and_then(|m| m.used_percent),
        Metric::Disk => s.system_volume().and_then(|v| v.free_percent).map(|f| 100.0 - f),
        Metric::Battery => s.battery.as_ref().and_then(|b| b.percent.map(f64::from)),
        Metric::Gpu => s.gpu.as_ref().and_then(|g| g.percent),
        // 섭씨 0–100을 막대의 비율로 쓴다.
        Metric::Temperature => hottest(s),
        _ => None,
    }
}

/// 비율이 아닌 지표의 현재 값.
fn amount(m: Metric, s: &Hub) -> Option<f64> {
    match m {
        Metric::Network => s.network.as_ref().and_then(|n| Some(n.down? + n.up.unwrap_or(0.0))),
        Metric::Fan => s.fan(),
        Metric::Power => s.power().first().map(|(_, w)| *w),
        _ => None,
    }
}

/// CPU 온도. 없으면 GPU, 그것도 없으면 가장 뜨거운 센서.
fn hottest(s: &Hub) -> Option<f64> {
    s.temperature(SensorClass::Cpu)
        .or_else(|| s.temperature(SensorClass::Gpu))
        .or_else(|| s.readings(x_pal::SensorKind::Temperature).map(|r| f64::from(r.value)).max_by(f64::total_cmp))
}

/// 색 단계 (FR-MON-035). 배터리는 낮을수록 나쁘다.
pub fn level(m: Metric, v: Option<f64>, w: &Widget) -> Level {
    if m == Metric::Battery {
        return match v {
            Some(v) if v <= w.critical => Level::Critical,
            Some(v) if v <= w.warn => Level::Warning,
            _ => Level::Normal,
        };
    }
    match v {
        Some(v) if w.critical > 0.0 && v >= w.critical => Level::Critical,
        Some(v) if w.warn > 0.0 && v >= w.warn => Level::Warning,
        _ => Level::Normal,
    }
}

pub(crate) struct Text<'a> {
    pub loc: &'a Localizer,
    pub cfg: &'a MonitorConfig,
}

impl Text<'_> {
    pub fn tr(&self, key: &str) -> String {
        self.loc.text(key)
    }

    pub fn tra(&self, key: &str, args: &[(&str, &str)]) -> String {
        let t = args.iter().fold(LocalizedText::new(key), |t, (k, v)| t.arg(*k, v));
        self.loc.render(&t)
    }

    pub fn metric(&self, m: Metric) -> String {
        self.tr(&format!("monitor.metric.{}", m.id()))
    }

    pub fn temp(&self, c: Option<f64>) -> String {
        match (c, self.cfg.units.temperature) {
            (None, _) => format!("{:>4}", self.missing()),
            (Some(c), TempUnit::Celsius) => format!("{:>3}°", c.round() as i64),
            (Some(c), TempUnit::Fahrenheit) => format!("{:>3}°", (c * 1.8 + 32.0).round() as i64),
        }
    }

    pub fn rpm(&self, v: Option<f64>) -> String {
        match v {
            // 100 단위 아래는 늘 흔들린다.
            Some(v) => format!("{:>4}", ((v / 10.0).round() * 10.0) as i64),
            None => format!("{:>4}", self.missing()),
        }
    }

    /// 화면에 글로 보일 팬 속도. Apple silicon은 식어 있으면 팬을 아예 멈춘다. 0만 보이면 고장처럼 읽힌다.
    pub fn fan(&self, v: Option<f64>) -> String {
        match v {
            Some(v) if v < 1.0 => self.loc.text("monitor.widget.fan_stopped"),
            v => self.rpm(v).trim().to_string(),
        }
    }

    pub fn watts(&self, v: Option<f64>) -> String {
        match v {
            Some(v) => format!("{v:>4.1}W"),
            None => format!("{:>5}", self.missing()),
        }
    }

    pub fn size(&self, bytes: u64) -> String {
        human_bytes(bytes as f64, false)
    }

    pub fn missing(&self) -> String {
        self.loc.text("monitor.widget.missing")
    }

    /// 고정폭: 숫자 세 자리 (FR-MON-033).
    pub fn pct(&self, v: Option<f64>) -> String {
        match v {
            Some(v) => self.loc.render(
                &LocalizedText::new("monitor.widget.value.percent").arg("value", format!("{:>3}", v.round() as i64)),
            ),
            None => format!("{:>4}", self.missing()),
        }
    }

    pub fn rate(&self, v: Option<f64>) -> String {
        match v {
            Some(v) => format!("{:>5}", human_bytes(v, self.cfg.units.network == NetUnit::Bits)),
            None => format!("{:>5}", self.missing()),
        }
    }

    pub fn value(&self, m: Metric, s: &Hub) -> String {
        if m == Metric::Memory
            && self.cfg.units.memory == MemUnit::Size
            && let Some(mem) = &s.memory
        {
            return format!("{:>5}", human_bytes(mem.used_bytes as f64, false));
        }
        match m {
            Metric::Temperature => self.temp(hottest(s)),
            Metric::Fan => self.rpm(s.fan()),
            Metric::Power => self.watts(s.power().first().map(|(_, w)| *w)),
            _ => self.pct(percent(m, s)),
        }
    }

    pub fn net(&self, s: &Hub) -> (String, String) {
        let (d, u) = s.network.as_ref().map(|n| (n.down, n.up)).unwrap_or((None, None));
        (
            self.loc.render(&LocalizedText::new("monitor.widget.value.down").arg("value", self.rate(d))),
            self.loc.render(&LocalizedText::new("monitor.widget.value.up").arg("value", self.rate(u))),
        )
    }

    /// 패널 타일의 큰 숫자, 짧은 설명, 최근 그래프.
    fn tile_metric(&self, m: Metric, s: &Hub, rings: &Rings) -> TileMetricVm {
        let (value, note) = match m {
            Metric::Network => self.net(s),
            Metric::Memory => {
                let of = |m: &crate::metrics::MemoryReading| {
                    format!("{} / {}", self.size(m.used_bytes), self.size(m.total_bytes))
                };
                (self.pct(percent(m, s)), s.memory.as_ref().map(of).unwrap_or_default())
            }
            Metric::Disk => {
                let free =
                    s.system_volume().map(|v| self.tra("monitor.disk.free", &[("size", &self.size(v.free_bytes))]));
                (self.value(m, s), free.unwrap_or_default())
            }
            Metric::Fan => (self.fan(s.fan()), String::new()),
            _ => (self.value(m, s), String::new()),
        };
        TileMetricVm {
            value: value.split_whitespace().collect::<Vec<_>>().join(" "),
            note: note.trim().to_string(),
            fraction: percent(m, s).map(|p| (p / 100.0).clamp(0.0, 1.0) as f32),
            // 천천히 바뀌는 비율은 고리로 보인다. 그래프는 늘 곧은 선이라 알려 주는 것이 없다.
            series: if matches!(m, Metric::Memory | Metric::Disk | Metric::Battery) { vec![] } else { rings.trend(m) },
            accent: match m {
                // 3번(주황)은 경고색과 비슷해 타일에는 쓰지 않는다.
                Metric::Cpu | Metric::Gpu | Metric::Temperature => 1,
                Metric::Battery | Metric::Network | Metric::Power => 2,
                Metric::Memory | Metric::Disk | Metric::Fan => 4,
            },
        }
    }

    fn tooltip(&self, m: Metric, s: &Hub) -> String {
        if m == Metric::Network {
            let (d, u) = self.net(s);
            return self.loc.render(
                &LocalizedText::new("monitor.widget.tooltip.network").arg("down", d.trim()).arg("up", u.trim()),
            );
        }
        let key = format!("monitor.widget.tooltip.{}", m.id());
        self.loc.render(&LocalizedText::new(key).arg("value", self.value(m, s).trim()))
    }
}

/// 이 기기에서 지표를 얻을 수 있는가.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Access {
    #[default]
    Ok,
    /// 하드웨어가 없다: 타일과 위젯을 숨긴다 (§7.3).
    Absent,
    /// 이유를 보인다.
    Blocked(LocalizedText),
}

pub type AccessMap = BTreeMap<Metric, Access>;

/// 표시할 위젯이 있는 지표 (하드웨어가 없는 지표의 위젯은 숨긴다).
pub fn visible(cfg: &MonitorConfig, access: &AccessMap) -> Vec<Metric> {
    cfg.enabled_widgets().into_iter().filter(|m| access.get(m) != Some(&Access::Absent)).collect()
}

/// 상태 항목 뷰 모델 (FR-MON-030, 031).
pub fn status_items(
    cfg: &MonitorConfig,
    s: &Hub,
    rings: &Rings,
    loc: &Localizer,
    access: &AccessMap,
) -> Vec<StatusItemVm> {
    let t = Text { loc, cfg };
    let metrics = visible(cfg, access);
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
            let (text, text2) = if m == Metric::Network { t.net(s) } else { (t.value(m, s), String::new()) };
            // 비율이 없는 지표는 글자로만 그린다.
            let style = match m {
                Metric::Network | Metric::Fan | Metric::Power => WidgetStyle::Text,
                _ => w.style,
            };
            StatusItemVm {
                id: format!("monitor.{}", m.id()),
                style,
                icon: format!("icon.monitor.{}", m.id()),
                text,
                text2,
                fraction: (style == WidgetStyle::Bar)
                    .then(|| pct.map(|p| (p.round() / 100.0).clamp(0.0, 1.0) as f32))
                    .flatten(),
                series: if style == WidgetStyle::Sparkline { rings.series(m) } else { Vec::new() },
                level: level(m, pct, &w),
                tooltip: t.tooltip(m, s),
                command: "monitor.detail.show".into(),
                args_json: serde_json::json!({ "metric": m.id() }).to_string(),
            }
        })
        .collect()
}

/// 결합 위젯: 두 줄에 나눠 담는다. 네트워크는 두 줄을 모두 쓴다(↓ 위, ↑ 아래).
fn combined(t: &Text, metrics: &[Metric], s: &Hub) -> StatusItemVm {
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
        lines[next].push(t.loc.render(&LocalizedText::new(key).arg("value", t.value(*m, s))));
        next = 1 - next;
        let l = level(*m, percent(*m, s), &t.cfg.widget(*m));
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
        args_json: String::new(),
    }
}

/// 위젯의 보조 클릭 메뉴 (FR-MON-034): 모양, 숨기기, 설정.
pub fn menus(cfg: &MonitorConfig, loc: &Localizer, access: &AccessMap) -> Vec<ActionsVm> {
    let t = Text { loc, cfg };
    let item = |label: String, command: &str, args: serde_json::Value, selected: bool| ActionVm {
        label,
        command: command.into(),
        args_json: args.to_string(),
        selected,
    };
    let hide =
        |m: Metric, label: String| item(label, "monitor.widget.toggle", serde_json::json!({ "metric": m.id() }), false);
    let settings = || {
        let args = serde_json::json!({ "path": "monitor" });
        item(loc.text("monitor.menu.settings"), "settings.window.open", args, false)
    };
    let metrics = visible(cfg, access);
    if cfg.layout == Layout::Combined && !metrics.is_empty() {
        let mut items: Vec<ActionVm> = metrics
            .into_iter()
            .map(|m| hide(m, loc.render(&LocalizedText::new("monitor.menu.hide_metric").arg("metric", t.metric(m)))))
            .collect();
        items.push(settings());
        return vec![ActionsVm { target: "monitor.combined".into(), on_tile: false, items, groups: Vec::new() }];
    }
    let menu = |m: Metric| {
        let mut items = Vec::new();
        if !matches!(m, Metric::Network | Metric::Fan | Metric::Power) {
            for (id, style) in
                [("text", WidgetStyle::Text), ("bar", WidgetStyle::Bar), ("sparkline", WidgetStyle::Sparkline)]
            {
                items.push(item(
                    loc.text(&format!("monitor.menu.style_{id}")),
                    "monitor.widget.set-style",
                    serde_json::json!({ "metric": m.id(), "style": id }),
                    cfg.widget(m).style == style,
                ));
            }
        }
        items.push(hide(m, loc.text("monitor.menu.hide")));
        items.push(settings());
        ActionsVm { target: format!("monitor.{}", m.id()), on_tile: false, items, groups: Vec::new() }
    };
    metrics.into_iter().map(menu).collect()
}

/// X 아이콘에 차례로 보일 값. 아직 못 읽었으면 없다 (FR-MNB-007).
/// 잔량과 충전 여부를 그대로 그린 배터리.
fn battery_icon(b: &x_pal::BatteryState) -> &'static str {
    match b.percent.unwrap_or(0.0) {
        _ if b.charging == Some(true) => "icon.power.battery.charging",
        p if p >= 88.0 => "icon.power.battery.100",
        p if p >= 63.0 => "icon.power.battery.75",
        p if p >= 38.0 => "icon.power.battery.50",
        p if p >= 13.0 => "icon.power.battery.25",
        _ => "icon.power.battery.0",
    }
}

pub fn cycle(cfg: &MonitorConfig, s: &Hub, loc: &Localizer, m: Metric) -> Option<CycleVm> {
    let t = Text { loc, cfg };
    let text = match m {
        Metric::Network => s.network.as_ref()?.down.map(|_| t.net(s).0)?,
        Metric::Fan => s.fan().map(|_| t.value(m, s))?,
        Metric::Power => s.power().first().map(|_| t.value(m, s))?,
        _ => percent(m, s).map(|_| t.value(m, s))?,
    };
    let text = text.split_whitespace().collect::<Vec<_>>().join("");
    let tone = match (level(m, percent(m, s), &cfg.widget(m)), m) {
        // 어댑터에 꽂혀 있으면 잔량이 낮아도 급하지 않다.
        (_, Metric::Battery) if s.battery.as_ref().is_some_and(|b| b.on_ac == Some(true)) => "ok",
        (Level::Critical, _) => "critical",
        (Level::Warning, _) => "warning",
        (_, Metric::Battery) => "ok",
        (_, Metric::Cpu) => "cyan",
        (_, Metric::Memory) => "purple",
        (_, Metric::Network) => "teal",
        (_, Metric::Gpu) => "pink",
        (_, Metric::Temperature | Metric::Fan) => "mint",
        (_, Metric::Power) => "yellow",
        (_, Metric::Disk) => "gray",
    };
    let icon = match &s.battery {
        Some(b) if m == Metric::Battery => battery_icon(b).to_string(),
        _ => format!("icon.monitor.{}", m.id()),
    };
    Some(CycleVm { icon, text, name: t.metric(m), tone: tone.into() })
}

fn tile_id(m: Metric) -> String {
    format!("monitor.{}", m.id())
}

/// 지표마다 하나씩 선언한다 (FR-CMD-061).
pub fn tile_specs() -> Vec<TileSpec> {
    let spec = |m: Metric| {
        TileSpec::new(
            tile_id(m),
            LocalizedText::new(format!("monitor.metric.{}", m.id())),
            format!("icon.monitor.{}", m.id()),
            "monitor.detail.show",
        )
        .args(serde_json::json!({ "metric": m.id() }))
        .with_detail()
    };
    Metric::ALL.into_iter().map(spec).collect()
}

/// 대시보드 타일 (FR-MON-041, 042). 값을 얻을 수 없는 지표는 이유를 보이거나 숨긴다 (§7.3).
pub fn tiles(cfg: &MonitorConfig, s: &Hub, rings: &Rings, loc: &Localizer, access: &AccessMap) -> Vec<TileUpdate> {
    let t = Text { loc, cfg };
    let mut out = Vec::new();
    for m in cfg.tiles.order.iter().copied().filter(|m| !cfg.tiles.hidden.contains(m)) {
        let mut metric = None;
        let (subtitle, state) = match access.get(&m) {
            Some(Access::Absent) => continue,
            Some(Access::Blocked(_)) if !cfg.tiles.show_unavailable => continue,
            Some(Access::Blocked(reason)) => (loc.render(reason), TileState::Unavailable),
            _ => {
                let subtitle = if m == Metric::Network {
                    let (d, u) = t.net(s);
                    format!("{}  {}", d.trim(), u.trim())
                } else if m == Metric::Fan {
                    t.fan(s.fan())
                } else {
                    t.value(m, s).trim().to_string()
                };
                metric = Some(t.tile_metric(m, s, rings));
                let l = level(m, percent(m, s), &cfg.widget(m));
                (subtitle, if l == Level::Normal { TileState::On } else { TileState::Attention })
            }
        };
        out.push(TileUpdate { metric, ..TileUpdate::new(tile_id(m), subtitle, state) });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_mon_035_levels() {
        let w = |warn, critical| Widget { enabled: true, style: WidgetStyle::Text, warn, critical };
        assert_eq!(level(Metric::Cpu, Some(95.0), &w(70.0, 90.0)), Level::Critical);
        assert_eq!(level(Metric::Cpu, Some(75.0), &w(70.0, 90.0)), Level::Warning);
        assert_eq!(level(Metric::Cpu, Some(75.0), &w(0.0, 0.0)), Level::Normal, "0이면 끔");
        assert_eq!(level(Metric::Cpu, None, &w(70.0, 90.0)), Level::Normal);
        assert_eq!(level(Metric::Battery, Some(8.0), &w(20.0, 10.0)), Level::Critical);
        assert_eq!(level(Metric::Battery, Some(60.0), &w(20.0, 10.0)), Level::Normal);
    }

    #[test]
    fn fr_mon_036_units() {
        let loc = Localizer::new(x_i18n::Catalog::builtin(), x_i18n::Lang::En);
        let cfg = |t: &str| MonitorConfig::parse(&toml::from_str(t).unwrap()).unwrap();
        let c = cfg("");
        let t = Text { loc: &loc, cfg: &c };
        assert_eq!(t.temp(Some(50.0)), " 50°");
        assert_eq!((t.fan(Some(0.0)), t.fan(Some(1444.0)), t.fan(None)), ("Stopped".into(), "1440".into(), "—".into()));
        assert_eq!(t.temp(None).chars().count(), 4, "값 없음도 폭이 같다 (FR-MON-033)");
        let f = cfg("[units]\ntemperature = \"fahrenheit\"\nnetwork = \"bits\"\n");
        let t = Text { loc: &loc, cfg: &f };
        assert_eq!(t.temp(Some(50.0)), "122°");
        assert_eq!(t.rate(Some(1_000_000.0)), "8.0Mb");
    }

    /// 큰 숫자와 그래프에 쓸 값. 비율이 아닌 지표의 그래프는 최근 최댓값에 맞춘다.
    #[test]
    fn fr_mon_041_tiles_carry_numbers_and_trends() {
        let mut rings = Rings::default();
        rings.raw.insert(Metric::Network, VecDeque::from([50.0, 200.0, 100.0]));
        rings.raw.insert(Metric::Fan, VecDeque::from([0.0, 0.0]));
        assert_eq!(rings.trend(Metric::Network), [0.25, 1.0, 0.5]);
        assert_eq!(rings.trend(Metric::Fan), [0.0, 0.0], "멈춘 팬은 바닥에 붙는다");
        let loc = Localizer::new(x_i18n::Catalog::builtin(), x_i18n::Lang::Ko);
        let v = tiles(&MonitorConfig::default(), &Hub::default(), &rings, &loc, &AccessMap::new());
        let of = |id: &str| v.iter().find(|t| t.id == id).unwrap().metric.clone().unwrap();
        assert_eq!(of("monitor.network").series.len(), 3);
        assert_eq!(
            (of("monitor.cpu").fraction, of("monitor.cpu").value.as_str()),
            (None, "—"),
            "값이 없으면 0으로 보이지 않는다"
        );
    }

    #[test]
    fn fr_mon_042_tile_order_and_visibility() {
        let loc = Localizer::new(x_i18n::Catalog::builtin(), x_i18n::Lang::Ko);
        let mut access = AccessMap::new();
        access.insert(Metric::Fan, Access::Absent);
        access.insert(Metric::Gpu, Access::Blocked("pal.sensors.unsupported".into()));
        let ids = |c: &MonitorConfig| -> Vec<String> {
            tiles(c, &Hub::default(), &Rings::default(), &loc, &access).into_iter().map(|t| t.id).collect()
        };
        let c = MonitorConfig::parse(
            &toml::from_str("[tiles]\norder = [\"gpu\", \"network\"]\nhidden = [\"cpu\"]\n").unwrap(),
        )
        .unwrap();
        let v = ids(&c);
        assert_eq!(&v[..2], ["monitor.gpu", "monitor.network"]);
        assert!(!v.contains(&"monitor.cpu".to_string()) && !v.contains(&"monitor.fan".to_string()));
        let mut c = c;
        c.tiles.show_unavailable = false;
        assert!(!ids(&c).contains(&"monitor.gpu".to_string()));
    }
}
