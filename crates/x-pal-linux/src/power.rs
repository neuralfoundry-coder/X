//! 잠자기 방지 (specs/06 §4.1). 시스템은 logind 억제 잠금, 화면은 데스크톱의 억제 인터페이스를 쓴다.
//!
//! 잠금은 모두 이 프로세스에 묶여 있다. X가 죽으면 파일과 연결이 닫히고 억제가 풀린다.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use x_pal::*;
use x11rb::protocol::screensaver::ConnectionExt as _;

use crate::bus::{Buses, LOGIND, Options, Target, call, proxy};
use crate::x11::X11;

const SCREENSAVER: Target = Target {
    system: false,
    name: "org.freedesktop.ScreenSaver",
    path: "/org/freedesktop/ScreenSaver",
    iface: "org.freedesktop.ScreenSaver",
};
const GNOME_SESSION: Target = Target {
    system: false,
    name: "org.gnome.SessionManager",
    path: "/org/gnome/SessionManager",
    iface: "org.gnome.SessionManager",
};
const PORTAL_INHIBIT: Target = Target {
    system: false,
    name: crate::portal::NAME,
    path: crate::portal::PATH,
    iface: "org.freedesktop.portal.Inhibit",
};
/// GNOME 세션과 포털이 쓰는 "유휴 상태로 만들지 않기".
const IDLE: u32 = 8;

/// logind 억제 잠금. 돌려받은 파일을 닫으면 풀린다.
pub fn inhibit(buses: &Buses, what: &str, why: &str) -> PalResult<OwnedFd> {
    let p = buses.proxy(LOGIND)?;
    let fd: zbus::zvariant::OwnedFd = call(&p, "Inhibit", &(what, "X", why, "block"))?;
    Ok(fd.into())
}

enum Held {
    /// 닫으면 풀린다.
    Logind(#[allow(dead_code)] OwnedFd),
    Cookie(Target, &'static str, u32),
    Portal(String),
    X11,
}

pub struct LinuxPower {
    buses: Buses,
    x11: Option<Arc<X11>>,
    held: Mutex<HashMap<u64, Vec<Held>>>,
    next: AtomicU64,
}

impl LinuxPower {
    pub fn new(buses: Buses, x11: Option<Arc<X11>>) -> Self {
        Self { buses, x11, held: Mutex::default(), next: AtomicU64::new(1) }
    }

    /// 화면 꺼짐과 화면 보호기를 막는다. 데스크톱마다 있는 인터페이스가 달라 차례로 시도한다.
    fn hold_display(&self, reason: &str) -> PalResult<Held> {
        let p = self.buses.proxy(SCREENSAVER);
        if let Ok(c) = p.and_then(|p| call(&p, "Inhibit", &("X", reason))) {
            return Ok(Held::Cookie(SCREENSAVER, "UnInhibit", c));
        }
        let p = self.buses.proxy(GNOME_SESSION);
        if let Ok(c) = p.and_then(|p| call(&p, "Inhibit", &("X", 0u32, reason, IDLE))) {
            return Ok(Held::Cookie(GNOME_SESSION, "Uninhibit", c));
        }
        if let Some(x) = &self.x11
            && x.conn.screensaver_suspend(1).is_ok_and(|c| c.check().is_ok())
        {
            return Ok(Held::X11);
        }
        let p = self.buses.proxy(PORTAL_INHIBIT);
        let opts = Options::from([("reason", reason.into())]);
        p.and_then(|p| call::<_, zbus::zvariant::OwnedObjectPath>(&p, "Inhibit", &("", IDLE, opts)))
            .map(|h| Held::Portal(h.to_string()))
            .map_err(|_| PalError::unsupported("pal.linux.no_screensaver"))
    }

    fn drop_held(&self, h: Held) {
        match h {
            Held::Logind(_) => {}
            Held::Cookie(t, method, c) => {
                let _ = self.buses.proxy(t).and_then(|p| call::<_, ()>(&p, method, &(c,)));
            }
            Held::Portal(path) => {
                let _ = self.buses.session().and_then(|c| {
                    call::<_, ()>(
                        &proxy(&c, crate::portal::NAME, &path, "org.freedesktop.portal.Request")?,
                        "Close",
                        &(),
                    )
                });
            }
            Held::X11 => {
                if let Some(x) = &self.x11 {
                    let _ = x.conn.screensaver_suspend(0).map(|c| c.check());
                }
            }
        }
    }
}

impl PowerAssertions for LinuxPower {
    fn capabilities(&self) -> Capability {
        if self.buses.has(true, LOGIND.name) {
            Capability::available()
        } else {
            Capability::unsupported("pal.linux.no_logind")
        }
    }

    fn acquire(&self, kind: AwakeKind, reason: &str) -> PalResult<AssertionId> {
        let mut held = Vec::new();
        if kind.system || kind.display {
            // 화면을 켜 두려면 시스템도 깨어 있어야 한다.
            held.push(Held::Logind(inhibit(&self.buses, "sleep:idle", reason)?));
        }
        if kind.display || kind.screensaver {
            match self.hold_display(reason) {
                Ok(h) => held.push(h),
                Err(e) => {
                    held.into_iter().for_each(|h| self.drop_held(h));
                    return Err(e);
                }
            }
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.held.lock().insert(id, held);
        Ok(AssertionId(id))
    }

    fn release(&self, id: AssertionId) -> PalResult<()> {
        let held = self.held.lock().remove(&id.0).ok_or(PalError::NotFound)?;
        held.into_iter().for_each(|h| self.drop_held(h));
        Ok(())
    }
}
