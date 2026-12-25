//! `[menubar]` 설정 (specs/03 §6). 범위를 벗어난 값은 기본값으로 바꾼다.

use std::time::Duration;

use serde::Deserialize;
use x_core::args::parse_duration;
use x_pal::{ItemKey, Zone};

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Raw {
    manage_others: Option<bool>,
    mode: Option<String>,
    new_item_section: Option<String>,
    allow_unverified_os: Option<bool>,
    pin_order: Option<bool>,
    own: RawOwn,
    reveal: RawReveal,
    bar: RawBar,
    appearance: RawAppearance,
    items: Vec<RawItem>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawOwn {
    collapsed: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawReveal {
    on_click: Option<bool>,
    on_hover: Option<bool>,
    hover_delay_ms: Option<i64>,
    on_scroll: Option<bool>,
    rehide_after: Option<String>,
    rehide_on_app_switch: Option<bool>,
    always_hidden_modifier: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawBar {
    r#use: Option<String>,
    show_images: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawAppearance {
    enabled: Option<bool>,
    tint: Option<toml::Value>,
    opacity: Option<toml::Value>,
    shape: Option<String>,
    border: RawBorder,
    shadow: Option<bool>,
    item_spacing: Option<toml::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawBorder {
    color: Option<String>,
    width: Option<toml::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawItem {
    app: String,
    item: String,
    section: String,
    position: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// 구분선 하나. 구역은 사용자가 ⌘-드래그로 정하고 OS가 기억한다.
    #[default]
    Simple,
    /// 항목마다 구역을 배정한다. 항상 숨김을 포함한다.
    Sections,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Modifier {
    #[default]
    Alt,
    Shift,
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BarUse {
    Always,
    #[default]
    Notch,
    Never,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shape {
    #[default]
    Full,
    Split,
    Rounded,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reveal {
    pub on_click: bool,
    pub on_hover: bool,
    pub hover_delay: Duration,
    pub on_scroll: bool,
    /// `None`이면 자동으로 숨기지 않는다.
    pub rehide_after: Option<Duration>,
    pub rehide_on_app_switch: bool,
    pub always_modifier: Modifier,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Appearance {
    pub enabled: bool,
    pub tint: Vec<String>,
    pub opacity: f32,
    pub shape: Shape,
    pub border_color: String,
    pub border_width: f32,
    pub shadow: bool,
    /// `None`은 OS 기본값.
    pub item_spacing: Option<i32>,
}

/// 항목별 배정 (`[[menubar.items]]`).
#[derive(Clone, Debug, PartialEq)]
pub struct Assignment {
    pub key: ItemKey,
    pub zone: Zone,
    pub position: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub manage_others: bool,
    pub mode: Mode,
    pub new_item: Zone,
    pub allow_unverified: bool,
    /// 저장한 순서를 고정한다 (FR-MNB-057).
    pub pin_order: bool,
    pub own_collapsed: bool,
    pub reveal: Reveal,
    pub bar_use: BarUse,
    pub show_images: bool,
    pub appearance: Appearance,
    pub items: Vec<Assignment>,
}

pub fn zone_from(s: &str) -> Option<Zone> {
    Some(match s {
        "shown" => Zone::Shown,
        "hidden" => Zone::Hidden,
        "always-hidden" => Zone::AlwaysHidden,
        _ => return None,
    })
}

pub fn zone_id(z: Zone) -> &'static str {
    match z {
        Zone::Shown => "shown",
        Zone::Hidden => "hidden",
        Zone::AlwaysHidden => "always-hidden",
    }
}

fn color(s: &str) -> Option<String> {
    let h = s.strip_prefix('#')?;
    (h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_ascii_uppercase())
}

fn number(v: &Option<toml::Value>) -> Option<f64> {
    match v {
        Some(toml::Value::Integer(i)) => Some(*i as f64),
        Some(toml::Value::Float(f)) => Some(*f),
        _ => None,
    }
}

fn in_range(v: Option<f64>, lo: f64, hi: f64, default: f64) -> f32 {
    v.filter(|n| (lo..=hi).contains(n)).unwrap_or(default) as f32
}

impl Config {
    pub fn parse(v: &toml::Value) -> Self {
        // 한 항목의 타입이 틀려도 나머지는 살린다: 설정 층이 이미 검사하므로 여기서는 기본값으로만 물러난다.
        let r: Raw = v.clone().try_into().unwrap_or_default();
        let rehide =
            r.reveal.rehide_after.as_deref().and_then(parse_duration).filter(|s| (0..=600).contains(s)).unwrap_or(10);
        let tint: Vec<String> = match &r.appearance.tint {
            Some(toml::Value::String(s)) => color(s).into_iter().collect(),
            Some(toml::Value::Array(a)) => a.iter().filter_map(|c| c.as_str().and_then(color)).take(2).collect(),
            _ => Vec::new(),
        };
        let mut items: Vec<Assignment> = Vec::new();
        for i in &r.items {
            let (Some(zone), false, false) = (zone_from(&i.section), i.app.is_empty(), i.item.is_empty()) else {
                continue;
            };
            let key = ItemKey::new(&i.app, &i.item);
            // 같은 항목이 두 번 있으면 나중 것이 이긴다.
            items.retain(|a| a.key != key);
            items.push(Assignment { key, zone, position: i.position.and_then(|p| u32::try_from(p).ok()) });
        }
        Self {
            manage_others: r.manage_others.unwrap_or(false),
            mode: if r.mode.as_deref() == Some("sections") { Mode::Sections } else { Mode::Simple },
            new_item: if r.new_item_section.as_deref() == Some("hidden") { Zone::Hidden } else { Zone::Shown },
            allow_unverified: r.allow_unverified_os.unwrap_or(false),
            pin_order: r.pin_order.unwrap_or(false),
            own_collapsed: r.own.collapsed.unwrap_or(false),
            reveal: Reveal {
                on_click: r.reveal.on_click.unwrap_or(true),
                on_hover: r.reveal.on_hover.unwrap_or(false),
                hover_delay: Duration::from_millis(
                    r.reveal.hover_delay_ms.filter(|m| (0..=2000).contains(m)).unwrap_or(200) as u64,
                ),
                on_scroll: r.reveal.on_scroll.unwrap_or(false),
                rehide_after: (rehide > 0).then(|| Duration::from_secs(rehide as u64)),
                rehide_on_app_switch: r.reveal.rehide_on_app_switch.unwrap_or(true),
                always_modifier: match r.reveal.always_hidden_modifier.as_deref() {
                    Some("shift") => Modifier::Shift,
                    Some("none") => Modifier::None,
                    _ => Modifier::Alt,
                },
            },
            bar_use: match r.bar.r#use.as_deref() {
                Some("always") => BarUse::Always,
                Some("never") => BarUse::Never,
                _ => BarUse::Notch,
            },
            show_images: r.bar.show_images.unwrap_or(false),
            appearance: Appearance {
                enabled: r.appearance.enabled.unwrap_or(false),
                tint: if tint.is_empty() { vec!["#1E1E2E".into()] } else { tint },
                opacity: in_range(number(&r.appearance.opacity), 0.0, 1.0, 0.6),
                shape: match r.appearance.shape.as_deref() {
                    Some("split") => Shape::Split,
                    Some("rounded") => Shape::Rounded,
                    _ => Shape::Full,
                },
                border_color: r.appearance.border.color.as_deref().and_then(color).unwrap_or("#FFFFFF".into()),
                border_width: in_range(number(&r.appearance.border.width), 0.0, 3.0, 0.0),
                shadow: r.appearance.shadow.unwrap_or(false),
                item_spacing: match &r.appearance.item_spacing {
                    Some(toml::Value::Integer(i)) if (0..=24).contains(i) => Some(*i as i32),
                    _ => None,
                },
            },
            items,
        }
    }

    pub fn assigned(&self, key: &ItemKey) -> Option<&Assignment> {
        self.items.iter().find(|a| a.key == *key)
    }
}

/// `menubar.items`에 쓸 TOML 값.
pub fn items_toml(items: &[Assignment]) -> String {
    let rows = items
        .iter()
        .map(|a| {
            let mut t = toml::Table::new();
            t.insert("app".into(), a.key.app.clone().into());
            t.insert("item".into(), a.key.item.clone().into());
            t.insert("section".into(), zone_id(a.zone).into());
            if let Some(p) = a.position {
                t.insert("position".into(), i64::from(p).into());
            }
            toml::Value::Table(t)
        })
        .collect();
    toml::Value::Array(rows).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(s: &str) -> Config {
        Config::parse(&toml::Value::Table(toml::from_str(s).unwrap()))
    }

    #[test]
    fn defaults_match_spec() {
        let c = cfg("");
        assert!(!c.manage_others && !c.pin_order && !c.show_images && !c.appearance.enabled);
        assert_eq!((c.mode, c.new_item, c.bar_use), (Mode::Simple, Zone::Shown, BarUse::Notch));
        assert_eq!(c.reveal.rehide_after, Some(Duration::from_secs(10)));
        assert_eq!(c.reveal.hover_delay, Duration::from_millis(200));
        assert!(c.reveal.on_click && !c.reveal.on_hover && !c.reveal.on_scroll && c.reveal.rehide_on_app_switch);
    }

    #[test]
    fn out_of_range_values_fall_back() {
        let c =
            cfg("[reveal]\nrehide_after='0s'\nhover_delay_ms=9999\n[appearance]\nopacity=7\ntint=['#112233','bad']\n\
             item_spacing=99\nborder={color='red',width=2}");
        assert_eq!(c.reveal.rehide_after, None);
        assert_eq!(c.reveal.hover_delay, Duration::from_millis(200));
        assert_eq!(c.appearance.tint, ["#112233"]);
        assert_eq!((c.appearance.opacity, c.appearance.border_width), (0.6, 2.0));
        assert_eq!((c.appearance.item_spacing, c.appearance.border_color.as_str()), (None, "#FFFFFF"));
        assert_eq!(cfg("[reveal]\nrehide_after='1h'").reveal.rehide_after, Some(Duration::from_secs(10)));
    }

    #[test]
    fn fr_mnb_025_assignments_round_trip() {
        let c = cfg("[[items]]\napp='a'\nitem='0'\nsection='hidden'\nposition=3\n\
             [[items]]\napp='a'\nitem='0'\nsection='always-hidden'\n[[items]]\napp='b'\nitem='x'\nsection='nope'");
        assert_eq!(c.items, [Assignment { key: ItemKey::new("a", "0"), zone: Zone::AlwaysHidden, position: None }]);
        let t = cfg(&format!("items = {}", items_toml(&c.items)));
        assert_eq!(t.items, c.items);
    }
}
