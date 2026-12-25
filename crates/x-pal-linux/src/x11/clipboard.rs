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
        let prop = x.atoms.X_CLIP;
        while x.conn.poll_for_event().map_err(err)?.is_some() {}
        x.conn.convert_selection(w, x.atoms.CLIPBOARD, target, prop, x11rb::CURRENT_TIME).map_err(err)?;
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
        let has_owner =
            x.conn.get_selection_owner(a.CLIPBOARD).map_err(err)?.reply().map_err(err)?.owner != x11rb::NONE;
        let mut out = ClipContent::default();
        if !has_owner {
            return Ok(out);
        }
        let targets: Vec<Atom> = Self::fetch(x, w, a.TARGETS)?
            .unwrap_or_default()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_ne_bytes(*b))
            .collect();
        let has = |t: Atom| targets.contains(&t);
        out.from_self = has(a.FROM_X);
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
        let mut offer = self.offer.lock();
        *offer = fresh;
        x.conn
            .set_selection_owner(self.window, x.atoms.CLIPBOARD, x11rb::CURRENT_TIME)
            .map_err(err)?
            .check()
            .map_err(err)?;
        let now = x.conn.get_selection_owner(x.atoms.CLIPBOARD).map_err(err)?.reply().map_err(err)?.owner;
        if now == self.window { Ok(()) } else { Err(PalError::Os("selection owner".into())) }
    }
}
