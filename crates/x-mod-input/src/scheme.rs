//! 스킴 해석과 판정 테이블 컴파일 (specs/07 §8.3, FR-INP-001–010).
//!
//! `resolve`는 순수 함수다: 맞는 스킴을 구체성(앱 8, 장치 4, 디스플레이 2, 장치 종류 1)이
//! 낮은 것부터 덮어쓴다. 합이 같으면 설정 파일에서 뒤에 적힌 스킴이 이긴다.
//!
//! M1 범위: 입력 허브의 판정 테이블은 (장치 종류 × 앱) 단위다. 특정 장치(`device`)와
//! 디스플레이(`display`) 조건은 테이블에 칸이 없어 아직 적용하지 않는다(그런 스킴은 건너뛴다).

use std::collections::{BTreeSet, HashMap};

use serde::Serialize;
use x_pal::input::{ScrollDirection, ScrollParams, ScrollRule};
use x_pal::{DeviceClass, PointerValues};

use crate::config::{InputConfig, PointerPatch, SchemeConfig, ScrollPatch};
use crate::smooth::{Easing, SmoothParams};

/// 장치 묶음. 입력 허브의 [`ScrollRule`]과 같은 세 칸이다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Bucket {
    Mouse,
    Trackpad,
    Other,
}

impl Bucket {
    pub const ALL: [Bucket; 3] = [Bucket::Mouse, Bucket::Trackpad, Bucket::Other];

    pub fn of(d: DeviceClass) -> Bucket {
        match d {
            DeviceClass::Mouse | DeviceClass::Trackball => Bucket::Mouse,
            DeviceClass::Trackpad => Bucket::Trackpad,
            _ => Bucket::Other,
        }
    }

    fn index(self) -> usize {
        self as usize
    }

    fn matches_class(self, class: &str) -> bool {
        matches!(
            (self, class),
            (Bucket::Mouse, "mouse") | (Bucket::Trackpad, "trackpad")
        )
    }
}

/// 구체성 가중치 (FR-INP-006).
pub fn specificity(s: &SchemeConfig) -> u32 {
    let c = &s.cond;
    8 * c.app.is_some() as u32
        + 4 * c.device.is_some() as u32
        + 2 * c.display.is_some() as u32
        + c.device_class.is_some() as u32
}

/// 최종 스크롤 설정.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScrollSettings {
    pub direction: ScrollDirection,
    pub direction_horizontal: ScrollDirection,
    pub speed: f64,
    pub smooth: bool,
    pub step: f64,
    pub gain: f64,
    pub duration_ms: u64,
    pub easing: Easing,
}

impl Default for ScrollSettings {
    fn default() -> Self {
        Self {
            direction: ScrollDirection::System,
            direction_horizontal: ScrollDirection::System,
            speed: 1.0,
            smooth: false,
            step: 40.0,
            gain: 2.5,
            duration_ms: 300,
            easing: Easing::ExpoOut,
        }
    }
}

/// 항목별 출처 (FR-INP-009).
pub type Origins = Vec<(&'static str, String)>;

fn set_origin(origins: &mut Origins, key: &'static str, from: &str) {
    if let Some(o) = origins.iter_mut().find(|(k, _)| *k == key) {
        o.1 = from.to_string();
    } else {
        origins.push((key, from.to_string()));
    }
}

impl ScrollSettings {
    fn apply(&mut self, p: &ScrollPatch, from: &str, origins: &mut Origins) {
        macro_rules! a {
            ($($f:ident),*) => { $( if let Some(v) = &p.$f { self.$f = v.clone(); set_origin(origins, stringify!($f), from); } )* };
        }
        a!(
            direction,
            direction_horizontal,
            speed,
            smooth,
            step,
            gain,
            duration_ms,
            easing
        );
    }

    pub fn params(&self, os_natural: bool) -> ScrollParams {
        ScrollParams {
            invert_v: invert(self.direction, os_natural),
            invert_h: invert(self.direction_horizontal, os_natural),
            speed: self.speed as f32,
            smooth: self.smooth,
        }
    }

    pub fn smooth_params(&self) -> SmoothParams {
        SmoothParams {
            step: self.step,
            gain: self.gain,
            duration_us: self.duration_ms * 1000,
            easing: self.easing,
        }
    }
}

/// 값은 최종 방향이다 (FR-INP-023). OS 설정과 다를 때만 뒤집는다.
pub fn invert(dir: ScrollDirection, os_natural: bool) -> bool {
    match dir {
        ScrollDirection::System => false,
        ScrollDirection::Natural => !os_natural,
        ScrollDirection::Standard => os_natural,
    }
}

/// 이 묶음·앱에서 판정 테이블이 평가할 수 있는 조건만 가진 스킴인가.
fn scroll_matches(s: &SchemeConfig, bucket: Bucket, app: Option<&str>) -> bool {
    let c = &s.cond;
    if !s.enabled || c.device.is_some() || c.display.is_some() {
        return false;
    }
    if let Some(class) = &c.device_class
        && !bucket.matches_class(class)
    {
        return false;
    }
    if let Some(apps) = &c.app {
        return app.is_some_and(|a| apps.to_vec().iter().any(|x| x == a));
    }
    true
}

/// 포인터 설정은 OS 전체 값이라 장치·디스플레이 조건이 없는 스킴만 본다.
fn pointer_matches(s: &SchemeConfig, app: Option<&str>) -> bool {
    let c = &s.cond;
    if !s.enabled || c.device.is_some() || c.display.is_some() || c.device_class.is_some() {
        return false;
    }
    match &c.app {
        Some(apps) => app.is_some_and(|a| apps.to_vec().iter().any(|x| x == a)),
        None => true,
    }
}

/// 구체성 오름차순(같으면 파일 순서). 뒤의 것이 덮어쓴다.
fn ordered(cfg: &InputConfig, pred: impl Fn(&SchemeConfig) -> bool) -> Vec<&SchemeConfig> {
    let mut v: Vec<(usize, &SchemeConfig)> = cfg
        .scheme
        .iter()
        .enumerate()
        .filter(|(_, s)| pred(s))
        .collect();
    v.sort_by_key(|(i, s)| (specificity(s), *i));
    v.into_iter().map(|(_, s)| s).collect()
}

pub const DEFAULT_SCHEME: &str = "default";

/// 해석 결과와 출처.
#[derive(Clone, Debug, Serialize)]
pub struct ResolvedScroll {
    pub settings: ScrollSettings,
    pub matched: Vec<String>,
    pub origins: Origins,
    pub exception: bool,
}

/// `resolve(schemes, device, app) -> Resolved` (§8.3).
pub fn resolve_scroll(
    cfg: &InputConfig,
    exceptions: &[String],
    bucket: Bucket,
    app: Option<&str>,
) -> ResolvedScroll {
    let mut settings = ScrollSettings::default();
    let mut origins = Origins::new();
    settings.apply(&cfg.default.scroll, DEFAULT_SCHEME, &mut origins);
    let mut matched = vec![DEFAULT_SCHEME.to_string()];
    for s in ordered(cfg, |s| scroll_matches(s, bucket, app)) {
        settings.apply(&s.scroll, &s.name, &mut origins);
        matched.push(s.name.clone());
    }
    let exception = app.is_some_and(|a| exceptions.iter().any(|e| e == a));
    ResolvedScroll {
        settings,
        matched,
        origins,
        exception,
    }
}

/// 포인터 해석. `None` 항목은 OS 값 그대로.
pub fn resolve_pointer(cfg: &InputConfig, app: Option<&str>) -> (PointerPatch, Vec<String>) {
    let mut p = cfg.default.pointer.clone();
    let mut matched = vec![DEFAULT_SCHEME.to_string()];
    for s in ordered(cfg, |s| pointer_matches(s, app)) {
        p.merge(&s.pointer);
        matched.push(s.name.clone());
    }
    (p, matched)
}

pub fn pointer_values(p: &PointerPatch) -> PointerValues {
    PointerValues {
        speed: p.speed_value(),
        acceleration: p.acceleration_value(),
    }
}

/// 합성 스레드가 읽는 보간 매개변수.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SmoothLookup {
    pub default: [SmoothParams; 3],
    pub by_app: HashMap<String, [SmoothParams; 3]>,
}

impl SmoothLookup {
    pub fn get(&self, app: Option<&str>, device: DeviceClass) -> SmoothParams {
        let row = app
            .and_then(|a| self.by_app.get(a))
            .unwrap_or(&self.default);
        row[Bucket::of(device).index()]
    }
}

/// 컴파일 결과. 입력 허브에 넘길 표.
#[derive(Clone, Debug, Default)]
pub struct Compiled {
    pub default: ScrollRule,
    pub by_app: HashMap<String, ScrollRule>,
    pub smooth: SmoothLookup,
    /// 이벤트를 바꾸는 규칙이 하나라도 있는가. 없으면 훅을 구독하지 않는다.
    pub any_transform: bool,
    /// 앱 조건이 있는 포인터 설정이 있는가 (활성 앱이 바뀔 때 다시 적용).
    pub pointer_by_app: bool,
}

fn rule_for(
    cfg: &InputConfig,
    exceptions: &[String],
    app: Option<&str>,
    os_natural: bool,
) -> (ScrollRule, [SmoothParams; 3]) {
    let mut params = [ScrollParams::IDENTITY; 3];
    let mut smooth = [SmoothParams::default(); 3];
    for b in Bucket::ALL {
        let r = resolve_scroll(cfg, exceptions, b, app);
        smooth[b.index()] = r.settings.smooth_params();
        params[b.index()] = if r.exception {
            ScrollParams::IDENTITY
        } else {
            r.settings.params(os_natural)
        };
    }
    (
        ScrollRule {
            mouse: params[0],
            trackpad: params[1],
            other: params[2],
        },
        smooth,
    )
}

fn is_identity(r: &ScrollRule) -> bool {
    r.mouse.is_identity() && r.trackpad.is_identity() && r.other.is_identity()
}

/// 스킴 컴파일러 (FR-INP-008, 061).
pub fn compile(cfg: &InputConfig, exceptions: &[String], os_natural: bool) -> Compiled {
    let (default, default_smooth) = rule_for(cfg, exceptions, None, os_natural);
    let mut apps: BTreeSet<String> = exceptions.iter().cloned().collect();
    let mut pointer_by_app = false;
    for s in cfg.scheme.iter().filter(|s| s.enabled) {
        if let Some(a) = &s.cond.app {
            apps.extend(a.to_vec());
            pointer_by_app |= s.pointer != PointerPatch::default();
        }
    }
    let mut out = Compiled {
        default,
        smooth: SmoothLookup {
            default: default_smooth,
            by_app: HashMap::new(),
        },
        pointer_by_app,
        ..Default::default()
    };
    let mut any = !is_identity(&default);
    for app in apps {
        let (rule, smooth) = rule_for(cfg, exceptions, Some(&app), os_natural);
        if rule != default {
            any |= !is_identity(&rule);
            out.by_app.insert(app.clone(), rule);
        }
        if smooth != default_smooth {
            out.smooth.by_app.insert(app, smooth);
        }
    }
    out.any_transform = any;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Condition, OneOrMany};

    fn scheme(name: &str, cond: Condition, scroll: ScrollPatch) -> SchemeConfig {
        SchemeConfig {
            name: name.into(),
            enabled: true,
            origin: None,
            cond,
            scroll,
            pointer: PointerPatch::default(),
        }
    }

    fn mouse_standard() -> SchemeConfig {
        scheme(
            "mouse",
            Condition {
                device_class: Some("mouse".into()),
                ..Default::default()
            },
            ScrollPatch {
                direction: Some(ScrollDirection::Standard),
                smooth: Some(true),
                ..Default::default()
            },
        )
    }

    /// FR-INP-023: 최종 방향. OS가 자연스러운 방향이면 "표준"만 뒤집는다.
    #[test]
    fn direction_is_final_not_relative() {
        assert!(!invert(ScrollDirection::Natural, true));
        assert!(invert(ScrollDirection::Standard, true));
        assert!(invert(ScrollDirection::Natural, false));
        assert!(!invert(ScrollDirection::System, false));
    }

    /// 시나리오 1: 마우스만 표준, 트랙패드는 그대로.
    #[test]
    fn per_device_class_direction() {
        let cfg = InputConfig {
            scheme: vec![mouse_standard()],
            ..Default::default()
        };
        let c = compile(&cfg, &[], true);
        assert!(c.default.mouse.invert_v);
        assert!(c.default.mouse.smooth);
        assert!(c.default.trackpad.is_identity());
        assert!(c.any_transform);
    }

    /// FR-INP-006: 앱 조건(8)이 장치 종류(1)보다 이긴다. 정하지 않은 항목은 물려받는다(007).
    #[test]
    fn specificity_and_inheritance() {
        let game = scheme(
            "game",
            Condition {
                app: Some(OneOrMany::One("g".into())),
                ..Default::default()
            },
            ScrollPatch {
                smooth: Some(false),
                ..Default::default()
            },
        );
        let cfg = InputConfig {
            scheme: vec![game, mouse_standard()],
            ..Default::default()
        };
        let r = resolve_scroll(&cfg, &[], Bucket::Mouse, Some("g"));
        assert!(!r.settings.smooth);
        assert_eq!(r.settings.direction, ScrollDirection::Standard);
        assert_eq!(r.matched, vec!["default", "mouse", "game"]);
        assert!(r.origins.contains(&("smooth", "game".to_string())));
        assert!(r.origins.contains(&("direction", "mouse".to_string())));
    }

    /// 합이 같으면 뒤에 적힌 스킴이 이긴다.
    #[test]
    fn tie_later_wins() {
        let a = scheme(
            "a",
            Condition::default(),
            ScrollPatch {
                speed: Some(2.0),
                ..Default::default()
            },
        );
        let b = scheme(
            "b",
            Condition::default(),
            ScrollPatch {
                speed: Some(3.0),
                ..Default::default()
            },
        );
        let cfg = InputConfig {
            scheme: vec![a, b],
            ..Default::default()
        };
        assert_eq!(
            resolve_scroll(&cfg, &[], Bucket::Other, None)
                .settings
                .speed,
            3.0
        );
    }

    /// 맞는 스킴이 없으면 기본 스킴과 같다. 아무 설정이 없으면 훅이 필요 없다.
    #[test]
    fn empty_config_is_identity() {
        let c = compile(&InputConfig::default(), &[], true);
        assert!(!c.any_transform);
        assert!(c.by_app.is_empty());
    }

    /// FR-INP-033: 예외 앱은 항등 규칙.
    #[test]
    fn exception_is_identity_rule() {
        let cfg = InputConfig {
            scheme: vec![mouse_standard()],
            ..Default::default()
        };
        let c = compile(&cfg, &["x.game".to_string()], true);
        assert_eq!(c.by_app["x.game"], ScrollRule::default());
    }

    #[test]
    fn disabled_scheme_ignored() {
        let mut s = mouse_standard();
        s.enabled = false;
        let cfg = InputConfig {
            scheme: vec![s],
            ..Default::default()
        };
        assert!(!compile(&cfg, &[], true).any_transform);
    }
}
