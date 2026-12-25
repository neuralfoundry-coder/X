//! 실제 실행 파일을 Xvfb·openbox·시험용 D-Bus 위에 띄우고, 사용자처럼 키와 포인터를 넣어 본다.
//! `X_SHOTS=<폴더>`를 주면 화면을 PPM으로 남긴다.
#![cfg(target_os = "linux")]

#[path = "../../../crates/x-pal-linux/tests/common/mod.rs"]
mod common;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Bus, Proc, XServer, spawn, until};
use serde_json::{Value, json};
use x_control::ControlClient;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// 트레이 호스트 역할.
struct Watcher(Arc<Mutex<Vec<String>>>);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, service: String) {
        self.0.lock().unwrap().push(service);
    }
    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }
}

struct Session {
    conn: RustConnection,
    root: Window,
    agent: Option<Proc>,
    tray: zbus::blocking::Connection,
    items: Arc<Mutex<Vec<String>>>,
    home: tempfile::TempDir,
    bus: Bus,
    x: XServer,
}

const CONFIG: &str = "
[settings]
language = \"ko\"
[launcher]
enabled = true
[window]
enabled = true
[window.drag]
native = \"x\"
[monitor]
enabled = true
";

impl Session {
    fn start(host: bool) -> Self {
        Self::with(host, CONFIG, None)
    }

    /// `wm`를 주면 창 관리자가 그 이름을 쓰는 것처럼 보이게 한다.
    fn with(host: bool, config: &str, wm: Option<&str>) -> Self {
        let (x, bus, home) = (XServer::start(true), Bus::start(), tempfile::tempdir().unwrap());
        std::fs::create_dir_all(home.path().join("run")).unwrap();
        std::fs::create_dir_all(home.path().join(".config/x")).unwrap();
        std::fs::write(home.path().join(".config/x/config.toml"), config).unwrap();
        let items = Arc::new(Mutex::new(Vec::new()));
        let tray = bus.connect();
        if host {
            tray.object_server().at("/StatusNotifierWatcher", Watcher(items.clone())).unwrap();
            tray.request_name("org.kde.StatusNotifierWatcher").unwrap();
        }
        let (conn, n) = x11rb::connect(Some(&x.display)).unwrap();
        let root = conn.setup().roots[n].root;
        let atom = |n: &str| conn.intern_atom(false, n.as_bytes()).unwrap().reply().unwrap().atom;
        let check = until("창 관리자", || {
            let a = atom("_NET_SUPPORTING_WM_CHECK");
            let p = conn.get_property(false, root, a, AtomEnum::WINDOW, 0, 1).unwrap().reply().unwrap();
            p.value32()?.next()
        });
        if let Some(n) = wm {
            let (name, utf8) = (atom("_NET_WM_NAME"), atom("UTF8_STRING"));
            conn.change_property8(PropMode::REPLACE, check, name, utf8, n.as_bytes()).unwrap();
            conn.sync().unwrap();
        }
        let mut me = Self { conn, root, agent: None, tray, items, home, bus, x };
        me.agent = Some(spawn(&mut me.command(&[])));
        until("제어 소켓", || ControlClient::connect(me.socket()).ok());
        me
    }

    fn socket(&self) -> std::path::PathBuf {
        self.home.path().join("run/x/control.sock")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_x-agent"));
        c.args(args).env_clear().env("PATH", std::env::var("PATH").unwrap());
        let home = self.home.path();
        c.env("HOME", home).env("XDG_RUNTIME_DIR", home.join("run")).env("DISPLAY", &self.x.display);
        c.env("DBUS_SESSION_BUS_ADDRESS", &self.bus.address).env("DBUS_SYSTEM_BUS_ADDRESS", &self.bus.address);
        c.env("GDK_BACKEND", "x11").env("GSK_RENDERER", "cairo").env("LANG", "C.UTF-8").env("NO_AT_BRIDGE", "1");
        c.env("X_LOG", std::env::var("X_LOG").unwrap_or_else(|_| "warn".into()));
        c
    }

    fn run(&self, id: &str, args: Value) -> Value {
        let mut c = ControlClient::connect(self.socket()).unwrap();
        c.call("command.run", json!({"id": id, "args": args})).unwrap_or_else(|e| panic!("{id}: {e:?}"))
    }

    fn text(&self, w: Window, atom: &str) -> Option<String> {
        let a = self.conn.intern_atom(false, atom.as_bytes()).ok()?.reply().ok()?.atom;
        let p = self.conn.get_property(false, w, a, AtomEnum::ANY, 0, 256).ok()?.reply().ok()?;
        String::from_utf8(p.value).ok().filter(|s| !s.is_empty())
    }

    /// 보이는 창을 제목으로 찾는다. 창 관리자가 감싼 창도 본다.
    fn window(&self, title: &str) -> Option<Window> {
        let mut all = vec![self.root];
        while let Some(w) = all.pop() {
            let viewable =
                || Some(self.conn.get_window_attributes(w).ok()?.reply().ok()?.map_state == MapState::VIEWABLE);
            if w != self.root && self.text(w, "_NET_WM_NAME").as_deref() == Some(title) && viewable() == Some(true) {
                return Some(w);
            }
            if let Some(t) = self.conn.query_tree(w).ok().and_then(|c| c.reply().ok()) {
                all.extend(t.children);
            }
        }
        None
    }

    fn shown(&self, title: &str) -> Window {
        until(&format!("{title}이 뜬다"), || self.window(title))
    }

    fn gone(&self, title: &str) {
        until(&format!("{title}이 닫힌다"), || self.window(title).is_none().then_some(()));
    }

    /// `(x, y, w, h)`
    fn frame(&self, w: Window) -> (i32, i32, i32, i32) {
        let g = self.conn.get_geometry(w).unwrap().reply().unwrap();
        let p = self.conn.translate_coordinates(w, self.root, 0, 0).unwrap().reply().unwrap();
        (p.dst_x.into(), p.dst_y.into(), g.width.into(), g.height.into())
    }

    fn focus(&self) -> Window {
        self.conn.get_input_focus().unwrap().reply().unwrap().focus
    }

    fn focused(&self, w: Window) {
        until("포커스", || (self.focus() == w).then_some(()));
    }

    fn fake(&self, kind: u8, detail: u8, at: (i32, i32)) {
        self.conn.xtest_fake_input(kind, detail, 0, self.root, at.0 as i16, at.1 as i16, 0).unwrap();
        self.conn.sync().unwrap();
    }

    fn code(&self, sym: u32) -> u8 {
        let s = self.conn.setup();
        let (lo, n) = (s.min_keycode, s.max_keycode - s.min_keycode + 1);
        let m = self.conn.get_keyboard_mapping(lo, n).unwrap().reply().unwrap();
        let i = m.keysyms.chunks(m.keysyms_per_keycode.into()).position(|k| k[0] == sym);
        lo + i.unwrap_or_else(|| panic!("키 {sym:#x}")) as u8
    }

    fn key(&self, sym: u32) {
        let c = self.code(sym);
        self.fake(KEY_PRESS_EVENT, c, (0, 0));
        self.fake(KEY_RELEASE_EVENT, c, (0, 0));
    }

    fn type_text(&self, s: &str) {
        s.chars().for_each(|c| self.key(c as u32));
    }

    fn move_to(&self, x: i32, y: i32) {
        self.fake(MOTION_NOTIFY_EVENT, 0, (x, y));
    }

    fn click(&self, x: i32, y: i32) {
        self.move_to(x, y);
        self.fake(BUTTON_PRESS_EVENT, 1, (x, y));
        self.fake(BUTTON_RELEASE_EVENT, 1, (x, y));
    }

    /// 창 관리자가 다루는 평범한 앱 창.
    fn app_window(&self) -> Window {
        let w = self.conn.generate_id().unwrap();
        let a = CreateWindowAux::new().background_pixel(0x335577).event_mask(EventMask::KEY_PRESS);
        let input = WindowClass::INPUT_OUTPUT;
        self.conn.create_window(0, w, self.root, 200, 300, 500, 400, 0, input, 0, &a).unwrap();
        self.conn.change_property8(PropMode::REPLACE, w, AtomEnum::WM_NAME, AtomEnum::STRING, b"app").unwrap();
        self.conn.map_window(w).unwrap();
        self.conn.sync().unwrap();
        self.focused(w);
        w
    }

    fn shot(&self, name: &str) {
        let Some(dir) = std::env::var_os("X_SHOTS") else { return };
        // 마지막 프레임이 그려질 때까지.
        std::thread::sleep(Duration::from_millis(500));
        let i = self.conn.get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, 1600, 900, !0).unwrap().reply().unwrap();
        let mut out = b"P6 1600 900 255\n".to_vec();
        out.extend(i.data.chunks(4).flat_map(|p| [p[2], p[1], p[0]]));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::File::create(Path::new(&dir).join(format!("{name}.ppm"))).unwrap().write_all(&out).unwrap();
    }

    fn item(&self, i: usize) -> String {
        until("상태 항목 등록", || self.items.lock().unwrap().get(i).cloned())
    }

    fn sni<B: serde::Serialize + zbus::zvariant::DynamicType>(
        &self,
        name: &str,
        path: &str,
        iface: &str,
        m: &str,
        b: &B,
    ) -> zbus::Message {
        self.tray.call_method(Some(name), path, Some(iface), m, b).unwrap()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.shot("panic");
        }
    }
}

const ESC: u32 = 0xff1b;
const ENTER: u32 = 0xff0d;
const DOWN: u32 = 0xff54;

#[test]
fn fr_lau_002_003_palette_opens_types_runs_and_returns_focus() {
    let s = Session::start(true);
    let app = s.app_window();
    s.move_to(5, 5);
    s.run("launcher.palette.toggle", json!({}));
    let p = s.shown("x-palette");
    s.focused(p);
    let (x, y, w, _) = s.frame(p);
    assert_eq!((x, y, w), ((1600 - 720) / 2, 225, 720), "가운데, 위에서 1/4");
    s.shot("palette-empty");
    // 친 글자가 결과로 이어지고, 행을 골라 실행할 수 있다.
    s.type_text("window");
    until("결과 행", || (s.frame(p).3 > 250).then_some(()));
    s.shot("palette-results");
    s.key(DOWN);
    s.key(ESC);
    s.key(ESC);
    s.gone("x-palette");
    s.focused(app);
    // 다른 창을 누르면 닫히고, 그 창의 포커스를 뺏지 않는다.
    s.run("launcher.palette.toggle", json!({}));
    s.focused(s.shown("x-palette"));
    s.conn.set_input_focus(InputFocus::PARENT, app, x11rb::CURRENT_TIME).unwrap();
    s.conn.sync().unwrap();
    s.gone("x-palette");
    s.focused(app);
}

#[test]
fn palette_enter_runs_the_selected_command() {
    let s = Session::start(true);
    let app = s.app_window();
    s.run("launcher.palette.toggle", json!({}));
    s.focused(s.shown("x-palette"));
    s.type_text("maximize");
    // 결과가 올 때까지 Enter를 미룬다. 사람이 읽고 누르는 것과 같다.
    std::thread::sleep(Duration::from_millis(400));
    s.shot("palette-maximize");
    s.key(ENTER);
    s.gone("x-palette");
    until("창이 최대화된다", || {
        let (.., w, h) = s.frame(app);
        (w > 1500 && h > 800).then_some(())
    });
}

#[test]
fn hud_shows_results_without_taking_focus() {
    let s = Session::start(true);
    let app = s.app_window();
    s.move_to(5, 5);
    s.run("launcher.palette.toggle", json!({}));
    s.focused(s.shown("x-palette"));
    // 되돌릴 것이 없다고 알린다.
    s.type_text("undo");
    std::thread::sleep(Duration::from_millis(400));
    s.shot("palette-undo");
    s.key(ENTER);
    let h = s.shown("x-hud");
    let (x, y, w, height) = s.frame(h);
    assert!((x + w / 2 - 800).abs() <= 1 && y + height == 900 - 120, "{x} {y} {w} {height}");
    s.shot("hud");
    s.focused(app);
    let t = Instant::now();
    s.gone("x-hud");
    assert!(t.elapsed() < Duration::from_secs(6));
}

#[test]
fn fr_win_038_the_question_does_not_take_focus() {
    let config = CONFIG.replace("native = \"x\"", "native = \"ask\"");
    let title = "창을 끌어 붙일 때 무엇을 쓸까요?";
    // 앱을 쓰는 중에 모듈이 켜져 물음이 뜬다.
    let s =
        Session::with(true, &config.replace("[window]\nenabled = true", "[window]\nenabled = false"), Some("Unknown"));
    let app = s.app_window();
    let mut c = ControlClient::connect(s.socket()).unwrap();
    c.call("config.set", json!({"key": "window.enabled", "value": true})).unwrap();
    s.shown(title);
    s.shot("ask");
    s.focused(app);
    // 가장자리 타일링이 없는 창 관리자면 묻지 않는다.
    let s = Session::with(true, &config, None);
    std::thread::sleep(Duration::from_millis(500));
    assert!(s.window(title).is_none());
}

#[test]
fn fr_mnb_001_tray_item_opens_the_panel_and_the_menu_works() {
    let s = Session::start(true);
    let app = s.app_window();
    let name = s.item(0);
    let iface = "org.kde.StatusNotifierItem";
    let p = zbus::blocking::Proxy::new(&s.tray, name.as_str(), "/StatusNotifierItem", iface).unwrap();
    assert_eq!(p.get_property::<String>("Id").unwrap(), "x-main");
    let icon: Vec<(i32, i32, Vec<u8>)> = p.get_property("IconPixmap").unwrap();
    assert_eq!(icon[0].2.len() as i32, icon[0].0 * icon[0].1 * 4);
    assert!(icon[0].2.chunks(4).filter(|p| p[0] > 100).count() > 50, "그림이 비어 있지 않다");

    s.sni(&name, "/StatusNotifierItem", iface, "Activate", &(1500i32, 10i32));
    let w = s.shown("x-panel");
    s.focused(w);
    let (x, y, pw, _) = s.frame(w);
    assert!(x + pw <= 1600 && x > 1000 && y < 40, "누른 자리 아래: {x} {y} {pw}");
    s.shot("panel");
    s.key(ESC);
    s.gone("x-panel");
    s.focused(app);

    // 메뉴: 설정 열기.
    let menu = "com.canonical.dbusmenu";
    let m = s.sni(&name, "/MenuBar", menu, "GetLayout", &(0i32, -1i32, Vec::<String>::new()));
    let text = format!("{:?}", m.body().deserialize::<zbus::zvariant::Structure<'_>>().unwrap());
    assert!(text.contains("팔레트") && text.contains("X 종료") && text.contains("separator"), "{text}");
    s.sni(&name, "/MenuBar", menu, "Event", &(2i32, "clicked", zbus::zvariant::Value::from(0i32), 0u32));
    s.shown("X 설정");
    s.shot("settings");
}

#[test]
fn fr_mnb_006_a_host_that_appears_later_gets_the_items() {
    let s = Session::start(false);
    assert!(s.items.lock().unwrap().is_empty());
    s.tray.object_server().at("/StatusNotifierWatcher", Watcher(s.items.clone())).unwrap();
    s.tray.request_name("org.kde.StatusNotifierWatcher").unwrap();
    assert!(s.item(0).starts_with("org.kde.StatusNotifierItem-"));
}

#[test]
fn fr_cmd_014_second_launch_hands_the_link_over() {
    let mut s = Session::start(true);
    let st = s.command(&["x://settings/window"]).stderr(Stdio::inherit()).status().unwrap();
    assert!(st.success());
    let w = s.shown("X 설정");
    s.shot("settings-window");
    // 창 관리자의 닫기.
    let (p, d) = ("WM_PROTOCOLS", "WM_DELETE_WINDOW");
    let [p, d] = [p, d].map(|a| s.conn.intern_atom(false, a.as_bytes()).unwrap().reply().unwrap().atom);
    let e = ClientMessageEvent::new(32, w, p, [d, 0, 0, 0, 0]);
    s.conn.send_event(false, w, EventMask::NO_EVENT, e).unwrap();
    s.conn.sync().unwrap();
    s.gone("X 설정");
    // SIGTERM은 정상 종료다.
    let mut agent = s.agent.take().unwrap();
    assert!(Command::new("kill").arg(agent.0.id().to_string()).status().unwrap().success());
    let t = Instant::now();
    assert!(agent.0.wait().unwrap().success());
    assert!(t.elapsed() < Duration::from_secs(8));
    assert!(ControlClient::connect(s.socket()).is_err());
}

#[test]
fn fr_win_030_dragging_a_window_shows_the_preview_and_snaps() {
    let s = Session::start(true);
    let app = s.app_window();
    let (x, y, ..) = s.frame(app);
    // 창 모듈은 제어 소켓이 열린 뒤에 드래그를 구독한다. 사람이 그 몇 ms 안에 끌 수는 없다.
    std::thread::sleep(Duration::from_millis(400));
    // 바로 앞의 클릭 때문에 다음 누름을 놓치지 않는다.
    s.click(700, 500);
    std::thread::sleep(Duration::from_millis(100));
    // 제목 표시줄을 잡고 왼쪽 끝까지 끈다.
    let grab = (x + 250, y - 10);
    s.move_to(grab.0, grab.1);
    s.fake(BUTTON_PRESS_EVENT, 1, grab);
    for i in 1..=40 {
        s.move_to(grab.0 - i * grab.0 / 40, grab.1);
        std::thread::sleep(Duration::from_millis(8));
    }
    s.move_to(0, grab.1);
    s.shown("x-overlay");
    s.shot("drag");
    s.fake(BUTTON_RELEASE_EVENT, 1, (0, grab.1));
    s.gone("x-overlay");
    until("왼쪽 절반", || {
        let (x, _, w, h) = s.frame(app);
        (x < 5 && (780..=800).contains(&w) && h > 800).then_some(())
    });
}

#[test]
fn radial_menu_follows_the_pointer_and_places_the_window() {
    let s = Session::start(true);
    let app = s.app_window();
    s.move_to(800, 450);
    s.run("window.radial.show", json!({}));
    let r = s.shown("x-radial");
    assert_eq!(s.frame(r), (800 - 132, 450 - 132, 264, 264));
    s.focused(r);
    s.move_to(880, 450);
    let cover = s.shown("x-overlay");
    assert_eq!(s.frame(cover), (0, 0, 1600, 900));
    s.shot("radial");
    let before = s.frame(app);
    s.click(880, 450);
    s.gone("x-radial");
    until("창이 옮겨진다", || (s.frame(app) != before).then_some(()));
    s.gone("x-overlay");
}
