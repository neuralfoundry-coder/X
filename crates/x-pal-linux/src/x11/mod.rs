//! X11 연결 (x11rb, 순수 Rust). 요청용 연결 하나를 나눠 쓰고, 이벤트를 기다리는 일은 저마다 새 연결을 연다.

pub mod capture;
pub mod clipboard;
pub mod displays;
pub mod input;
pub mod windows;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use x_pal::input::{Chord, Mods};
use x_pal::{PalError, PalResult};
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::errors::ReplyError;
use x11rb::protocol::screensaver::{self, ConnectionExt as _};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::protocol::xtest::{self, ConnectionExt as _};
use x11rb::protocol::{ErrorKind, Event};
use x11rb::rust_connection::RustConnection;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        _NET_CLIENT_LIST_STACKING,
        _NET_ACTIVE_WINDOW,
        _NET_CURRENT_DESKTOP,
        _NET_WM_DESKTOP,
        _NET_WORKAREA,
        _NET_FRAME_EXTENTS,
        _GTK_FRAME_EXTENTS,
        _NET_MOVERESIZE_WINDOW,
        _NET_SUPPORTED,
        _NET_WM_NAME,
        _NET_SUPPORTING_WM_CHECK,
        _NET_WM_PID,
        _NET_WM_STATE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_STATE_MODAL,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_NORMAL,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_UTILITY,
        UTF8_STRING,
        CLIPBOARD,
        TARGETS,
        TIMESTAMP,
        INCR,
        TEXT,
        TEXT_PLAIN: b"text/plain",
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        IMAGE_PNG: b"image/png",
        URI_LIST: b"text/uri-list",
        GNOME_FILES: b"x-special/gnome-copied-files",
        COLOR: b"application/x-color",
        PASSWORD_HINT: b"x-kde-passwordManagerHint",
        FROM_X: b"dev.x.agent.self",
        SELF_TRANSIENT: b"dev.x.agent.transient",
        TEXT_HTML: b"text/html",
        TEXT_RTF: b"text/rtf",
        APP_RTF: b"application/rtf",
        _XKB_RULES_NAMES,
        _XROOTPMAP_ID,
        _NET_WM_CM_S0,
        X_CLIP: b"_X_AGENT_CLIP",
        EDID,
    }
}

/// X 오류를 PAL 오류로. 닫힌 창은 `NotFound`다. 창이나 속성 값은 넣지 않는다.
pub fn err(e: impl Into<ReplyError>) -> PalError {
    match e.into() {
        ReplyError::X11Error(e) => match e.error_kind {
            ErrorKind::Window | ErrorKind::Drawable => PalError::NotFound,
            k => PalError::Os(format!("x11 {k:?}")),
        },
        ReplyError::ConnectionError(_) => PalError::Os("x11 connection".into()),
    }
}

/// X의 물리 키 번호는 evdev 번호에 8을 더한 것이다.
pub fn keycode(k: x_pal::input::Key) -> Option<u8> {
    u8::try_from(x_ipc::inputd::key_to_evdev(k)? + 8).ok()
}

pub fn key_of(code: u8) -> Option<x_pal::input::Key> {
    x_ipc::inputd::evdev_to_key(u16::from(code).checked_sub(8)?)
}

/// 표준 배치의 수식키 비트. Mod1 = Alt, Mod4 = Super.
const MOD_BITS: [(Mods, KeyButMask); 4] = [
    (Mods::SHIFT, KeyButMask::SHIFT),
    (Mods::CTRL, KeyButMask::CONTROL),
    (Mods::ALT, KeyButMask::MOD1),
    (Mods::CMD, KeyButMask::MOD4),
];

pub fn mods_of(state: KeyButMask) -> Mods {
    MOD_BITS.iter().filter(|(_, b)| state.contains(*b)).fold(Mods::NONE, |m, (x, _)| m | *x)
}

pub fn mask_of(m: Mods) -> u16 {
    MOD_BITS.iter().filter(|(x, _)| m.contains(*x)).fold(0, |a, (_, b)| a | u16::from(*b))
}

/// 우리가 낸 합성 키. 훅이 자기 이벤트를 알아보는 데 쓴다 (FR-INP-067).
type OwnKeys = Mutex<VecDeque<(u8, bool, Instant)>>;

pub struct X11 {
    pub conn: RustConnection,
    pub root: Window,
    pub atoms: Atoms,
    display: Option<String>,
    own: OwnKeys,
    held: Mutex<Vec<u8>>,
}

impl std::fmt::Debug for X11 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("X11").finish_non_exhaustive()
    }
}

impl X11 {
    pub fn display_name(&self) -> String {
        self.display.clone().or_else(|| std::env::var("DISPLAY").ok()).unwrap_or_default()
    }

    /// `display`가 없으면 `DISPLAY`의 서버.
    pub fn connect(display: Option<&str>) -> PalResult<Arc<Self>> {
        let no = |_| PalError::unsupported("pal.linux.no_display");
        let (conn, screen) = x11rb::connect(display).map_err(no)?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn).map_err(err)?.reply().map_err(err)?;
        // 확장을 미리 확인해 둔다. 없으면 그 기능의 호출만 실패한다.
        for n in [xinput::X11_EXTENSION_NAME, xtest::X11_EXTENSION_NAME, screensaver::X11_EXTENSION_NAME] {
            let _ = conn.prefetch_extension_information(n);
        }
        let _ = conn.xinput_xi_query_version(2, 2).map_err(err)?.reply();
        Ok(Arc::new(Self {
            conn,
            root,
            atoms,
            display: display.map(String::from),
            own: Mutex::default(),
            held: Mutex::default(),
        }))
    }

    /// 같은 서버로 새 연결을 연다. 이벤트를 기다리는 스레드가 하나씩 갖는다.
    pub fn another(&self) -> PalResult<Arc<Self>> {
        Self::connect(self.display.as_deref())
    }

    pub fn flush(&self) -> PalResult<()> {
        self.conn.flush().map_err(err)
    }

    /// 32비트 속성 (창 목록, 원자, 수).
    pub fn prop32(&self, w: Window, name: Atom) -> PalResult<Vec<u32>> {
        let r = self.conn.get_property(false, w, name, AtomEnum::ANY, 0, 1 << 16).map_err(err)?.reply().map_err(err)?;
        Ok(r.value32().map(|v| v.collect()).unwrap_or_default())
    }

    pub fn prop_bytes(&self, w: Window, name: Atom) -> PalResult<Vec<u8>> {
        let r = self.conn.get_property(false, w, name, AtomEnum::ANY, 0, 1 << 16).map_err(err)?.reply().map_err(err)?;
        Ok(r.value)
    }

    /// 창 관리자에게 보내는 요청 (EWMH).
    pub fn ask_wm(&self, w: Window, kind: Atom, data: [u32; 5]) -> PalResult<()> {
        let e = ClientMessageEvent::new(32, w, kind, data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        self.conn.send_event(false, self.root, mask, e).map_err(err)?.check().map_err(err)
    }

    pub fn pointer(&self) -> PalResult<QueryPointerReply> {
        self.conn.query_pointer(self.root).map_err(err)?.reply().map_err(err)
    }

    fn fake(&self, kind: u8, detail: u8) -> PalResult<()> {
        self.conn.xtest_fake_input(kind, detail, 0, self.root, 0, 0, 0).map_err(err)?.check().map_err(err)
    }

    pub fn fake_key(&self, code: u8, down: bool) -> PalResult<()> {
        {
            let mut own = self.own.lock();
            own.retain(|(_, _, t)| t.elapsed() < Duration::from_secs(1));
            own.push_back((code, down, Instant::now()));
        }
        self.fake(if down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT }, code)
    }

    /// 이 합성 키가 우리가 낸 것인가. 맞으면 목록에서 뺀다.
    pub fn take_own(&self, code: u8, down: bool) -> bool {
        let mut own = self.own.lock();
        let at = own.iter().position(|(c, d, t)| (*c, *d) == (code, down) && t.elapsed() < Duration::from_secs(1));
        at.is_some_and(|i| own.remove(i).is_some())
    }

    pub fn fake_button(&self, button: u8) -> PalResult<()> {
        self.fake(BUTTON_PRESS_EVENT, button)?;
        self.fake(BUTTON_RELEASE_EVENT, button)
    }

    /// 조합을 누르거나 뗀다. 눌린 키는 [`Self::release_all`]이 뗄 수 있게 적어 둔다.
    pub fn fake_chord(&self, c: Chord, down: bool) -> PalResult<()> {
        use x_pal::input::Key;
        let mods = [
            (Mods::CTRL, Key::LeftCtrl),
            (Mods::ALT, Key::LeftAlt),
            (Mods::SHIFT, Key::LeftShift),
            (Mods::CMD, Key::LeftCmd),
        ];
        let mut keys: Vec<u8> =
            mods.iter().filter(|(m, _)| c.mods.contains(*m)).filter_map(|(_, k)| keycode(*k)).collect();
        keys.push(keycode(c.key).ok_or_else(|| PalError::unsupported("pal.linux.no_key"))?);
        if !down {
            keys.reverse();
        }
        for k in keys {
            self.fake_key(k, down)?;
            let mut held = self.held.lock();
            held.retain(|h| *h != k);
            if down {
                held.push(k);
            }
        }
        Ok(())
    }

    pub fn release_all(&self) {
        let held = std::mem::take(&mut *self.held.lock());
        for k in held.into_iter().rev() {
            let _ = self.fake_key(k, false);
        }
    }

    /// 눌려 있는 수식키를 뗀 뒤 `f`를 한다. 다시 누르지 않는다: 그사이 사용자가 손을 뗐으면
    /// 눌린 채로 남기 때문이다. 떼지 않고 계속 쓰려면 사용자가 한 번 더 누르면 된다.
    pub fn without_mods(&self, f: impl FnOnce(&Self) -> PalResult<()>) -> PalResult<()> {
        let map = self.conn.query_keymap().map_err(err)?.reply().map_err(err)?.keys;
        for code in 8..=255u8 {
            let down = map[code as usize / 8] >> (code % 8) & 1 == 1;
            let modifier = key_of(code).is_some_and(|k| k.is_modifier() && k != x_pal::input::Key::CapsLock);
            if down && modifier {
                self.fake_key(code, false)?;
            }
        }
        f(self)
    }

    /// 지금의 배열과 변형 (`us`, `dvorak`). 여러 개면 지금 쓰는 묶음의 것이다.
    pub fn xkb_layout(&self) -> Option<(String, String)> {
        use x11rb::protocol::xkb::{ConnectionExt as _, ID};
        // 규칙\0모델\0배열\0변형\0옵션\0
        let raw = self.prop_bytes(self.root, self.atoms._XKB_RULES_NAMES).ok()?;
        let f: Vec<String> = raw.split(|b| *b == 0).map(|s| String::from_utf8_lossy(s).into_owned()).collect();
        let _ = self.conn.xkb_use_extension(1, 0).ok()?.reply().ok()?;
        let group = self.conn.xkb_get_state(ID::USE_CORE_KBD.into()).ok()?.reply().map_or(0, |s| u8::from(s.group));
        let nth = |i: usize| f.get(i).and_then(|s| s.split(',').nth(usize::from(group))).unwrap_or("");
        Some((nth(2).to_string(), nth(3).to_string())).filter(|l| !l.0.is_empty())
    }

    /// 글자를 자판과 무관하게 넣는다. 쓰지 않는 키 번호에 글자를 잠깐 얹고 그 키를 누른다.
    pub fn type_text(&self, text: &str) -> PalResult<()> {
        /// 앱이 바뀐 자판 표를 다시 읽을 시간. 너무 빨리 되돌리면 엉뚱한 글자가 들어간다.
        const SETTLE: Duration = Duration::from_millis(100);
        let setup = self.conn.setup();
        let (min, count) = (setup.min_keycode, setup.max_keycode - setup.min_keycode + 1);
        let map = self.conn.get_keyboard_mapping(min, count).map_err(err)?.reply().map_err(err)?;
        let per = usize::from(map.keysyms_per_keycode).max(1);
        let spare: Vec<u8> = (min..=setup.max_keycode)
            .zip(map.keysyms.chunks(per))
            .filter(|(code, k)| k.iter().all(|s| *s == 0) && key_of(*code).is_none())
            .map(|(code, _)| code)
            .take(16)
            .collect();
        if spare.is_empty() {
            return Err(PalError::Os("no spare keycode".into()));
        }
        let put = |code: u8, sym: u32| {
            let c = self.conn.change_keyboard_mapping(1, code, 2, &[sym, sym]).map_err(err)?;
            c.check().map_err(err)
        };
        let mut rest = text.chars().peekable();
        let mut r = Ok(());
        while r.is_ok() && rest.peek().is_some() {
            let (mut syms, mut codes) = (Vec::new(), Vec::new());
            while let Some(c) = rest.peek() {
                let s = crate::actions::keysym(*c);
                let i = syms.iter().position(|x| *x == s).unwrap_or(syms.len());
                if i == spare.len() {
                    break;
                }
                if i == syms.len() {
                    syms.push(s);
                }
                codes.push(spare[i]);
                rest.next();
            }
            r = syms.iter().zip(&spare).try_for_each(|(s, code)| put(*code, *s));
            std::thread::sleep(SETTLE);
            for code in codes {
                r = r.and_then(|()| self.fake_key(code, true)).and_then(|()| self.fake_key(code, false));
            }
            std::thread::sleep(SETTLE);
        }
        // 실패해도 얹은 글자는 거둔다.
        for code in spare {
            let _ = put(code, 0);
        }
        r
    }

    /// 루트 창에서 XInput2 이벤트를 고른다.
    pub fn select_xi(&self, mask: xinput::XIEventMask) -> PalResult<()> {
        // 1은 모든 마스터 장치다. 원시 이벤트는 다른 앱이 잡고 있어도 온다.
        let m = xinput::EventMask { deviceid: 1, mask: vec![mask] };
        self.conn.xinput_xi_select_events(self.root, &[m]).map_err(err)?.check().map_err(err)
    }
}

/// 화면 보호기(화면 끄기 포함)가 켜지고 꺼지는 것을 알린다.
pub fn watch_screensaver(x: &X11, f: impl Fn(bool) + Send + 'static) {
    let Ok(x) = x.another() else { return };
    let ok = x.conn.screensaver_select_input(x.root, screensaver::Event::NOTIFY_MASK).is_ok_and(|c| c.check().is_ok());
    if !ok {
        return;
    }
    let _ = std::thread::Builder::new().name("x-screensaver".into()).spawn(move || {
        while let Ok(e) = x.conn.wait_for_event() {
            if let Event::ScreensaverNotify(n) = e {
                f(n.state == screensaver::State::ON);
            }
        }
    });
}

/// 다음 키·버튼·이동을 한 번만 알린다.
pub fn on_next_activity(x: &X11, f: Box<dyn FnOnce() + Send>) -> PalResult<()> {
    let x = x.another()?;
    use xinput::XIEventMask as M;
    x.select_xi(M::RAW_KEY_PRESS | M::RAW_BUTTON_PRESS | M::RAW_MOTION)?;
    std::thread::Builder::new()
        .name("x-activity".into())
        .spawn(move || {
            if x.conn.wait_for_event().is_ok() {
                f();
            }
        })
        .map_err(crate::util::io_err)?;
    Ok(())
}
