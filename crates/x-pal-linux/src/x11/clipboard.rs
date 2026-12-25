//! 클립보드 (X11 선택). 내용을 쓴 앱이 살아서 요청에 답해야 하므로 전용 스레드가 소유한다.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use x_pal::*;
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::*;
use x11rb::wrapper::ConnectionExt as _;

use super::{X11, err};
use crate::desktop::AppIndex;
use crate::files::{file_uri, uri_path};

/// 내용을 가진 앱이 답할 시간.
const ANSWER: Duration = Duration::from_secs(2);
/// 이보다 큰 항목은 읽지 않는다.
const MAX: usize = 64 << 20;

/// 형식별 내용.
type Offer = Vec<(Atom, Vec<u8>)>;

pub struct X11Clipboard {
    x: Arc<X11>,
    /// 소유 스레드의 연결과 창.
    owner: Arc<X11>,
    window: Window,
    offer: Arc<Mutex<Offer>>,
    count: Arc<AtomicU64>,
    /// 마지막으로 바뀌었을 때 앞에 있던 앱.
    source: Arc<Mutex<Option<String>>>,
    /// 한 번에 하나만 읽는다. 연결 하나와 창 하나를 쓴다.
    reader: Mutex<(Arc<X11>, Window)>,
}

fn hidden_window(x: &X11) -> PalResult<Window> {
    let w = x.conn.generate_id().map_err(|_| PalError::Os("x11 id".into()))?;
    let aux = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    x.conn
        .create_window(0, w, x.root, -10, -10, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &aux)
        .map_err(err)?
        .check()
        .map_err(err)?;
    Ok(w)
}

impl X11Clipboard {
    pub fn new(x: Arc<X11>, apps: Arc<AppIndex>) -> PalResult<Self> {
        let owner = x.another()?;
        let window = hidden_window(&owner)?;
        owner.conn.xfixes_query_version(5, 0).map_err(err)?.reply().map_err(err)?;
        owner
            .conn
            .xfixes_select_selection_input(window, owner.atoms.CLIPBOARD, SelectionEventMask::SET_SELECTION_OWNER)
            .map_err(err)?
            .check()
            .map_err(err)?;
        let r = x.another()?;
        let rw = hidden_window(&r)?;
        let me = Self {
            x,
            owner,
            window,
            offer: Arc::default(),
            count: Arc::new(AtomicU64::new(1)),
            source: Arc::default(),
            reader: Mutex::new((r, rw)),
        };
        me.serve(apps)?;
        Ok(me)
    }

    fn serve(&self, apps: Arc<AppIndex>) -> PalResult<()> {
        let (x, w, offer, count, source) =
            (self.owner.clone(), self.window, self.offer.clone(), self.count.clone(), self.source.clone());
        let windows = super::windows::X11Windows::new(self.x.clone(), apps);
        std::thread::Builder::new()
            .name("x-clipboard".into())
            .spawn(move || {
                // INCR로 나눠 보내는 중인 것: (받는 창, 속성, 형식, 내용, 보낸 만큼)
                let mut sending: Vec<(Window, Atom, Atom, Vec<u8>, usize)> = Vec::new();
                while let Ok(e) = x.conn.wait_for_event() {
                    match e {
                        Event::XfixesSelectionNotify(n) => {
                            if n.owner != w {
                                *source.lock() = windows.frontmost_app().ok().flatten();
                            }
                            count.fetch_add(1, Ordering::AcqRel);
                        }
                        Event::SelectionClear(_) => {
                            // 그사이 X가 다시 썼을 수 있다. 정말 잃었을 때만 비운다.
                            let mut offer = offer.lock();
                            let owner = x.conn.get_selection_owner(x.atoms.CLIPBOARD).ok().and_then(|c| c.reply().ok());
                            if owner.is_none_or(|o| o.owner != w) {
                                offer.clear();
                            }
                        }
                        Event::SelectionRequest(r) => answer(&x, &r, &offer.lock(), &mut sending),
                        Event::PropertyNotify(p) if p.state == Property::DELETE => {
                            let Some(i) = sending.iter().position(|s| (s.0, s.1) == (p.window, p.atom)) else {
                                continue;
                            };
                            let (to, prop, kind, data, at) = &mut sending[i];
                            let end = (*at + chunk(&x)).min(data.len());
                            // 빈 조각이 끝을 알린다.
                            let part = &data[*at..end];
                            let sent = x.conn.change_property8(PropMode::REPLACE, *to, *prop, *kind, part);
                            let _ = sent.map(|c| c.ignore_error());
                            let _ = x.flush();
                            let done = part.is_empty();
                            *at = end;
                            if done {
                                sending.remove(i);
                            }
                        }
                        _ => {}
                    }
                }
            })
            .map_err(crate::util::io_err)?;
        Ok(())
    }

    /// 형식 하나를 읽는다. 없으면 `None`.
    fn fetch(x: &X11, w: Window, target: Atom) -> PalResult<Option<Vec<u8>>> {
        Self::fetch_from(x, w, x.atoms.CLIPBOARD, target)
    }

    fn fetch_from(x: &X11, w: Window, selection: Atom, target: Atom) -> PalResult<Option<Vec<u8>>> {
        let prop = x.atoms.X_CLIP;
        while x.conn.poll_for_event().map_err(err)?.is_some() {}
        x.conn.convert_selection(w, selection, target, prop, x11rb::CURRENT_TIME).map_err(err)?;
        x.flush()?;
        let end = Instant::now() + ANSWER;
        let n = wait(x, end, |e| match e {
            Event::SelectionNotify(n) if n.requestor == w && n.target == target => Some(n),
            _ => None,
        })?;
        if n.property == x11rb::NONE {
            return Ok(None);
        }
        let take = || -> PalResult<GetPropertyReply> {
            x.conn.get_property(true, w, prop, AtomEnum::ANY, 0, u32::MAX / 4).map_err(err)?.reply().map_err(err)
        };
        let first = take()?;
        if first.type_ != x.atoms.INCR {
            return Ok(Some(first.value).filter(|v| v.len() <= MAX));
        }
        // 큰 내용은 조각으로 온다. 속성을 지우면 다음 조각이 온다.
        let mut all = Vec::new();
        loop {
            let end = Instant::now() + ANSWER;
            wait(x, end, |e| match e {
                Event::PropertyNotify(p) if p.atom == prop && p.state == Property::NEW_VALUE => Some(()),
                _ => None,
            })?;
            let part = take()?.value;
            if part.is_empty() {
                return Ok(Some(all));
            }
            all.extend(part);
            if all.len() > MAX {
                return Ok(None);
            }
        }
    }

    fn owner_of(x: &X11, selection: Atom) -> PalResult<Window> {
        Ok(x.conn.get_selection_owner(selection).map_err(err)?.reply().map_err(err)?.owner)
    }

    fn targets(x: &X11, w: Window) -> PalResult<Vec<Atom>> {
        if Self::owner_of(x, x.atoms.CLIPBOARD)? == x11rb::NONE {
            return Ok(Vec::new());
        }
        let raw = Self::fetch(x, w, x.atoms.TARGETS)?.unwrap_or_default();
        Ok(raw.as_chunks::<4>().0.iter().map(|b| u32::from_ne_bytes(*b)).collect())
    }

    /// `active` 창과 같은 앱(같은 X 연결)이 내놓은 PRIMARY 글. 다른 앱의 것이면 `None`.
    pub fn primary_of(&self, active: Window) -> PalResult<Option<String>> {
        let g = self.reader.lock();
        let (x, w) = (&g.0, g.1);
        let owner = Self::owner_of(x, AtomEnum::PRIMARY.into())?;
        let mask = !x.conn.setup().resource_id_mask;
        if active == x11rb::NONE || owner == x11rb::NONE || owner & mask != active & mask {
            return Ok(None);
        }
        let raw = Self::fetch_from(x, w, AtomEnum::PRIMARY.into(), x.atoms.UTF8_STRING)?;
        Ok(raw.map(|b| String::from_utf8_lossy(&b).into_owned()))
    }

    /// 내용을 내놓고, 바뀐 횟수에 반영될 때까지 기다린다. 비었으면 클립보드를 비운다.
    fn offer(&self, fresh: Offer) -> PalResult<()> {
        let x = &self.owner;
        let before = self.count.load(Ordering::Acquire);
        let to = if fresh.is_empty() { x11rb::NONE } else { self.window };
        let clip = x.atoms.CLIPBOARD;
        let had = Self::owner_of(x, clip)? != x11rb::NONE;
        *self.offer.lock() = fresh;
        x.conn.set_selection_owner(to, clip, x11rb::CURRENT_TIME).map_err(err)?.check().map_err(err)?;
        if to != x11rb::NONE && Self::owner_of(x, clip)? != to {
            return Err(PalError::Os("selection owner".into()));
        }
        // 부른 쪽은 바로 횟수를 읽어 자기가 쓴 것인지 가린다.
        let end = Instant::now() + Duration::from_millis(300);
        while (had || to != x11rb::NONE) && self.count.load(Ordering::Acquire) == before && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}

/// 되돌릴 때 뜻이 없는 형식: 규약이 정한 물음과 다른 형식에서 다시 만들 수 있는 것.
pub fn is_meta(name: &str) -> bool {
    matches!(
        name,
        "TARGETS" | "TIMESTAMP" | "MULTIPLE" | "SAVE_TARGETS" | "DELETE" | "INSERT_SELECTION" | "INSERT_PROPERTY"
    ) || name.starts_with("image/") && name != "image/png"
}

/// 한 번에 보낼 수 있는 크기.
fn chunk(x: &X11) -> usize {
    (x.conn.maximum_request_bytes() / 2).min(1 << 20)
}

/// 조건에 맞는 이벤트를 시간 안에서 기다린다.
fn wait<T>(x: &X11, end: Instant, mut f: impl FnMut(Event) -> Option<T>) -> PalResult<T> {
    use std::os::fd::AsRawFd;
    loop {
        while let Some(e) = x.conn.poll_for_event().map_err(err)? {
            if let Some(v) = f(e) {
                return Ok(v);
            }
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(PalError::Timeout);
        }
        let mut p = libc::pollfd { fd: x.conn.stream().as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: 살아 있는 연결의 파일 하나를 정해진 시간만 기다린다.
        unsafe { libc::poll(&mut p, 1, left.as_millis().min(1000) as i32 + 1) };
    }
}

fn answer(x: &X11, r: &SelectionRequestEvent, offer: &Offer, sending: &mut Vec<(Window, Atom, Atom, Vec<u8>, usize)>) {
    // 옛 프로그램은 속성을 비워 보낸다. 규약은 형식 이름을 속성으로 쓰는 것이다.
    let prop = if r.property == x11rb::NONE { r.target } else { r.property };
    let a = &x.atoms;
    let ok = if offer.is_empty() {
        false
    } else if r.target == a.TARGETS {
        let mut t: Vec<u32> = vec![a.TARGETS];
        t.extend(offer.iter().map(|o| o.0));
        x.conn.change_property32(PropMode::REPLACE, r.requestor, prop, AtomEnum::ATOM, &t).is_ok()
    } else if let Some((kind, data)) = offer.iter().find(|o| o.0 == r.target) {
        if data.len() > chunk(x) {
            let on = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
            let _ = x.conn.change_window_attributes(r.requestor, &on).map(|c| c.ignore_error());
            sending.retain(|s| (s.0, s.1) != (r.requestor, prop));
            sending.push((r.requestor, prop, *kind, data.clone(), 0));
            x.conn.change_property32(PropMode::REPLACE, r.requestor, prop, a.INCR, &[data.len() as u32]).is_ok()
        } else {
            x.conn.change_property8(PropMode::REPLACE, r.requestor, prop, *kind, data).is_ok()
        }
    } else {
        false
    };
    let e = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: r.time,
        requestor: r.requestor,
        selection: r.selection,
        target: r.target,
        property: if ok { prop } else { x11rb::NONE },
    };
    let _ = x.conn.send_event(false, r.requestor, EventMask::NO_EVENT, e).map(|c| c.ignore_error());
    let _ = x.flush();
}

/// `text/uri-list`의 파일들. 주석과 다른 주소는 뺀다.
pub fn parse_uris(raw: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(raw).lines().filter(|l| !l.starts_with('#')).filter_map(uri_path).collect()
}

/// 형식에 매인 값들: `(원자 이름, 내용)`. X11과 Wayland가 같이 쓴다.
pub fn encode(c: &ClipContent) -> Vec<(&'static str, Vec<u8>)> {
    let mut v: Vec<(&'static str, Vec<u8>)> = Vec::new();
    let text = c.text.clone().or_else(|| c.color.clone()).or_else(|| (!c.files.is_empty()).then(|| c.files.join("\n")));
    if !c.files.is_empty() {
        let uris: Vec<String> = c.files.iter().map(|f| file_uri(f)).collect();
        v.push(("text/uri-list", (uris.join("\r\n") + "\r\n").into_bytes()));
        v.push(("x-special/gnome-copied-files", format!("copy\n{}", uris.join("\n")).into_bytes()));
    }
    if let Some(p) = &c.image_png {
        v.push(("image/png", p.clone()));
    }
    if let Some(t) = text {
        for k in ["UTF8_STRING", "text/plain;charset=utf-8", "text/plain"] {
            v.push((k, t.clone().into_bytes()));
        }
    }
    if let Some(h) = &c.html {
        v.push(("text/html", h.clone().into_bytes()));
    }
    if let Some(r) = &c.rtf {
        v.push(("text/rtf", r.clone()));
        v.push(("application/rtf", r.clone()));
    }
    if c.transient {
        v.push(("dev.x.agent.transient", b"1".to_vec()));
    }
    if c.concealed {
        v.push(("x-kde-passwordManagerHint", b"secret".to_vec()));
    }
    v.push(("dev.x.agent.self", b"1".to_vec()));
    v
}

impl Clipboard for X11Clipboard {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn change_count(&self) -> PalResult<u64> {
        Ok(self.count.load(Ordering::Acquire))
    }

    fn read(&self) -> PalResult<ClipContent> {
        let g = self.reader.lock();
        let (x, w) = (&g.0, g.1);
        let a = &x.atoms;
        let mut out = ClipContent::default();
        let targets = Self::targets(x, w)?;
        if targets.is_empty() {
            return Ok(out);
        }
        let has = |t: Atom| targets.contains(&t);
        out.from_self = has(a.FROM_X);
        out.transient = has(a.SELF_TRANSIENT);
        out.source_app = self.source.lock().clone().filter(|_| !out.from_self);
        // 숨김 항목은 내용을 읽지도 않는다 (FR-LAU-074).
        if has(a.PASSWORD_HINT) && Self::fetch(x, w, a.PASSWORD_HINT)?.is_some_and(|v| v.starts_with(b"secret")) {
            out.concealed = true;
            return Ok(out);
        }
        if has(a.URI_LIST) {
            out.files = Self::fetch(x, w, a.URI_LIST)?.map(|b| parse_uris(&b)).unwrap_or_default();
        }
        if has(a.IMAGE_PNG) {
            out.image_png = Self::fetch(x, w, a.IMAGE_PNG)?;
        }
        if has(a.TEXT_HTML) {
            out.html = Self::fetch(x, w, a.TEXT_HTML)?.map(|b| decode_html(&b));
        }
        if let Some(t) = [a.TEXT_RTF, a.APP_RTF].into_iter().find(|t| has(*t)) {
            out.rtf = Self::fetch(x, w, t)?;
        }
        if let Some(t) = [a.UTF8_STRING, a.TEXT_PLAIN_UTF8, a.TEXT_PLAIN].into_iter().find(|t| has(*t)) {
            out.text = Self::fetch(x, w, t)?.map(|b| String::from_utf8_lossy(&b).into_owned());
        } else if has(AtomEnum::STRING.into()) {
            // STRING은 Latin-1이다.
            out.text = Self::fetch(x, w, AtomEnum::STRING.into())?.map(|b| b.iter().map(|c| *c as char).collect());
        }
        Ok(out)
    }

    fn write(&self, content: &ClipContent) -> PalResult<()> {
        let x = &self.owner;
        let mut fresh = Vec::new();
        for (name, data) in encode(content) {
            fresh.push((x.conn.intern_atom(false, name.as_bytes()).map_err(err)?.reply().map_err(err)?.atom, data));
        }
        self.offer(fresh)
    }

    fn formats(&self) -> PalResult<ClipFormats> {
        let g = self.reader.lock();
        let (x, w) = (&g.0, g.1);
        let a = &x.atoms;
        let t = Self::targets(x, w)?;
        let from_self = t.contains(&a.FROM_X);
        let hint = || Self::fetch(x, w, a.PASSWORD_HINT).ok().flatten().is_some_and(|v| v.starts_with(b"secret"));
        Ok(ClipFormats {
            concealed: t.contains(&a.PASSWORD_HINT) && hint(),
            transient: t.contains(&a.SELF_TRANSIENT),
            from_self,
            source_app: self.source.lock().clone().filter(|_| !from_self),
        })
    }

    fn take_snapshot(&self) -> PalResult<ClipSnapshot> {
        let g = self.reader.lock();
        let (x, w) = (&g.0, g.1);
        let (mut item, mut total) = (Vec::new(), 0);
        for t in Self::targets(x, w)? {
            let name = x.conn.get_atom_name(t).map_err(err)?.reply().map_err(err)?.name;
            let name = String::from_utf8_lossy(&name).into_owned();
            if is_meta(&name) {
                continue;
            }
            if let Some(b) = Self::fetch(x, w, t)? {
                total += b.len();
                if total > MAX {
                    // 일부만 되돌리면 사용자의 내용을 잃는다.
                    return Err(PalError::Os("clipboard too large".into()));
                }
                item.push((name, b));
            }
        }
        Ok(ClipSnapshot(if item.is_empty() { Vec::new() } else { vec![item] }))
    }

    fn restore(&self, snapshot: &ClipSnapshot) -> PalResult<()> {
        let mut fresh = Vec::new();
        for (name, data) in snapshot.0.iter().flatten() {
            let a = self.owner.conn.intern_atom(false, name.as_bytes()).map_err(err)?.reply().map_err(err)?.atom;
            fresh.push((a, data.clone()));
        }
        self.offer(fresh)
    }
}

/// HTML은 UTF-8이 보통이지만 UTF-16으로 내놓는 앱(Firefox)도 있다.
pub fn decode_html(b: &[u8]) -> String {
    match b {
        [0xff, 0xfe, rest @ ..] => {
            let u: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            String::from_utf16_lossy(&u)
        }
        _ => String::from_utf8_lossy(b).trim_end_matches('\0').to_string(),
    }
}
