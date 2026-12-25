//! 세션에 맞는 구현을 골라 한 묶음으로 만든다.

use std::sync::Arc;

use x_pal::unsupported::Unsupported;
use x_pal::{
    Capability, ClipContent, Clipboard, Displays, Listener, OsKind, PalError, PalResult, Platform, Processes, Rect,
    WindowEvent, WindowId, WindowInfo, Windows,
};

use crate::bus::Buses;
use crate::desktop::AppIndex;
use crate::session::{DisplayServer, Session};
use crate::util::Roots;
use crate::wayland::idle::IdleTracker;
use crate::x11::X11;
use crate::{
    LinuxInput, actions, apps, battery, capture, charge, devices, file_ops, files, host, menubar, network,
    notifications, peripherals, pointer, portal, power, processes, secrets, selection, sensors, state, sway, wayland,
    x11,
};

/// 이 세션의 PAL.
pub fn platform() -> Platform {
    platform_with(&Session::detect(), Roots::from_env(), Buses::from_env())
}

/// 창을 다룰 수 없는 세션. 이유를 화면 서버와 컴포지터에 맞춰 알린다.
struct NoWindows(Capability);

impl Windows for NoWindows {
    fn capabilities(&self) -> Capability {
        self.0.clone()
    }
    fn focused(&self) -> PalResult<Option<WindowInfo>> {
        self.no()
    }
    fn get(&self, _: WindowId) -> PalResult<WindowInfo> {
        self.no()
    }
    fn list(&self) -> PalResult<Vec<WindowInfo>> {
        self.no()
    }
    fn set_frame(&self, _: WindowId, _: Rect) -> PalResult<()> {
        self.no()
    }
    fn focus(&self, _: WindowId) -> PalResult<()> {
        self.no()
    }
    fn watch(&self, _: Listener<WindowEvent>) {}
}

impl NoWindows {
    fn no<T>(&self) -> PalResult<T> {
        self.0.require().and(Err(PalError::unsupported("pal.linux.no_display")))
    }
}

/// 뿌리와 버스를 정해 만든다 (시험용).
pub fn platform_with(session: &Session, roots: Roots, buses: Buses) -> Platform {
    let index = Arc::new(AppIndex::new(roots.clone()));
    let x11: Option<Arc<X11>> =
        (session.server == DisplayServer::X11).then(|| X11::connect(session.display.as_deref()).ok()).flatten();
    let wayland = session.server == DisplayServer::Wayland;
    let sway = session.sway_socket.clone().filter(|_| wayland).and_then(sway::Ipc::open);
    let idle = wayland.then(|| IdleTracker::start().ok()).flatten();

    let windows: Arc<dyn Windows> = match (&x11, &sway) {
        (Some(x), _) => Arc::new(x11::windows::X11Windows::new(x.clone(), index.clone())),
        (_, Some(s)) => Arc::new(sway::SwayWindows::new(s.clone(), index.clone())),
        _ => Arc::new(NoWindows(Capability::unsupported(session.window_reason()))),
    };
    let displays: Arc<dyn Displays> = match &x11 {
        Some(x) => Arc::new(x11::displays::X11Displays::new(x.clone())),
        None if wayland => match wayland::displays::WaylandDisplays::start(sway.clone()) {
            Ok(d) => Arc::new(d),
            Err(_) => Arc::new(Unsupported),
        },
        None => Arc::new(Unsupported),
    };
    let x11_clip = x11.as_ref().and_then(|x| {
        let c = x11::clipboard::X11Clipboard::new(x.clone(), index.clone()).ok()?;
        Some((x.clone(), Arc::new(c)))
    });
    let clipboard: Arc<dyn Clipboard> = match &x11 {
        Some(_) => match &x11_clip {
            Some((_, c)) => c.clone(),
            None => Arc::new(Unsupported),
        },
        None if wayland => match wayland::clipboard::WaylandClipboard::start() {
            Ok(c) => Arc::new(c),
            Err(_) => Arc::new(NoClipboard),
        },
        None => Arc::new(Unsupported),
    };
    let procs: Arc<dyn Processes> =
        Arc::new(processes::LinuxProcesses::new(roots.clone(), index.clone(), windows.clone()));

    let screen = match &x11 {
        Some(x) => x11::capture::X11Capture::new(x).map_or(capture::Screen::None, capture::Screen::X11),
        None if wayland && wayland::screencopy::available() => capture::Screen::Copy,
        None if wayland && portal::has_screenshot(&buses) => capture::Screen::Portal,
        None => capture::Screen::None,
    };
    let shots = capture::LinuxCapture::new(screen, windows.clone(), displays.clone(), index.clone(), buses.clone());

    Platform {
        displays,
        capture: Arc::new(shots),
        selection: Arc::new(selection::LinuxSelection::new(x11_clip)),
        file_ops: Arc::new(file_ops::LinuxFileOps::new(roots.clone())),
        host: Arc::new(host::LinuxHost::new(roots.clone(), buses.clone(), x11.clone())),
        input: Arc::new(LinuxInput::new(x11.clone(), buses.clone(), &roots)),
        power: Arc::new(power::LinuxPower::new(buses.clone(), x11.clone())),
        battery: Arc::new(battery::LinuxBattery::new(roots.clone(), buses.clone())),
        sensors: Arc::new(sensors::LinuxSensors::new(roots.clone())),
        pointer: Arc::new(pointer::LinuxPointer::new(x11.clone(), session.compositor, sway, roots.clone())),
        devices: Arc::new(devices::LinuxDevices::new(roots.clone())),
        apps: Arc::new(apps::LinuxApps::new(index, procs.clone(), windows.clone(), buses.clone())),
        files: Arc::new(files::LinuxFiles::new(buses.clone())),
        clipboard,
        text: Arc::new(actions::LinuxText::new(x11.clone(), buses.clone())),
        system_actions: Arc::new(actions::LinuxActions::new(roots.clone(), buses.clone())),
        system_state: Arc::new(state::LinuxState::new(roots.clone(), buses.clone(), x11, idle)),
        secrets: Arc::new(secrets::LinuxSecrets::new(buses.clone())),
        menubar: Arc::new(menubar::LinuxMenuBar::new(session.compositor)),
        notifications: Arc::new(notifications::LinuxNotifications::new(buses.clone())),
        charge: Arc::new(charge::LinuxCharge::new(roots.clone(), buses.clone())),
        network: Arc::new(network::LinuxNetwork::new(roots.clone(), buses.clone())),
        peripherals: Arc::new(peripherals::LinuxPeripherals::new(roots, buses)),
        processes: procs,
        windows,
        ..x_pal::unsupported::platform(OsKind::Linux)
    }
}

/// 다른 앱의 클립보드 변화를 볼 수 없는 컴포지터 (GNOME).
struct NoClipboard;

impl Clipboard for NoClipboard {
    fn capabilities(&self) -> Capability {
        Capability::unsupported("pal.linux.no_clipboard")
    }
    fn change_count(&self) -> PalResult<u64> {
        Err(PalError::unsupported("pal.linux.no_clipboard"))
    }
    fn read(&self) -> PalResult<ClipContent> {
        Err(PalError::unsupported("pal.linux.no_clipboard"))
    }
    fn write(&self, _: &ClipContent) -> PalResult<()> {
        Err(PalError::unsupported("pal.linux.no_clipboard"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Compositor;
    use x_pal::{AwakeKind, Companion, Remedy};

    /// 화면도 버스도 없는 곳에서도 만들어지고, 안 되는 것은 이유를 말한다.
    #[test]
    fn headless_session_reports_reasons() {
        let d = tempfile::tempdir().unwrap();
        let no = Some("unix:path=/nonexistent".to_string());
        let s =
            Session { server: DisplayServer::None, compositor: Compositor::Other, display: None, sway_socket: None };
        let p = platform_with(&s, Roots::under(d.path()), Buses::with(no.clone(), no));
        for c in [p.windows.capabilities(), p.input.capabilities(), p.power.capabilities(), p.menubar.capabilities()] {
            assert!(!c.is_available());
        }
        assert!(matches!(
            p.input.capabilities(),
            Capability::Blocked { remedy: Remedy::InstallCompanion(Companion::InputDaemon), .. }
        ));
        assert!(
            p.windows.list().is_err()
                && p.power.acquire(AwakeKind { system: true, display: false, screensaver: false }, "t").is_err()
        );
        assert!(p.apps.list().unwrap().is_empty());
    }
}
