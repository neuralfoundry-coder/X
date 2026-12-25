//! 다른 앱의 트레이 항목 (specs/03). 패널은 데스크톱 환경의 것이라 다룰 방법이 없다. 설정 화면만 연다.

use std::process::{Command, Stdio};

use x_pal::*;

use crate::session::Compositor;
use crate::util::which;

const REASON: &str = "pal.linux.tray_owned";

pub struct LinuxMenuBar {
    compositor: Compositor,
}

impl LinuxMenuBar {
    pub fn new(compositor: Compositor) -> Self {
        Self { compositor }
    }
}

fn no<T>() -> PalResult<T> {
    Err(PalError::unsupported(REASON))
}

impl MenuBarItems for LinuxMenuBar {
    fn capabilities(&self) -> Capability {
        Capability::unsupported(REASON)
    }
    fn backend(&self) -> Backend {
        Backend::none(REASON)
    }
    fn areas(&self) -> PalResult<Vec<BarArea>> {
        no()
    }
    fn snapshot(&self) -> PalResult<BarSnapshot> {
        no()
    }
    fn apply(&self, _: &BarPlan) -> PalResult<()> {
        no()
    }
    fn restore(&self, _: &BarOriginal) -> PalResult<()> {
        no()
    }
    fn activate(&self, _: &ItemKey, _: ClickButton) -> PalResult<()> {
        no()
    }
    fn image(&self, _: &ItemKey) -> PalResult<Vec<u8>> {
        no()
    }
    fn spacing(&self) -> PalResult<Option<i32>> {
        no()
    }
    fn set_spacing(&self, _: Option<i32>) -> PalResult<()> {
        no()
    }
    fn open_os_settings(&self) -> PalResult<()> {
        // 트레이 설정이 있는 곳: GNOME은 확장 앱, KDE는 시스템 설정 (FR-MNB-010).
        let tools: &[&str] = match self.compositor {
            Compositor::Gnome => &["gnome-extensions-app", "extension-manager"],
            Compositor::Kde => &["systemsettings"],
            _ => &[],
        };
        let Some(t) = tools.iter().find(|t| which(t).is_some()) else {
            return Err(PalError::unsupported("pal.linux.no_tray_settings"));
        };
        let mut c = Command::new(t)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(crate::util::io_err)?;
        std::thread::spawn(move || c.wait());
        Ok(())
    }
    fn watch(&self, _: Listener<BarEvent>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_mnb_010_reports_why_and_never_pretends() {
        let m = LinuxMenuBar::new(Compositor::Sway);
        assert!(matches!(m.capabilities(), Capability::Unsupported { reason } if reason.key == REASON));
        assert_eq!(m.backend().id, "none");
        assert!(m.snapshot().is_err() && m.apply(&BarPlan::default()).is_err());
        assert!(matches!(m.open_os_settings(), Err(PalError::Unsupported { .. })));
    }
}
