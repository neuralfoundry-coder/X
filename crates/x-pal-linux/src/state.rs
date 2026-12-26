//! 유휴·덮개·잠금·잠자기 신호 (specs/06, specs/09 §4.2). logind, UPower, X11, Wayland 유휴 알림을 합친다.

use std::sync::Arc;

use parking_lot::Mutex;
use x_pal::*;
use x11rb::protocol::screensaver::ConnectionExt as _;
use x11rb::protocol::xproto::MOTION_NOTIFY_EVENT;
use x11rb::protocol::xtest::ConnectionExt as _;

use crate::battery;
use crate::bus::{Buses, LOGIND, SignalRule, Target, UPOWER, call, changed, on_signals, prop, proxy};
use crate::util::{Roots, entries, read};
use crate::wayland::idle::IdleTracker;
use crate::x11::X11;

const MUTTER_IDLE: Target = Target {
    system: false,
    name: "org.gnome.Mutter.IdleMonitor",
    path: "/org/gnome/Mutter/IdleMonitor/Core",
    iface: "org.gnome.Mutter.IdleMonitor",
};
const PORTAL_SETTINGS: Target = Target {
    system: false,
    name: crate::portal::NAME,
    path: crate::portal::PATH,
    iface: "org.freedesktop.portal.Settings",
};
/// 새 이름과 옛 이름.
const PROFILES: [Target; 2] = [
    Target {
        system: true,
        name: "org.freedesktop.UPower.PowerProfiles",
        path: "/org/freedesktop/UPower/PowerProfiles",
        iface: "org.freedesktop.UPower.PowerProfiles",
    },
    Target {
        system: true,
        name: "net.hadess.PowerProfiles",
        path: "/net/hadess/PowerProfiles",
        iface: "net.hadess.PowerProfiles",
    },
];
const SESSION_IFACE: &str = "org.freedesktop.login1.Session";

/// 이 프로세스가 속한 logind 세션. 사용자 서비스로 떠 있으면 세션 밖이라 같은 사용자의 세션을 찾는다.
pub fn session_path(buses: &Buses) -> PalResult<String> {
    let m = buses.proxy(LOGIND)?;
    if let Ok(id) = std::env::var("XDG_SESSION_ID")
        && let Ok(p) = call::<_, zbus::zvariant::OwnedObjectPath>(&m, "GetSession", &(id,))
    {
        return Ok(p.to_string());
    }
    if let Ok(p) = call::<_, zbus::zvariant::OwnedObjectPath>(&m, "GetSessionByPID", &(std::process::id(),)) {
        return Ok(p.to_string());
    }
    type Row = (String, u32, String, String, zbus::zvariant::OwnedObjectPath);
    let all: Vec<Row> = call(&m, "ListSessions", &())?;
    // SAFETY: 인자 없는 조회다.
    let me = unsafe { libc::getuid() };
    // 자리(seat)가 있는 세션이 화면 앞의 세션이다.
    all.iter().filter(|s| s.1 == me).max_by_key(|s| !s.3.is_empty()).map(|s| s.4.to_string()).ok_or(PalError::NotFound)
}

pub struct LinuxState {
    roots: Roots,
    buses: Buses,
    x11: Option<Arc<X11>>,
    idle: Option<IdleTracker>,
}

impl LinuxState {
    pub fn new(roots: Roots, buses: Buses, x11: Option<Arc<X11>>, idle: Option<IdleTracker>) -> Self {
        Self { roots, buses, x11, idle }
    }

    fn session_prop<T>(&self, name: &str) -> PalResult<T>
    where
        T: TryFrom<zbus::zvariant::OwnedValue>,
        T::Error: Into<zbus::Error>,
    {
        let path = session_path(&self.buses)?;
        prop(&proxy(&self.buses.system()?, LOGIND.name, &path, SESSION_IFACE)?, name)
    }

    fn profile(&self) -> Option<String> {
        PROFILES.iter().find_map(|t| prop(&self.buses.proxy(*t).ok()?, "ActiveProfile").ok())
    }
}

impl SystemState for LinuxState {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn idle_seconds(&self) -> PalResult<f64> {
        if let Some(x) = &self.x11 {
            let r = x.conn.screensaver_query_info(x.root).ok().and_then(|c| c.reply().ok());
            return r.map(|r| r.ms_since_user_input as f64 / 1000.0).ok_or(PalError::Os("screensaver".into()));
        }
        if let Some(i) = &self.idle {
            return Ok(i.seconds());
        }
        let p = self.buses.proxy(MUTTER_IDLE);
        p.and_then(|p| call::<_, u64>(&p, "GetIdletime", &()))
            .map(|ms| ms as f64 / 1000.0)
            .map_err(|_| PalError::unsupported("pal.linux.no_idle"))
    }

    fn lid_closed(&self) -> PalResult<Option<bool>> {
        for lid in entries(self.roots.proc.join("acpi/button/lid")) {
            if let Some(s) = read(lid.join("state")) {
                return Ok(Some(s.ends_with("closed")));
            }
        }
        let Ok(p) = self.buses.proxy(UPOWER) else { return Ok(None) };
        if prop::<bool>(&p, "LidIsPresent").ok() != Some(true) {
            return Ok(None);
        }
        Ok(prop(&p, "LidIsClosed").ok())
    }

    fn on_ac_power(&self) -> PalResult<Option<bool>> {
        if let Some(ac) = battery::on_ac(&self.roots) {
            return Ok(Some(ac));
        }
        Ok(self.buses.proxy(UPOWER).and_then(|p| prop::<bool>(&p, "OnBattery")).ok().map(|b| !b))
    }

    fn low_power_mode(&self) -> PalResult<Option<bool>> {
        Ok(self.profile().map(|p| p == "power-saver"))
    }

    fn nudge_pointer(&self) -> PalResult<()> {
        let Some(x) = &self.x11 else {
            return Capability::<()>::blocked(
                "pal.linux.pointer_inputd",
                Remedy::InstallCompanion(Companion::InputDaemon),
            )
            .require();
        };
        // detail 1은 상대 이동이다.
        for dx in [1, -1] {
            x.conn.xtest_fake_input(MOTION_NOTIFY_EVENT, 1, 0, x.root, dx, 0, 0).map_err(crate::x11::err)?;
        }
        x.flush()
    }

    fn reduce_motion(&self) -> PalResult<Option<bool>> {
        let Ok(p) = self.buses.proxy(PORTAL_SETTINGS) else { return Ok(None) };
        let v: Option<zbus::zvariant::OwnedValue> =
            call(&p, "Read", &("org.gnome.desktop.interface", "enable-animations")).ok();
        Ok(v.and_then(crate::portal::unwrap_bool).map(|animate| !animate))
    }

    fn watch(&self, listener: Listener<SystemEvent>) {
        let f = Arc::new(listener);
        if let Some(x) = &self.x11 {
            let g = f.clone();
            crate::x11::watch_screensaver(x, move |on| g(SystemEvent::DisplaysAsleep(on)));
        }
        let Ok(c) = self.buses.system() else { return };
        let session = session_path(&self.buses).ok();
        let mut rules = vec![SignalRule::new(LOGIND.iface, "PrepareForSleep"), SignalRule::props(UPOWER.path)];
        if let Some(s) = &session {
            rules.push(SignalRule::new(SESSION_IFACE, "Lock").at(s));
            rules.push(SignalRule::new(SESSION_IFACE, "Unlock").at(s));
            rules.push(SignalRule::props(s));
        }
        rules.extend(PROFILES.iter().map(|t| SignalRule::props(t.path)));
        // 잠금은 신호와 속성 두 길로 온다. 같은 상태를 두 번 알리지 않는다.
        let locked = Mutex::new(None::<bool>);
        let set_locked = move |v: bool| {
            let mut l = locked.lock();
            (l.replace(v) != Some(v)).then_some(SystemEvent::ScreenLocked(v))
        };
        let _ = on_signals(&c, &rules, "x-system-state", move |m| {
            let h = m.header();
            let member = h.member().map(|m| m.as_str()).unwrap_or("");
            let mut out = Vec::new();
            match member {
                "PrepareForSleep" => {
                    if let Ok(start) = m.body().deserialize::<bool>() {
                        out.push(if start { SystemEvent::WillSleep } else { SystemEvent::DidWake });
                    }
                }
                "Lock" => out.extend(set_locked(true)),
                "Unlock" => out.extend(set_locked(false)),
                _ => {
                    let Some((_, p)) = changed(m) else { return true };
                    let flag = |k: &str| p.get(k).and_then(|v| bool::try_from(v).ok());
                    if let Some(b) = flag("OnBattery") {
                        out.push(SystemEvent::PowerSourceChanged { on_ac: !b });
                    }
                    if let Some(closed) = flag("LidIsClosed") {
                        out.push(SystemEvent::LidChanged { closed });
                    }
                    if let Some(l) = flag("LockedHint") {
                        out.extend(set_locked(l));
                    }
                    if let Some(n) = p.get("ActiveProfile").and_then(|v| <&str>::try_from(v).ok()) {
                        out.push(SystemEvent::LowPowerMode(n == "power-saver"));
                    }
                }
            }
            out.into_iter().for_each(|e| f(e));
            true
        });
    }

    fn screen_locked(&self) -> PalResult<Option<bool>> {
        Ok(self.session_prop("LockedHint").ok())
    }

    fn on_next_activity(&self, listener: Box<dyn FnOnce() + Send>) -> PalResult<()> {
        if let Some(x) = &self.x11 {
            return crate::x11::on_next_activity(x, listener);
        }
        match &self.idle {
            Some(i) => {
                i.on_active(listener);
                Ok(())
            }
            None => Err(PalError::unsupported("pal.linux.no_idle")),
        }
    }

    fn watch_clock(&self, listener: Listener<()>) {
        let f = Arc::new(listener);
        let g = f.clone();
        let _ = std::thread::Builder::new().name("x-clock".into()).stack_size(64 << 10).spawn(move || clock_loop(&*g));
        if let Ok(c) = self.buses.system() {
            let rules = [SignalRule::props("/org/freedesktop/timedate1")];
            let _ = on_signals(&c, &rules, "x-timezone", move |m| {
                if changed(m).is_some_and(|(_, p)| p.contains_key("Timezone")) {
                    f(());
                }
                true
            });
        }
    }
}

/// 시스템 시각이 바뀌면 커널이 취소하는 타이머를 건다. 타이머 자체는 울리지 않을 만큼 멀다.
fn clock_loop(f: &(dyn Fn(()) + Send + Sync)) {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: 새 파일을 만들고 성공했을 때만 소유한다.
    let fd = unsafe {
        let fd = libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC);
        if fd < 0 {
            return;
        }
        OwnedFd::from_raw_fd(fd)
    };
    let far = libc::itimerspec {
        it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 },
        it_value: libc::timespec { tv_sec: i32::MAX as libc::time_t, tv_nsec: 0 },
    };
    let flags = libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET;
    loop {
        // SAFETY: 열린 타이머와 유효한 구조체를 넘긴다.
        if unsafe { libc::timerfd_settime(fd.as_raw_fd(), flags, &far, std::ptr::null_mut()) } != 0 {
            return;
        }
        let mut buf = 0u64;
        // SAFETY: 8바이트 버퍼에 8바이트를 읽는다.
        let n = unsafe { libc::read(fd.as_raw_fd(), (&raw mut buf).cast(), 8) };
        if n >= 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ECANCELED) {
            return;
        }
        f(());
    }
}
