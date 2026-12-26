//! 상태 항목: StatusNotifierItem과 dbusmenu. 그림은 UI 스레드가 만들어 준다.
//!
//! 항목마다 버스 연결을 하나씩 쓴다. 호스트가 항목을 (서비스, 고정 경로)로 구분하는 경우가 많기 때문이다.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};

use futures::channel::mpsc::UnboundedSender;
use zbus::blocking::{Connection, connection::Builder, fdo::DBusProxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Structure, Value};
use zbus::{interface, object_server::SignalEmitter};

use crate::core::Msg;

const ITEM: &str = "/StatusNotifierItem";
const MENU: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";

/// 사용자가 상태 항목에 한 일.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Activate {
        id: String,
        x: i32,
        y: i32,
    },
    Menu {
        id: String,
        index: usize,
    },
    /// 트레이 호스트가 있는지 (FR-MNB-006).
    Host(bool),
}

/// 폭, 높이, 네트워크 순서 ARGB.
pub type Pixmap = (i32, i32, Vec<u8>);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuEntry {
    pub label: String,
    pub checked: bool,
    pub separator: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub tooltip: String,
    pub pixmap: Pixmap,
    pub attention: bool,
    pub menu: Vec<MenuEntry>,
}

type Shared = Arc<Mutex<Item>>;

struct Sni {
    item: Shared,
    out: UnboundedSender<Msg>,
}

impl Sni {
    fn get<T>(&self, f: impl FnOnce(&Item) -> T) -> T {
        f(&self.item.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn send(&self, f: impl FnOnce(String) -> Event) {
        let _ = self.out.unbounded_send(Msg::Tray(f(self.get(|i| i.id.clone()))));
    }
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl Sni {
    fn activate(&self, x: i32, y: i32) {
        self.send(|id| Event::Activate { id, x, y });
    }
    fn secondary_activate(&self, x: i32, y: i32) {
        self.send(|id| Event::Activate { id, x, y });
    }
    /// 메뉴는 호스트가 `Menu` 속성으로 그린다.
    fn context_menu(&self, _x: i32, _y: i32) {}
    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> String {
        self.get(|i| format!("x-{}", i.id))
    }
    #[zbus(property)]
    fn title(&self) -> String {
        self.get(|i| i.title.clone())
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        if self.get(|i| i.attention) { "NeedsAttention" } else { "Active" }
    }
    #[zbus(property)]
    fn window_id(&self) -> u32 {
        0
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        self.get(|i| vec![i.pixmap.clone()])
    }
    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Vec<Pixmap> {
        self.icon_pixmap()
    }
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        self.get(|i| (String::new(), Vec::new(), i.tooltip.clone(), String::new()))
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(MENU).unwrap_or_default()
    }

    #[zbus(signal)]
    async fn new_icon(e: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_title(e: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_tool_tip(e: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_status(e: &SignalEmitter<'_>, status: &str) -> zbus::Result<()>;
}

type Props = HashMap<String, OwnedValue>;
type Layout = (i32, Props, Vec<OwnedValue>);

struct Menu(Sni);

fn owned<'a>(v: impl Into<Value<'a>>) -> Option<OwnedValue> {
    v.into().try_to_owned().ok()
}

impl Menu {
    fn props(&self, id: i32) -> Option<Props> {
        let entry = self.0.get(|i| i.menu.get(usize::try_from(id - 1).ok()?).cloned())?;
        let mut p: Vec<(&str, Option<OwnedValue>)> = Vec::new();
        if entry.separator {
            p.push(("type", owned("separator")));
        } else {
            // 밑줄은 단축 글자 표시라 두 번 쓴다.
            p.push(("label", owned(entry.label.replace('_', "__"))));
            if entry.checked {
                p.push(("toggle-type", owned("radio")));
                p.push(("toggle-state", owned(1i32)));
            }
        }
        Some(p.into_iter().filter_map(|(k, v)| Some((k.to_string(), v?))).collect())
    }

    fn all(&self) -> Vec<(i32, Props)> {
        let n = self.0.get(|i| i.menu.len() as i32);
        (1..=n).filter_map(|i| Some((i, self.props(i)?))).collect()
    }
}

#[interface(name = "com.canonical.dbusmenu")]
impl Menu {
    fn get_layout(&self, parent: i32, _depth: i32, _names: Vec<String>) -> (u32, Layout) {
        if parent != 0 {
            return (1, (parent, self.props(parent).unwrap_or_default(), Vec::new()));
        }
        let kids = self.all().into_iter().filter_map(|(id, p)| {
            let s: Structure<'_> = (id, p, Vec::<OwnedValue>::new()).into();
            Value::from(s).try_to_owned().ok()
        });
        let root = owned("submenu").map(|v| ("children-display".to_string(), v)).into_iter().collect();
        (1, (0, root, kids.collect()))
    }
    fn get_group_properties(&self, ids: Vec<i32>, _names: Vec<String>) -> Vec<(i32, Props)> {
        self.all().into_iter().filter(|(i, _)| ids.is_empty() || ids.contains(i)).collect()
    }
    fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<OwnedValue> {
        self.props(id).and_then(|mut p| p.remove(name)).ok_or_else(|| zbus::fdo::Error::InvalidArgs(name.to_string()))
    }
    fn event(&self, id: i32, kind: &str, _data: Value<'_>, _time: u32) {
        if let (true, Ok(index)) = (kind == "clicked", usize::try_from(id - 1)) {
            self.0.send(|id| Event::Menu { id, index });
        }
    }
    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, kind, _, _) in events {
            if let (true, Ok(index)) = (kind == "clicked", usize::try_from(id - 1)) {
                self.0.send(|id| Event::Menu { id, index });
            }
        }
        Vec::new()
    }
    fn about_to_show(&self, _id: i32) -> bool {
        true
    }
    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (ids, Vec::new())
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }
    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(signal)]
    async fn layout_updated(e: &SignalEmitter<'_>, revision: u32, parent: i32) -> zbus::Result<()>;
}

struct Live {
    conn: Connection,
    item: Shared,
    name: String,
}

impl Live {
    fn new(item: Item, out: &UnboundedSender<Msg>, n: u32) -> zbus::Result<Self> {
        let name = format!("org.kde.StatusNotifierItem-{}-{n}", std::process::id());
        let item = Arc::new(Mutex::new(item));
        let sni = |i: &Shared| Sni { item: i.clone(), out: out.clone() };
        let conn = Builder::session()?
            .name(name.as_str())?
            .serve_at(ITEM, sni(&item))?
            .serve_at(MENU, Menu(sni(&item)))?
            .build()?;
        Ok(Self { conn, item, name })
    }

    fn get<T>(&self, f: impl FnOnce(&Item) -> T) -> T {
        f(&self.item.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn register(&self) -> bool {
        let m = "RegisterStatusNotifierItem";
        self.conn.call_method(Some(WATCHER), "/StatusNotifierWatcher", Some(WATCHER), m, &(&self.name,)).is_ok()
    }

    fn update(&self, new: Item) {
        let old = {
            let mut i = self.item.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *i, new.clone())
        };
        let Ok(item) = self.conn.object_server().interface::<_, Sni>(ITEM) else { return };
        let e = item.signal_emitter();
        zbus::block_on(async {
            if old.pixmap != new.pixmap {
                let _ = Sni::new_icon(e).await;
            }
            if old.title != new.title {
                let _ = Sni::new_title(e).await;
            }
            if old.tooltip != new.tooltip {
                let _ = Sni::new_tool_tip(e).await;
            }
            if old.attention != new.attention {
                let _ = Sni::new_status(e, if new.attention { "NeedsAttention" } else { "Active" }).await;
            }
            if old.menu != new.menu
                && let Ok(m) = SignalEmitter::new(self.conn.inner(), MENU)
            {
                let _ = Menu::layout_updated(&m, 1, 0).await;
            }
        });
    }
}

enum Cmd {
    Items(Vec<Item>),
    /// 그림만 바꾼다. 애니메이션이 쓴다.
    Icon(String, Pixmap),
    /// 감시자가 나타났거나 사라졌다.
    Host(bool),
}

#[derive(Clone)]
pub struct Tray(mpsc::Sender<Cmd>);

impl Tray {
    /// 세션 버스가 없으면 항목도 없다. 호스트가 없는 것과 같게 알린다.
    pub fn start(out: UnboundedSender<Msg>) -> Self {
        let (tx, rx) = mpsc::channel();
        let watch = tx.clone();
        let _ = std::thread::Builder::new().name("x-tray".into()).spawn(move || {
            watch_host(watch);
            let mut live: Vec<Live> = Vec::new();
            let (mut n, mut host) = (0, None);
            while let Ok(c) = rx.recv() {
                match c {
                    Cmd::Items(want) => {
                        // 순서가 바뀌면 호스트가 다시 줄 세우도록 새로 만든다.
                        let ids = |v: &[Live]| -> Vec<String> { v.iter().map(|l| l.get(|i| i.id.clone())).collect() };
                        let new: Vec<&str> = want.iter().map(|w| w.id.as_str()).collect();
                        if ids(&live) != new {
                            let keep = ids(&live).iter().zip(&new).take_while(|(a, b)| a == *b).count();
                            live.truncate(keep);
                        }
                        for (i, w) in want.into_iter().enumerate() {
                            if let Some(l) = live.get(i) {
                                l.update(w);
                                continue;
                            }
                            n += 1;
                            match Live::new(w, &out, n) {
                                Ok(l) => {
                                    if host == Some(true) {
                                        l.register();
                                    }
                                    live.push(l);
                                }
                                Err(e) => {
                                    tracing::warn!(error = %e, "상태 항목을 만들지 못했다");
                                    break;
                                }
                            }
                        }
                    }
                    Cmd::Icon(id, p) => {
                        // 호스트가 없으면 보이지 않으므로 버스를 깨우지 않는다.
                        if host == Some(true)
                            && let Some(l) = live.iter().find(|l| l.get(|i| i.id == id))
                        {
                            l.update(Item { pixmap: p, ..l.get(Item::clone) });
                        }
                    }
                    Cmd::Host(on) => {
                        if on {
                            live.iter().for_each(|l| {
                                l.register();
                            });
                        }
                        if host.replace(on) != Some(on) {
                            let _ = out.unbounded_send(Msg::Tray(Event::Host(on)));
                        }
                    }
                }
            }
        });
        Self(tx)
    }

    pub fn set(&self, items: Vec<Item>) {
        let _ = self.0.send(Cmd::Items(items));
    }

    pub fn icon(&self, id: &str, p: Pixmap) {
        let _ = self.0.send(Cmd::Icon(id.into(), p));
    }
}

fn watch_host(tx: mpsc::Sender<Cmd>) {
    let _ = std::thread::Builder::new().name("x-tray-host".into()).spawn(move || {
        let run = || -> zbus::Result<()> {
            let c = Connection::session()?;
            let bus = DBusProxy::new(&c)?;
            let changes = bus.receive_name_owner_changed_with_args(&[(0, WATCHER)])?;
            let name = zbus::names::BusName::try_from(WATCHER)?;
            let _ = tx.send(Cmd::Host(bus.name_has_owner(name)?));
            for s in changes {
                let on = s.args()?.new_owner().is_some();
                if tx.send(Cmd::Host(on)).is_err() {
                    break;
                }
            }
            Ok(())
        };
        if run().is_err() {
            let _ = tx.send(Cmd::Host(false));
        }
    });
}
