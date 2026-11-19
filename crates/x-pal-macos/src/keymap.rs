//! macOS 가상 키 코드(kVK_*, HIToolbox/Events.h) ↔ [`Key`] 표. 콜백에서 쓰므로 할당이 없다.

use x_pal::input::Key;

const N: usize = 128;

/// kVK → Key. 인덱스가 키 코드.
pub static KVK_TO_KEY: [Option<Key>; N] = build();

const PAIRS: &[(u16, Key)] = &[
    (0x00, Key::A),
    (0x01, Key::S),
    (0x02, Key::D),
    (0x03, Key::F),
    (0x04, Key::H),
    (0x05, Key::G),
    (0x06, Key::Z),
    (0x07, Key::X),
    (0x08, Key::C),
    (0x09, Key::V),
    (0x0B, Key::B),
    (0x0C, Key::Q),
    (0x0D, Key::W),
    (0x0E, Key::E),
    (0x0F, Key::R),
    (0x10, Key::Y),
    (0x11, Key::T),
    (0x12, Key::Num1),
    (0x13, Key::Num2),
    (0x14, Key::Num3),
    (0x15, Key::Num4),
    (0x16, Key::Num6),
    (0x17, Key::Num5),
    (0x18, Key::Equal),
    (0x19, Key::Num9),
    (0x1A, Key::Num7),
    (0x1B, Key::Minus),
    (0x1C, Key::Num8),
    (0x1D, Key::Num0),
    (0x1E, Key::RightBracket),
    (0x1F, Key::O),
    (0x20, Key::U),
    (0x21, Key::LeftBracket),
    (0x22, Key::I),
    (0x23, Key::P),
    (0x24, Key::Enter),
    (0x25, Key::L),
    (0x26, Key::J),
    (0x27, Key::Quote),
    (0x28, Key::K),
    (0x29, Key::Semicolon),
    (0x2A, Key::Backslash),
    (0x2B, Key::Comma),
    (0x2C, Key::Slash),
    (0x2D, Key::N),
    (0x2E, Key::M),
    (0x2F, Key::Period),
    (0x30, Key::Tab),
    (0x31, Key::Space),
    (0x32, Key::Grave),
    (0x33, Key::Backspace),
    (0x35, Key::Escape),
    (0x36, Key::RightCmd),
    (0x37, Key::LeftCmd),
    (0x38, Key::LeftShift),
    (0x39, Key::CapsLock),
    (0x3A, Key::LeftAlt),
    (0x3B, Key::LeftCtrl),
    (0x3C, Key::RightShift),
    (0x3D, Key::RightAlt),
    (0x3E, Key::RightCtrl),
    (0x3F, Key::Fn),
    (0x40, Key::F17),
    (0x4F, Key::F18),
    (0x50, Key::F19),
    (0x5A, Key::F20),
    (0x60, Key::F5),
    (0x61, Key::F6),
    (0x62, Key::F7),
    (0x63, Key::F3),
    (0x64, Key::F8),
    (0x65, Key::F9),
    (0x67, Key::F11),
    (0x69, Key::F13),
    (0x6A, Key::F16),
    (0x6B, Key::F14),
    (0x6D, Key::F10),
    (0x6F, Key::F12),
    (0x71, Key::F15),
    (0x73, Key::Home),
    (0x74, Key::PageUp),
    (0x75, Key::Delete),
    (0x76, Key::F4),
    (0x77, Key::End),
    (0x78, Key::F2),
    (0x79, Key::PageDown),
    (0x7A, Key::F1),
    (0x7B, Key::Left),
    (0x7C, Key::Right),
    (0x7D, Key::Down),
    (0x7E, Key::Up),
];

/// 숫자 패드 Enter(0x4C)는 Enter로 취급한다(역방향 표에는 넣지 않는다).
const KEYPAD_ENTER: u16 = 0x4C;

const fn build() -> [Option<Key>; N] {
    let mut t = [None; N];
    let mut i = 0;
    while i < PAIRS.len() {
        t[PAIRS[i].0 as usize] = Some(PAIRS[i].1);
        i += 1;
    }
    t[KEYPAD_ENTER as usize] = Some(Key::Enter);
    t
}

#[inline]
pub fn key_from_kvk(code: i64) -> Option<Key> {
    if (0..N as i64).contains(&code) { KVK_TO_KEY[code as usize] } else { None }
}

/// Key → kVK (합성용).
pub fn kvk_from_key(key: Key) -> Option<u16> {
    PAIRS.iter().find(|(_, k)| *k == key).map(|(c, _)| *c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_table_roundtrip() {
        for (code, key) in PAIRS {
            assert_eq!(key_from_kvk(*code as i64), Some(*key));
            assert_eq!(kvk_from_key(*key), Some(*code));
        }
        assert_eq!(key_from_kvk(0x4C), Some(Key::Enter));
        assert_eq!(kvk_from_key(Key::Enter), Some(0x24));
        assert_eq!(key_from_kvk(-1), None);
        assert_eq!(key_from_kvk(500), None);
        assert_eq!(kvk_from_key(Key::V), Some(9));
    }
}
