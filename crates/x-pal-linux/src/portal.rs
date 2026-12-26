//! XDG 데스크톱 포털. 요청은 핸들을 돌려주고 결과는 `Response` 신호로 온다.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use x_pal::input::{Chord, Key, Mods};
use x_pal::{PalError, PalResult};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::bus::{Buses, Options, SignalRule, call, on_signals, proxy};

pub const NAME: &str = "org.freedesktop.portal.Desktop";
pub const PATH: &str = "/org/freedesktop/portal/desktop";
const REQUEST: &str = "org.freedesktop.portal.Request";
/// 사용자가 동의 창에 답할 시간.
const ANSWER: Duration = Duration::from_secs(120);

fn token() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    format!("x{}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

/// 값이 한 겹 더 싸여 올 수 있다 (`Read`는 variant 안에 variant를 넣는다).
pub fn unwrap_bool(v: OwnedValue) -> Option<bool> {
    let mut v: Value<'_> = v.into();
    while let Value::Value(inner) = v {
        v = *inner;
    }
    bool::try_from(v).ok()
}

type Results = HashMap<String, OwnedValue>;

/// 포털 요청 하나를 보내고 답을 기다린다. 거절과 취소는 `Rejected`다.
fn request<B>(c: &Connection, p: &Proxy<'_>, method: &str, body: impl FnOnce(&str) -> B) -> PalResult<Results>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let t = token();
    // 답이 먼저 올 수 있으므로 핸들 경로를 미리 계산해 구독한다.
    let me = c.unique_name().map(|n| n.trim_start_matches(':').replace('.', "_")).unwrap_or_default();
    let path = format!("/org/freedesktop/portal/desktop/request/{me}/{t}");
    let (tx, rx) = std::sync::mpsc::channel();
    let rule = SignalRule::new(REQUEST, "Response").at(&path);
    on_signals(c, &[rule], "x-portal", move |m| {
        let _ = tx.send(m.body().deserialize::<(u32, Results)>().ok());
        false
    })?;
    let _: OwnedObjectPath = call(p, method, &body(&t))?;
    match rx.recv_timeout(ANSWER) {
        Ok(Some((0, r))) => Ok(r),
        Ok(_) => Err(PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.linux.portal_denied") }),
        Err(_) => Err(PalError::Timeout),
    }
}

fn create_session(c: &Connection, p: &Proxy<'_>) -> PalResult<OwnedObjectPath> {
    let r = request(c, p, "CreateSession", |t| {
        (Options::from([("handle_token", t.to_string().into()), ("session_handle_token", token().into())]),)
    })?;
    let v = r.get("session_handle").ok_or(PalError::NotFound)?;
    // 명세는 문자열이지만 객체 경로로 주는 구현도 있다.
    let s = <&str>::try_from(v)
        .map(String::from)
        .or_else(|_| <&zbus::zvariant::ObjectPath<'_>>::try_from(v).map(|p| p.to_string()));
    OwnedObjectPath::try_from(s.map_err(|_| PalError::NotFound)?).map_err(|_| PalError::NotFound)
}

/// 포털의 단축키 표기 (`LOGO+SHIFT+a`). XKB 키 이름을 쓴다.
pub fn trigger(c: Chord) -> String {
    let mut s = String::new();
    for (m, n) in [(Mods::CTRL, "CTRL"), (Mods::ALT, "ALT"), (Mods::SHIFT, "SHIFT"), (Mods::CMD, "LOGO")] {
        if c.mods.contains(m) {
            s.push_str(n);
            s.push('+');
        }
    }
    s + &key_name(c.key)
}

/// XKB 키 이름.
pub fn key_name(k: Key) -> String {
    let n = match k {
        Key::Enter => "Return",
        Key::Space => "space",
        Key::Backspace => "BackSpace",
        Key::PageUp => "Page_Up",
        Key::PageDown => "Page_Down",
        Key::Minus => "minus",
        Key::Equal => "equal",
        Key::LeftBracket => "bracketleft",
        Key::RightBracket => "bracketright",
        Key::Backslash => "backslash",
        Key::Semicolon => "semicolon",
        Key::Quote => "apostrophe",
        Key::Comma => "comma",
        Key::Period => "period",
        Key::Slash => "slash",
        Key::Grave => "grave",
        Key::Escape => "Escape",
        k => {
            let n = k.name();
            return if n.len() == 1 { n.to_lowercase() } else { n };
        }
    };
    n.into()
}

/// 전역 단축키 세션 (GNOME 48+, KDE, Hyprland). 세션을 닫으면 단축키도 풀린다.
pub struct Shortcuts {
    conn: Connection,
    session: OwnedObjectPath,
}

impl Shortcuts {
    pub fn available(buses: &Buses) -> bool {
        let Ok(c) = buses.session() else { return false };
        proxy(&c, NAME, PATH, "org.freedesktop.portal.GlobalShortcuts")
            .and_then(|p| crate::bus::prop::<u32>(&p, "version"))
            .is_ok()
    }

    /// 묶는다. 실제 키는 사용자가 동의 창에서 바꿀 수 있다. `f`는 (번호, 눌림)을 받는다.
    pub fn bind(buses: &Buses, chords: &[(u32, Chord)], f: impl Fn(u32, bool) + Send + 'static) -> PalResult<Self> {
        let conn = buses.session()?;
        let p = proxy(&conn, NAME, PATH, "org.freedesktop.portal.GlobalShortcuts")?;
        let session = create_session(&conn, &p)?;
        let iface = "org.freedesktop.portal.GlobalShortcuts";
        let mine = session.clone();
        on_signals(
            &conn,
            &[SignalRule::new(iface, "Activated"), SignalRule::new(iface, "Deactivated")],
            "x-shortcuts",
            move |m| {
                let down = m.header().member().is_some_and(|m| m.as_str() == "Activated");
                if let Ok((s, id, _, _)) = m.body().deserialize::<(OwnedObjectPath, String, u64, Results)>()
                    && s == mine
                    && let Some(n) = id.strip_prefix("x-").and_then(|n| n.parse().ok())
                {
                    f(n, down);
                }
                true
            },
        )?;
        let list: Vec<(String, Options<'_>)> = chords
            .iter()
            .map(|(n, c)| {
                let t = trigger(*c);
                (
                    format!("x-{n}"),
                    Options::from([("description", format!("X {t}").into()), ("preferred_trigger", t.into())]),
                )
            })
            .collect();
        request(&conn, &p, "BindShortcuts", |t| {
            (session.clone(), list, "", Options::from([("handle_token", t.to_string().into())]))
        })?;
        Ok(Self { conn, session })
    }
}

impl Drop for Shortcuts {
    fn drop(&mut self) {
        if let Ok(p) = proxy(&self.conn, NAME, self.session.as_str(), "org.freedesktop.portal.Session") {
            let _ = call::<_, ()>(&p, "Close", &());
        }
    }
}

/// 원격 데스크톱 포털로 키를 넣는다 (붙여넣기, FR-LAU-072). 첫 사용 때 동의 창이 뜬다.
pub struct Keyboard {
    session: Mutex<Option<OwnedObjectPath>>,
}

impl Keyboard {
    pub fn new() -> Self {
        Self { session: Mutex::new(None) }
    }

    pub fn available(buses: &Buses) -> bool {
        let Ok(c) = buses.session() else { return false };
        // 1은 키보드다.
        proxy(&c, NAME, PATH, "org.freedesktop.portal.RemoteDesktop")
            .and_then(|p| crate::bus::prop::<u32>(&p, "AvailableDeviceTypes"))
            .is_ok_and(|t| t & 1 != 0)
    }

    /// 차례로 누르고 뗀다. `keysym`이면 값이 XKB 키심, 아니면 evdev 번호다.
    pub fn send(&self, buses: &Buses, keys: &[(i32, bool)], keysym: bool) -> PalResult<()> {
        let conn = buses.session()?;
        let p = proxy(&conn, NAME, PATH, "org.freedesktop.portal.RemoteDesktop")?;
        let mut session = self.session.lock();
        if session.is_none() {
            let s = create_session(&conn, &p)?;
            let opts = |t: &str| Options::from([("handle_token", t.to_string().into()), ("types", 1u32.into())]);
            request(&conn, &p, "SelectDevices", |t| (s.clone(), opts(t)))?;
            request(&conn, &p, "Start", |t| (s.clone(), "", Options::from([("handle_token", t.to_string().into())])))?;
            *session = Some(s);
        }
        let Some(s) = session.clone() else { return Err(PalError::NotFound) };
        let method = if keysym { "NotifyKeyboardKeysym" } else { "NotifyKeyboardKeycode" };
        for (key, down) in keys {
            if let Err(e) = call::<_, ()>(&p, method, &(s.clone(), Options::new(), *key, u32::from(*down))) {
                // 사용자가 세션을 끝냈으면 다음에 다시 묻는다.
                *session = None;
                return Err(e);
            }
        }
        Ok(())
    }
}

/// 화면 공유 세션. 무엇을 내보일지는 데스크톱의 선택 창에서 사용자가 고른다. 버리면 공유가 끝난다.
pub struct Cast {
    conn: Connection,
    session: OwnedObjectPath,
    /// 사용자가 데스크톱의 표시에서 공유를 끝냈다.
    closed: Arc<AtomicBool>,
    node: u32,
    pub size: Option<(i32, i32)>,
    /// 논리 좌표의 왼쪽 위. 화면일 때만 있다.
    pub at: Option<(i32, i32)>,
}

const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";

impl Cast {
    pub fn available(buses: &Buses) -> bool {
        let Ok(c) = buses.session() else { return false };
        proxy(&c, NAME, PATH, SCREEN_CAST).and_then(|p| crate::bus::prop::<u32>(&p, "version")).is_ok()
    }

    /// `types`: 1 화면, 2 창. PipeWire에 붙을 파일도 함께 준다.
    pub fn start(buses: &Buses, types: u32, cursor: bool) -> PalResult<(Self, std::os::fd::OwnedFd)> {
        let conn = buses.own_session()?;
        let p = proxy(&conn, NAME, PATH, SCREEN_CAST)?;
        let session = create_session(&conn, &p)?;
        let closed = Arc::new(AtomicBool::new(false));
        let c = closed.clone();
        let rule = SignalRule::new("org.freedesktop.portal.Session", "Closed").at(&session);
        on_signals(&conn, &[rule], "x-cast", move |_| {
            c.store(true, Ordering::Relaxed);
            false
        })?;
        let mut me = Self { conn, session, closed, node: 0, size: None, at: None };
        let s = || me.session.clone();
        request(&me.conn, &p, "SelectSources", |t| {
            let o = [
                ("handle_token", t.to_string().into()),
                ("types", types.into()),
                ("multiple", false.into()),
                // 1 숨김, 2 그림에 넣음.
                ("cursor_mode", (if cursor { 2u32 } else { 1 }).into()),
            ];
            (s(), Options::from(o))
        })?;
        let mut r =
            request(&me.conn, &p, "Start", |t| (s(), "", Options::from([("handle_token", t.to_string().into())])))?;
        let list: Vec<(u32, Results)> =
            r.remove("streams").and_then(|v| v.try_into().ok()).ok_or(PalError::NotFound)?;
        let (node, mut o) = list.into_iter().next().ok_or(PalError::NotFound)?;
        let mut pair = |k: &str| o.remove(k).and_then(|v| <(i32, i32)>::try_from(v).ok());
        let (size, at) = (pair("size"), pair("position"));
        let fd: zbus::zvariant::OwnedFd = call(&p, "OpenPipeWireRemote", &(s(), Options::new()))?;
        (me.node, me.size, me.at) = (node, size, at);
        Ok((me, fd.into()))
    }
}

impl Cast {
    pub fn node(&self) -> u32 {
        self.node
    }

    pub fn open(&self) -> bool {
        !self.closed.load(Ordering::Relaxed)
    }
}

impl Drop for Cast {
    fn drop(&mut self) {
        if let Ok(p) = proxy(&self.conn, NAME, self.session.as_str(), "org.freedesktop.portal.Session") {
            let _ = call::<_, ()>(&p, "Close", &());
        }
        let _ = self.conn.clone().close();
    }
}

/// 화면 한 장을 찍는다. `interactive`면 데스크톱의 선택 화면이 뜬다. 결과는 포털이 만든 PNG 파일이다.
pub fn screenshot(buses: &Buses, interactive: bool) -> PalResult<std::path::PathBuf> {
    let conn = buses.session()?;
    let p = proxy(&conn, NAME, PATH, "org.freedesktop.portal.Screenshot")?;
    let r = request(&conn, &p, "Screenshot", |t| {
        ("", Options::from([("handle_token", t.to_string().into()), ("interactive", interactive.into())]))
    })?;
    let uri = r.get("uri").and_then(|v| <&str>::try_from(v).ok()).and_then(crate::files::uri_path);
    uri.map(Into::into).ok_or(PalError::NotFound)
}

pub fn has_screenshot(buses: &Buses) -> bool {
    let Ok(c) = buses.session() else { return false };
    proxy(&c, NAME, PATH, "org.freedesktop.portal.Screenshot")
        .and_then(|p| crate::bus::prop::<u32>(&p, "version"))
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triggers_use_xkb_names() {
        let c = |mods, key| trigger(Chord { mods, key });
        assert_eq!(c(Mods::CMD | Mods::SHIFT, Key::A), "SHIFT+LOGO+a");
        assert_eq!(c(Mods::CTRL | Mods::ALT, Key::Left), "CTRL+ALT+Left");
        assert_eq!(c(Mods::ALT, Key::Space), "ALT+space");
        assert_eq!(c(Mods::NONE, Key::F5), "F5");
    }
}
