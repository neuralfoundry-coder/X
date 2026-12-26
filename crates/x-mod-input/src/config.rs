//! `[input]` 설정 (specs/07 §6). 모든 기본값은 "OS 동작 그대로"다.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use x_pal::OsKind;
use x_pal::input::{EmergencyCombo, ScrollDirection, ScrollModifier};

use crate::action::{ButtonValue, Buttons, button_index, validate_buttons};
use crate::smooth::Easing;

/// 받을 수 없는 설정: 항목과 이유(문자열 키).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invalid {
    pub field: String,
    pub key: &'static str,
}

impl Invalid {
    pub fn new(field: impl Into<String>, key: &'static str) -> Self {
        Self { field: field.into(), key }
    }
}

/// 건너뛴 스킴.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub scheme: String,
    pub reason: Invalid,
}

type Check = Result<(), Invalid>;

/// 전체 화면 앱 처리 (FR-INP-034).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fullscreen {
    #[default]
    Keep,
    Off,
}

/// 장치 종류마다 스크롤을 OS 설정과 반대로 (FR-INP-035). 스킴이나 기본 방향이 정해져 있으면 그것이 이긴다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reverse {
    pub mouse: bool,
    pub mouse_horizontal: bool,
    pub trackpad: bool,
    pub trackpad_horizontal: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct InputConfig {
    pub reverse: Reverse,
    pub fullscreen: Fullscreen,
    pub builtin_exceptions: bool,
    /// 스크롤 변환 전체를 끄는 앱 (FR-INP-033). `input.exception.toggle`이 다룬다.
    pub exceptions: Vec<String>,
    /// OS의 "자연스러운 스크롤" 설정을 덮어쓰는 숨김 값. 보통은 비워 두고 PAL이 읽은 값을 쓴다.
    /// PAL도 모르면 macOS는 `true`(OS 기본값), 그 밖의 OS는 `false`로 본다.
    pub os_natural: Option<bool>,
    pub safety: SafetyConfig,
    pub default: DefaultScheme,
    pub scheme: Vec<SchemeConfig>,
    /// 이름 → 켜짐. 스킴의 `enabled`를 덮어쓴다. 배열인 `scheme`을 고칠 수 없는 프로필이 쓴다 (FR-INP-010).
    pub scheme_enabled: BTreeMap<String, bool>,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            reverse: Reverse::default(),
            fullscreen: Fullscreen::Keep,
            builtin_exceptions: true,
            exceptions: Vec::new(),
            os_natural: None,
            safety: SafetyConfig::default(),
            default: DefaultScheme::default(),
            scheme: Vec::new(),
            scheme_enabled: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct SafetyConfig {
    pub bypass: EmergencyCombo,
    pub trip_count: u32,
    pub trip_window_s: u64,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self { bypass: EmergencyCombo::BothShiftEsc, trip_count: 3, trip_window_s: 60 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct DefaultScheme {
    pub scroll: ScrollPatch,
    pub pointer: PointerPatch,
    pub buttons: Buttons,
    pub gesture: GesturePatch,
}

/// 스크롤 설정 묶음. 비어 있는 항목은 덜 구체적인 스킴에서 물려받는다 (FR-INP-007).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrollPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<ScrollDirection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction_horizontal: Option<ScrollDirection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smooth: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gain: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub easing: Option<Easing>,
    /// 수식키 + 스크롤 (FR-INP-031). 키마다 따로 물려받는다.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub modifier: BTreeMap<ModKey, ScrollModifier>,
}

/// 수식키 이름. 순서는 [`x_pal::input::Resolved::modifiers`]와 같다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModKey {
    Shift,
    Ctrl,
    Alt,
    Cmd,
}

/// 제스처 버튼 (FR-INP-055).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GesturePatch {
    /// 버튼 이름. `"none"`이면 덜 구체적인 스킴의 제스처를 끈다.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub button: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub up: Option<ButtonValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub down: Option<ButtonValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left: Option<ButtonValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right: Option<ButtonValue>,
}

impl GesturePatch {
    pub fn merge(&mut self, o: &GesturePatch) {
        macro_rules! m {
            ($($f:ident),*) => { $( if o.$f.is_some() { self.$f = o.$f.clone(); } )* };
        }
        m!(button, threshold, up, down, left, right);
    }

    /// 위, 아래, 왼쪽, 오른쪽 순서.
    pub fn directions(&self) -> [(&'static str, Option<&ButtonValue>); 4] {
        [
            ("up", self.up.as_ref()),
            ("down", self.down.as_ref()),
            ("left", self.left.as_ref()),
            ("right", self.right.as_ref()),
        ]
    }

    pub fn validate(&self, os: OsKind) -> Check {
        if let Some(b) = self.button.as_deref().filter(|b| *b != "none") {
            match button_index(b) {
                Some(0) => return Err(Invalid::new("gesture.button", "input.invalid.primary_click")),
                Some(1) | None => return Err(Invalid::new("gesture.button", "input.invalid.button")),
                _ => {}
            }
        }
        range("gesture.threshold", self.threshold, 16.0, 200.0)?;
        for (name, v) in self.directions() {
            // 제스처는 한 번 실행하는 동작만 받는다. 다른 버튼이나 비활성은 뜻이 없다.
            match v.map(|v| v.resolve(os)) {
                None | Some(Ok(crate::action::Resolved::Run(_))) => {}
                Some(Ok(_)) => return Err(Invalid::new(format!("gesture.{name}"), "input.invalid.action")),
                Some(Err(key)) => return Err(Invalid::new(format!("gesture.{name}"), key)),
            }
        }
        Ok(())
    }
}

impl ScrollPatch {
    pub fn merge(&mut self, o: &ScrollPatch) {
        macro_rules! m {
            ($($f:ident),*) => { $( if o.$f.is_some() { self.$f = o.$f.clone(); } )* };
        }
        m!(direction, direction_horizontal, speed, smooth, step, gain, duration_ms, easing);
        self.modifier.extend(o.modifier.iter().map(|(k, v)| (*k, *v)));
    }

    pub fn validate(&self) -> Check {
        range("scroll.speed", self.speed, 0.1, 10.0)?;
        range("scroll.step", self.step, 10.0, 200.0)?;
        range("scroll.gain", self.gain, 1.0, 10.0)?;
        range("scroll.duration_ms", self.duration_ms.map(|v| v as f64), 80.0, 1000.0)?;
        for m in self.modifier.values() {
            if let ScrollModifier::Fast(f) = m {
                range("scroll.modifier", Some(*f as f64), 0.1, 10.0)?;
            }
        }
        Ok(())
    }
}

/// `"system"` 또는 숫자.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PointerSpeed {
    Value(f64),
    Keyword(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Acceleration {
    System,
    On,
    Off,
    /// [`PointerPatch::curve`]의 점을 따른다 (FR-INP-044).
    Curve,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointerPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<PointerSpeed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acceleration: Option<Acceleration>,
    /// `(속도, 배율)` 점 목록. 속도가 커지는 순서로 2–16개 (FR-INP-044).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub curve: Option<Vec<(f64, f64)>>,
}

impl PointerPatch {
    pub fn merge(&mut self, o: &PointerPatch) {
        if o.speed.is_some() {
            self.speed = o.speed.clone();
        }
        if o.acceleration.is_some() {
            self.acceleration = o.acceleration;
        }
        if o.curve.is_some() {
            self.curve = o.curve.clone();
        }
    }

    pub fn validate(&self) -> Check {
        if let Some(c) = &self.curve {
            let ordered = c.windows(2).all(|w| w[0].0 < w[1].0);
            let sane = c.iter().all(|(v, g)| (0.0..=1e6).contains(v) && (0.01..=100.0).contains(g));
            if !(2..=16).contains(&c.len()) || !ordered || !sane {
                return Err(Invalid::new("pointer.curve", "input.invalid.curve"));
            }
        }
        match &self.speed {
            Some(PointerSpeed::Value(v)) => range("pointer.speed", Some(*v), 0.0, 1.0),
            Some(PointerSpeed::Keyword(k)) if k != "system" => {
                Err(Invalid::new("pointer.speed", "input.invalid.range"))
            }
            _ => Ok(()),
        }
    }

    /// `acceleration = "curve"`이고 점이 있을 때의 곡선.
    pub fn curve_points(&self) -> Option<&[(f64, f64)]> {
        (self.acceleration == Some(Acceleration::Curve)).then_some(self.curve.as_deref()).flatten()
    }

    /// OS에 적용할 값. `None`은 OS 값 그대로.
    pub fn speed_value(&self) -> Option<f64> {
        match &self.speed {
            Some(PointerSpeed::Value(v)) => Some(*v),
            _ => None,
        }
    }

    pub fn acceleration_value(&self) -> Option<bool> {
        match self.acceleration {
            Some(Acceleration::On) => Some(true),
            Some(Acceleration::Off) => Some(false),
            _ => None,
        }
    }
}

/// 문자열 하나 또는 목록.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    pub fn contains(&self, s: &str) -> bool {
        match self {
            OneOrMany::One(v) => v == s,
            OneOrMany::Many(v) => v.iter().any(|v| v == s),
        }
    }
    pub fn to_vec(&self) -> Vec<String> {
        match self {
            OneOrMany::One(s) => vec![s.clone()],
            OneOrMany::Many(v) => v.clone(),
        }
    }
}

/// 스킴 조건 (FR-INP-002–005).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Condition {
    pub device_class: Option<String>,
    pub device: Option<String>,
    pub app: Option<OneOrMany>,
    pub display: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct SchemeConfig {
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(rename = "if", default)]
    pub cond: Condition,
    #[serde(default)]
    pub scroll: ScrollPatch,
    #[serde(default)]
    pub pointer: PointerPatch,
    #[serde(default)]
    pub buttons: Buttons,
    #[serde(default)]
    pub gesture: GesturePatch,
}

fn yes() -> bool {
    true
}

impl SchemeConfig {
    pub fn validate(&self, os: OsKind) -> Check {
        let bad = |field: &str| Err(Invalid::new(field, "input.invalid.condition"));
        if self.name.trim().is_empty() || self.name == crate::scheme::DEFAULT_SCHEME {
            return Err(Invalid::new("name", "input.invalid.name"));
        }
        if self.cond.device_class.as_deref().is_some_and(|c| c != "mouse" && c != "trackpad") {
            return bad("if.device-class");
        }
        if let Some(d) = &self.cond.device {
            let mut parts = d.splitn(3, ':');
            let mut hex = || parts.next().is_some_and(|s| s.len() == 4 && u16::from_str_radix(s, 16).is_ok());
            if !hex() || !hex() || parts.next().is_some_and(str::is_empty) {
                return bad("if.device");
            }
        }
        if self.cond.app.as_ref().is_some_and(|a| a.to_vec().is_empty() || a.to_vec().iter().any(String::is_empty)) {
            return bad("if.app");
        }
        if self.cond.display.as_deref() == Some("") {
            return bad("if.display");
        }
        self.scroll.validate()?;
        self.pointer.validate()?;
        validate_buttons(&self.buttons, os)?;
        self.gesture.validate(os)
    }
}

fn range(name: &str, v: Option<f64>, min: f64, max: f64) -> Check {
    match v {
        Some(x) if !(min..=max).contains(&x) => Err(Invalid::new(name, "input.invalid.range")),
        _ => Ok(()),
    }
}

impl InputConfig {
    /// 설정 구획을 읽는다. 기본 구획이나 안전 설정이 잘못되면 오류(이전 테이블을 유지),
    /// 스킴 하나가 잘못되면 그 스킴만 건너뛴다 (specs/07 §6, §11).
    pub fn parse(v: &toml::Value, os: OsKind) -> Result<(Self, Vec<Skipped>), Invalid> {
        // 스킴은 하나씩 읽는다. 모르는 값이 하나 있다고 전부 버리지 않는다.
        let mut v = v.clone();
        let raw = v.as_table_mut().and_then(|t| t.remove("scheme"));
        let mut cfg: InputConfig =
            v.try_into().map_err(|e: toml::de::Error| Invalid::new(e.message(), "input.invalid.value"))?;
        range("safety.trip_count", Some(cfg.safety.trip_count as f64), 2.0, 10.0)?;
        range("safety.trip_window_s", Some(cfg.safety.trip_window_s as f64), 10.0, 600.0)?;
        cfg.default.scroll.validate()?;
        cfg.default.pointer.validate()?;
        validate_buttons(&cfg.default.buttons, os)?;
        cfg.default.gesture.validate(os)?;
        let mut skipped = Vec::new();
        let raw = match raw {
            None => Vec::new(),
            Some(toml::Value::Array(a)) => a,
            Some(_) => return Err(Invalid::new("scheme", "input.invalid.value")),
        };
        for s in raw {
            let name = s.get("name").and_then(|n| n.as_str()).unwrap_or_default().to_string();
            let read = s
                .try_into::<SchemeConfig>()
                .map_err(|e| Invalid::new(e.message(), "input.invalid.value"))
                .and_then(|s| s.validate(os).map(|()| s))
                .and_then(|s| {
                    let dup = cfg.scheme.iter().any(|o| o.name == s.name);
                    if dup { Err(Invalid::new("name", "input.invalid.name")) } else { Ok(s) }
                });
            match read {
                Ok(mut s) => {
                    if let Some(on) = cfg.scheme_enabled.get(&s.name) {
                        s.enabled = *on;
                    }
                    cfg.scheme.push(s);
                }
                Err(reason) => skipped.push(Skipped { scheme: name, reason }),
            }
        }
        Ok((cfg, skipped))
    }

    pub fn os_natural(&self, os: x_pal::OsKind) -> bool {
        self.os_natural.unwrap_or(os == x_pal::OsKind::Macos)
    }
}

/// 예전 판이 커맨드로 바꾼 값을 상태 저장소에 두던 모양. 읽어서 설정 파일로 옮긴다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overlay {
    pub default_scroll: ScrollPatch,
    pub default_pointer: PointerPatch,
    pub scheme_scroll: BTreeMap<String, ScrollPatch>,
    pub scheme_pointer: BTreeMap<String, PointerPatch>,
    pub scheme_enabled: BTreeMap<String, bool>,
    pub default_buttons: Buttons,
    pub scheme_buttons: BTreeMap<String, Buttons>,
    /// 앱 → 예외 여부. `false`는 내장·설정 목록에서 뺀 것.
    pub exceptions: BTreeMap<String, bool>,
}

impl Overlay {
    pub fn apply(&self, base: &InputConfig) -> InputConfig {
        let mut c = base.clone();
        c.default.scroll.merge(&self.default_scroll);
        c.default.pointer.merge(&self.default_pointer);
        c.default.buttons.extend(self.default_buttons.clone());
        for s in &mut c.scheme {
            if let Some(p) = self.scheme_scroll.get(&s.name) {
                s.scroll.merge(p);
            }
            if let Some(p) = self.scheme_pointer.get(&s.name) {
                s.pointer.merge(p);
            }
            if let Some(b) = self.scheme_buttons.get(&s.name) {
                s.buttons.extend(b.clone());
            }
            if let Some(e) = self.scheme_enabled.get(&s.name) {
                s.enabled = *e;
            }
        }
        c
    }
}

/// 자체적으로 부드럽게 스크롤하거나 원격·가상화로 이중 변환이 생기는 앱 (FR-INP-034, §11).
/// TODO: 08 §6의 보정 표 갱신 경로가 생기면 거기서 받는다.
pub const BUILTIN_EXCEPTIONS: &[&str] = &[
    "com.microsoft.rdc.macos",
    "com.vmware.fusion",
    "com.parallels.desktop.console",
    "org.virtualbox.app.VirtualBoxVM",
    "com.utmapp.UTM",
    "com.apple.ScreenSharing",
    "com.moonlight-stream.Moonlight",
    "com.blizzard.worldofwarcraft",
];

impl InputConfig {
    /// 예외 앱 집합 (내장 목록 + 설정 + 커맨드로 바꾼 값).
    pub fn exceptions(&self, overlay: &Overlay) -> Vec<String> {
        let mut set: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        if self.builtin_exceptions {
            set.extend(BUILTIN_EXCEPTIONS.iter().map(|s| s.to_string()));
        }
        set.extend(self.exceptions.iter().cloned());
        for (app, on) in &overlay.exceptions {
            if *on {
                set.insert(app.clone());
            } else {
                set.remove(app);
            }
        }
        set.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spec_example() {
        let src = r#"
fullscreen = "keep"
builtin_exceptions = true
[safety]
bypass = "esc-x5"
trip_count = 3
trip_window_s = 60
[default.scroll]
direction = "system"
speed = 1.0
smooth = false
step = 40
easing = "expo-out"
[default.scroll.modifier]
shift = "none"
[default.pointer]
speed = "system"
acceleration = "system"
[[scheme]]
name = "마우스"
if = { device-class = "mouse" }
[scheme.scroll]
direction = "standard"
smooth = true
[scheme.pointer]
acceleration = "off"
[[scheme]]
name = "게임"
if = { app = ["com.example.game"] }
scroll = { smooth = false, speed = 1.0, direction = "system" }
[[scheme]]
name = "bad"
if = { device-class = "joystick" }
"#;
        let v: toml::Value = toml::from_str(src).unwrap();
        let (c, skipped) = InputConfig::parse(&v, OsKind::Macos).unwrap();
        assert_eq!(c.safety.bypass, EmergencyCombo::EscFive);
        assert_eq!(c.scheme.len(), 2);
        assert_eq!(skipped.len(), 1);
        assert_eq!(c.scheme[0].scroll.direction, Some(ScrollDirection::Standard));
        assert_eq!(c.scheme[0].pointer.acceleration, Some(Acceleration::Off));
        assert_eq!(c.scheme[1].cond.app.as_ref().unwrap().to_vec(), vec!["com.example.game"]);
    }

    #[test]
    fn rejects_out_of_range_default() {
        let v: toml::Value = toml::from_str("[default.scroll]\nspeed = 20.0").unwrap();
        assert!(InputConfig::parse(&v, OsKind::Macos).is_err());
        let v: toml::Value = toml::from_str("[safety]\ntrip_count = 1").unwrap();
        assert!(InputConfig::parse(&v, OsKind::Macos).is_err());
    }
}
