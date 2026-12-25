//! 잠금·잠자기·끄기·음소거·휴지통 (specs/01 FR-LAU-044)과 붙여넣기.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use x_pal::input::{Chord, Key, Mods};
use x_pal::*;

use crate::bus::{Buses, LOGIND, call, proxy};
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

/// 활성 앱에 `Ctrl+V`를 보낸다.
pub struct LinuxText {
    x11: Option<Arc<X11>>,
    buses: Buses,
    portal: crate::portal::Keyboard,
}

impl LinuxText {
    pub fn new(x11: Option<Arc<X11>>, buses: Buses) -> Self {
        Self { x11, buses, portal: crate::portal::Keyboard::new() }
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
        match &self.x11 {
            Some(x) => {
                let c = Chord { mods: Mods::CTRL, key: Key::V };
                // 단축키로 불렀을 때 아직 누르고 있는 수식키가 섞이지 않게 잠깐 뗀다.
                x.without_mods(|x| {
                    x.fake_chord(c, true)?;
                    x.fake_chord(c, false)
                })
            }
            None if crate::portal::Keyboard::available(&self.buses) => self.portal.paste(&self.buses),
            None => TextInjection::capabilities(self).require(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testfs::tree;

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
