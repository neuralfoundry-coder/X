//! `Host`의 가짜 구현.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use x_i18n::LocalizedText;
use x_pal::*;

use crate::Fake;

#[derive(Default)]
pub struct HostWorld {
    pub processes: HashMap<i32, ProcessIdentity>,
    pub shortcuts: Vec<SystemShortcut>,
    pub layout: KeyLayout,
    pub secure_input: bool,
    /// 앱 경로 → 버전.
    pub versions: HashMap<String, String>,
    pub autostart: bool,
    pub installed: Vec<PathBuf>,
    pub rolled_back: bool,
    pub unregistered: bool,
}

impl Host for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("host")
    }
    fn identify(&self, pid: i32) -> PalResult<ProcessIdentity> {
        self.check("host")?;
        self.with(|w| w.host.processes.get(&pid).cloned()).ok_or(PalError::NotFound)
    }
    fn system_shortcuts(&self) -> PalResult<Vec<SystemShortcut>> {
        self.check("host")?;
        Ok(self.with(|w| w.host.shortcuts.clone()))
    }
    fn key_layout(&self) -> KeyLayout {
        self.with(|w| w.host.layout)
    }
    fn secure_input(&self) -> bool {
        self.with(|w| w.host.secure_input)
    }
    fn app_version(&self, app_path: &str) -> Option<String> {
        self.with(|w| w.host.versions.get(app_path).cloned())
    }
    fn os_version(&self) -> Option<String> {
        Some("27.2".into())
    }
    fn autostart(&self) -> PalResult<bool> {
        self.check("autostart")?;
        Ok(self.with(|w| w.host.autostart))
    }
    fn set_autostart(&self, on: bool) -> PalResult<()> {
        self.check("autostart")?;
        self.with(|w| w.host.autostart = on);
        Ok(())
    }
    fn install_update(&self, package: &Path, _: &Path) -> PalResult<()> {
        self.check("update")?;
        self.with(|w| w.host.installed.push(package.into()));
        Ok(())
    }
    fn restore_previous(&self, _: &Path) -> PalResult<()> {
        self.check("update")?;
        self.with(|w| w.host.rolled_back = true);
        Ok(())
    }
    fn unregister_components(&self) -> Vec<(LocalizedText, PalResult<()>)> {
        self.with(|w| {
            w.host.unregistered = true;
            w.host.autostart = false;
        });
        vec![("settings.uninstall.part.autostart".into(), Ok(())), ("settings.uninstall.part.url".into(), Ok(()))]
    }
}
