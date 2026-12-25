//! 자판 배열 판정과 Windows가 쓰는 단축키 목록.

use x_i18n::LocalizedText;
use x_pal::input::{Chord, Key, Mods};
use x_pal::{KeyLayout, SystemShortcut};

/// 배열을 가르는 자리의 스캔 코드. US 배열에서 Q, W, E, Y, S 자리다.
pub const PROBE: [u16; 5] = [0x10, 0x11, 0x12, 0x15, 0x1F];

/// `PROBE` 자리의 가상 키 → 배열.
pub fn layout(vks: [u16; 5]) -> KeyLayout {
    let [q, w, e, y, s] = vks.map(|v| char::from_u32(v.into()).unwrap_or('?'));
    match (q, w, e, y, s) {
        ('A', 'Z', ..) => KeyLayout::Azerty,
        (_, _, _, 'Z', _) => KeyLayout::Qwertz,
        ('Q', 'W', 'F', ..) => KeyLayout::Colemak,
        // Q 자리가 따옴표, S 자리가 O.
        (_, _, _, 'F', 'O') => KeyLayout::Dvorak,
        _ => KeyLayout::Us,
    }
}

/// 이름 키와 조합. 사용자가 끌 수 있는 것은 셸의 Win 조합뿐이다.
const SHORTCUTS: &[(&str, Mods, Key)] = &[
    ("app_switcher", Mods::ALT, Key::Tab),
    ("app_switcher", Mods(Mods::ALT.0 | Mods::SHIFT.0), Key::Tab),
    ("close", Mods::ALT, Key::F4),
    ("window_menu", Mods::ALT, Key::Space),
    ("cycle", Mods::ALT, Key::Escape),
    ("start", Mods::CTRL, Key::Escape),
    ("task_manager", Mods(Mods::CTRL.0 | Mods::SHIFT.0), Key::Escape),
    ("security", Mods(Mods::CTRL.0 | Mods::ALT.0), Key::Delete),
    ("lock", Mods::CMD, Key::L),
    ("task_view", Mods::CMD, Key::Tab),
    ("input_source", Mods::CMD, Key::Space),
    ("desktop", Mods::CMD, Key::D),
    ("desktop", Mods::CMD, Key::M),
    ("explorer", Mods::CMD, Key::E),
    ("run", Mods::CMD, Key::R),
    ("search", Mods::CMD, Key::S),
    ("search", Mods::CMD, Key::Q),
    ("settings", Mods::CMD, Key::I),
    ("quick_settings", Mods::CMD, Key::A),
    ("notifications", Mods::CMD, Key::N),
    ("clipboard", Mods::CMD, Key::V),
    ("emoji", Mods::CMD, Key::Period),
    ("quick_menu", Mods::CMD, Key::X),
    ("project", Mods::CMD, Key::P),
    ("cast", Mods::CMD, Key::K),
    ("widgets", Mods::CMD, Key::W),
    ("snap", Mods::CMD, Key::Z),
    ("snap", Mods::CMD, Key::Left),
    ("snap", Mods::CMD, Key::Right),
    ("snap", Mods::CMD, Key::Up),
    ("snap", Mods::CMD, Key::Down),
    ("move_display", Mods(Mods::CMD.0 | Mods::SHIFT.0), Key::Left),
    ("move_display", Mods(Mods::CMD.0 | Mods::SHIFT.0), Key::Right),
    ("screenshot", Mods(Mods::CMD.0 | Mods::SHIFT.0), Key::S),
    ("game_bar", Mods::CMD, Key::G),
    ("virtual_desktop", Mods(Mods::CMD.0 | Mods::CTRL.0), Key::D),
    ("virtual_desktop", Mods(Mods::CMD.0 | Mods::CTRL.0), Key::Left),
    ("virtual_desktop", Mods(Mods::CMD.0 | Mods::CTRL.0), Key::Right),
    ("virtual_desktop", Mods(Mods::CMD.0 | Mods::CTRL.0), Key::F4),
];

/// `disabled`는 탐색기 설정 `DisabledHotkeys`의 글자들: Win과 함께 쓰는 키 중 끈 것.
pub fn system_shortcuts(disabled: &str) -> Vec<SystemShortcut> {
    let off = |m: Mods, k: Key| {
        // 잠금은 이 설정으로 끌 수 없다.
        m == Mods::CMD && k != Key::L && disabled.chars().any(|c| Some(k) == letter(c))
    };
    SHORTCUTS
        .iter()
        .filter(|(_, m, k)| !off(*m, *k))
        .map(|(n, mods, key)| SystemShortcut {
            name: LocalizedText::new(format!("pal.win.shortcut.{n}")),
            chord: Chord { mods: *mods, key: *key },
        })
        .collect()
}

fn letter(c: char) -> Option<Key> {
    let vk = c.to_ascii_uppercase();
    vk.is_ascii_alphanumeric().then(|| crate::keymap::key_from_event(vk as u32, 0, false)).flatten()
}

/// `Run` 값에 적는 명령. 빈칸이 있는 경로를 따옴표로 감싼다.
pub fn run_command(exe: &str) -> String {
    format!("\"{exe}\"")
}

/// `StartupApproved\Run`의 값: 첫 바이트의 가장 낮은 비트가 1이면 사용자가 작업 관리자나 설정에서 껐다.
pub fn startup_disabled(approved: &[u8]) -> bool {
    approved.first().is_some_and(|b| b & 1 == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_are_told_apart_by_key_positions() {
        let vk = |s: &str| -> [u16; 5] { s.bytes().map(u16::from).collect::<Vec<_>>().try_into().unwrap() };
        assert_eq!(layout(vk("QWEYS")), KeyLayout::Us);
        assert_eq!(layout(vk("AZEYS")), KeyLayout::Azerty);
        assert_eq!(layout(vk("QWEZS")), KeyLayout::Qwertz);
        assert_eq!(layout(vk("QWFJR")), KeyLayout::Colemak);
        // VK_OEM_7, VK_OEM_COMMA, VK_OEM_PERIOD
        assert_eq!(layout([0xDE, 0xBC, 0xBE, 0x46, 0x4F]), KeyLayout::Dvorak);
        assert_eq!(layout([0; 5]), KeyLayout::Us);
    }

    #[test]
    fn fr_cmd_022_windows_shortcuts_follow_the_user_setting() {
        let has = |v: &[SystemShortcut], m, k| v.iter().any(|s| s.chord == Chord { mods: m, key: k });
        let all = system_shortcuts("");
        assert!(has(&all, Mods::ALT, Key::Tab) && has(&all, Mods::CMD, Key::V));
        let some = system_shortcuts("VsL");
        assert!(!has(&some, Mods::CMD, Key::V) && !has(&some, Mods::CMD, Key::S));
        assert!(has(&some, Mods::CMD, Key::L), "잠금은 끌 수 없다");
        assert!(has(&some, Mods::CMD | Mods::SHIFT, Key::S), "Win만 함께 누른 조합에만 듣는다");
    }

    #[test]
    fn shortcut_names_exist_in_both_languages() {
        let c = x_i18n::Catalog::builtin();
        for s in system_shortcuts("") {
            for l in [x_i18n::Lang::Ko, x_i18n::Lang::En] {
                assert!(c.has(l, &s.name.key), "{l:?} {}", s.name.key);
            }
        }
    }

    #[test]
    fn fr_set_007_startup_values() {
        assert_eq!(run_command(r"C:\Program Files\X\X.exe"), r#""C:\Program Files\X\X.exe""#);
        assert!(startup_disabled(&[3, 0, 0, 0]) && !startup_disabled(&[2, 0]) && !startup_disabled(&[]));
    }
}
