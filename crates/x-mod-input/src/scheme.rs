//! 스킴 해석과 판정 테이블 컴파일 (specs/07 §8.3, FR-INP-001–010).
//!
//! [`resolve`]는 순수 함수다: 맞는 스킴을 구체성(앱 8, 장치 4, 디스플레이 2, 장치 종류 1)이
//! 낮은 것부터 덮어쓴다. 합이 같으면 설정 파일에서 뒤에 적힌 스킴이 이긴다.
//! [`compile`]은 (장치 × 앱 × 디스플레이)의 모든 조합을 미리 풀어 훅이 읽을 표로 만든다.

use std::collections::{BTreeSet, HashMap};

use serde::Serialize;
use x_pal::input::{
    ButtonAction, CLASS_SLOTS, GestureRule, InputTable, MAX_BUTTONS, Resolved, ScrollDirection, ScrollModifier,
    ScrollParams, device_key,
};
use x_pal::{DeviceClass, Display, InputDevice, OsKind, PointerValues};

use crate::action::{self, Action, ButtonValue, Buttons, button_index};
use crate::config::{GesturePatch, InputConfig, PointerPatch, SchemeConfig, ScrollPatch};
use crate::smooth::{Easing, SmoothParams};

/// 장치 묶음. 표의 앞쪽 세 칸([`CLASS_SLOTS`])과 순서가 같다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Bucket {
    Mouse,
    Trackpad,
    Other,
}

impl Bucket {
    pub const ALL: [Bucket; CLASS_SLOTS] = [Bucket::Mouse, Bucket::Trackpad, Bucket::Other];

    pub fn of(d: DeviceClass) -> Bucket {
        Self::ALL[x_pal::input::class_slot(d)]
    }

    fn matches_class(self, class: &str) -> bool {
        matches!((self, class), (Bucket::Mouse, "mouse") | (Bucket::Trackpad, "trackpad"))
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

/// 조건을 맞춰 볼 상황. 장치·앱·디스플레이를 모르면 그 조건이 있는 스킴은 맞지 않는다.
#[derive(Clone, Copy, Debug)]
pub struct Situation<'a> {
    pub bucket: Bucket,
    pub device: Option<&'a InputDevice>,
    pub app: Option<&'a str>,
    pub display: Option<&'a Display>,
}

impl<'a> Situation<'a> {
    pub fn class(bucket: Bucket) -> Self {
        Self { bucket, device: None, app: None, display: None }
    }
    pub fn app(self, app: Option<&'a str>) -> Self {
        Self { app, ..self }
    }
}

/// `제조사:제품[:일련번호]` 조건이 이 장치인가 (FR-INP-003). 일련번호를 적지 않으면 같은 모델 모두다.
fn device_matches(cond: &str, d: &InputDevice) -> bool {
    let (Some(v), Some(p)) = (d.vendor_id, d.product_id) else { return false };
    let mut parts = cond.splitn(3, ':');
    let mut hex = || parts.next().and_then(|s| u16::from_str_radix(s, 16).ok());
    hex() == Some(v) && hex() == Some(p) && parts.next().is_none_or(|s| d.serial.as_deref() == Some(s))
}

fn display_matches(cond: &str, d: &Display) -> bool {
    match cond {
        "builtin" => d.builtin,
        "external" => !d.builtin,
        id => d.id.0 == id,
    }
}

pub fn matches(s: &SchemeConfig, at: &Situation<'_>) -> bool {
    let c = &s.cond;
    s.enabled
        && c.device_class.as_deref().is_none_or(|k| at.bucket.matches_class(k))
        && c.device.as_deref().is_none_or(|k| at.device.is_some_and(|d| device_matches(k, d)))
        && c.display.as_deref().is_none_or(|k| at.display.is_some_and(|d| display_matches(k, d)))
        && c.app.as_ref().is_none_or(|k| at.app.is_some_and(|a| k.contains(a)))
}

/// 최종 스크롤 설정.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScrollSettings {
    pub direction: ScrollDirection,
    pub direction_horizontal: ScrollDirection,
    /// 방향을 따로 정하지 않았을 때 OS 설정의 반대로 (세로, 가로).
    pub reversed: (bool, bool),
    pub speed: f64,
    pub smooth: bool,
    pub step: f64,
    pub gain: f64,
    pub duration_ms: u64,
    pub easing: Easing,
    /// Shift, Ctrl, Alt, Cmd 순서 (FR-INP-031).
    pub modifiers: [ScrollModifier; 4],
}

impl Default for ScrollSettings {
    fn default() -> Self {
        Self {
            direction: ScrollDirection::System,
            direction_horizontal: ScrollDirection::System,
            reversed: (false, false),
            speed: 1.0,
            smooth: false,
            step: 40.0,
            gain: 2.5,
            duration_ms: 300,
            easing: Easing::ExpoOut,
            modifiers: [ScrollModifier::None; 4],
        }
    }
}

/// 항목별 출처 (FR-INP-009).
pub type Origins = Vec<(String, String)>;

fn set_origin(origins: &mut Option<Origins>, key: &str, from: &str) {
    let Some(origins) = origins else { return };
    if let Some(o) = origins.iter_mut().find(|(k, _)| k == key) {
        o.1 = from.to_string();
    } else {
        origins.push((key.to_string(), from.to_string()));
    }
}

impl ScrollSettings {
    fn apply(&mut self, p: &ScrollPatch, from: &str, origins: &mut Option<Origins>) {
        macro_rules! a {
            ($($f:ident),*) => { $( if let Some(v) = &p.$f { self.$f = v.clone(); set_origin(origins, stringify!($f), from); } )* };
        }
        a!(direction, direction_horizontal, speed, smooth, step, gain, duration_ms, easing);
        for (k, v) in &p.modifier {
            self.modifiers[*k as usize] = *v;
            set_origin(origins, ["modifier.shift", "modifier.ctrl", "modifier.alt", "modifier.cmd"][*k as usize], from);
        }
    }

    pub fn params(&self, os_natural: bool) -> ScrollParams {
        ScrollParams {
            invert_v: turn(self.direction, self.reversed.0, os_natural),
            invert_h: turn(self.direction_horizontal, self.reversed.1, os_natural),
            speed: self.speed as f32,
            smooth: self.smooth,
        }
    }

    pub fn smooth_params(&self) -> SmoothParams {
        SmoothParams { step: self.step, gain: self.gain, duration_us: self.duration_ms * 1000, easing: self.easing }
    }
}

fn turn(dir: ScrollDirection, reversed: bool, os_natural: bool) -> bool {
    if dir == ScrollDirection::System { reversed } else { invert(dir, os_natural) }
}

/// 값은 최종 방향이다 (FR-INP-023). OS 설정과 다를 때만 뒤집는다.
pub fn invert(dir: ScrollDirection, os_natural: bool) -> bool {
    match dir {
        ScrollDirection::System => false,
        ScrollDirection::Natural => !os_natural,
        ScrollDirection::Standard => os_natural,
    }
}

pub const DEFAULT_SCHEME: &str = "default";

/// 해석 결과. 정하지 않은 항목은 비어 있다("OS 그대로").
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Settings {
    pub scroll: ScrollSettings,
    pub pointer: PointerPatch,
    pub buttons: Buttons,
    pub gesture: GesturePatch,
    /// 기본 스킴부터 구체성 순서.
    pub matched: Vec<String>,
    pub origins: Origins,
}

fn apply_all(
    out: &mut Settings,
    from: &str,
    (scroll, pointer, buttons, gesture): (&ScrollPatch, &PointerPatch, &Buttons, &GesturePatch),
    origins: &mut Option<Origins>,
) {
    out.scroll.apply(scroll, from, origins);
    out.pointer.merge(pointer);
    out.gesture.merge(gesture);
    for (k, v) in buttons {
        out.buttons.insert(k.clone(), v.clone());
    }
    if origins.is_some() {
        let mut set = |on: bool, key: &str| {
            if on {
                set_origin(origins, key, from);
            }
        };
        set(pointer.speed.is_some(), "pointer.speed");
        set(pointer.acceleration.is_some(), "pointer.acceleration");
        set(pointer.curve.is_some(), "pointer.curve");
        set(gesture.button.is_some(), "gesture.button");
        set(gesture.threshold.is_some(), "gesture.threshold");
        for (d, v) in gesture.directions() {
            set(v.is_some(), &format!("gesture.{d}"));
        }
        for k in buttons.keys() {
            set(true, &format!("buttons.{k}"));
        }
    }
}

fn resolve_with(cfg: &InputConfig, at: &Situation<'_>, trace: bool) -> Settings {
    let mut origins = trace.then(Origins::new);
    let mut out = Settings {
        scroll: ScrollSettings::default(),
        pointer: PointerPatch::default(),
        buttons: Buttons::new(),
        gesture: GesturePatch::default(),
        matched: Vec::new(),
        origins: Origins::new(),
    };
    let r = &cfg.reverse;
    out.scroll.reversed = match at.bucket {
        Bucket::Mouse => (r.mouse, r.mouse_horizontal),
        Bucket::Trackpad => (r.trackpad, r.trackpad_horizontal),
        _ => (false, false),
    };
    let d = &cfg.default;
    apply_all(&mut out, DEFAULT_SCHEME, (&d.scroll, &d.pointer, &d.buttons, &d.gesture), &mut origins);
    // 구체성 오름차순(같으면 파일 순서). 뒤의 것이 덮어쓴다.
    let mut hit: Vec<&SchemeConfig> = cfg.scheme.iter().filter(|s| matches(s, at)).collect();
    hit.sort_by_key(|s| specificity(s));
    for s in &hit {
        apply_all(&mut out, &s.name, (&s.scroll, &s.pointer, &s.buttons, &s.gesture), &mut origins);
    }
    if let Some(o) = origins {
        out.origins = o;
        out.matched = std::iter::once(DEFAULT_SCHEME.to_string()).chain(hit.iter().map(|s| s.name.clone())).collect();
    }
    out
}

/// `resolve(schemes, device, app, display) -> Resolved` (§8.3). 출처를 함께 적는다.
pub fn resolve(cfg: &InputConfig, at: &Situation<'_>) -> Settings {
    resolve_with(cfg, at, true)
}

pub fn pointer_values(p: &PointerPatch) -> PointerValues {
    PointerValues { speed: p.speed_value(), acceleration: p.acceleration_value() }
}

/// 훅과 합성 스레드가 번호로만 아는 것들. 번호는 다시 쓰지 않으므로 표를 바꾼 뒤에 온
/// 옛 메시지도 누를 때 정한 동작으로 처리된다 (§11). 서로 다른 값만 쌓여 크기는 설정이 정한다.
#[derive(Debug, Default)]
pub struct Registry {
    actions: Vec<Action>,
    profiles: Vec<SmoothParams>,
}

fn intern<T: PartialEq>(v: &mut Vec<T>, item: T) -> u32 {
    let i = v.iter().position(|x| *x == item).unwrap_or_else(|| {
        v.push(item);
        v.len() - 1
    });
    i as u32
}

impl Registry {
    pub fn action(&self, id: u32) -> Option<&Action> {
        self.actions.get(id as usize)
    }
    pub fn profile(&self, id: u32) -> SmoothParams {
        self.profiles.get(id as usize).copied().unwrap_or_default()
    }

    fn button(&mut self, v: &ButtonValue, os: OsKind) -> ButtonAction {
        match v.resolve(os) {
            Ok(action::Resolved::Hook(a)) => a,
            Ok(action::Resolved::Run(a)) => ButtonAction::Act(intern(&mut self.actions, a)),
            Err(_) => ButtonAction::Pass,
        }
    }

    fn compile(&mut self, s: &Settings, exception: bool, os_natural: bool, os: OsKind) -> Resolved {
        let mut r = Resolved::default();
        // 예외 앱은 스크롤 변환 전체를 끈다 (FR-INP-033). 버튼은 그대로 둔다.
        if !exception {
            r.scroll = s.scroll.params(os_natural);
            r.modifiers = s.scroll.modifiers;
            r.profile = intern(&mut self.profiles, s.scroll.smooth_params());
        }
        for (name, v) in &s.buttons {
            if let Some(i) = button_index(name).filter(|i| (*i as usize) < MAX_BUTTONS) {
                r.buttons[i as usize] = self.button(v, os);
            }
        }
        if let Some(button) = s.gesture.button.as_deref().and_then(button_index) {
            let mut dirs = [None; 4];
            for (slot, (_, v)) in dirs.iter_mut().zip(s.gesture.directions()) {
                if let Some(ButtonAction::Act(id)) = v.map(|v| self.button(v, os)) {
                    *slot = Some(id);
                }
            }
            if dirs.iter().any(Option::is_some) {
                let threshold = s.gesture.threshold.unwrap_or(DEFAULT_THRESHOLD) as f32;
                r.gesture = Some(GestureRule { button, threshold, dirs });
            }
        }
        r
    }
}

/// 제스처 임계 거리 (px).
pub const DEFAULT_THRESHOLD: f64 = 40.0;

/// 컴파일 결과. 입력 허브에 넘길 표.
#[derive(Clone, Debug, Default)]
pub struct Compiled {
    pub table: InputTable,
    /// `apps[i]`는 표의 앱 칸 `i + 1`.
    pub apps: Vec<String>,
    /// 이벤트를 바꾸는 규칙이 하나라도 있는가. 없으면 훅을 구독하지 않는다.
    pub any_transform: bool,
    /// 앱·디스플레이 조건이 있는 포인터 설정이 있는가 (바뀔 때 다시 적용, FR-INP-043).
    pub pointer_by_app: bool,
    pub pointer_by_display: bool,
}

/// 컴파일러의 입력.
#[derive(Clone, Copy, Debug)]
pub struct Environment<'a> {
    pub exceptions: &'a [String],
    pub os_natural: bool,
    pub os: OsKind,
    pub devices: &'a [InputDevice],
    pub displays: &'a [Display],
}

/// 스킴 컴파일러 (FR-INP-008, 061).
pub fn compile(cfg: &InputConfig, env: &Environment<'_>, reg: &mut Registry) -> Compiled {
    let on = || cfg.scheme.iter().filter(|s| s.enabled);
    let has_pointer = |s: &SchemeConfig| s.pointer != PointerPatch::default();
    let mut out = Compiled {
        pointer_by_app: on().any(|s| s.cond.app.is_some() && has_pointer(s)),
        pointer_by_display: on().any(|s| s.cond.display.is_some() && has_pointer(s)),
        ..Default::default()
    };

    // 장치 칸: 종류 세 칸 + (장치 조건이 있을 때만) 연결된 장치마다 한 칸.
    let by_device = on().any(|s| s.cond.device.is_some());
    let mut rows: Vec<(Bucket, Option<&InputDevice>)> = Bucket::ALL.into_iter().map(|b| (b, None)).collect();
    let t = &mut out.table;
    t.class_default = [0, 1, 2];
    let mut per_class = [0usize; CLASS_SLOTS];
    for d in env.devices {
        let bucket = Bucket::of(d.class);
        let slot = if by_device {
            rows.push((bucket, Some(d)));
            rows.len() as u16 - 1
        } else {
            bucket as u16
        };
        t.devices.insert(device_key(&d.id), slot);
        per_class[bucket as usize] += 1;
        // 그 종류의 장치가 하나뿐이면 출처를 몰라도 그 장치다.
        t.class_default[bucket as usize] = if per_class[bucket as usize] == 1 { slot } else { bucket as u16 };
    }

    // 앱 칸: 조건과 예외에 나오는 앱만. 나머지는 "기타" 한 칸.
    let mut apps: BTreeSet<String> = env.exceptions.iter().cloned().collect();
    for s in on() {
        apps.extend(s.cond.app.iter().flat_map(|a| a.to_vec()));
    }
    out.apps = apps.into_iter().collect();
    let app_rows: Vec<(Option<&str>, bool)> = std::iter::once((None, false))
        .chain(out.apps.iter().map(|a| (Some(a.as_str()), env.exceptions.contains(a))))
        .collect();

    // 디스플레이 칸: 조건이 있을 때만.
    let mut displays: Vec<Option<&Display>> = vec![None];
    if on().any(|s| s.cond.display.is_some()) {
        for d in env.displays {
            t.displays.push((d.frame, displays.len() as u16));
            displays.push(Some(d));
        }
    }

    t.device_slots = rows.len() as u16;
    t.app_slots = app_rows.len() as u16;
    t.display_slots = displays.len() as u16;
    // 같은 스킴 묶음에 맞고 장치 종류가 같은 칸은 결과도 같다. 한 번만 푼다. 종류가 다르면 반전이 다를 수 있다 (FR-INP-035).
    let mut seen: HashMap<(Vec<usize>, bool, usize), u16> = HashMap::new();
    for (bucket, device) in &rows {
        for (app, exception) in &app_rows {
            for display in &displays {
                let at = Situation { bucket: *bucket, device: *device, app: *app, display: *display };
                let hit: Vec<usize> =
                    cfg.scheme.iter().enumerate().filter(|(_, s)| matches(s, &at)).map(|(i, _)| i).collect();
                let i = *seen.entry((hit, *exception, *bucket as usize)).or_insert_with(|| {
                    let r = reg.compile(&resolve_with(cfg, &at, false), *exception, env.os_natural, env.os);
                    out.any_transform |= !r.is_identity();
                    intern(&mut t.resolved, r) as u16
                });
                t.index.push(i);
            }
        }
    }
    let used = |id: u32| {
        let hit = |r: &Resolved| {
            r.buttons.contains(&ButtonAction::Act(id)) || r.gesture.is_some_and(|g| g.dirs.contains(&Some(id)))
        };
        t.resolved.iter().any(hit)
    };
    let chords = reg.actions.iter().enumerate().filter_map(|(i, a)| match a {
        Action::Keys(c) if used(i as u32) => Some((i as u32, *c)),
        _ => None,
    });
    let chords = chords.collect();
    t.chords = chords;
    out
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use x_pal::input::{EventMeta, HookTable};
    use x_pal::{DisplayId, Rect};

    use super::*;
    use crate::config::{Condition, OneOrMany};

    fn parse(src: &str) -> InputConfig {
        let (c, skipped) = InputConfig::parse(&toml::from_str(src).unwrap(), OsKind::Macos).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        c
    }

    fn device(id: &str, class: DeviceClass, vp: (u16, u16), serial: Option<&str>) -> InputDevice {
        InputDevice {
            id: id.into(),
            class,
            vendor_id: Some(vp.0),
            product_id: Some(vp.1),
            name: id.into(),
            builtin: false,
            serial: serial.map(String::from),
        }
    }

    fn display(id: &str, x: i32, builtin: bool) -> Display {
        let frame = Rect::new(x, 0, 1000, 800);
        Display { id: DisplayId(id.into()), frame, work_area: frame, scale: 1.0, primary: x == 0, builtin }
    }

    fn env<'a>(exceptions: &'a [String], devices: &'a [InputDevice], displays: &'a [Display]) -> Environment<'a> {
        Environment { exceptions, os_natural: true, os: OsKind::Macos, devices, displays }
    }

    fn build(cfg: &InputConfig, exceptions: &[String]) -> Compiled {
        compile(cfg, &env(exceptions, &[], &[]), &mut Registry::default())
    }

    /// 앱 이름 → 서비스가 매길 번호를 흉내 낸 표 조회.
    fn at(c: &Compiled, class: DeviceClass, app: Option<&str>, device: u64, x: f32) -> Resolved {
        let mut t = c.table.clone();
        t.apps = c.apps.iter().zip(1u16..).map(|(_, i)| (i as u32, i)).collect();
        let slot = app.and_then(|a| c.apps.iter().position(|b| b == a)).map_or(0, |i| i as u32 + 1);
        *t.lookup(class, slot, &EventMeta { device, x, y: 10.0, ..Default::default() }).unwrap()
    }

    const MOUSE_STANDARD: &str = r#"
[[scheme]]
name = "mouse"
if = { device-class = "mouse" }
scroll = { direction = "standard", smooth = true }
"#;

    /// FR-INP-023: 최종 방향. OS가 자연스러운 방향이면 "표준"만 뒤집는다.
    #[test]
    fn direction_is_final_not_relative() {
        assert!(!invert(ScrollDirection::Natural, true));
        assert!(invert(ScrollDirection::Standard, true));
        assert!(invert(ScrollDirection::Natural, false));
        assert!(!invert(ScrollDirection::System, false));
    }

    /// 시나리오 1: 마우스만 표준, 트랙패드는 그대로. 연속 스크롤을 내는 마우스도 장치를 알면 마우스다.
    #[test]
    fn fr_inp_002_021_per_device_class_direction() {
        let cfg = parse(MOUSE_STANDARD);
        let magic = [device("magic", DeviceClass::Mouse, (0x5ac, 0x269), None)];
        let c = compile(&cfg, &env(&[], &magic, &[]), &mut Registry::default());
        let mouse = at(&c, DeviceClass::Mouse, None, 0, 0.0).scroll;
        assert!(mouse.invert_v && mouse.smooth && !mouse.invert_h);
        assert!(at(&c, DeviceClass::Trackpad, None, 0, 0.0).is_identity());
        assert!(at(&c, DeviceClass::Trackpad, None, device_key("magic"), 0.0).scroll.invert_v);
        assert!(c.any_transform);
    }

    /// FR-INP-035: 마우스만 반대로. OS 설정이 어느 쪽이든 그 반대이고, 직접 정한 방향이 있으면 그것을 따른다.
    #[test]
    fn fr_inp_035_reverse_is_per_device_class() {
        let get = |src: &str, class| {
            let c = compile(&parse(src), &env(&[], &[], &[]), &mut Registry::default());
            let s = at(&c, class, None, 0, 0.0).scroll;
            (s.invert_v, s.invert_h, c.any_transform)
        };
        let on = "[reverse]\nmouse = true\n";
        assert_eq!(get(on, DeviceClass::Mouse), (true, false, true));
        assert_eq!(get(on, DeviceClass::Trackpad), (false, false, true));
        assert_eq!(get("[reverse]\ntrackpad_horizontal = true\n", DeviceClass::Trackpad), (false, true, true));
        let fixed = "[reverse]\nmouse = true\n[default.scroll]\ndirection = \"natural\"\n";
        assert!(!get(fixed, DeviceClass::Mouse).0, "정한 방향이 이미 자연스러운 스크롤이면 그대로 둔다");
        let s = ScrollSettings { reversed: (true, false), ..Default::default() };
        assert!(s.params(true).invert_v && s.params(false).invert_v);
    }

    /// FR-INP-003: 제조사·제품·일련번호로 장치를 고른다. 출처를 몰라도 그 종류가 하나뿐이면 그 장치다.
    #[test]
    fn fr_inp_003_specific_device() {
        let cfg = parse("[[scheme]]\nname = \"a\"\nif = { device = \"046d:c52b:S1\" }\nscroll = { speed = 2.0 }");
        let one = device("one", DeviceClass::Mouse, (0x46d, 0xc52b), Some("S1"));
        let two = device("two", DeviceClass::Mouse, (0x46d, 0xc52b), Some("S2"));
        let speed = |devs: &[InputDevice], id: &str| {
            let c = compile(&cfg, &env(&[], devs, &[]), &mut Registry::default());
            at(&c, DeviceClass::Mouse, None, if id.is_empty() { 0 } else { device_key(id) }, 0.0).scroll.speed
        };
        let both = [one.clone(), two.clone()];
        assert_eq!((speed(&both, "one"), speed(&both, "two")), (2.0, 1.0));
        assert_eq!(speed(&both, ""), 1.0, "둘 중 어느 것인지 모르면 장치 조건을 적용하지 않는다");
        assert_eq!(speed(&[one], ""), 2.0);
        assert_eq!(speed(&[two], ""), 1.0);
    }

    /// FR-INP-005: 포인터가 있는 디스플레이. 식별자, builtin, external.
    #[test]
    fn fr_inp_005_display_condition() {
        let displays = [display("1", 0, true), display("2", 1000, false)];
        for (cond, want) in [("builtin", (2.0, 1.0)), ("external", (1.0, 2.0)), ("2", (1.0, 2.0)), ("9", (1.0, 1.0))] {
            let cfg = parse(&format!(
                "[[scheme]]\nname = \"d\"\nif = {{ display = \"{cond}\" }}\nscroll = {{ speed = 2.0 }}"
            ));
            let c = compile(&cfg, &env(&[], &[], &displays), &mut Registry::default());
            let s = |x| at(&c, DeviceClass::Mouse, None, 0, x).scroll.speed;
            assert_eq!((s(10.0), s(1010.0)), want, "{cond}");
        }
    }

    /// FR-INP-006: 앱 조건(8)이 장치 종류(1)보다 이긴다. 정하지 않은 항목은 물려받는다(007).
    #[test]
    fn specificity_and_inheritance() {
        let game = "[[scheme]]\nname = \"game\"\nif = { app = \"g\" }\nscroll = { smooth = false }\n";
        let cfg = parse(&format!("{game}{MOUSE_STANDARD}"));
        let r = resolve(&cfg, &Situation::class(Bucket::Mouse).app(Some("g")));
        assert!(!r.scroll.smooth);
        assert_eq!(r.scroll.direction, ScrollDirection::Standard);
        assert_eq!(r.matched, vec!["default", "mouse", "game"]);
        let from = |k: &str| r.origins.iter().find(|(o, _)| o == k).map(|(_, s)| s.as_str());
        assert_eq!((from("smooth"), from("direction"), from("speed")), (Some("game"), Some("mouse"), None));
    }

    /// FR-INP-006: 가중치의 합으로 견준다. 앱(8) > 장치+디스플레이+종류(7) > 장치(4) > 디스플레이+종류(3).
    #[test]
    fn fr_inp_006_weights_are_summed() {
        let dev = device("m", DeviceClass::Mouse, (1, 2), None);
        let disp = display("1", 0, true);
        let at = Situation { bucket: Bucket::Mouse, device: Some(&dev), app: Some("g"), display: Some(&disp) };
        let conds = [
            "display = \"builtin\", device-class = \"mouse\"",
            "device = \"0001:0002\"",
            "device = \"0001:0002\", display = \"1\", device-class = \"mouse\"",
            "app = [\"x\", \"g\"]",
        ];
        // 파일 순서를 뒤집어 적어도 구체성이 이긴다.
        for n in 1..=conds.len() {
            let src: String = (0..n)
                .rev()
                .map(|i| {
                    format!(
                        "[[scheme]]\nname = \"s{i}\"\nif = {{ {} }}\nscroll = {{ speed = {}.5 }}\n",
                        conds[i],
                        i + 1
                    )
                })
                .collect();
            assert_eq!(resolve(&parse(&src), &at).scroll.speed, n as f64 + 0.5);
        }
    }

    /// 합이 같으면 뒤에 적힌 스킴이 이긴다.
    #[test]
    fn fr_inp_006_tie_later_wins() {
        let cfg = parse(
            "[[scheme]]\nname = \"a\"\nscroll = { speed = 2.0 }\n[[scheme]]\nname = \"b\"\nscroll = { speed = 3.0 }",
        );
        assert_eq!(resolve(&cfg, &Situation::class(Bucket::Other)).scroll.speed, 3.0);
    }

    /// 맞는 스킴이 없으면 기본 스킴과 같다. 아무 설정이 없으면 훅이 필요 없다.
    #[test]
    fn fr_inp_001_empty_config_is_identity() {
        let c = build(&InputConfig::default(), &[]);
        assert!(!c.any_transform);
        assert_eq!(c.table.resolved, vec![Resolved::default()]);
        let r = resolve(&InputConfig::default(), &Situation::class(Bucket::Mouse));
        assert_eq!(r.matched, vec!["default"]);
    }

    /// FR-INP-033: 예외 앱은 스크롤 변환이 없다. 버튼 배정은 남는다.
    #[test]
    fn exception_is_identity_rule() {
        let cfg = parse(&format!("[default.buttons]\nbutton4 = \"none\"\n{MOUSE_STANDARD}"));
        let c = build(&cfg, &["x.game".to_string()]);
        let r = at(&c, DeviceClass::Mouse, Some("x.game"), 0, 0.0);
        assert!(r.scroll.is_identity());
        assert_eq!(r.buttons[3], ButtonAction::Block);
        assert!(at(&c, DeviceClass::Mouse, Some("other"), 0, 0.0).scroll.invert_v);
    }

    #[test]
    fn fr_inp_010_disabled_scheme_ignored() {
        let cfg = parse(&format!("[scheme_enabled]\nmouse = false\n{MOUSE_STANDARD}"));
        assert!(!build(&cfg, &[]).any_transform);
    }

    /// FR-INP-055: 제스처 규칙과 동작 번호. 같은 동작은 같은 번호이고 번호는 다시 쓰지 않는다.
    #[test]
    fn fr_inp_055_gesture_compiles_and_ids_are_stable() {
        let mut reg = Registry::default();
        let src = "[default.gesture]\nbutton = \"button5\"\nup = { command = \"window.snap.maximize\" }\nleft = { keys = \"Mod+[\" }\n";
        let c = compile(&parse(src), &env(&[], &[], &[]), &mut reg);
        let g = at(&c, DeviceClass::Mouse, None, 0, 0.0).gesture.unwrap();
        assert_eq!((g.button, g.threshold, g.dirs), (4, 40.0, [Some(0), None, Some(1), None]));
        let c2 = compile(&parse("[default.buttons]\nmiddle = \"back\""), &env(&[], &[], &[]), &mut reg);
        // 뒤로는 ⌘[이므로 제스처의 왼쪽과 같은 동작이다.
        assert_eq!(at(&c2, DeviceClass::Mouse, None, 0, 0.0).buttons[2], ButtonAction::Act(1));
        assert!(matches!(reg.action(0), Some(Action::Command { .. })));
    }

    /// FR-INP-008: 스킴 50개, 장치 8개에서 표가 작고 훅이 규칙 엔진 없이 표만 읽는다.
    #[test]
    fn fr_inp_008_table_stays_small() {
        let src: String = (0..50)
            .map(|i| format!("[[scheme]]\nname = \"s{i}\"\nif = {{ app = \"app{i}\", device = \"0001:000{}\" }}\nscroll = {{ speed = {}.0 }}\n", i % 8, 1 + i % 9))
            .collect();
        let devices: Vec<_> = (0..8).map(|i| device(&format!("d{i}"), DeviceClass::Mouse, (1, i), None)).collect();
        let c = compile(&parse(&src), &env(&[], &devices, &[]), &mut Registry::default());
        let t = &c.table;
        let bytes = t.index.len() * 2 + t.resolved.len() * std::mem::size_of::<Resolved>();
        assert!(bytes < 64 * 1024, "{bytes}");
        assert_eq!(at(&c, DeviceClass::Mouse, Some("app9"), device_key("d1"), 0.0).scroll.speed, 1.0);
        assert_eq!(at(&c, DeviceClass::Mouse, Some("app10"), device_key("d2"), 0.0).scroll.speed, 2.0);
        assert!(HookTable { input: Some(c.table), ..Default::default() }.needs_hook());
    }

    fn cond() -> impl Strategy<Value = Condition> {
        (any::<[bool; 4]>(), 0..2usize, 0..2usize).prop_map(|(b, app, class)| Condition {
            device_class: b[0].then(|| ["mouse", "trackpad"][class].to_string()),
            device: b[1].then(|| "0001:0002".to_string()),
            app: b[2].then(|| OneOrMany::One(["a", "b"][app].to_string())),
            display: b[3].then(|| "builtin".to_string()),
        })
    }

    prop_compose! {
        fn schemes()(items in proptest::collection::vec((cond(), 1u8..100, any::<bool>(), any::<bool>()), 0..8)) -> Vec<SchemeConfig> {
            items.into_iter().enumerate().map(|(i, (cond, speed, smooth, enabled))| SchemeConfig {
                name: format!("s{i}"),
                enabled,
                origin: None,
                cond,
                scroll: ScrollPatch {
                    speed: Some(speed as f64 / 10.0),
                    smooth: smooth.then_some(true),
                    ..Default::default()
                },
                pointer: PointerPatch::default(),
                buttons: Buttons::new(),
                gesture: GesturePatch::default(),
            }).collect()
        }
    }

    proptest! {
        /// §8.3: 결정적이다. 구체성이 모두 다르면 순서를 바꿔도 같다. 맞는 스킴이 없으면 기본 스킴이다.
        /// 표를 조회한 값은 직접 푼 값과 같다.
        #[test]
        fn fr_inp_006_007_resolve_properties(list in schemes(), known in any::<[bool; 3]>()) {
            let dev = device("m", DeviceClass::Mouse, (1, 2), None);
            let disp = display("1", 0, true);
            let s = Situation {
                bucket: Bucket::Mouse,
                device: known[0].then_some(&dev),
                app: known[1].then_some("a"),
                display: known[2].then_some(&disp),
            };
            let cfg = InputConfig { scheme: list.clone(), ..Default::default() };
            let r = resolve(&cfg, &s);
            prop_assert_eq!(&r, &resolve(&cfg, &s));
            if !list.iter().any(|x| matches(x, &s)) {
                prop_assert_eq!(&r, &resolve(&InputConfig::default(), &s));
            }
            let mut distinct = list.clone();
            let mut seen = BTreeSet::new();
            distinct.retain(|x| seen.insert(specificity(x)));
            let forward = resolve(&InputConfig { scheme: distinct.clone(), ..Default::default() }, &s);
            distinct.reverse();
            prop_assert_eq!(forward, resolve(&InputConfig { scheme: distinct, ..Default::default() }, &s));

            let devs: Vec<_> = known[0].then(|| dev.clone()).into_iter().collect();
            let disps: Vec<_> = known[2].then(|| disp.clone()).into_iter().collect();
            let c = compile(&cfg, &env(&[], &devs, &disps), &mut Registry::default());
            let got = at(&c, DeviceClass::Mouse, s.app, 0, 10.0);
            prop_assert_eq!(got.scroll, r.scroll.params(true));
        }
    }
}
