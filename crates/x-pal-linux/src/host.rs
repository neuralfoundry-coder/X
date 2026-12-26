//! `Host`: 접속한 프로세스, 데스크톱이 쓰는 단축키, 자판 배열, 자동 시작 (specs/10, specs/11).

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use x_i18n::LocalizedText;
use x_pal::input::{Chord, Key, Mods};
use x_pal::*;

use crate::bus::{Buses, Target, prop};
use crate::file_ops::{DESKTOP_ID, release_defaults};
use crate::portal::key_name;
use crate::util::{Roots, io_err, read, run, which, write_atomic};
use crate::x11::X11;

const CLI_NAME: &str = "xctl";

pub struct LinuxHost {
    roots: Roots,
    buses: Buses,
    x11: Option<Arc<X11>>,
}

const LOCALE1: Target = Target {
    system: true,
    name: "org.freedesktop.locale1",
    path: "/org/freedesktop/locale1",
    iface: "org.freedesktop.locale1",
};

/// GNOME의 단축키 묶음. Cinnamon·Unity 계열도 앞의 것을 쓴다.
const SCHEMAS: [&str; 5] = [
    "org.gnome.desktop.wm.keybindings",
    "org.gnome.settings-daemon.plugins.media-keys",
    "org.gnome.shell.keybindings",
    "org.gnome.mutter.keybindings",
    "org.gnome.mutter.wayland.keybindings",
];

/// 화면에 보일 이름. 자세한 이름이 없는 것은 "데스크톱 단축키"다.
fn title(action: &str) -> LocalizedText {
    let a = action.to_lowercase().replace([' ', '_'], "-");
    let has = |words: &[&str]| words.iter().any(|w| a.contains(w));
    let k = if has(&["screenshot", "screencast", "spectacle", "print"]) {
        "command.system_shortcut.screenshot"
    } else if has(&["switch-application", "switch-windows", "walk-through-windows", "cycle-windows"]) {
        "command.system_shortcut.app_switcher"
    } else if has(&["switch-group", "cycle-group", "walk-through-windows-of-current"]) {
        "command.system_shortcut.next_window"
    } else if has(&["input-source", "keyboard-layout"]) {
        "command.system_shortcut.input_source"
    } else if has(&["screensaver", "lock-session"]) {
        "command.system_shortcut.lock"
    } else if has(&["workspace", "desktop"]) {
        "pal.linux.shortcut.workspace"
    } else {
        "pal.linux.shortcut.other"
    };
    LocalizedText::new(k)
}

/// XKB 키 이름이나 Qt 키 이름.
fn key(name: &str) -> Option<Key> {
    let low = name.to_lowercase();
    let alias = match low.as_str() {
        "esc" => "escape",
        "return" | "kp_enter" => "return",
        "pgup" | "prior" => "page_up",
        "pgdown" | "next" => "page_down",
        "del" => "delete",
        "above_tab" | "`" => "grave",
        "-" => "minus",
        "=" => "equal",
        "[" => "bracketleft",
        "]" => "bracketright",
        "\\" => "backslash",
        ";" => "semicolon",
        "'" => "apostrophe",
        "," => "comma",
        "." => "period",
        "/" => "slash",
        n => n,
    };
    (1..=200).filter_map(Key::from_u16).find(|k| key_name(*k).to_lowercase() == alias)
}

fn modifier(name: &str) -> Option<Mods> {
    Some(match name.to_lowercase().as_str() {
        "super" | "mod4" | "meta" => Mods::CMD,
        "control" | "ctrl" | "primary" => Mods::CTRL,
        "alt" | "mod1" => Mods::ALT,
        "shift" => Mods::SHIFT,
        _ => return None,
    })
}

/// GTK 표기: `<Super><Shift>Tab`. 수식키가 없는 것(미디어 키)은 X의 단축키와 겹치지 않는다.
fn gtk_accel(s: &str) -> Option<Chord> {
    let (mut mods, mut rest) = (Mods::NONE, s);
    while let Some(r) = rest.strip_prefix('<') {
        let (m, tail) = r.split_once('>')?;
        mods = mods | modifier(m)?;
        rest = tail;
    }
    Some(Chord { mods, key: key(rest)? }).filter(|c| c.mods != Mods::NONE)
}

/// Qt 표기: `Meta+Shift+Tab`.
fn qt_accel(s: &str) -> Option<Chord> {
    let (mods, k) = match s.strip_suffix("++") {
        Some(m) => (m, "+"),
        None => s.rsplit_once('+')?,
    };
    let mods = mods.split('+').try_fold(Mods::NONE, |a, m| Some(a | modifier(m)?))?;
    Some(Chord { mods, key: key(k)? })
}

/// `gsettings list-recursively`: `스키마 이름 ['<Alt>Tab', '<Super>Tab']`.
fn gnome(text: &str) -> Vec<SystemShortcut> {
    let mut out = Vec::new();
    for l in text.lines() {
        let mut f = l.splitn(3, ' ');
        let (Some(_), Some(action), Some(v)) = (f.next(), f.next(), f.next()) else { continue };
        // 따옴표로 싼 것이 하나씩이다.
        for chord in v.split('\'').skip(1).step_by(2).filter_map(gtk_accel) {
            out.push(SystemShortcut { name: title(action), chord });
        }
    }
    out
}

/// `kglobalshortcutsrc`: `동작=지금,기본,설명`. 한 동작의 여러 조합은 탭으로 나뉜다.
fn kde(text: &str) -> Vec<SystemShortcut> {
    let mut out = Vec::new();
    for l in text.lines().filter(|l| !l.starts_with('[')) {
        let Some((action, v)) = l.split_once('=') else { continue };
        let now = v.split(',').next().unwrap_or("");
        for chord in now.split("\\t").filter_map(qt_accel) {
            out.push(SystemShortcut { name: title(action), chord });
        }
    }
    out
}

/// XKB의 배열과 변형 이름 (`us` + `dvorak`).
pub fn layout_of(layout: &str, variant: &str) -> KeyLayout {
    let (l, v) = (layout.split(',').next().unwrap_or(""), variant.split(',').next().unwrap_or(""));
    if v.contains("dvorak") {
        KeyLayout::Dvorak
    } else if v.contains("colemak") {
        KeyLayout::Colemak
    } else if v.contains("qwerty") || v == "us" {
        KeyLayout::Us
    } else {
        match l {
            "de" | "at" | "ch" | "hu" | "sk" | "cz" | "si" | "hr" | "ba" | "rs" => KeyLayout::Qwertz,
            "fr" | "be" => KeyLayout::Azerty,
            _ => KeyLayout::Us,
        }
    }
}

impl LinuxHost {
    pub fn new(roots: Roots, buses: Buses, x11: Option<Arc<X11>>) -> Self {
        Self { roots, buses, x11 }
    }

    fn autostart_file(&self) -> PathBuf {
        self.roots.config_home.join("autostart").join(DESKTOP_ID)
    }

    fn installed_entry(&self) -> PalResult<String> {
        std::iter::once(&self.roots.data_home)
            .chain(&self.roots.data_dirs)
            .find_map(|d| std::fs::read_to_string(d.join("applications").join(DESKTOP_ID)).ok())
            .ok_or_else(|| PalError::unsupported("pal.linux.not_installed"))
    }

    /// 실행 파일 옆의 `xctl`인가. 서명이 없으므로 사용자 권한으로 바꿀 수 없는 자리(패키지 설치)일 때만 믿는다.
    fn is_own_cli(path: &Path) -> bool {
        let sibling = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(CLI_NAME)));
        let sealed = |p: &Path| p.metadata().is_ok_and(|m| m.uid() == 0 && m.permissions().mode() & 0o022 == 0);
        sibling.is_some_and(|s| s == path) && path.ancestors().all(sealed)
    }
}

impl Host for LinuxHost {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn identify(&self, pid: i32) -> PalResult<ProcessIdentity> {
        // 지워진 실행 파일은 `… (deleted)`로 읽혀 우리 것과 같지 않다.
        let path =
            std::fs::read_link(self.roots.proc.join(pid.to_string()).join("exe")).map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => PalError::NotFound,
                _ => io_err(e),
            })?;
        Ok(ProcessIdentity { own_cli: Self::is_own_cli(&path), path: path.to_string_lossy().into_owned() })
    }

    fn system_shortcuts(&self) -> PalResult<Vec<SystemShortcut>> {
        if let Ok(t) = std::fs::read_to_string(self.roots.config_home.join("kglobalshortcutsrc")) {
            return Ok(kde(&t));
        }
        if which("gsettings").is_none() {
            return Err(PalError::unsupported("pal.linux.no_shortcut_list"));
        }
        // 없는 스키마는 실패한다. 있는 것만 모은다.
        let v: Vec<_> = SCHEMAS
            .iter()
            .filter_map(|s| run("gsettings", &["list-recursively", s]).ok())
            .flat_map(|t| gnome(&t))
            .collect();
        if v.is_empty() { Err(PalError::unsupported("pal.linux.no_shortcut_list")) } else { Ok(v) }
    }

    fn key_layout(&self) -> KeyLayout {
        if let Some((l, v)) = self.x11.as_ref().and_then(|x| x.xkb_layout()) {
            return layout_of(&l, &v);
        }
        let p = self.buses.proxy(LOCALE1);
        let get = |n: &str| p.as_ref().ok().and_then(|p| prop::<String>(p, n).ok());
        get("X11Layout").map(|l| layout_of(&l, &get("X11Variant").unwrap_or_default())).unwrap_or_default()
    }

    /// Linux에는 암호 입력란을 알려 주는 방법이 없다.
    fn secure_input(&self) -> bool {
        false
    }

    /// 데스크톱 항목에는 앱의 버전이 없다.
    fn app_version(&self, _: &str) -> Option<String> {
        None
    }

    fn os_version(&self) -> Option<String> {
        let t = read(self.roots.etc.join("os-release"))?;
        let v = t.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="))?;
        Some(v.trim_matches('"').to_string()).filter(|v| !v.is_empty())
    }

    fn autostart(&self) -> PalResult<bool> {
        self.installed_entry()?;
        let Ok(t) = std::fs::read_to_string(self.autostart_file()) else { return Ok(false) };
        Ok(!t.lines().any(|l| matches!(l.trim(), "Hidden=true" | "X-GNOME-Autostart-enabled=false")))
    }

    fn set_autostart(&self, on: bool) -> PalResult<()> {
        let p = self.autostart_file();
        if !on {
            return match std::fs::remove_file(p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io_err(e)),
                _ => Ok(()),
            };
        }
        write_atomic(&p, &self.installed_entry()?)
    }

    fn install_update(&self, _: &Path, _: &Path) -> PalResult<()> {
        Err(PalError::unsupported("pal.linux.package_update"))
    }

    fn restore_previous(&self, _: &Path) -> PalResult<()> {
        Err(PalError::unsupported("pal.linux.package_update"))
    }

    fn unregister_components(&self) -> Vec<(LocalizedText, PalResult<()>)> {
        vec![
            ("settings.uninstall.part.autostart".into(), self.set_autostart(false)),
            // URL 스킴은 데스크톱 항목에 딸려 패키지와 함께 지워진다. 사용자가 고른 연결만 거둔다.
            ("settings.uninstall.part.url".into(), release_defaults(&self.roots)),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testfs::{put, tree};

    fn host(d: &tempfile::TempDir) -> LinuxHost {
        let no = Some("unix:path=/nonexistent".to_string());
        LinuxHost::new(Roots::under(d.path()), Buses::with(no.clone(), no), None)
    }

    #[test]
    fn fr_cmd_022_reads_gnome_and_kde_shortcuts() {
        let c = |mods, key| Chord { mods, key };
        let g = gnome(concat!(
            "org.gnome.desktop.wm.keybindings switch-windows ['<Alt>Tab']\n",
            "org.gnome.desktop.wm.keybindings close @as []\n",
            "org.gnome.desktop.wm.keybindings minimize ['<Super>h', '<Primary><Alt>KP_0']\n",
            "org.gnome.shell.keybindings show-screenshot-ui ['Print']\n",
            "org.gnome.shell.keybindings screenshot ['<Shift>Print', '<Shift><Super>s']\n",
        ));
        let has = |v: &[SystemShortcut], c| v.iter().find(|s| s.chord == c).map(|s| s.name.key.to_string());
        assert_eq!(has(&g, c(Mods::ALT, Key::Tab)).as_deref(), Some("command.system_shortcut.app_switcher"));
        assert_eq!(has(&g, c(Mods::CMD, Key::H)).as_deref(), Some("pal.linux.shortcut.other"));
        assert_eq!(has(&g, c(Mods::CMD | Mods::SHIFT, Key::S)).as_deref(), Some("command.system_shortcut.screenshot"));
        assert_eq!(g.len(), 3, "모르는 키와 수식키 없는 키는 뺀다");

        let k = kde(concat!(
            "[kwin]\n_k_friendly_name=KWin\nWalk Through Windows=Alt+Tab,Alt+Tab,창 넘기기\n",
            "Window Maximize=Meta+PgUp\\tMeta+Up,Meta+PgUp,최대화\nWindow Close=none,Alt+F4,닫기\n",
        ));
        assert_eq!(has(&k, c(Mods::ALT, Key::Tab)).as_deref(), Some("command.system_shortcut.app_switcher"));
        assert!(has(&k, c(Mods::CMD, Key::PageUp)).is_some() && has(&k, c(Mods::CMD, Key::Up)).is_some());
        assert_eq!(k.len(), 3, "끈 것(none)은 빠진다");
    }

    #[test]
    fn layout_names() {
        for (l, v, want) in [
            ("us", "", KeyLayout::Us),
            ("kr", "kr104", KeyLayout::Us),
            ("us,kr", "dvorak,", KeyLayout::Dvorak),
            ("us", "colemak_dh", KeyLayout::Colemak),
            ("de", "nodeadkeys", KeyLayout::Qwertz),
            ("cz", "qwerty", KeyLayout::Us),
            ("fr", "", KeyLayout::Azerty),
        ] {
            assert_eq!(layout_of(l, v), want, "{l} {v}");
        }
    }

    #[test]
    fn fr_cmd_045_identifies_this_process() {
        let d = tempfile::tempdir().unwrap();
        let h = LinuxHost { roots: Roots::from_env(), ..host(&d) };
        let me = h.identify(std::process::id() as i32).unwrap();
        assert_eq!(Path::new(&me.path), std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap());
        assert!(!me.own_cli);
        // 사용자가 바꿀 수 있는 폴더의 xctl은 이름이 같아도 믿지 않는다.
        let fake = std::env::current_exe().unwrap().with_file_name(CLI_NAME);
        assert!(!LinuxHost::is_own_cli(&fake));
        assert_eq!(h.identify(-5), Err(PalError::NotFound));
    }

    #[test]
    fn fr_set_007_autostart_follows_the_installed_entry() {
        let d = tree(&[("etc/os-release", "NAME=\"Debian\"\nPRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"\n")]);
        let h = host(&d);
        assert_eq!(h.os_version().as_deref(), Some("Debian GNU/Linux 13 (trixie)"));
        // 설치하지 않은 개발 빌드는 등록하지 않는다.
        assert!(matches!(h.autostart(), Err(PalError::Unsupported { .. })));
        assert!(matches!(h.set_autostart(true), Err(PalError::Unsupported { .. })));
        put(d.path(), "share/applications/dev.x.agent.desktop", "[Desktop Entry]\nExec=x-agent\n");
        assert_eq!(h.autostart(), Ok(false));
        h.set_autostart(true).unwrap();
        assert_eq!(h.autostart(), Ok(true));
        // 데스크톱의 시작 프로그램 설정에서 끈 것도 읽는다.
        put(d.path(), "config/autostart/dev.x.agent.desktop", "[Desktop Entry]\nHidden=true\n");
        assert_eq!(h.autostart(), Ok(false));
        h.set_autostart(true).unwrap();
        assert!(h.unregister_components().iter().all(|r| r.1.is_ok()));
        assert_eq!(h.autostart(), Ok(false));
        assert!(matches!(h.install_update(Path::new("/a"), Path::new("/b")), Err(PalError::Unsupported { .. })));
    }
}
