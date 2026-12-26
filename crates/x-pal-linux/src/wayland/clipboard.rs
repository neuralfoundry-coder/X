//! 클립보드 (`wlr-data-control`: sway, KDE, Hyprland, niri 등). GNOME에는 이 규약이 없다.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use wayland_client::backend::ObjectId;
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1 as device, zwlr_data_control_manager_v1 as manager,
    zwlr_data_control_offer_v1 as offer, zwlr_data_control_source_v1 as source,
};
use x_pal::*;

use crate::x11::clipboard::{decode_html, encode, is_meta, parse_uris};

const ANSWER: Duration = Duration::from_secs(2);
const MAX: usize = 64 << 20;

type Offer = (offer::ZwlrDataControlOfferV1, Vec<String>);

#[derive(Default)]
struct Shared {
    current: Mutex<Option<Offer>>,
    count: AtomicU64,
}

struct State {
    shared: Arc<Shared>,
    /// 형식을 받는 중인 것.
    fresh: HashMap<ObjectId, Offer>,
}

pub struct WaylandClipboard {
    shared: Arc<Shared>,
    conn: Connection,
    qh: QueueHandle<State>,
    manager: manager::ZwlrDataControlManagerV1,
    device: device::ZwlrDataControlDeviceV1,
}

impl WaylandClipboard {
    pub fn start() -> PalResult<Self> {
        let (conn, globals, mut queue) = super::connect::<State>()?;
        let qh = queue.handle();
        let no = || PalError::unsupported("pal.linux.no_clipboard");
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|_| no())?;
        let manager: manager::ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=2, ()).map_err(|_| no())?;
        let device = manager.get_data_device(&seat, &qh, ());
        let shared = Arc::new(Shared { current: Mutex::new(None), count: AtomicU64::new(1) });
        let mut state = State { shared: shared.clone(), fresh: HashMap::new() };
        queue.roundtrip(&mut state).map_err(|_| no())?;
        std::thread::Builder::new()
            .name("x-clipboard".into())
            .spawn(move || while queue.blocking_dispatch(&mut state).is_ok() {})
            .map_err(crate::util::io_err)?;
        Ok(Self { shared, conn, qh, manager, device })
    }

    fn fetch(&self, o: &offer::ZwlrDataControlOfferV1, mime: &str) -> PalResult<Vec<u8>> {
        let (mut r, w) = std::io::pipe().map_err(crate::util::io_err)?;
        o.receive(mime.to_string(), w.as_fd());
        self.conn.flush().map_err(|_| PalError::Os("wayland".into()))?;
        // 쓰는 쪽을 닫아야 끝을 알 수 있다.
        drop(w);
        let (end, mut all, mut buf) = (Instant::now() + ANSWER, Vec::new(), vec![0u8; 64 << 10]);
        loop {
            let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
            let mut p = libc::pollfd { fd: r.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: 열린 파이프 하나를 정해진 시간만 기다린다.
            if left <= 0 || unsafe { libc::poll(&mut p, 1, left) } == 0 {
                return Err(PalError::Timeout);
            }
            match r.read(&mut buf).map_err(crate::util::io_err)? {
                0 => return Ok(all),
                n => all.extend(&buf[..n]),
            }
            if all.len() > MAX {
                return Err(PalError::Os("clipboard too large".into()));
            }
        }
    }
}

impl Clipboard for WaylandClipboard {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn change_count(&self) -> PalResult<u64> {
        Ok(self.shared.count.load(Ordering::Acquire))
    }

    fn read(&self) -> PalResult<ClipContent> {
        let mut out = ClipContent::default();
        let Some((o, mimes)) = self.shared.current.lock().clone() else { return Ok(out) };
        let has = |m: &str| mimes.iter().any(|x| x == m);
        out.from_self = has("dev.x.agent.self");
        out.transient = has("dev.x.agent.transient");
        if has("x-kde-passwordManagerHint") && self.fetch(&o, "x-kde-passwordManagerHint")?.starts_with(b"secret") {
            out.concealed = true;
            return Ok(out);
        }
        if has("text/uri-list") {
            out.files = parse_uris(&self.fetch(&o, "text/uri-list")?);
        }
        if has("image/png") {
            out.image_png = Some(self.fetch(&o, "image/png")?);
        }
        if has("text/html") {
            out.html = Some(decode_html(&self.fetch(&o, "text/html")?));
        }
        if let Some(m) = ["text/rtf", "application/rtf"].into_iter().find(|m| has(m)) {
            out.rtf = Some(self.fetch(&o, m)?);
        }
        if let Some(m) = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"].into_iter().find(|m| has(m)) {
            out.text = Some(String::from_utf8_lossy(&self.fetch(&o, m)?).into_owned());
        }
        Ok(out)
    }

    fn write(&self, content: &ClipContent) -> PalResult<()> {
        self.offer(encode(content).into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    fn formats(&self) -> PalResult<ClipFormats> {
        let Some((o, mimes)) = self.shared.current.lock().clone() else { return Ok(ClipFormats::default()) };
        let has = |m: &str| mimes.iter().any(|x| x == m);
        let hint = "x-kde-passwordManagerHint";
        Ok(ClipFormats {
            concealed: has(hint) && self.fetch(&o, hint)?.starts_with(b"secret"),
            transient: has("dev.x.agent.transient"),
            from_self: has("dev.x.agent.self"),
            // 컴포지터가 어느 앱이 썼는지 알려 주지 않는다.
            source_app: None,
        })
    }

    fn take_snapshot(&self) -> PalResult<ClipSnapshot> {
        let Some((o, mimes)) = self.shared.current.lock().clone() else { return Ok(ClipSnapshot::default()) };
        let (mut item, mut total) = (Vec::new(), 0);
        for m in mimes.iter().filter(|m| !is_meta(m)) {
            let b = self.fetch(&o, m)?;
            total += b.len();
            if total > MAX {
                return Err(PalError::Os("clipboard too large".into()));
            }
            item.push((m.clone(), b));
        }
        Ok(ClipSnapshot(if item.is_empty() { Vec::new() } else { vec![item] }))
    }

    fn restore(&self, snapshot: &ClipSnapshot) -> PalResult<()> {
        self.offer(snapshot.0.iter().flatten().cloned().collect())
    }
}

impl WaylandClipboard {
    /// 내용을 내놓고, 바뀐 횟수에 반영될 때까지 기다린다. 비었으면 클립보드를 비운다.
    fn offer(&self, data: HashMap<String, Vec<u8>>) -> PalResult<()> {
        let before = self.shared.count.load(Ordering::Acquire);
        if data.is_empty() {
            self.device.set_selection(None);
        } else {
            let mimes: Vec<String> = data.keys().cloned().collect();
            let s = self.manager.create_data_source(&self.qh, Arc::new(data));
            mimes.into_iter().for_each(|m| s.offer(m));
            self.device.set_selection(Some(&s));
        }
        self.conn.flush().map_err(|_| PalError::Os("wayland".into()))?;
        let end = Instant::now() + Duration::from_millis(300);
        while self.shared.count.load(Ordering::Acquire) == before && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}

impl Dispatch<device::ZwlrDataControlDeviceV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &device::ZwlrDataControlDeviceV1,
        e: device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            device::Event::DataOffer { id } => {
                s.fresh.insert(id.id(), (id, Vec::new()));
            }
            device::Event::Selection { id } => {
                let new = id.and_then(|o| s.fresh.remove(&o.id()));
                if let Some((old, _)) = std::mem::replace(&mut *s.shared.current.lock(), new) {
                    old.destroy();
                }
                s.shared.count.fetch_add(1, Ordering::AcqRel);
            }
            // 가운데 단추 붙여넣기의 선택은 쓰지 않는다.
            device::Event::PrimarySelection { id: Some(o) } => {
                if let Some((o, _)) = s.fresh.remove(&o.id()) {
                    o.destroy();
                }
            }
            _ => {}
        }
    }
    event_created_child!(State, device::ZwlrDataControlDeviceV1, [
        device::EVT_DATA_OFFER_OPCODE => (offer::ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<offer::ZwlrDataControlOfferV1, ()> for State {
    fn event(
        s: &mut Self,
        o: &offer::ZwlrDataControlOfferV1,
        e: offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let offer::Event::Offer { mime_type } = e
            && let Some((_, m)) = s.fresh.get_mut(&o.id())
        {
            m.push(mime_type);
        }
    }
}

impl Dispatch<source::ZwlrDataControlSourceV1, Arc<HashMap<String, Vec<u8>>>> for State {
    fn event(
        _: &mut Self,
        s: &source::ZwlrDataControlSourceV1,
        e: source::Event,
        data: &Arc<HashMap<String, Vec<u8>>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            source::Event::Send { mime_type, fd } => {
                // 받는 앱이 천천히 읽어도 다른 요청이 막히지 않게 따로 쓴다.
                let data = data.clone();
                std::thread::spawn(move || {
                    if let Some(d) = data.get(&mime_type) {
                        let _ = std::fs::File::from(fd).write_all(d);
                    }
                });
            }
            source::Event::Cancelled => s.destroy(),
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

super::ignore_events!(State: wl_seat::WlSeat, manager::ZwlrDataControlManagerV1);
