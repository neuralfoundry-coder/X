//! D-Bus 연결. 쓸 때 연결하고, 서비스가 없으면 이유를 돌려준다.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use x_pal::{PalError, PalResult};
use zbus::blocking::{Connection, MessageIterator, Proxy, connection::Builder};
use zbus::zvariant::{DynamicType, OwnedValue, Value};

const TIMEOUT: Duration = Duration::from_secs(5);

struct Slot {
    system: bool,
    /// 시험용 버스 주소. 없으면 환경이 정한 버스.
    address: Option<String>,
    conn: Mutex<Option<Connection>>,
}

impl Slot {
    fn get(&self) -> PalResult<Connection> {
        let mut c = self.conn.lock();
        if let Some(c) = &*c {
            return Ok(c.clone());
        }
        let conn = self.open()?;
        *c = Some(conn.clone());
        Ok(conn)
    }

    fn open(&self) -> PalResult<Connection> {
        let b = match (&self.address, self.system) {
            (Some(a), _) => Builder::address(a.as_str()),
            (None, true) => Builder::system(),
            (None, false) => Builder::session(),
        };
        b.map(|b| b.method_timeout(TIMEOUT))
            .and_then(Builder::build)
            .map_err(|_| PalError::unsupported("pal.linux.no_bus"))
    }
}

/// 시스템 버스와 세션 버스.
#[derive(Clone)]
pub struct Buses {
    system: Arc<Slot>,
    session: Arc<Slot>,
}

impl std::fmt::Debug for Buses {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Buses").finish_non_exhaustive()
    }
}

impl Buses {
    pub fn from_env() -> Self {
        Self::with(None, None)
    }

    /// 주소를 정한다 (시험용 버스).
    pub fn with(system: Option<String>, session: Option<String>) -> Self {
        let slot = |system, address| Arc::new(Slot { system, address, conn: Mutex::new(None) });
        Self { system: slot(true, system), session: slot(false, session) }
    }

    pub fn system(&self) -> PalResult<Connection> {
        self.system.get()
    }

    pub fn session(&self) -> PalResult<Connection> {
        self.session.get()
    }

    /// 따로 여는 세션 버스 연결. 닫으면 그 연결의 포털 세션과 신호 스레드가 함께 끝난다.
    pub fn own_session(&self) -> PalResult<Connection> {
        self.session.open()
    }

    pub fn proxy(&self, t: Target) -> PalResult<Proxy<'static>> {
        let c = if t.system { self.system()? } else { self.session()? };
        proxy(&c, t.name, t.path, t.iface)
    }

    /// 서비스가 떠 있거나 필요할 때 뜨는가.
    pub fn has(&self, system: bool, name: &str) -> bool {
        let Ok(c) = (if system { self.system() } else { self.session() }) else { return false };
        let Ok(p) = proxy(&c, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus") else {
            return false;
        };
        p.call::<_, _, bool>("NameHasOwner", &(name,)).unwrap_or(false)
            || p.call::<_, _, Vec<String>>("ListActivatableNames", &()).is_ok_and(|v| v.iter().any(|n| n == name))
    }
}

/// 고정된 D-Bus 객체 하나.
#[derive(Clone, Copy, Debug)]
pub struct Target {
    pub system: bool,
    pub name: &'static str,
    pub path: &'static str,
    pub iface: &'static str,
}

pub const LOGIND: Target = Target {
    system: true,
    name: "org.freedesktop.login1",
    path: "/org/freedesktop/login1",
    iface: "org.freedesktop.login1.Manager",
};
pub const UPOWER: Target = Target {
    system: true,
    name: "org.freedesktop.UPower",
    path: "/org/freedesktop/UPower",
    iface: "org.freedesktop.UPower",
};
pub const NM: Target = Target {
    system: true,
    name: "org.freedesktop.NetworkManager",
    path: "/org/freedesktop/NetworkManager",
    iface: "org.freedesktop.NetworkManager",
};

pub fn proxy(c: &Connection, name: &str, path: &str, iface: &str) -> PalResult<Proxy<'static>> {
    zbus::blocking::proxy::Builder::new(c)
        .destination(name.to_string())
        .and_then(|b| b.path(path.to_string()))
        .and_then(|b| b.interface(iface.to_string()))
        // 속성은 부를 때마다 새로 읽는다. 캐시를 켜면 서비스가 없을 때 만들기부터 실패한다.
        .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
        .and_then(|b| b.build())
        .map_err(bus_err)
}

/// 서비스가 없거나 인터페이스가 없으면 미지원, 그 밖은 오류. 메시지 본문은 넣지 않는다.
pub fn bus_err(e: zbus::Error) -> PalError {
    let name = match &e {
        zbus::Error::MethodError(n, _, _) => n.as_str().to_string(),
        zbus::Error::FDO(f) => format!("{f:?}").split(['(', ' ']).next().unwrap_or("").to_string(),
        zbus::Error::InputOutput(io) if io.kind() == std::io::ErrorKind::TimedOut => return PalError::Timeout,
        _ => return PalError::Os("dbus".into()),
    };
    if ["ServiceUnknown", "NameHasNoOwner", "UnknownInterface", "UnknownObject", "UnknownMethod", "UnknownProperty"]
        .iter()
        .any(|k| name.ends_with(k))
    {
        PalError::unsupported("pal.linux.no_service")
    } else {
        PalError::Os(name)
    }
}

/// 메서드를 부르고 결과를 받는다.
pub fn call<B, R>(p: &Proxy<'_>, method: &str, body: &B) -> PalResult<R>
where
    B: serde::Serialize + DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    p.call::<_, _, R>(method, body).map_err(bus_err)
}

pub fn prop<T>(p: &Proxy<'_>, name: &str) -> PalResult<T>
where
    T: TryFrom<OwnedValue>,
    T::Error: Into<zbus::Error>,
{
    p.get_property::<T>(name).map_err(bus_err)
}

/// 신호를 받는 스레드. 연결이 끊기면 끝난다. `f`가 거짓을 돌려주면 멈춘다.
pub fn on_signals(
    c: &Connection,
    rules: &[SignalRule<'_>],
    thread: &str,
    mut f: impl FnMut(&zbus::Message) -> bool + Send + 'static,
) -> PalResult<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut iters = Vec::new();
    for r in rules {
        let mut b = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal);
        if let Some(i) = r.iface {
            b = b.interface(i.to_string()).map_err(bus_err)?;
        }
        if let Some(m) = r.member {
            b = b.member(m.to_string()).map_err(bus_err)?;
        }
        if let Some(p) = r.path {
            b = b.path(p.to_string()).map_err(bus_err)?;
        }
        iters.push(MessageIterator::for_match_rule(b.build(), c, Some(64)).map_err(bus_err)?);
    }
    for it in iters {
        let tx = tx.clone();
        std::thread::Builder::new()
            .name(format!("{thread}-rx"))
            .spawn(move || {
                for m in it.flatten() {
                    if tx.send(m).is_err() {
                        break;
                    }
                }
            })
            .map_err(crate::util::io_err)?;
    }
    drop(tx);
    std::thread::Builder::new()
        .name(thread.into())
        .spawn(move || {
            while let Ok(m) = rx.recv() {
                if !f(&m) {
                    break;
                }
            }
        })
        .map_err(crate::util::io_err)?;
    Ok(())
}

/// 구독할 신호. 비운 항목은 가리지 않는다.
#[derive(Clone, Copy, Debug, Default)]
pub struct SignalRule<'a> {
    pub iface: Option<&'a str>,
    pub member: Option<&'a str>,
    pub path: Option<&'a str>,
}

impl<'a> SignalRule<'a> {
    pub fn new(iface: &'a str, member: &'a str) -> Self {
        Self { iface: Some(iface), member: Some(member), path: None }
    }
    pub fn at(mut self, path: &'a str) -> Self {
        self.path = Some(path);
        self
    }
    /// 객체의 속성 변화.
    pub fn props(path: &'a str) -> Self {
        Self::new("org.freedesktop.DBus.Properties", "PropertiesChanged").at(path)
    }
}

/// `PropertiesChanged` 신호의 인터페이스와 바뀐 값.
pub fn changed(m: &zbus::Message) -> Option<(String, HashMap<String, OwnedValue>)> {
    let (iface, props, _): (String, HashMap<String, OwnedValue>, Vec<String>) = m.body().deserialize().ok()?;
    Some((iface, props))
}

/// `a{sv}` 인자.
pub type Options<'a> = HashMap<&'a str, Value<'a>>;
