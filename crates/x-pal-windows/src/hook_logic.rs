//! 저수준 훅의 순수 판정: 반복 입력, AltGr, 휠 값, 재주입 순서, 훅 생존 판단.
//! 콜백이 부르는 함수는 할당이 없다.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::Duration;

use x_pal::DeviceClass;
use x_pal::input::{Mods, RawEvent};

use crate::keymap::{MOD_VKS, SCAN_ALTGR_CTRL};

/// 휠 한 칸의 값.
pub const WHEEL_DELTA: i32 = 120;
/// 휠 한 칸으로 치는 거리 (점). 부드러운 스크롤의 기본 단계와 같다.
pub const PX_PER_NOTCH: f64 = 40.0;
/// 이보다 뜸하면 반복 입력이 아니다. OS의 첫 반복 지연은 최대 1초다.
const REPEAT_GAP_MS: u32 = 1200;

/// 저수준 훅은 반복 여부를 알려 주지 않는다. 뗌을 놓쳤을 때(관리자 권한 창) 굳지 않도록 시간도 본다.
pub struct Repeats {
    down: [bool; 256],
    at: [u32; 256],
}

impl Default for Repeats {
    fn default() -> Self {
        Self { down: [false; 256], at: [0; 256] }
    }
}

impl Repeats {
    pub fn press(&mut self, vk: u32, time_ms: u32) -> bool {
        let i = (vk & 0xFF) as usize;
        let repeat = self.down[i] && time_ms.wrapping_sub(self.at[i]) <= REPEAT_GAP_MS;
        self.down[i] = true;
        self.at[i] = time_ms;
        repeat
    }

    pub fn release(&mut self, vk: u32) {
        self.down[(vk & 0xFF) as usize] = false;
    }
}

/// AltGr은 Ctrl + 오른쪽 Alt로 온다. 글자를 치는 중이므로 단축키의 수식키로 치지 않는다.
#[derive(Clone, Copy, Debug, Default)]
pub struct AltGr(bool);

impl AltGr {
    /// `down`은 누름인가. 가짜 Ctrl이면 참을 돌려준다(판정기에 넘기지 않는다).
    pub fn observe(&mut self, vk: u32, scan: u32, down: bool) -> bool {
        if scan == SCAN_ALTGR_CTRL {
            self.0 = down;
            return true;
        }
        if vk == 0xA5 && !down {
            self.0 = false;
        }
        false
    }

    pub fn strip(self, m: Mods) -> Mods {
        if self.0 { Mods(m.0 & !(Mods::CTRL.0 | Mods::ALT.0)) } else { m }
    }
}

/// 지금 눌린 수식키. `down`은 가상 키가 눌려 있는지 묻는다.
pub fn mods(down: impl Fn(u16) -> bool) -> Mods {
    MOD_VKS.iter().filter(|(_, l, r)| down(*l) || down(*r)).fold(Mods::NONE, |a, (m, ..)| a | *m)
}

/// 이벤트 하나를 반영한 수식키. OS의 키 상태는 콜백이 끝난 뒤에 바뀐다.
pub fn apply_modifier(m: Mods, vk: u32, down: bool, other_side: bool) -> Mods {
    match MOD_VKS.iter().find(|(_, l, r)| *l as u32 == vk || *r as u32 == vk) {
        Some((bit, ..)) if down => m | *bit,
        Some((bit, ..)) if !other_side => Mods(m.0 & !bit.0),
        _ => m,
    }
}

/// 휠 이벤트. PAL 규약: `dy` 양수는 위로, `dx` 양수는 왼쪽으로(macOS와 같다). Windows의 가로 휠은 오른쪽이 양수다.
/// `class`는 Raw Input으로 추정한 출처. 모르면 한 칸 단위가 아닌 값을 트랙패드로 본다.
pub fn scroll_event(delta: i32, horizontal: bool, class: DeviceClass) -> RawEvent {
    let continuous = match class {
        DeviceClass::Trackpad => true,
        DeviceClass::Mouse | DeviceClass::Trackball => false,
        _ => delta % WHEEL_DELTA != 0,
    };
    let unit = if continuous { PX_PER_NOTCH as f32 } else { 1.0 };
    let v = delta as f32 / WHEEL_DELTA as f32 * unit;
    let device = match (class, continuous) {
        (DeviceClass::Unknown | DeviceClass::Keyboard, true) => DeviceClass::Trackpad,
        (DeviceClass::Unknown | DeviceClass::Keyboard, false) => DeviceClass::Mouse,
        (c, _) => c,
    };
    if horizontal {
        RawEvent::Scroll { dx: -v, dy: 0.0, continuous, device }
    } else {
        RawEvent::Scroll { dx: 0.0, dy: v, continuous, device }
    }
}

/// 휠 값으로 바꾸고 남은 소수를 다음으로 넘긴다 (FR-INP-030).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WheelCarry {
    x: f64,
    y: f64,
}

impl WheelCarry {
    /// 칸 단위의 값 → (가로, 세로) 휠 값. 부호는 Windows 규약으로 바뀐다.
    pub fn notches(&mut self, dx: f64, dy: f64) -> (i32, i32) {
        let one = |acc: &mut f64, v: f64| {
            // 방향이 바뀌면 남은 양을 버린다. 반대로 새는 움직임을 막는다.
            if *acc * v < 0.0 {
                *acc = 0.0;
            }
            *acc += v * WHEEL_DELTA as f64;
            // 0.1처럼 이진수로 딱 떨어지지 않는 값의 오차로 1이 밀리지 않게 한다.
            let w = (*acc + acc.signum() * 1e-6).trunc();
            *acc -= w;
            w as i32
        };
        (one(&mut self.x, -dx), one(&mut self.y, dy))
    }

    pub fn pixels(&mut self, dx: f64, dy: f64) -> (i32, i32) {
        self.notches(dx / PX_PER_NOTCH, dy / PX_PER_NOTCH)
    }
}

/// 바꾼 스크롤을 다시 주입할 때 떼었다 다시 누를 수식키(가상 키). 실제로 눌린 쪽만.
pub fn keys_to_lift(clear: Mods, down: impl Fn(u16) -> bool) -> Vec<u16> {
    MOD_VKS.iter().filter(|(m, ..)| clear.contains(*m)).flat_map(|(_, l, r)| [*l, *r]).filter(|vk| down(*vk)).collect()
}

/// 가로챈 뒤 수식키만 남으면 메뉴가 열리는 조합인가 (Win → 시작 메뉴, Alt → 메뉴 막대).
pub fn opens_menu(m: Mods) -> bool {
    m.contains(Mods::CMD) || m.contains(Mods::ALT)
}

/// Raw Input이 마지막으로 알린 장치. 훅은 이벤트의 장치를 알 수 없어 이것으로 추정한다 (SP-06).
/// Raw Input 통지는 대개 같은 이벤트의 훅보다 늦게 오므로 "직전에 쓴 장치"가 된다.
#[derive(Debug, Default)]
pub struct LastDevice {
    key: AtomicU64,
    class: AtomicU8,
}

impl LastDevice {
    pub fn set(&self, key: u64, class: DeviceClass) {
        self.key.store(key, Ordering::Relaxed);
        self.class.store(class_code(class), Ordering::Release);
    }

    pub fn get(&self) -> (u64, DeviceClass) {
        let c = match self.class.load(Ordering::Acquire) {
            1 => DeviceClass::Mouse,
            2 => DeviceClass::Trackpad,
            3 => DeviceClass::Trackball,
            _ => DeviceClass::Unknown,
        };
        (self.key.load(Ordering::Relaxed), c)
    }
}

fn class_code(c: DeviceClass) -> u8 {
    match c {
        DeviceClass::Mouse => 1,
        DeviceClass::Trackpad => 2,
        DeviceClass::Trackball => 3,
        _ => 0,
    }
}

/// 감시 스레드의 판단 (specs/07 §8.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Alive,
    /// OS는 입력을 봤는데 훅은 못 봤다. 표식 붙인 이벤트로 확인한 뒤 재설치한다.
    Suspect,
}

const LAG_MS: u32 = 500;
const WATCH_MIN: Duration = Duration::from_secs(2);
const WATCH_MAX: Duration = Duration::from_secs(30);

/// `reachable`이 거짓이면(잠금 화면, 관리자 권한 창) 훅이 입력을 못 받는 것이 정상이다.
pub fn health(os_last_ms: u32, hook_last_ms: u32, reachable: bool) -> Health {
    let ahead = os_last_ms.wrapping_sub(hook_last_ms) as i32;
    if reachable && ahead > LAG_MS as i32 { Health::Suspect } else { Health::Alive }
}

/// 새 입력이 없으면 확인 간격을 30초까지 늘린다.
pub fn next_interval(prev: Duration, had_input: bool) -> Duration {
    if had_input { WATCH_MIN } else { (prev * 2).clamp(WATCH_MIN, WATCH_MAX) }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn repeat_needs_a_recent_press() {
        let mut r = Repeats::default();
        assert!(!r.press(0x41, 1000));
        assert!(r.press(0x41, 1500));
        r.release(0x41);
        assert!(!r.press(0x41, 1600));
        // 뗌을 놓친 키는 나중에 누르면 새 누름이다.
        assert!(!r.press(0x41, 9000));
        // 시각이 한 바퀴 돌아도 된다.
        assert!(!r.press(0x42, u32::MAX - 10));
        assert!(r.press(0x42, 20));
    }

    #[test]
    fn altgr_does_not_trigger_ctrl_alt_hotkeys() {
        let mut a = AltGr::default();
        let all = Mods::CTRL | Mods::ALT | Mods::SHIFT;
        assert_eq!(a.strip(all), all);
        assert!(a.observe(0xA2, SCAN_ALTGR_CTRL, true));
        assert!(!a.observe(0xA5, 0x38, true));
        assert_eq!(a.strip(all), Mods::SHIFT);
        a.observe(0xA5, 0x38, false);
        assert_eq!(a.strip(all), all);
    }

    #[test]
    fn modifiers_include_the_current_event() {
        assert_eq!(mods(|vk| vk == 0xA1 || vk == 0x5C), Mods::SHIFT | Mods::CMD);
        assert_eq!(apply_modifier(Mods::NONE, 0xA0, true, false), Mods::SHIFT);
        assert_eq!(apply_modifier(Mods::SHIFT, 0xA0, false, false), Mods::NONE);
        // 반대쪽 Shift가 아직 눌려 있다.
        assert_eq!(apply_modifier(Mods::SHIFT, 0xA0, false, true), Mods::SHIFT);
        assert_eq!(apply_modifier(Mods::ALT, 0x41, true, false), Mods::ALT);
    }

    #[test]
    fn fr_inp_020_wheel_signs_match_the_pal_convention() {
        let e = scroll_event(120, false, DeviceClass::Mouse);
        assert_eq!(e, RawEvent::Scroll { dx: 0.0, dy: 1.0, continuous: false, device: DeviceClass::Mouse });
        // 오른쪽으로 미는 가로 휠은 dx 음수.
        let e = scroll_event(120, true, DeviceClass::Mouse);
        assert_eq!(e, RawEvent::Scroll { dx: -1.0, dy: 0.0, continuous: false, device: DeviceClass::Mouse });
        assert_eq!(WheelCarry::default().notches(-1.0, 1.0), (120, 120));
    }

    #[test]
    fn fr_inp_002_unknown_device_is_guessed_from_the_step() {
        let e = scroll_event(-30, false, DeviceClass::Unknown);
        assert_eq!(e, RawEvent::Scroll { dx: 0.0, dy: -10.0, continuous: true, device: DeviceClass::Trackpad });
        // 고해상도 휠은 마우스임을 알면 트랙패드로 보지 않는다.
        let e = scroll_event(-30, false, DeviceClass::Mouse);
        assert_eq!(e, RawEvent::Scroll { dx: 0.0, dy: -0.25, continuous: false, device: DeviceClass::Mouse });
    }

    #[test]
    fn fr_inp_031_lifts_only_held_modifiers() {
        let held = |vk| vk == 0xA0 || vk == 0xA2;
        assert_eq!(keys_to_lift(Mods::SHIFT | Mods::ALT, held), [0xA0]);
        assert!(opens_menu(Mods::CMD | Mods::SHIFT) && opens_menu(Mods::ALT) && !opens_menu(Mods::CTRL));
    }

    #[test]
    fn fr_inp_062_hook_loss_is_suspected_only_when_input_could_arrive() {
        assert_eq!(health(10_600, 10_000, true), Health::Suspect);
        assert_eq!(health(10_400, 10_000, true), Health::Alive);
        assert_eq!(health(20_000, 10_000, false), Health::Alive);
        // 훅이 더 최근이면 살아 있다. 시계가 한 바퀴 돌아도 같다.
        assert_eq!(health(10_000, 10_900, true), Health::Alive);
        assert_eq!(health(400, u32::MAX - 200, true), Health::Suspect);
        assert_eq!(next_interval(Duration::from_secs(2), false), Duration::from_secs(4));
        assert_eq!(next_interval(Duration::from_secs(30), false), Duration::from_secs(30));
        assert_eq!(next_interval(Duration::from_secs(30), true), Duration::from_secs(2));
    }

    #[test]
    fn last_device_round_trips() {
        let d = LastDevice::default();
        assert_eq!(d.get(), (0, DeviceClass::Unknown));
        d.set(7, DeviceClass::Trackpad);
        assert_eq!(d.get(), (7, DeviceClass::Trackpad));
    }

    proptest! {
        /// FR-INP-030: 잘게 나눠 보내도 합이 어긋나지 않는다.
        #[test]
        fn fr_inp_030_wheel_carry_keeps_the_sum(steps in prop::collection::vec(0.01f64..30.0, 1..60)) {
            let mut c = WheelCarry::default();
            let sum: i32 = steps.iter().map(|s| c.pixels(0.0, *s).1).sum();
            let want = steps.iter().sum::<f64>() / PX_PER_NOTCH * WHEEL_DELTA as f64;
            prop_assert!((sum as f64 - want).abs() <= 1.0, "{} {}", sum, want);
        }
    }
}
