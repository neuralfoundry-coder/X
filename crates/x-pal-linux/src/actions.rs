//! 잠금·잠자기·끄기·음소거·휴지통 (specs/01 FR-LAU-044)과 붙여넣기.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use x_pal::input::{Chord, Key, Mods};
use x_pal::*;

use crate::bus::{Buses, LOGIND, Target, call, proxy};
use crate::util::{Roots, entries, io_err, run, which};
use crate::x11::X11;

pub struct LinuxActions {
    roots: Roots,
    buses: Buses,
}

impl LinuxActions {
    pub fn new(roots: Roots, buses: Buses) -> Self {
        Self { roots, buses }
    }

    fn trash(&self) -> PathBuf {
        self.roots.data_home.join("Trash")
    }

    /// logind가 이 동작을 허락하는가. `challenge`는 암호를 묻는다는 뜻이라 할 수 있는 것으로 본다.
    fn can(&self, method: &str) -> Capability {
        let r = self.buses.proxy(LOGIND).and_then(|p| call::<_, String>(&p, method, &()));
        match r.as_deref() {
            Ok("yes" | "challenge") => Capability::available(),
            Ok(_) => Capability::unsupported("pal.linux.action_denied"),
            Err(_) => Capability::unsupported("pal.linux.no_logind"),
        }
    }

    fn session(&self, method: &str) -> PalResult<()> {
        let path = crate::state::session_path(&self.buses)?;
        call(&proxy(&self.buses.system()?, LOGIND.name, &path, "org.freedesktop.login1.Session")?, method, &())
    }
}

/// 휴지통을 비운다. 폴더 자체는 남긴다. 링크는 따라가지 않고 링크만 지운다.
fn empty_trash(trash: &Path) -> PalResult<()> {
    let mut failed = None;
    // 정보 파일보다 내용을 먼저 지운다. 중간에 실패해도 남은 파일은 휴지통에 보인다.
    for p in entries(trash.join("files")) {
        let r = match p.symlink_metadata() {
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(&p),
            _ => std::fs::remove_file(&p),
        };
        match r {
            Ok(()) => {
                let info = format!("{}.trashinfo", crate::util::file_name(&p));
                let _ = std::fs::remove_file(trash.join("info").join(info));
            }
            Err(e) => failed = Some(e),
        }
    }
    match failed {
        Some(e) => Err(io_err(e)),
        None => {
            let _ = std::fs::remove_file(trash.join("directorysizes"));
            Ok(())
        }
    }
}

impl SystemActions for LinuxActions {
    fn capabilities(&self, action: SystemAction) -> Capability {
        match action {
            SystemAction::Sleep => self.can("CanSuspend"),
            SystemAction::Restart => self.can("CanReboot"),
            SystemAction::Shutdown => self.can("CanPowerOff"),
            SystemAction::Lock | SystemAction::Logout => match crate::state::session_path(&self.buses) {
                Ok(_) => Capability::available(),
                Err(_) => Capability::unsupported("pal.linux.no_logind"),
            },
            SystemAction::Mute if which("pactl").is_none() && which("wpctl").is_none() => {
                Capability::unsupported("pal.linux.no_pactl")
            }
            SystemAction::Mute | SystemAction::EmptyTrash => Capability::available(),
        }
    }

    fn perform(&self, action: SystemAction) -> PalResult<()> {
        let manager = |m: &str| call(&self.buses.proxy(LOGIND)?, m, &(true,));
        match action {
            SystemAction::Lock => self.session("Lock"),
            SystemAction::Logout => self.session("Terminate"),
            SystemAction::Sleep => manager("Suspend"),
            SystemAction::Restart => manager("Reboot"),
            SystemAction::Shutdown => manager("PowerOff"),
            SystemAction::Mute if which("pactl").is_some() => {
                run("pactl", &["set-sink-mute", "@DEFAULT_SINK@", "toggle"]).map(|_| ())
            }
            SystemAction::Mute => run("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]).map(|_| ()),
            SystemAction::EmptyTrash => empty_trash(&self.trash()),
        }
    }
}

/// 활성 앱에 키와 글자를 보낸다.
pub struct LinuxText {
    x11: Option<Arc<X11>>,
    buses: Buses,
    portal: crate::portal::Keyboard,
}

const FCITX: Target =
    Target { system: false, name: "org.fcitx.Fcitx5", path: "/controller", iface: "org.fcitx.Fcitx.Controller1" };

/// 유니코드 문자의 X 키심.
pub fn keysym(c: char) -> u32 {
    match c {
        '\n' | '\r' => 0xff0d,
        '\t' => 0xff09,
        ' '..='~' | '\u{a0}'..='\u{ff}' => c as u32,
        c => 0x0100_0000 | c as u32,
    }
}

/// 입력기 이름 → 자판. fcitx는 `keyboard-us`, ibus는 `xkb:us::eng`처럼 바탕 배열을 이름에 적는다.
fn layout_of_engine(name: &str) -> InputLayout {
    match name {
        "keyboard-us" | "keyboard-kr" | "xkb:us::eng" | "xkb:kr::kor" | "xkb:kr:kr104:kor" => InputLayout::Latin,
        // fcitx5의 한글 입력기가 활성이면 한글 상태다. ibus-hangul은 안에서 한/영을 바꾸므로 알 수 없다.
        "hangul" => InputLayout::Unknown,
        _ => InputLayout::Other,
    }
}

impl LinuxText {
    pub fn new(x11: Option<Arc<X11>>, buses: Buses) -> Self {
        Self { x11, buses, portal: crate::portal::Keyboard::new() }
    }

    fn chord(&self, c: Chord, times: usize) -> PalResult<()> {
        if let Some(x) = &self.x11 {
            // 단축키로 불렀을 때 아직 누르고 있는 수식키가 섞이지 않게 잠깐 뗀다.
            return x.without_mods(|x| {
                (0..times).try_for_each(|_| x.fake_chord(c, true).and_then(|()| x.fake_chord(c, false)))
            });
        }
        if !crate::portal::Keyboard::available(&self.buses) {
            return TextInjection::capabilities(self).require();
        }
        let code = |k: Key| x_ipc::inputd::key_to_evdev(k).map(i32::from);
        let key = code(c.key).ok_or_else(|| PalError::unsupported("pal.linux.no_key"))?;
        let ctrl = c.mods.contains(Mods::CTRL).then(|| code(Key::LeftCtrl)).flatten();
        let mut one: Vec<(i32, bool)> = ctrl.iter().map(|k| (*k, true)).collect();
        one.extend([(key, true), (key, false)]);
        one.extend(ctrl.iter().map(|k| (*k, false)));
        self.portal.send(&self.buses, &one.repeat(times), false)
    }
}

impl TextInjection for LinuxText {
    fn capabilities(&self) -> Capability {
        if self.x11.is_some() || crate::portal::Keyboard::available(&self.buses) {
            Capability::available()
        } else {
            Capability::unsupported("pal.linux.no_paste")
        }
    }

    fn paste(&self) -> PalResult<()> {
        self.chord(Chord { mods: Mods::CTRL, key: Key::V }, 1)
    }

    fn copy(&self) -> PalResult<()> {
        self.chord(Chord { mods: Mods::CTRL, key: Key::C }, 1)
    }

    fn tap(&self, key: Key, count: usize) -> PalResult<()> {
        if count == 0 { Ok(()) } else { self.chord(Chord { mods: Mods::NONE, key }, count) }
    }

    fn type_text(&self, text: &str) -> PalResult<()> {
        if let Some(x) = &self.x11 {
            return x.without_mods(|x| x.type_text(text));
        }
        if !crate::portal::Keyboard::available(&self.buses) {
            return TextInjection::capabilities(self).require();
        }
        let keys: Vec<(i32, bool)> =
            text.chars().map(|c| keysym(c) as i32).flat_map(|k| [(k, true), (k, false)]).collect();
        self.portal.send(&self.buses, &keys, true)
    }

    /// 암호 입력란은 알 수 없다. 자판은 입력기가 알려 줄 때만, 입력기가 없으면 XKB 배열로 안다.
    fn input_state(&self) -> PalResult<InputState> {
        let engine = if self.buses.has(false, FCITX.name) {
            self.buses.proxy(FCITX).and_then(|p| call::<_, String>(&p, "CurrentInputMethod", &())).ok()
        } else if std::env::var("XMODIFIERS").is_ok_and(|v| v.contains("ibus")) && which("ibus").is_some() {
            run("ibus", &["engine"]).ok().map(|s| s.trim().to_string())
        } else {
            let us = |(l, v): (String, String)| match (l.as_str(), v.as_str()) {
                ("us" | "gb" | "au" | "kr", "" | "intl" | "kr104") => InputLayout::Latin,
                _ => InputLayout::Other,
            };
            let layout = self.x11.as_ref().and_then(|x| x.xkb_layout()).map_or(InputLayout::Unknown, us);
            return Ok(InputState { secure: false, layout });
        };
        Ok(InputState { secure: false, layout: engine.map_or(InputLayout::Unknown, |e| layout_of_engine(&e)) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testfs::tree;

    #[test]
    fn keysyms_and_engines() {
        assert_eq!([keysym('a'), keysym('é'), keysym('한'), keysym('\n')], [0x61, 0xe9, 0x0100_d55c, 0xff0d]);
        assert_eq!(layout_of_engine("keyboard-us"), InputLayout::Latin);
        assert_eq!(layout_of_engine("hangul"), InputLayout::Unknown);
        assert_eq!(layout_of_engine("mozc"), InputLayout::Other);
    }

    #[test]
    fn fr_lau_044_empty_trash_removes_only_its_contents() {
        let d = tree(&[
            ("data/Trash/files/a.txt", "x"),
            ("data/Trash/files/dir/b", "y"),
            ("data/Trash/info/a.txt.trashinfo", "[Trash Info]"),
            ("data/Trash/info/dir.trashinfo", "[Trash Info]"),
            ("data/keep", "z"),
        ]);
        std::os::unix::fs::symlink(d.path().join("data/keep"), d.path().join("data/Trash/files/link")).unwrap();
        let no = Some("unix:path=/nonexistent".to_string());
        let a = LinuxActions::new(Roots::under(d.path()), Buses::with(no.clone(), no));
        a.perform(SystemAction::EmptyTrash).unwrap();
        assert!(entries(d.path().join("data/Trash/files")).is_empty());
        assert!(entries(d.path().join("data/Trash/info")).is_empty());
        assert!(d.path().join("data/keep").exists());
        // 휴지통이 아직 없어도 성공이다.
        a.perform(SystemAction::EmptyTrash).unwrap();
        assert!(!a.capabilities(SystemAction::Sleep).is_available());
        assert!(a.perform(SystemAction::Sleep).is_err());
    }
}
