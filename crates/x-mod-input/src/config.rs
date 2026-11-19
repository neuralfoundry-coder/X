//! `[input]` 설정 (specs/07 §6). 모든 기본값은 "OS 동작 그대로"다.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use x_pal::input::{EmergencyCombo, ScrollDirection};

use crate::smooth::Easing;

/// 전체 화면 앱 처리 (FR-INP-034).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fullscreen {
    #[default]
    Keep,
    Off,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct InputConfig {
    pub fullscreen: Fullscreen,
    pub builtin_exceptions: bool,
    /// 스크롤 변환 전체를 끄는 앱 (FR-INP-033). `input.exception.toggle`이 다룬다.
    pub exceptions: Vec<String>,
    /// OS의 "자연스러운 스크롤" 설정. 숨김 값.
    /// TODO(FR-INP-023): PAL에 OS 스크롤 방향 조회·변경 알림이 생기면 그 값으로 바꾼다.
    /// 지금은 macOS에서 `true`(OS 기본값), 그 밖의 OS에서 `false`로 가정한다.
    pub os_natural: Option<bool>,
    pub safety: SafetyConfig,
    pub default: DefaultScheme,
    pub scheme: Vec<SchemeConfig>,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            fullscreen: Fullscreen::Keep,
            builtin_exceptions: true,
            exceptions: Vec::new(),
            os_natural: None,
            safety: SafetyConfig::default(),
            default: DefaultScheme::default(),
            scheme: Vec::new(),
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
        Self {
            bypass: EmergencyCombo::BothShiftEsc,
            trip_count: 3,
            trip_window_s: 60,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct DefaultScheme {
    pub scroll: ScrollPatch,
    pub pointer: PointerPatch,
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
    /// 수식키 + 스크롤 (FR-INP-031). M1에서는 읽기만 하고 적용하지 않는다.
    #[serde(skip_serializing)]
    pub modifier: Option<toml::Value>,
}

impl ScrollPatch {
    pub fn merge(&mut self, o: &ScrollPatch) {
        macro_rules! m {
            ($($f:ident),*) => { $( if o.$f.is_some() { self.$f = o.$f.clone(); } )* };
        }
        m!(
            direction,
            direction_horizontal,
            speed,
            smooth,
            step,
            gain,
            duration_ms,
            easing,
            modifier
        );
    }

    pub fn validate(&self) -> Result<(), String> {
        range("scroll.speed", self.speed, 0.1, 10.0)?;
        range("scroll.step", self.step, 10.0, 200.0)?;
        range("scroll.gain", self.gain, 1.0, 10.0)?;
        range(
            "scroll.duration_ms",
            self.duration_ms.map(|v| v as f64),
            80.0,
            1000.0,
        )?;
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
    /// FR-INP-044 (P2). M1에서는 `system`처럼 다룬다.
    Curve,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointerPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<PointerSpeed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acceleration: Option<Acceleration>,
}

impl PointerPatch {
    pub fn merge(&mut self, o: &PointerPatch) {
        if o.speed.is_some() {
            self.speed = o.speed.clone();
        }
        if o.acceleration.is_some() {
            self.acceleration = o.acceleration;
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match &self.speed {
            Some(PointerSpeed::Value(v)) => range("pointer.speed", Some(*v), 0.0, 1.0),
            Some(PointerSpeed::Keyword(k)) if k != "system" => Err("pointer.speed".into()),
            _ => Ok(()),
        }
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
}

fn yes() -> bool {
    true
}

impl SchemeConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("name".into());
        }
        if let Some(c) = &self.cond.device_class
            && c != "mouse"
            && c != "trackpad"
        {
            return Err("if.device-class".into());
        }
        if let Some(d) = &self.cond.device {
            let parts: Vec<_> = d.split(':').collect();
            let hex = |s: &str| u16::from_str_radix(s, 16).is_ok();
            if !(parts.len() == 2 || parts.len() == 3) || !hex(parts[0]) || !hex(parts[1]) {
                return Err("if.device".into());
            }
        }
        if let Some(OneOrMany::Many(v)) = &self.cond.app
            && v.is_empty()
        {
            return Err("if.app".into());
        }
        self.scroll.validate()?;
        self.pointer.validate()
    }
}

fn range(name: &str, v: Option<f64>, min: f64, max: f64) -> Result<(), String> {
    match v {
        Some(x) if !(min..=max).contains(&x) || x.is_nan() => Err(name.to_string()),
        _ => Ok(()),
    }
}

impl InputConfig {
    /// 설정 구획을 읽는다. 기본 구획이나 안전 설정이 잘못되면 오류(이전 테이블을 유지),
    /// 스킴 하나가 잘못되면 그 스킴만 건너뛴다 (specs/07 §6, §11).
    pub fn parse(v: &toml::Value) -> Result<(Self, Vec<String>), String> {
        let mut cfg: InputConfig = v
            .clone()
            .try_into()
            .map_err(|e: toml::de::Error| e.message().to_string())?;
        if !(2..=10).contains(&cfg.safety.trip_count) {
            return Err("safety.trip_count".into());
        }
        if !(10..=600).contains(&cfg.safety.trip_window_s) {
            return Err("safety.trip_window_s".into());
        }
        cfg.default.scroll.validate()?;
        cfg.default.pointer.validate()?;
        let mut skipped = Vec::new();
        cfg.scheme.retain(|s| match s.validate() {
            Ok(()) => true,
            Err(field) => {
                skipped.push(format!("{}: {field}", s.name));
                false
            }
        });
        Ok((cfg, skipped))
    }

    pub fn os_natural(&self, os: x_pal::OsKind) -> bool {
        self.os_natural.unwrap_or(os == x_pal::OsKind::Macos)
    }
}

/// 커맨드로 바꾼 값. 설정 파일 쓰기 경로가 코어에 생기기 전까지 상태 저장소에 둔다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overlay {
    pub default_scroll: ScrollPatch,
    pub default_pointer: PointerPatch,
    pub scheme_scroll: BTreeMap<String, ScrollPatch>,
    pub scheme_pointer: BTreeMap<String, PointerPatch>,
    pub scheme_enabled: BTreeMap<String, bool>,
    /// 앱 → 예외 여부. `false`는 내장·설정 목록에서 뺀 것.
    pub exceptions: BTreeMap<String, bool>,
}

impl Overlay {
    pub fn apply(&self, base: &InputConfig) -> InputConfig {
        let mut c = base.clone();
        c.default.scroll.merge(&self.default_scroll);
        c.default.pointer.merge(&self.default_pointer);
        for s in &mut c.scheme {
            if let Some(p) = self.scheme_scroll.get(&s.name) {
                s.scroll.merge(p);
            }
            if let Some(p) = self.scheme_pointer.get(&s.name) {
                s.pointer.merge(p);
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
        let (c, skipped) = InputConfig::parse(&v).unwrap();
        assert_eq!(c.safety.bypass, EmergencyCombo::EscFive);
        assert_eq!(c.scheme.len(), 2);
        assert_eq!(skipped.len(), 1);
        assert_eq!(
            c.scheme[0].scroll.direction,
            Some(ScrollDirection::Standard)
        );
        assert_eq!(c.scheme[0].pointer.acceleration, Some(Acceleration::Off));
        assert_eq!(
            c.scheme[1].cond.app.as_ref().unwrap().to_vec(),
            vec!["com.example.game"]
        );
    }

    #[test]
    fn rejects_out_of_range_default() {
        let v: toml::Value = toml::from_str("[default.scroll]\nspeed = 20.0").unwrap();
        assert!(InputConfig::parse(&v).is_err());
        let v: toml::Value = toml::from_str("[safety]\ntrip_count = 1").unwrap();
        assert!(InputConfig::parse(&v).is_err());
    }
}
