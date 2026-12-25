//! `Host`: 연결한 프로세스 확인, 시스템 단축키, 자판 배열, 보안 입력 상태. 모두 공개 API·설정 파일 읽기다.

use std::ffi::{c_int, c_void};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use core_foundation::array::CFArray;
use core_foundation::base::CFType;
use security_framework::os::macos::code_signing::{Flags, GuestAttributes, SecCode, SecRequirement};
use x_i18n::LocalizedText;
use x_pal::input::{Chord, Key, Mods};
use x_pal::{Capability, Host, KeyLayout, PalError, PalResult, ProcessIdentity, SystemShortcut};

use crate::cf::{as_dict_ref, as_i64, dict_bool, dict_get, dict_string, read_plist};
use crate::keymap::key_from_kvk;

const CLI_NAME: &str = "xctl";

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

unsafe extern "C" {
    /// libproc.h (libSystem). 성공하면 경로 길이.
    fn proc_pidpath(pid: c_int, buffer: *mut c_void, size: u32) -> c_int;
}

pub struct MacHost;

fn exe_path(pid: i32) -> Option<PathBuf> {
    let mut buf = vec![0u8; 4 * 1024];
    // SAFETY: buf는 size 바이트를 쓸 수 있고 호출 동안 살아 있다.
    let n = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    let n = usize::try_from(n).ok().filter(|n| *n > 0)?;
    let p = PathBuf::from(String::from_utf8_lossy(&buf[..n]).into_owned());
    Some(std::fs::canonicalize(&p).unwrap_or(p))
}

/// 실행 중인 프로세스의 서명이 온전한가. 우리가 Apple 인증서로 서명돼 있으면 상대도 그래야 한다.
fn signature_ok(pid: i32) -> bool {
    let apple = format!("anchor apple generic and identifier \"{CLI_NAME}\"");
    let check = |code: &SecCode, req: &str| {
        SecRequirement::from_str(req).is_ok_and(|r| code.check_validity(Flags::NONE, &r).is_ok())
    };
    let signed = SecCode::for_self(Flags::NONE).is_ok_and(|c| check(&c, "anchor apple generic"));
    let mut attrs = GuestAttributes::new();
    attrs.set_pid(pid);
    let Ok(code) = SecCode::copy_guest_with_attribues(None, &attrs, Flags::NONE) else { return false };
    // 개발 빌드는 임시 서명이므로 서명이 깨지지 않았는지만 본다.
    check(&code, if signed { &apple } else { "!(identifier \"-\")" })
}

fn is_own_cli(path: &Path, pid: i32) -> bool {
    let sibling =
        std::env::current_exe().and_then(std::fs::canonicalize).ok().and_then(|p| p.parent().map(|d| d.join(CLI_NAME)));
    sibling.is_some_and(|s| s == path) && signature_ok(pid)
}

/// 기본으로 켜져 있는 시스템 단축키: (번호, 이름 키, 가상 키 코드, 수식키).
const DEFAULTS: &[(i64, &str, i64, i64)] = &[
    (27, "next_window", 0x32, CMD),
    (28, "screenshot", 0x14, CMD | SHIFT),
    (29, "screenshot", 0x14, CMD | SHIFT | CTRL),
    (30, "screenshot", 0x15, CMD | SHIFT),
    (31, "screenshot", 0x15, CMD | SHIFT | CTRL),
    (32, "mission_control", 0x7E, CTRL),
    (33, "app_windows", 0x7D, CTRL),
    (52, "dock", 0x02, CMD | ALT),
    (60, "input_source", 0x31, CTRL),
    (61, "input_source", 0x31, CTRL | ALT),
    (64, "spotlight", 0x31, CMD),
    (65, "finder_search", 0x31, CMD | ALT),
    (79, "space", 0x7B, CTRL),
    (81, "space", 0x7C, CTRL),
    (162, "accessibility", 0x60, CMD | ALT),
    (184, "screenshot", 0x17, CMD | SHIFT),
];

/// 끌 수 없는 것.
const FIXED: &[(&str, i64, i64)] = &[
    ("app_switcher", 0x30, CMD),
    ("app_switcher", 0x30, CMD | SHIFT),
    ("force_quit", 0x35, CMD | ALT),
    ("lock", 0x0C, CMD | CTRL),
];

const SHIFT: i64 = 1 << 17;
const CTRL: i64 = 1 << 18;
const ALT: i64 = 1 << 19;
const CMD: i64 = 1 << 20;

fn chord(code: i64, flags: i64) -> Option<Chord> {
    let mut mods = Mods::NONE;
    for (bit, m) in [(SHIFT, Mods::SHIFT), (CTRL, Mods::CTRL), (ALT, Mods::ALT), (CMD, Mods::CMD)] {
        if flags & bit != 0 {
            mods = mods | m;
        }
    }
    let key: Key = key_from_kvk(code)?;
    (mods != Mods::NONE).then_some(Chord { mods, key })
}

fn name(n: &str) -> LocalizedText {
    LocalizedText::new(format!("command.system_shortcut.{n}"))
}

/// `com.apple.symbolichotkeys`의 항목 하나: 켜짐 여부와 (키 코드, 수식키).
fn entry(all: &CFType, id: i64) -> Option<(bool, Option<(i64, i64)>)> {
    let keys = dict_get(as_dict_ref(all)?, "AppleSymbolicHotKeys")?;
    let e = dict_get(as_dict_ref(&keys)?, &id.to_string())?;
    let d = as_dict_ref(&e)?;
    let on = dict_bool(d, "enabled").or_else(|| dict_get(d, "enabled").as_ref().and_then(as_i64).map(|v| v != 0));
    let params = dict_get(d, "value").and_then(|v| {
        let p = dict_get(as_dict_ref(&v)?, "parameters")?;
        let a: CFArray = p.downcast()?;
        let at = |i: isize| {
            let raw = *a.get(i)?;
            crate::cf::borrowed(raw).as_ref().and_then(as_i64)
        };
        Some((at(1)?, at(2)?))
    });
    Some((on.unwrap_or(true), params))
}

fn shortcuts(plist: Option<&CFType>) -> Vec<SystemShortcut> {
    let mut out: Vec<SystemShortcut> = FIXED
        .iter()
        .filter_map(|(n, code, flags)| chord(*code, *flags).map(|chord| SystemShortcut { name: name(n), chord }))
        .collect();
    for (id, n, code, flags) in DEFAULTS {
        let (on, custom) = plist.and_then(|p| entry(p, *id)).unwrap_or((true, None));
        let (code, flags) = custom.unwrap_or((*code, *flags));
        if let Some(chord) = chord(code, flags).filter(|_| on) {
            out.push(SystemShortcut { name: name(n), chord });
        }
    }
    out
}

fn prefs(file: &str) -> Option<CFType> {
    let home = std::env::var_os("HOME")?;
    read_plist(&PathBuf::from(home).join("Library/Preferences").join(file))
}

fn layout_of(id: &str) -> KeyLayout {
    let n = id.rsplit('.').next().unwrap_or(id).to_ascii_lowercase();
    if n.contains("dvorak") {
        KeyLayout::Dvorak
    } else if n.contains("colemak") {
        KeyLayout::Colemak
    } else if ["german", "austrian", "swissgerman", "swissfrench", "abc-qwertz", "hungarian", "slovak", "czech"]
        .iter()
        .any(|x| n == *x || n.starts_with(&format!("{x}-")))
    {
        KeyLayout::Qwertz
    } else if n.starts_with("french") || n == "abc-azerty" || n == "belgian" {
        KeyLayout::Azerty
    } else {
        KeyLayout::Us
    }
}

impl Host for MacHost {
    fn capabilities(&self) -> Capability {
        Capability::Available(())
    }
    fn identify(&self, pid: i32) -> PalResult<ProcessIdentity> {
        let path = exe_path(pid).ok_or(PalError::NotFound)?;
        Ok(ProcessIdentity { own_cli: is_own_cli(&path, pid), path: path.to_string_lossy().into_owned() })
    }
    fn system_shortcuts(&self) -> PalResult<Vec<SystemShortcut>> {
        Ok(shortcuts(prefs("com.apple.symbolichotkeys.plist").as_ref()))
    }
    fn key_layout(&self) -> KeyLayout {
        // 한글 같은 입력기를 쓰는 동안에도 바탕 자판 배열이 여기에 있다.
        prefs("com.apple.HIToolbox.plist")
            .as_ref()
            .and_then(as_dict_ref)
            .and_then(|d| dict_string(d, "AppleCurrentKeyboardLayoutInputSourceID"))
            .map(|id| layout_of(&id))
            .unwrap_or_default()
    }
    fn secure_input(&self) -> bool {
        // SAFETY: 인자 없는 조회.
        unsafe { IsSecureEventInputEnabled() != 0 }
    }
    fn app_version(&self, app_path: &str) -> Option<String> {
        let p = read_plist(&Path::new(app_path).join("Contents/Info.plist"))?;
        dict_string(as_dict_ref(&p)?, "CFBundleShortVersionString")
    }
    fn os_version(&self) -> Option<String> {
        let p = read_plist(Path::new("/System/Library/CoreServices/SystemVersion.plist"))?;
        dict_string(as_dict_ref(&p)?, "ProductVersion")
    }
    fn app_control(&self, apps: &[String]) -> PalResult<x_pal::app_control::AppControl> {
        crate::permissions::app_control(apps, self.os_version().as_deref())
    }
    fn request_app_control(&self, app_id: &str) -> PalResult<()> {
        crate::permissions::request_app_control(app_id, self.os_version().as_deref())
    }
    fn gated_backends(&self) -> Vec<x_pal::compat::GatedBackend> {
        crate::compat::backends()
    }
    fn allow_backend(&self, id: &str, on: bool) {
        crate::compat::allow(id, on);
    }
    fn autostart(&self) -> PalResult<bool> {
        crate::app_bundle::autostart()
    }
    fn set_autostart(&self, on: bool) -> PalResult<()> {
        crate::app_bundle::set_autostart(on)
    }
    fn install_update(&self, package: &Path, keep: &Path) -> PalResult<()> {
        crate::app_bundle::install_update(package, keep)
    }
    fn restore_previous(&self, keep: &Path) -> PalResult<()> {
        crate::app_bundle::restore_previous(keep)
    }
    fn unregister_components(&self) -> Vec<(LocalizedText, PalResult<()>)> {
        crate::app_bundle::unregister()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plist(xml: &str) -> CFType {
        let p = std::env::temp_dir().join(format!("x-host-{}-{}.plist", std::process::id(), xml.len()));
        std::fs::write(&p, xml).unwrap();
        let v = read_plist(&p).unwrap();
        let _ = std::fs::remove_file(p);
        v
    }

    #[test]
    fn fr_cmd_022_reads_enabled_changed_and_disabled() {
        let has = |v: &[SystemShortcut], code, flags| v.iter().any(|s| Some(s.chord) == chord(code, flags));
        let d = shortcuts(None);
        assert!(has(&d, 0x31, CMD), "기본값: ⌘Space");
        assert!(has(&d, 0x30, CMD), "⌘Tab은 언제나 있다");
        let p = plist(
            r#"<?xml version="1.0"?><plist version="1.0"><dict><key>AppleSymbolicHotKeys</key><dict>
<key>64</key><dict><key>enabled</key><false/></dict>
<key>60</key><dict><key>enabled</key><integer>1</integer><key>value</key><dict><key>parameters</key>
<array><integer>32</integer><integer>49</integer><integer>1572864</integer></array></dict></dict>
</dict></dict></plist>"#,
        );
        let v = shortcuts(Some(&p));
        assert!(!has(&v, 0x31, CMD), "끈 것은 빠진다");
        assert!(!has(&v, 0x31, CTRL), "바꾼 것은 새 조합으로");
        assert_eq!(v.iter().filter(|s| Some(s.chord) == chord(0x31, CMD | ALT)).count(), 2);
    }

    #[test]
    fn layout_names() {
        for (id, l) in [
            ("com.apple.keylayout.ABC", KeyLayout::Us),
            ("com.apple.keylayout.Dvorak", KeyLayout::Dvorak),
            ("com.apple.keylayout.German-DIN-2137", KeyLayout::Qwertz),
            ("com.apple.keylayout.French", KeyLayout::Azerty),
            ("com.apple.keylayout.Colemak", KeyLayout::Colemak),
        ] {
            assert_eq!(layout_of(id), l, "{id}");
        }
    }

    #[test]
    fn fr_cmd_045_identifies_this_process() {
        let me = MacHost.identify(std::process::id() as i32).unwrap();
        assert_eq!(Path::new(&me.path), std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap());
        assert!(!me.own_cli, "테스트 실행 파일은 xctl이 아니다");
        assert!(MacHost.identify(-5).is_err());
    }
}
