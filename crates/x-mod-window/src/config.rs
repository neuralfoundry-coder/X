//! `[window]` 설정 (specs/02 §6).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Deserialize;
use x_pal::input::Mods;
use x_pal::{DisplayId, FrameOrder};

use crate::geom::{Gaps, GridSpan, parse_fraction};

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawAlign {
    max_windows: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawConfig {
    gap: Option<i64>,
    gap_outer: Option<i64>,
    ignore: Vec<String>,
    align: RawAlign,
    snap: RawSnap,
    drag: RawDrag,
    preview: RawPreview,
    animation: RawAnimation,
    radial: RawRadial,
    modifier_drag: RawModifierDrag,
    layout: RawLayout,
    zone_set: Vec<ZoneSet>,
    rule: Vec<Rule>,
    quirk: BTreeMap<String, RawQuirk>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawDrag {
    enabled: Option<bool>,
    native: Option<String>,
    edge: Option<i64>,
    corner: Option<i64>,
    edges: BTreeMap<String, String>,
    zone_modifier: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawPreview {
    motion: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawAnimation {
    enabled: bool,
    duration_ms: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawRadial {
    dead_zone: Option<i64>,
    items: BTreeMap<String, String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawModifierDrag {
    enabled: bool,
    modifier: Option<String>,
    ignore: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawLayout {
    launch: Option<bool>,
    launch_timeout_s: Option<i64>,
    remember_per_display: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawSnap {
    cycle: Option<Vec<String>>,
    cross_display: bool,
    restore_on_drag: Option<bool>,
    almost_maximize: Option<toml::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawQuirk {
    flags: Vec<String>,
}

/// 보정 표 한 줄 (§8.5). `size-twice`는 실행기가 모든 앱에 하는 한 번 재시도와 같다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quirk {
    pub no_resize: bool,
    pub settle_ms: u64,
    pub order: FrameOrder,
    pub no_drag: bool,
}

impl Quirk {
    fn parse(flags: &[String]) -> Self {
        let mut out = Quirk::default();
        for f in flags {
            match f.as_str() {
                "no-resize" => out.no_resize = true,
                "no-drag" => out.no_drag = true,
                "position-last" => out.order = FrameOrder::PositionLast,
                f => {
                    if let Some(ms) = f.strip_prefix("settle-ms=") {
                        out.settle_ms = ms.parse::<u64>().unwrap_or(0).min(2000);
                    }
                }
            }
        }
        out
    }
}

/// 서명된 호환 표에 실려 온 보정 (FR-WIN-080). `{앱: [플래그]}`.
pub const QUIRKS_SIGNAL: &str = "compat.window.quirks";

/// 앱에 내장한 보정 표. 받은 표, 사용자 값의 순서로 덮는다.
const BUILTIN_QUIRKS: &str = include_str!("quirks.toml");

/// 표를 읽는다. 한 줄이 잘못돼도 나머지는 쓴다.
pub fn parse_quirks(src: &str) -> HashMap<String, Quirk> {
    let t: toml::Table = src.parse().unwrap_or_default();
    t.into_iter()
        .filter_map(|(app, v)| {
            v.try_into::<RawQuirk>().ok().map(|q| (app.to_ascii_lowercase(), Quirk::parse(&q.flags)))
        })
        .collect()
}

/// OS 자체 타일링과의 관계 (FR-WIN-038).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NativeChoice {
    #[default]
    Ask,
    X,
    Os,
}

/// 드래그 스냅 설정. 변별 값은 `window.snap.<이름>`의 이름, `thirds`, `quarters`, `none`이다.
#[derive(Clone, Debug, PartialEq)]
pub struct DragConfig {
    pub enabled: bool,
    pub native: NativeChoice,
    pub edge: i32,
    pub corner: i32,
    pub top: String,
    pub left: String,
    pub right: String,
    pub bottom: String,
    pub corners: String,
    pub zone_modifier: Mods,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MotionPref {
    #[default]
    System,
    Full,
    Reduced,
}

impl MotionPref {
    pub fn as_str(self) -> &'static str {
        match self {
            MotionPref::System => "system",
            MotionPref::Full => "full",
            MotionPref::Reduced => "reduced",
        }
    }
}

/// 구역 세트 (FR-WIN-060). 영역은 `[시작 열, 시작 행, 열 수, 행 수]`이고 0부터 센다.
#[derive(Clone, Debug, PartialEq, Deserialize, serde::Serialize)]
pub struct ZoneSet {
    pub name: String,
    pub columns: u8,
    pub rows: u8,
    pub zones: Vec<[u8; 4]>,
}

impl ZoneSet {
    pub const MAX_COLUMNS: u8 = 24;
    pub const MAX_ROWS: u8 = 12;
    /// 겹침을 허용하므로 칸 수보다 많을 수 있지만 표 크기는 제한한다.
    pub const MAX_ZONES: usize = 64;

    pub fn is_valid(&self) -> bool {
        !self.name.trim().is_empty()
            && self.name.chars().count() <= 64
            && (1..=Self::MAX_COLUMNS).contains(&self.columns)
            && (1..=Self::MAX_ROWS).contains(&self.rows)
            && (1..=Self::MAX_ZONES).contains(&self.zones.len())
            && self.spans().all(|g| g.is_valid())
    }

    pub fn spans(&self) -> impl Iterator<Item = GridSpan> + '_ {
        self.zones.iter().map(|z| GridSpan::new(self.columns, self.rows, z[0], z[1], z[2], z[3]))
    }

    pub fn span(&self, index: usize) -> Option<GridSpan> {
        self.spans().nth(index)
    }
}

/// 앱별 규칙 (FR-WIN-065).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Rule {
    pub app: String,
    /// 창 제목 패턴. `*`는 아무 글자나 된다. 없으면 모든 창.
    #[serde(default)]
    pub title: Option<String>,
    /// 스냅 이름이나 `zone:<번호>`.
    pub place: String,
    /// `primary`, `builtin` 또는 디스플레이 식별자. 없으면 창이 있는 디스플레이.
    #[serde(default)]
    pub display: Option<String>,
}

/// 방사형 메뉴의 방향. 오른쪽에서 시계 방향이고 셸의 구역 번호와 같다.
pub const DIRECTIONS: [(&str, &str); 8] = [
    ("right", "window.snap.right-half"),
    ("down_right", "window.snap.bottom-right"),
    ("down", "window.snap.center"),
    ("down_left", "window.snap.bottom-left"),
    ("left", "window.snap.left-half"),
    ("up_left", "window.snap.top-left"),
    ("up", "window.snap.maximize"),
    ("up_right", "window.snap.top-right"),
];

/// 해석한 설정.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowConfig {
    pub gaps: Gaps,
    /// 한 번에 정렬할 창(앱별이면 앱)의 수. 0이면 모두 (FR-WIN-091).
    pub align_max: usize,
    /// 설정 파일의 제외 목록.
    pub ignore: BTreeSet<String>,
    /// 순환 크기 (분자, 분모). 비어 있으면 순환하지 않는다.
    pub cycle: Vec<(u8, u8)>,
    pub cross_display: bool,
    pub restore_on_drag: bool,
    /// 거의 최대화 비율 (0.5–0.99).
    pub almost_maximize: f32,
    pub drag: DragConfig,
    pub motion: MotionPref,
    /// 창 이동 애니메이션 시간. `None`이면 끔 (FR-WIN-016).
    pub animation_ms: Option<u64>,
    pub radial_dead_zone: i32,
    /// [`DIRECTIONS`] 순서의 커맨드. 빈 문자열은 빈 방향.
    pub radial_items: [String; 8],
    /// 수식키 드래그의 조합. `None`이면 끔.
    pub modifier_drag: Option<Mods>,
    pub modifier_ignore: Vec<String>,
    pub layout_launch: bool,
    pub launch_timeout_s: u64,
    pub remember_per_display: bool,
    pub zone_sets: Vec<ZoneSet>,
    pub rules: Vec<Rule>,
    /// 앱 식별자는 소문자로 맞춘다.
    pub quirks: HashMap<String, Quirk>,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            align_max: 9,
            gaps: Gaps::default(),
            ignore: BTreeSet::new(),
            cycle: vec![(1, 2), (2, 3), (1, 3)],
            cross_display: false,
            restore_on_drag: true,
            almost_maximize: 0.9,
            drag: DragConfig {
                enabled: true,
                native: NativeChoice::Ask,
                edge: 6,
                corner: 96,
                top: "maximize".into(),
                left: "left-half".into(),
                right: "right-half".into(),
                bottom: "thirds".into(),
                corners: "quarters".into(),
                zone_modifier: Mods::SHIFT,
            },
            motion: MotionPref::System,
            animation_ms: None,
            radial_dead_zone: 24,
            radial_items: DIRECTIONS.map(|(_, c)| c.to_string()),
            modifier_drag: None,
            modifier_ignore: Vec::new(),
            layout_launch: true,
            launch_timeout_s: 10,
            remember_per_display: true,
            zone_sets: Vec::new(),
            rules: Vec::new(),
            quirks: parse_quirks(BUILTIN_QUIRKS),
        }
    }
}

fn parse_ratio(v: &toml::Value) -> Option<f32> {
    let pct = match v {
        toml::Value::String(s) => s.trim().trim_end_matches('%').trim().parse::<f64>().ok()?,
        toml::Value::Integer(i) => *i as f64,
        toml::Value::Float(f) if *f <= 1.0 => *f * 100.0,
        toml::Value::Float(f) => *f,
        _ => return None,
    };
    Some((pct.clamp(50.0, 99.0) / 100.0) as f32)
}

impl WindowConfig {
    /// 잘못된 값은 기본값이나 허용 범위로 맞춘다. 설정 검증은 설정 계층이 먼저 한다.
    pub fn from_toml(v: &toml::Value) -> Self {
        Self::with_quirks(v, None)
    }

    pub fn with_quirks(v: &toml::Value, remote: Option<serde_json::Value>) -> Self {
        let raw: RawConfig = v.clone().try_into().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "window 설정을 읽지 못해 기본값을 쓴다");
            RawConfig::default()
        });
        let d = Self::default();
        let inner = raw.gap.unwrap_or(0).clamp(0, 64) as i32;
        let outer = raw.gap_outer.map(|g| g.clamp(0, 64) as i32).unwrap_or(inner);
        let cycle = match raw.snap.cycle {
            None => d.cycle,
            Some(list) => list.iter().filter_map(|s| parse_fraction(s)).take(5).collect(),
        };
        let almost_maximize = raw.snap.almost_maximize.as_ref().and_then(parse_ratio).unwrap_or(d.almost_maximize);
        let mut quirks = d.quirks;
        let remote: HashMap<String, Vec<String>> =
            remote.and_then(|r| serde_json::from_value(r).ok()).unwrap_or_default();
        for (app, flags) in remote {
            quirks.insert(app.to_ascii_lowercase(), Quirk::parse(&flags));
        }
        for (app, q) in raw.quirk {
            quirks.insert(app.to_ascii_lowercase(), Quirk::parse(&q.flags));
        }
        let mut edges = raw.drag.edges;
        let mut edge = |name: &str, default: String| {
            edges.remove(name).filter(|v| crate::zones::is_edge_value(name, v)).unwrap_or(default)
        };
        let drag = DragConfig {
            enabled: raw.drag.enabled.unwrap_or(d.drag.enabled),
            native: match raw.drag.native.as_deref() {
                Some("x") => NativeChoice::X,
                Some("os") => NativeChoice::Os,
                _ => NativeChoice::Ask,
            },
            edge: raw.drag.edge.map_or(d.drag.edge, |v| v.clamp(2, 40) as i32),
            corner: raw.drag.corner.map_or(d.drag.corner, |v| v.clamp(32, 256) as i32),
            top: edge("top", d.drag.top),
            left: edge("left", d.drag.left),
            right: edge("right", d.drag.right),
            bottom: edge("bottom", d.drag.bottom),
            corners: edge("corners", d.drag.corners),
            zone_modifier: raw.drag.zone_modifier.as_deref().and_then(parse_mods).unwrap_or(d.drag.zone_modifier),
        };
        let mut radial_items = d.radial_items;
        for ((name, _), slot) in DIRECTIONS.iter().zip(radial_items.iter_mut()) {
            if let Some(c) = raw.radial.items.get(*name) {
                *slot = c.trim().to_string();
            }
        }
        Self {
            align_max: raw.align.max_windows.map_or(d.align_max, |n| n.clamp(0, 50) as usize),
            gaps: Gaps { inner, outer },
            ignore: raw.ignore.into_iter().collect(),
            cycle,
            cross_display: raw.snap.cross_display,
            restore_on_drag: raw.snap.restore_on_drag.unwrap_or(true),
            almost_maximize,
            drag,
            motion: match raw.preview.motion.as_deref() {
                Some("full") => MotionPref::Full,
                Some("reduced") => MotionPref::Reduced,
                _ => MotionPref::System,
            },
            animation_ms: raw
                .animation
                .enabled
                .then(|| raw.animation.duration_ms.map_or(120, |v| v.clamp(60, 300) as u64)),
            radial_dead_zone: raw.radial.dead_zone.map_or(d.radial_dead_zone, |v| v.clamp(12, 64) as i32),
            radial_items,
            modifier_drag: raw
                .modifier_drag
                .enabled
                .then(|| parse_mods(raw.modifier_drag.modifier.as_deref().unwrap_or("Mod")))
                .flatten(),
            modifier_ignore: raw.modifier_drag.ignore,
            layout_launch: raw.layout.launch.unwrap_or(true),
            launch_timeout_s: raw.layout.launch_timeout_s.map_or(10, |v| v.clamp(3, 60) as u64),
            remember_per_display: raw.layout.remember_per_display.unwrap_or(true),
            zone_sets: raw.zone_set.into_iter().filter(ZoneSet::is_valid).collect(),
            rules: raw.rule,
            quirks,
        }
    }

    pub fn quirk(&self, app: &str) -> Quirk {
        self.quirks.get(&app.to_ascii_lowercase()).copied().unwrap_or_default()
    }

    pub fn zone_set(&self, name: &str) -> Option<&ZoneSet> {
        self.zone_sets.iter().find(|s| s.name == name)
    }

    /// 디스플레이의 활성 세트. 고른 적이 없고 세트가 하나뿐이면 그것이고, 빈 이름은 꺼 둔 것이다.
    /// 커맨드와 드래그 표가 함께 쓴다 (FR-WIN-040, 063).
    pub fn active_zone_set(&self, active: &HashMap<DisplayId, String>, id: &DisplayId) -> Option<&ZoneSet> {
        let only = self.zone_sets.first().filter(|_| self.zone_sets.len() == 1);
        match active.get(id) {
            Some(n) if n.is_empty() => None,
            Some(n) => self.zone_set(n).or(only),
            None => only,
        }
    }

    /// 창 이벤트나 훅을 계속 구독해야 하는가 (§8.1 "로드").
    pub fn needs_watch(&self) -> bool {
        self.drag.enabled || self.modifier_drag.is_some() || !self.rules.is_empty() || self.remember_per_display
    }
}

/// `Mod`, `Ctrl+Alt`, `shift` 같은 수식키 조합. 키가 섞여 있거나 비어 있으면 `None`.
pub fn parse_mods(s: &str) -> Option<Mods> {
    let mut m = Mods::NONE;
    for p in s.split('+') {
        m = m | match p.trim().to_ascii_lowercase().as_str() {
            // specs/00의 `Mod`는 모든 OS에서 Ctrl+Alt다.
            "mod" => Mods::CTRL | Mods::ALT,
            "mod2" => Mods::CTRL | Mods::ALT | Mods::SHIFT,
            "cmd" | "command" | "super" | "win" => Mods::CMD,
            "ctrl" | "control" => Mods::CTRL,
            "alt" | "option" | "opt" => Mods::ALT,
            "shift" => Mods::SHIFT,
            _ => return None,
        };
    }
    Some(m)
}

/// `*`가 있는 제목 패턴. 대소문자를 가리지 않고 전체가 맞아야 한다.
pub fn title_matches(pattern: &str, title: &str) -> bool {
    let (p, t) = (pattern.to_lowercase(), title.to_lowercase());
    let mut parts = p.split('*');
    let Some(mut rest) = t.strip_prefix(parts.next().unwrap_or("")) else { return false };
    let mut parts: Vec<&str> = parts.collect();
    let Some(last) = parts.pop() else { return rest.is_empty() };
    for part in parts {
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_parsing() {
        let c = WindowConfig::from_toml(&toml::Value::Table(Default::default()));
        assert_eq!(c, WindowConfig::default());
        let v: toml::Value = toml::from_str(
            r#"
            gap = 8
            ignore = ["com.example.game"]
            [snap]
            cycle = ["1/2", "3/4", "9/10"]
            almost_maximize = "80%"
            [quirk."com.example.term"]
            flags = ["size-twice", "no-resize", "settle-ms=50"]
            "#,
        )
        .unwrap();
        let c = WindowConfig::from_toml(&v);
        assert_eq!(c.gaps, Gaps { inner: 8, outer: 8 });
        assert_eq!(c.cycle, vec![(1, 2), (3, 4)]);
        assert!((c.almost_maximize - 0.8).abs() < 1e-6);
        assert!(c.ignore.contains("com.example.game"));
        assert_eq!(c.quirk("com.example.Term"), Quirk { no_resize: true, settle_ms: 50, ..Default::default() });
    }

    /// FR-WIN-080: 내장 표를 읽고, 사용자 값이 우선하고, 모르는 플래그는 건너뛴다.
    #[test]
    fn fr_win_080_quirk_table_merges_user_over_builtin() {
        assert!(BUILTIN_QUIRKS.parse::<toml::Table>().is_ok(), "내장 표는 올바른 TOML이다");
        let q = parse_quirks("[\"com.A.b\"]\nflags=[\"position-last\",\"no-drag\",\"??\"]\n[bad]\nflags=3");
        assert_eq!(q.len(), 1);
        assert_eq!(q["com.a.b"], Quirk { order: FrameOrder::PositionLast, no_drag: true, ..Default::default() });
        let mut c = WindowConfig { quirks: q, ..Default::default() };
        assert!(c.quirk("COM.a.B").no_drag);
        let user: toml::Value = toml::from_str("[quirk.\"com.x\"]\nflags=[\"no-drag\"]").unwrap();
        let remote = serde_json::json!({"com.X": ["position-last"], "com.Y": ["position-last"]});
        let r = WindowConfig::with_quirks(&user, Some(remote));
        assert_eq!(r.quirk("com.x"), Quirk::parse(&["no-drag".into()]), "사용자 값이 받은 표보다 먼저다");
        assert_eq!(r.quirk("com.y"), Quirk::parse(&["position-last".into()]));
        c.quirks.insert("com.a.b".into(), Quirk::parse(&["settle-ms=99999".into()]));
        assert_eq!(c.quirk("com.a.b"), Quirk { settle_ms: 2000, ..Default::default() });
    }

    #[test]
    fn section_six_values_are_clamped_and_validated() {
        let v: toml::Value = toml::from_str(
            r#"
            drag = { edge = 1, corner = 999, native = "x", zone_modifier = "alt", edges = { top = "none", left = "bogus", bottom = "maximize" } }
            animation = { enabled = true, duration_ms = 5 }
            radial = { dead_zone = 1, items = { up = "window.display.next", down = "" } }
            modifier_drag = { enabled = true, modifier = "Cmd+Shift" }
            layout = { launch_timeout_s = 1 }
            zone_set = [
              { name = "ok", columns = 4, rows = 1, zones = [[0, 0, 1, 1], [1, 0, 3, 1]] },
              { name = "넘침", columns = 4, rows = 1, zones = [[3, 0, 2, 1]] },
              { name = "큼", columns = 25, rows = 1, zones = [[0, 0, 1, 1]] },
            ]
            "#,
        )
        .unwrap();
        let c = WindowConfig::from_toml(&v);
        assert_eq!((c.drag.edge, c.drag.corner, c.drag.native), (2, 256, NativeChoice::X));
        assert_eq!(
            (c.drag.top.as_str(), c.drag.left.as_str(), c.drag.bottom.as_str()),
            ("none", "left-half", "maximize")
        );
        assert_eq!(c.drag.zone_modifier, Mods::ALT);
        assert_eq!(c.animation_ms, Some(60));
        assert_eq!(c.radial_dead_zone, 12);
        assert_eq!((c.radial_items[6].as_str(), c.radial_items[2].as_str()), ("window.display.next", ""));
        assert_eq!(c.modifier_drag, Some(Mods::CMD | Mods::SHIFT));
        assert_eq!(c.launch_timeout_s, 3);
        assert_eq!(c.zone_sets.iter().map(|z| z.name.as_str()).collect::<Vec<_>>(), ["ok"]);
        assert_eq!(parse_mods("Mod+K"), None);
        assert_eq!(parse_mods(""), None);
    }

    #[test]
    fn title_patterns() {
        for (p, t, want) in [
            ("보고서*", "보고서 - 3월", true),
            ("*Inbox*", "mail — inbox (3)", true),
            ("a*b*c", "aXXbYYc", true),
            ("a*b*c", "aXXcYYb", false),
            ("exact", "exactly", false),
            ("ab*b", "ab", false),
            ("*", "", true),
        ] {
            assert_eq!(title_matches(p, t), want, "{p} / {t}");
        }
    }

    proptest::proptest! {
        /// 임의의 패턴·제목에서 패닉하지 않고, 제목의 어느 두 조각을 `*`로 이어도 맞는다.
        #[test]
        fn title_pattern_never_panics(any in ".{0,20}", p in "[a-c*가]{0,10}", t in "[a-z ]{0,20}", cut in 0usize..20) {
            title_matches(&p, &any);
            title_matches(&any, &t);
            let cut = cut.min(t.len());
            let pat = format!("{}*{}", &t[..cut], &t[cut..]);
            proptest::prop_assert!(title_matches(&pat, &t));
        }
    }
}
