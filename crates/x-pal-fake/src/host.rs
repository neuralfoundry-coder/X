//! `Host`의 가짜 구현.

use std::collections::HashMap;

use x_pal::*;

use crate::Fake;

#[derive(Default)]
pub struct HostWorld {
    pub processes: HashMap<i32, ProcessIdentity>,
    pub shortcuts: Vec<SystemShortcut>,
    pub layout: KeyLayout,
    pub secure_input: bool,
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
}
