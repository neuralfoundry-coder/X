//! 물리 키(스캔 코드) ↔ [`Key`] ↔ 가상 키.
//!
//! 단축키는 물리 키 기준이다 (specs/10 §11). 가상 키는 자판 배열에 따라 달라지므로 스캔 코드를 먼저 본다.
//! 스캔 코드 없이 합성된 이벤트(스캔 코드 0)만 가상 키로 찾는다.

use x_pal::input::{Key, Mods};

/// 확장 키 표시. 스캔 코드의 위 바이트에 둔다.
pub const EXT: u16 = 0xE000;
pub const VK_HANGUL: u16 = 0x15;
pub const VK_HANJA: u16 = 0x19;
/// 메뉴가 열리지 않게 끼워 넣는, 아무 뜻이 없는 가상 키.
pub const VK_DUMMY: u16 = 0xFF;
/// AltGr을 누르면 OS가 앞에 끼워 넣는 가짜 왼쪽 Ctrl의 스캔 코드.
pub const SCAN_ALTGR_CTRL: u32 = 0x21D;

/// (키, 스캔 코드, 가상 키)
#[rustfmt::skip]
const TABLE: &[(Key, u16, u16)] = &[
    (Key::A, 0x1E, 0x41), (Key::B, 0x30, 0x42), (Key::C, 0x2E, 0x43), (Key::D, 0x20, 0x44), (Key::E, 0x12, 0x45),
    (Key::F, 0x21, 0x46), (Key::G, 0x22, 0x47), (Key::H, 0x23, 0x48), (Key::I, 0x17, 0x49), (Key::J, 0x24, 0x4A),
    (Key::K, 0x25, 0x4B), (Key::L, 0x26, 0x4C), (Key::M, 0x32, 0x4D), (Key::N, 0x31, 0x4E), (Key::O, 0x18, 0x4F),
    (Key::P, 0x19, 0x50), (Key::Q, 0x10, 0x51), (Key::R, 0x13, 0x52), (Key::S, 0x1F, 0x53), (Key::T, 0x14, 0x54),
    (Key::U, 0x16, 0x55), (Key::V, 0x2F, 0x56), (Key::W, 0x11, 0x57), (Key::X, 0x2D, 0x58), (Key::Y, 0x15, 0x59),
    (Key::Z, 0x2C, 0x5A),
    (Key::Num1, 0x02, 0x31), (Key::Num2, 0x03, 0x32), (Key::Num3, 0x04, 0x33), (Key::Num4, 0x05, 0x34),
    (Key::Num5, 0x06, 0x35), (Key::Num6, 0x07, 0x36), (Key::Num7, 0x08, 0x37), (Key::Num8, 0x09, 0x38),
    (Key::Num9, 0x0A, 0x39), (Key::Num0, 0x0B, 0x30),
    (Key::Left, EXT | 0x4B, 0x25), (Key::Up, EXT | 0x48, 0x26), (Key::Right, EXT | 0x4D, 0x27),
    (Key::Down, EXT | 0x50, 0x28),
    (Key::Enter, 0x1C, 0x0D), (Key::Space, 0x39, 0x20), (Key::Backspace, 0x0E, 0x08), (Key::Tab, 0x0F, 0x09),
    (Key::Escape, 0x01, 0x1B), (Key::Delete, EXT | 0x53, 0x2E), (Key::Home, EXT | 0x47, 0x24),
    (Key::End, EXT | 0x4F, 0x23), (Key::PageUp, EXT | 0x49, 0x21), (Key::PageDown, EXT | 0x51, 0x22),
    (Key::F1, 0x3B, 0x70), (Key::F2, 0x3C, 0x71), (Key::F3, 0x3D, 0x72), (Key::F4, 0x3E, 0x73), (Key::F5, 0x3F, 0x74),
    (Key::F6, 0x40, 0x75), (Key::F7, 0x41, 0x76), (Key::F8, 0x42, 0x77), (Key::F9, 0x43, 0x78),
    (Key::F10, 0x44, 0x79), (Key::F11, 0x57, 0x7A), (Key::F12, 0x58, 0x7B), (Key::F13, 0x64, 0x7C),
    (Key::F14, 0x65, 0x7D), (Key::F15, 0x66, 0x7E), (Key::F16, 0x67, 0x7F), (Key::F17, 0x68, 0x80),
    (Key::F18, 0x69, 0x81), (Key::F19, 0x6A, 0x82), (Key::F20, 0x6B, 0x83), (Key::F21, 0x6C, 0x84),
    (Key::F22, 0x6D, 0x85), (Key::F23, 0x6E, 0x86), (Key::F24, 0x76, 0x87),
    (Key::Minus, 0x0C, 0xBD), (Key::Equal, 0x0D, 0xBB), (Key::LeftBracket, 0x1A, 0xDB),
    (Key::RightBracket, 0x1B, 0xDD), (Key::Backslash, 0x2B, 0xDC), (Key::Semicolon, 0x27, 0xBA),
    (Key::Quote, 0x28, 0xDE), (Key::Comma, 0x33, 0xBC), (Key::Period, 0x34, 0xBE), (Key::Slash, 0x35, 0xBF),
    (Key::Grave, 0x29, 0xC0),
    (Key::LeftShift, 0x2A, 0xA0), (Key::RightShift, 0x36, 0xA1), (Key::LeftCtrl, 0x1D, 0xA2),
    (Key::RightCtrl, EXT | 0x1D, 0xA3), (Key::LeftAlt, 0x38, 0xA4), (Key::RightAlt, EXT | 0x38, 0xA5),
    (Key::LeftCmd, EXT | 0x5B, 0x5B), (Key::RightCmd, EXT | 0x5C, 0x5C), (Key::CapsLock, 0x3A, 0x14),
];

/// 훅 이벤트의 키. 한/영·한자 키는 오른쪽 Alt·Ctrl과 스캔 코드가 같지만 수식키가 아니므로 `None`이다.
pub fn key_from_event(vk: u32, scan: u32, extended: bool) -> Option<Key> {
    if vk == VK_HANGUL as u32 || vk == VK_HANJA as u32 {
        return None;
    }
    if scan == 0 {
        return TABLE.iter().find(|(_, _, v)| *v as u32 == vk).map(|(k, ..)| *k);
    }
    // 저수준 훅은 오른쪽 Shift에도 확장 표시를 붙인다.
    let code = if extended && scan != 0x36 { EXT as u32 | scan } else { scan };
    TABLE.iter().find(|(_, s, _)| *s as u32 == code).map(|(k, ..)| *k)
}

/// (스캔 코드, 확장 키인가, US 배열의 가상 키). `Fn`은 OS에 오지 않는다.
pub fn codes(key: Key) -> Option<(u16, bool, u16)> {
    let (_, s, v) = TABLE.iter().find(|(k, ..)| *k == key)?;
    Some((s & 0xFF, s & EXT != 0, *v))
}

/// 수식키 비트마다의 왼쪽·오른쪽 가상 키.
pub const MOD_VKS: [(Mods, u16, u16); 4] =
    [(Mods::SHIFT, 0xA0, 0xA1), (Mods::CTRL, 0xA2, 0xA3), (Mods::ALT, 0xA4, 0xA5), (Mods::CMD, 0x5B, 0x5C)];

/// 조합을 누르거나 뗄 때의 키 순서. 수식키를 먼저 누르고 나중에 뗀다.
pub fn chord_steps(mods: Mods, key: Key, down: bool) -> Option<Vec<(Key, bool)>> {
    codes(key)?;
    let held = [
        (Mods::CTRL, Key::LeftCtrl),
        (Mods::ALT, Key::LeftAlt),
        (Mods::SHIFT, Key::LeftShift),
        (Mods::CMD, Key::LeftCmd),
    ];
    let mut keys: Vec<Key> = held.into_iter().filter(|(m, _)| mods.contains(*m)).map(|(_, k)| k).collect();
    keys.push(key);
    if !down {
        keys.reverse();
    }
    Some(keys.into_iter().map(|k| (k, down)).collect())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn table_is_a_bijection_and_covers_every_key() {
        assert_eq!(TABLE.iter().map(|t| t.0).collect::<HashSet<_>>().len(), TABLE.len());
        assert_eq!(TABLE.iter().map(|t| t.1).collect::<HashSet<_>>().len(), TABLE.len());
        assert_eq!(TABLE.iter().map(|t| t.2).collect::<HashSet<_>>().len(), TABLE.len());
        for v in 1..=Key::Fn as u16 {
            let k = Key::from_u16(v).unwrap();
            assert_eq!(codes(k).is_some(), k != Key::Fn, "{k:?}");
        }
    }

    #[test]
    fn fr_cmd_010_hotkeys_follow_physical_position() {
        // 독일어 자판의 Z 자리(가상 키 Y)는 US의 Z 자리 = 스캔 0x2C.
        assert_eq!(key_from_event(0x59, 0x2C, false), Some(Key::Z));
        // 스캔 코드가 없는 합성 이벤트는 가상 키로.
        assert_eq!(key_from_event(0x59, 0, false), Some(Key::Y));
        for (k, s, v) in TABLE {
            assert_eq!(key_from_event(*v as u32, (*s & 0xFF) as u32, s & EXT != 0), Some(*k));
        }
    }

    /// 숫자판의 화살표(확장 아님)를 화살표 키로 보지 않는다.
    #[test]
    fn numpad_is_not_navigation() {
        assert_eq!(key_from_event(0x25, 0x4B, false), None);
        assert_eq!(key_from_event(0xA1, 0x36, true), Some(Key::RightShift));
    }

    /// 한국어 자판에서 한/영 키를 눌러도 Alt가 눌린 것으로 보지 않는다.
    #[test]
    fn hangul_and_hanja_keys_are_not_modifiers() {
        assert_eq!(key_from_event(VK_HANGUL as u32, 0x38, true), None);
        assert_eq!(key_from_event(VK_HANJA as u32, 0x1D, true), None);
        assert_eq!(key_from_event(0xA5, 0x38, true), Some(Key::RightAlt));
    }

    #[test]
    fn fr_inp_051_chord_releases_in_reverse() {
        let m = Mods::CTRL | Mods::SHIFT;
        let down = chord_steps(m, Key::T, true).unwrap();
        assert_eq!(down, [(Key::LeftCtrl, true), (Key::LeftShift, true), (Key::T, true)]);
        let up = chord_steps(m, Key::T, false).unwrap();
        assert_eq!(up, [(Key::T, false), (Key::LeftShift, false), (Key::LeftCtrl, false)]);
        assert!(chord_steps(m, Key::Fn, true).is_none());
    }
}
