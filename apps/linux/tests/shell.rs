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

/// 시험이 쓰는 단축키: Ctrl+Alt+Shift+숫자. 화면을 읽거나 창을 옮기는 커맨드는 제어 소켓으로 부르면
/// 사용자에게 확인을 받으므로(FR-CMD-045), 사용자처럼 키를 눌러 부른다.
const KEYS: [&str; 7] = [
    "window.radial.show",
    "capture.screenshot.area",
    "capture.pin.area",
    "capture.screenshot.screen",
    "capture.color.pick",
    "capture.ruler.show",
    "user.preset.later",
];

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
        let keys = KEYS.iter().enumerate().map(|(i, id)| format!("\"{id}\" = \"Mod2+{}\"\n", i + 1));
        let keymap = format!("schema = 1\n[bindings]\n{}", keys.collect::<String>());
        std::fs::write(home.path().join(".config/x/keymap.toml"), keymap).unwrap();
        let later = "schema = 1\n[[preset]]\nname = \"later\"\ntitle = \"나중에\"\n\
                     command = \"capture.screenshot.screen\"\nargs = { delay = \"5s\" }\n";
        std::fs::write(home.path().join(".config/x/commands.toml"), later).unwrap();
        // 신호가 없어 도는 일이 없는 규칙. 자동화 창 시험이 연다.
        let rules = "[[rule]]\nid = \"r\"\nname = \"battery\"\nkind = \"state\"\nenabled = false\n\
                     while = \"env.battery.percent < 20 and env.power.source == 'battery'\"\n\
                     do = [{ run = \"power.awake.start\" }]\n";
        std::fs::write(home.path().join(".config/x/rules.toml"), rules).unwrap();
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
        // 처음 뜨면 이용약관이 뜬다. 동의 스위치를 켜고 기본 버튼을 누른다 (FR-SET-130).
        let managed = |me: &Self| {
            // openbox는 읽어 둔 요청을 다음 이벤트가 올 때에야 처리하기도 한다. 창을 하나 만들어 깨운다.
            let (c, w) = (&me.conn, me.conn.generate_id().unwrap());
            c.create_window(0, w, me.root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &Default::default()).unwrap();
            c.destroy_window(w).unwrap();
            c.flush().unwrap();
            me.managed()
        };
        let w = until("이용약관 창", || managed(&me));
        me.focused(w);
        // 포커스는 그리기보다 먼저 온다. 자리가 잡히기 전에 누르면 스위치가 받지 못한다.
        me.still();
        me.shot("terms");
        let agreement = me.text(w, "_NET_WM_NAME");
        let (x, y, width, height) = me.frame(w);
        // 스위치는 단추 줄 위, 오른쪽 끝에 늘 보인다.
        let before = me.pixels();
        me.click(x + width - 50, y + height - 101);
        me.redrawn(&before);
        me.still();
        me.shot("terms-agreed");
        me.key(ENTER);
        // 동의하면 온보딩이 뜬다. 기본 버튼으로 마친다 (FR-SET-001).
        let w = until("온보딩 창", || managed(&me).filter(|w| me.text(*w, "_NET_WM_NAME") != agreement));
        me.focused(w);
        me.shot("onboarding");
        // 단계 수는 겹치는 단축키나 앱이 있는지에 따라 다르다. 단계마다 기본 버튼을 누른다.
        for _ in 0..10 {
            me.key(ENTER);
            std::thread::sleep(Duration::from_millis(400));
            if me.managed().is_none() {
                break;
            }
        }
        until("온보딩이 끝난다", || me.managed().is_none().then_some(()));
        me
    }

    fn press(&self, id: &str) {
        let n = KEYS.iter().position(|k| *k == id).unwrap() as u32;
        let held = [CTRL, ALT, SHIFT].map(|k| self.code(k));
        held.iter().for_each(|k| self.fake(KEY_PRESS_EVENT, *k, (0, 0)));
        self.key('1' as u32 + n);
        held.iter().rev().for_each(|k| self.fake(KEY_RELEASE_EVENT, *k, (0, 0)));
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

    #[track_caller]
    fn shown(&self, title: &str) -> Window {
        until(&format!("{title}이 뜬다"), || self.window(title))
    }

    fn pixels(&self) -> Vec<u8> {
        self.conn.get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, 1600, 900, !0).unwrap().reply().unwrap().data
    }

    /// 화면이 0.4초 동안 그대로일 때까지 기다린다.
    #[track_caller]
    fn still(&self) {
        let mut last = self.pixels();
        until("화면이 멈춘다", || {
            std::thread::sleep(Duration::from_millis(400));
            let now = self.pixels();
            let same = now == last;
            last = now;
            same.then_some(())
        });
    }

    /// 화면이 `before`에서 바뀌고, 그리기가 끝날 때까지 기다린다.
    #[track_caller]
    fn redrawn(&self, before: &[u8]) {
        until("화면이 바뀐다", || (self.pixels() != before).then_some(()));
        std::thread::sleep(Duration::from_millis(400));
    }

    #[track_caller]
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

    #[track_caller]
    fn focused(&self, w: Window) {
        // GTK는 평범한 창의 포커스를 안쪽의 보이지 않는 창에 둔다.
        until("포커스", || {
            let f = self.focus();
            let inside = || Some(self.conn.query_tree(f).ok()?.reply().ok()?.parent == w);
            (f == w || inside() == Some(true)).then_some(())
        });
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

    #[track_caller]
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
        // 감시 스레드가 끝냈거나 죽었으면 화면만 봐서는 알 수 없다.
        let ended = self.agent.as_mut().and_then(|a| a.0.try_wait().unwrap());
        if let Some(st) = ended {
            eprintln!("에이전트가 먼저 끝났다: {st}");
        }
        if std::thread::panicking() {
            self.shot("panic");
        }
    }
}

const ESC: u32 = 0xff1b;
const ENTER: u32 = 0xff0d;
const SPACE: u32 = 0x20;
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
    // 되돌릴 것이 없다고 알린다.
    let held = [CTRL, ALT].map(|k| s.code(k));
    held.iter().for_each(|k| s.fake(KEY_PRESS_EVENT, *k, (0, 0)));
    s.key('z' as u32);
    held.iter().for_each(|k| s.fake(KEY_RELEASE_EVENT, *k, (0, 0)));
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
    std::fs::write(s.home.path().join(".config/x/config.toml"), &config).unwrap();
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
    s.press("window.radial.show");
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

// ───────────── 대화상자·압축·캡처 화면 ─────────────

impl Session {
    /// 창 안 비율 자리를 누른다.
    fn click_in(&self, w: Window, dx: i32, dy: i32) {
        let (x, y, ww, h) = self.frame(w);
        self.click(if dx < 0 { x + ww + dx } else { x + dx }, if dy < 0 { y + h + dy } else { y + dy });
    }

    /// 창 관리자가 다루는 X의 창 (대화상자, 탐색 창, 편집기).
    fn managed(&self) -> Option<Window> {
        let list = self.conn.intern_atom(false, b"_NET_CLIENT_LIST").ok()?.reply().ok()?.atom;
        let p = self.conn.get_property(false, self.root, list, AtomEnum::WINDOW, 0, 64).ok()?.reply().ok()?;
        p.value32()?.find(|w| self.text(*w, "WM_NAME").is_some_and(|n| n != "app"))
    }

    fn drag(&self, from: (i32, i32), to: (i32, i32)) {
        self.move_to(from.0, from.1);
        std::thread::sleep(Duration::from_millis(50));
        self.fake(BUTTON_PRESS_EVENT, 1, from);
        for i in 1..=10 {
            self.move_to(from.0 + (to.0 - from.0) * i / 10, from.1 + (to.1 - from.1) * i / 10);
            std::thread::sleep(Duration::from_millis(10));
        }
        self.fake(BUTTON_RELEASE_EVENT, 1, to);
    }

    fn chord(&self, modifier: u32, sym: u32) {
        let m = self.code(modifier);
        self.fake(KEY_PRESS_EVENT, m, (0, 0));
        self.key(sym);
        self.fake(KEY_RELEASE_EVENT, m, (0, 0));
    }

    fn pixel(&self, x: i32, y: i32) -> [u8; 3] {
        let f = ImageFormat::Z_PIXMAP;
        let i = self.conn.get_image(f, self.root, x as i16, y as i16, 1, 1, !0).unwrap().reply().unwrap();
        [i.data[2], i.data[1], i.data[0]]
    }

    /// 작업 프로세스는 실행 파일 옆에 있어야 한다.
    fn worker() {
        let p = Path::new(env!("CARGO_BIN_EXE_x-agent")).with_file_name("x-worker");
        assert!(p.exists(), "먼저 `cargo build -p x-worker`로 작업 프로세스를 만들어야 한다");
    }

    fn zip(&self, name: &str) -> std::path::PathBuf {
        let p = self.home.path().join(name);
        let code = "import sys,zipfile\nz=zipfile.ZipFile(sys.argv[1],'w')\n\
                    z.writestr('문서/메모.txt','안녕하세요\\n')\nz.writestr('문서/표.csv','a,b\\n1,2\\n')\n\
                    z.writestr('read.me','x'*5000)\n";
        assert!(Command::new("python3").args(["-c", code]).arg(&p).status().unwrap().success());
        p
    }

    /// 파일 관리자가 두 번 누른 파일을 넘기는 것과 같다.
    fn open_file(&self, p: &Path) {
        assert!(self.command(&[p.to_str().unwrap()]).stderr(Stdio::inherit()).status().unwrap().success());
    }
}

const RIGHT: u32 = 0xff53;
const CTRL: u32 = 0xffe3;
const ALT: u32 = 0xffe9;
const SHIFT: u32 = 0xffe1;

#[test]
fn fr_set_001_009_onboarding_can_be_opened_again_and_closed() {
    let s = Session::start(true);
    s.run("settings.onboarding.start", json!({}));
    let first = until("온보딩 창", || s.managed());
    s.focused(first);
    s.key(ESC);
    until("온보딩이 닫힌다", || s.managed().is_none().then_some(()));
}

#[test]
fn fr_cmd_026_cheatsheet_lists_shortcuts_and_searches() {
    let s = Session::start(true);
    let app = s.app_window();
    s.run("command.keymap.show", json!({}));
    let w = s.shown("x-cheatsheet");
    s.focused(w);
    let (x, y, ww, h) = s.frame(w);
    assert!((x + ww / 2 - 800).abs() <= 1 && (y + h / 2 - 450).abs() <= 1, "{x} {y} {ww} {h}");
    s.shot("cheatsheet");
    s.type_text("half");
    std::thread::sleep(Duration::from_millis(500));
    s.shot("cheatsheet-search");
    s.key(ESC);
    s.gone("x-cheatsheet");
    s.focused(app);
}

#[test]
fn fr_arc_030_081_opened_archive_is_browsed_and_extracted() {
    Session::worker();
    let s = Session::with(true, &format!("{CONFIG}[archive]\nenabled = true\nopen_action = \"browse\"\n"), None);
    let p = s.zip("묶음.zip");
    s.open_file(&p);
    let w = until("탐색 창", || s.managed());
    s.focused(w);
    std::thread::sleep(Duration::from_millis(700));
    s.shot("archive-browser");
    // 폴더를 펼치고, 안의 글을 미리 본다.
    s.key(DOWN);
    s.key(RIGHT);
    std::thread::sleep(Duration::from_millis(400));
    s.key(DOWN);
    s.key(SPACE);
    std::thread::sleep(Duration::from_millis(900));
    s.shot("archive-preview");
    // 고른 것만 푼다. 풀 위치를 묻고, 처음 자리는 압축 파일의 폴더다.
    s.key(ENTER);
    let pick = until("풀 위치 선택", || {
        let f = s.focus();
        let top = s.conn.query_tree(f).ok()?.reply().ok()?.parent;
        [f, top].into_iter().find(|v| *v != w && s.text(*v, "_NET_WM_NAME").is_some_and(|n| n == "풀 위치 선택"))
    });
    std::thread::sleep(Duration::from_millis(700));
    s.shot("archive-pick");
    s.click_in(pick, -37, -28);
    until("고른 파일만 풀린다", || {
        let mut all = vec![s.home.path().to_path_buf()];
        while let Some(d) = all.pop() {
            for e in std::fs::read_dir(d).ok()?.flatten() {
                if e.file_name() == "메모.txt" {
                    return Some(());
                }
                if e.path().is_dir() {
                    all.push(e.path());
                }
            }
        }
        None
    });
    assert!(!s.home.path().join("read.me").exists());
    s.shot("archive-done");
    s.click_in(w, 200, 200);
    s.key(ESC);
}

#[test]
fn fr_cap_001_010_020_an_area_is_selected_and_becomes_a_thumbnail() {
    let s = Session::with(true, &format!("{CONFIG}[capture]\nenabled = true\n"), None);
    let app = s.app_window();
    s.move_to(400, 400);
    s.press("capture.screenshot.area");
    let o = s.shown("x-capture");
    s.focused(o);
    assert_eq!(s.frame(o), (0, 0, 1600, 900));
    std::thread::sleep(Duration::from_millis(300));
    s.shot("capture-overlay");
    // Esc는 취소하고 포커스를 돌려준다.
    s.key(ESC);
    s.gone("x-capture");
    s.focused(app);
    assert!(s.window("x-thumbs").is_none());

    s.press("capture.screenshot.area");
    s.focused(s.shown("x-capture"));
    std::thread::sleep(Duration::from_millis(200));
    s.drag((600, 300), (920, 540));
    s.gone("x-capture");
    let t = until("섬네일", || s.window("x-thumbs"));
    let (x, y, w, h) = s.frame(t);
    assert_eq!((x + w, y + h, w), (1600 - 16, 900 - 16, 222), "오른쪽 아래. 테두리 포함");
    assert_eq!(h, 167, "320×240의 비율");
    // 창 안을 찍었으므로 창의 색이 보인다.
    until("찍은 그림", || (s.pixel(x + w / 2, y + 30) == [0x33, 0x55, 0x77]).then_some(()));
    s.move_to(x + w / 2, y + h / 2);
    std::thread::sleep(Duration::from_millis(300));
    s.shot("capture-thumb");
    // 올려 둔 동안에는 사라지지 않는다. 두 번 누르면 편집기가 열린다.
    s.click(x + w / 2, y + 30);
    s.click(x + w / 2, y + 30);
    let e = until("편집기", || s.managed());
    s.focused(e);
    std::thread::sleep(Duration::from_millis(500));
    s.shot("capture-editor");
    // 도구를 고르고 그린다. 그린 자리의 색이 바뀐다.
    let (x, y, w, h) = s.frame(e);
    let mid = (x + w / 2, y + h / 2);
    s.key('r' as u32);
    s.drag((mid.0 - 80, mid.1 - 60), (mid.0 + 80, mid.1 + 60));
    until("사각형", || (s.pixel(mid.0, mid.1 - 60) != [0x33, 0x55, 0x77]).then_some(()));
    // 글을 넣는다.
    s.key(ESC);
    s.key('t' as u32);
    s.click(mid.0 - 40, mid.1);
    std::thread::sleep(Duration::from_millis(300));
    s.type_text("hello");
    std::thread::sleep(Duration::from_millis(300));
    s.shot("capture-editor-text");
    s.key(ESC);
    std::thread::sleep(Duration::from_millis(300));
    s.shot("capture-editor-done");
    s.chord(CTRL, 'z' as u32);
    s.chord(CTRL, 'z' as u32);
    until("되돌리면 사각형이 사라진다", || {
        (s.pixel(mid.0, mid.1 - 60) == [0x33, 0x55, 0x77]).then_some(())
    });
}

#[test]
fn fr_cap_040_a_pinned_capture_moves_and_closes() {
    let s = Session::with(true, &format!("{CONFIG}[capture]\nenabled = true\n"), None);
    let app = s.app_window();
    s.move_to(5, 5);
    s.press("capture.pin.area");
    s.focused(s.shown("x-capture"));
    std::thread::sleep(Duration::from_millis(200));
    s.drag((300, 350), (500, 500));
    let p = s.shown("x-pin");
    let (x, y, w, h) = until("자리", || Some(s.frame(p)).filter(|f| f.2 == 200));
    assert_eq!((w, h), (200, 150));
    // 선택 화면의 테두리가 찍히지 않았다. 고른 곳은 바탕뿐이라 모두 검정이다.
    std::thread::sleep(Duration::from_millis(300));
    for (dx, dy) in (2..198).map(|dx| (dx, 75)).chain((2..148).map(|dy| (100, dy))) {
        assert_eq!(s.pixel(x + dx, y + dy), [0, 0, 0], "({dx}, {dy})");
    }
    s.focused(app);
    s.drag((x + 100, y + 75), (x + 400, y + 175));
    until("옮긴다", || (s.frame(p) == (x + 300, y + 100, 200, 150)).then_some(()));
    s.focused(p);
    // 남은 사건까지 처리하고 나서 다시 잡는다.
    std::thread::sleep(Duration::from_millis(200));
    // 오른쪽 아래 모서리를 끌면 비율대로 커진다.
    s.drag((x + 498, y + 248), (x + 698, y + 398));
    let f = until("커진다", || Some(s.frame(p)).filter(|f| f.2 > 390));
    assert!((f.2 * 3 / 4 - f.3).abs() <= 1 && (f.0, f.1) == (x + 300, y + 100), "{f:?}");
    s.shot("pin");
    s.move_to(f.0 + 50, f.1 + 50);
    s.fake(BUTTON_PRESS_EVENT, 3, (f.0 + 50, f.1 + 50));
    s.fake(BUTTON_RELEASE_EVENT, 3, (f.0 + 50, f.1 + 50));
    std::thread::sleep(Duration::from_millis(300));
    s.shot("pin-menu");
    // 메뉴를 닫고, 한 번 더 눌러 고정 창을 닫는다.
    s.key(ESC);
    std::thread::sleep(Duration::from_millis(300));
    assert!(s.window("x-pin").is_some(), "메뉴만 닫힌다");
    s.key(ESC);
    s.gone("x-pin");
}

#[test]
fn fr_cap_006_countdown_is_cancelled_by_escape_without_focus() {
    let s = Session::with(true, &format!("{CONFIG}[capture]\nenabled = true\n"), None);
    let app = s.app_window();
    s.press("user.preset.later");
    let w = s.shown("x-countdown");
    s.focused(app);
    s.shot("countdown");
    assert_eq!(s.frame(w).2, 120);
    s.key(ESC);
    s.gone("x-countdown");
    std::thread::sleep(Duration::from_millis(500));
    assert!(s.window("x-thumbs").is_none(), "찍지 않는다");
}

#[test]
fn fr_cap_069_070_color_and_ruler_read_the_screen() {
    let s = Session::with(true, &format!("{CONFIG}[capture]\nenabled = true\n"), None);
    s.app_window();
    s.move_to(450, 500);
    s.press("capture.color.pick");
    s.shown("x-capture");
    s.move_to(451, 501);
    std::thread::sleep(Duration::from_millis(300));
    s.shot("capture-color");
    s.click(451, 501);
    s.gone("x-capture");
    s.press("capture.ruler.show");
    s.shown("x-capture");
    s.drag((300, 400), (500, 400));
    std::thread::sleep(Duration::from_millis(300));
    s.shot("capture-ruler");
    s.key(ESC);
    s.gone("x-capture");
}

#[test]
fn fr_ctx_057_070_072_automation_window_edits_simulates_and_adds_rules() {
    let s = Session::start(true);
    let rules = || std::fs::read_to_string(s.home.path().join(".config/x/rules.toml")).unwrap();
    s.run("context.rule.edit", json!({}));
    let w = s.shown("자동화");
    s.focused(w);
    s.shot("context-rules");
    // 이미 열린 창에서 규칙 편집으로 넘어간다.
    s.run("context.rule.edit", json!({"id": "r"}));
    std::thread::sleep(Duration::from_millis(400));
    s.shot("context-editor");
    // 값을 고치고 칸을 떠나지 않은 채 바로 저장해도 마지막 글자까지 들어간다.
    let (x, y, width, height) = s.frame(w);
    s.click(x + 510, y + 193);
    s.chord(CTRL, 'a' as u32);
    s.type_text("35");
    s.click(x + width - 60, y + height - 33);
    until("저장한 규칙", || rules().contains("env.battery.percent < 35 and").then_some(()));
    assert!(rules().contains("power.awake.start"));
    std::thread::sleep(Duration::from_millis(800));
    let list = s.pixels();
    s.run("context.rule.edit", json!({"id": "r"}));
    // 편집 화면이 뜨기 전에 누른 Esc는 창을 닫는다.
    s.redrawn(&list);
    // Esc는 편집만 그만두고, 한 번 더 누르면 창을 닫는다.
    s.key(ESC);
    std::thread::sleep(Duration::from_millis(400));
    assert!(s.window("자동화").is_some(), "편집만 닫힌다");
    assert!(rules().contains("\"battery\""), "그만두면 바꾸지 않는다");
    for (id, shot) in [
        ("context.simulator.show", "context-simulator"),
        ("context.gallery.show", "context-gallery"),
        ("context.log.show", "context-log"),
    ] {
        s.run(id, json!({}));
        std::thread::sleep(Duration::from_millis(400));
        s.shot(shot);
    }
    s.key(ESC);
    s.gone("자동화");
    // 닫은 뒤 다시 열린다.
    s.run("context.gallery.show", json!({}));
    s.shown("자동화");
}

#[test]
fn fr_mon_080_083_the_runner_moves_in_the_tray_icon() {
    let s = Session::with(true, &format!("{CONFIG}[monitor.runner]\nenabled = true\ncharacter = \"orbit\"\n"), None);
    let name = s.item(0);
    let icon = || {
        let p = "org.freedesktop.DBus.Properties";
        let m = s.sni(&name, "/StatusNotifierItem", p, "Get", &("org.kde.StatusNotifierItem", "IconPixmap"));
        format!("{:?}", m.body().deserialize::<zbus::zvariant::Value<'_>>().unwrap())
    };
    // 가장 느린 단계도 초당 한 프레임이다 (§8.4).
    let mut seen = std::collections::HashSet::new();
    until("그림이 세 번 넘게 바뀐다", || {
        seen.insert(icon());
        (seen.len() > 3).then_some(())
    });
    assert_eq!(s.items.lock().unwrap().iter().filter(|i| **i == name).count(), 1, "항목을 새로 만들지 않는다");
}

#[test]
fn fr_arc_080_file_manager_menus_run_the_archive_commands() {
    let s = Session::with(true, &format!("{CONFIG}[archive]\nenabled = true\n"), None);
    let dir = s.home.path().join("files");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("한글 a.txt"), "hello").unwrap();
    let path = dir.join("한글 a.txt");
    // 메뉴 파일에 적힌 그대로 부른다.
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("dist/file-managers");
    let exec = |file: &str, group: &str, path: &Path| {
        let all = std::fs::read_to_string(dist.join(file)).unwrap();
        let part = &all[all.find(group).unwrap()..];
        let line = part.lines().find_map(|l| l.strip_prefix("Exec=x-agent ")).unwrap();
        let args: Vec<&str> = line.split(' ').map(|a| if a == "%F" { path.to_str().unwrap() } else { a }).collect();
        assert!(s.command(&args).stderr(Stdio::inherit()).status().unwrap().success());
    };
    let made = |ext: &'static str| {
        let dir = dir.clone();
        move || {
            std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).find(|p| p.extension() == Some(ext.as_ref()))
        }
    };
    exec("kio/dev.x.agent.compress.desktop", "[Desktop Action quick]", &path);
    let zip = until("압축 파일", made("zip"));
    std::fs::remove_file(&path).unwrap();
    exec("thunar/dev.x.agent.here.desktop", "[Desktop Entry]", &zip);
    until("풀린 파일", || std::fs::read_to_string(&path).ok().filter(|t| t == "hello"));
    // 모르는 동작은 아무것도 하지 않는다.
    assert!(s.command(&["--files", "settings.app.quit", path.to_str().unwrap()]).status().unwrap().success());
    std::thread::sleep(Duration::from_millis(300));
    ControlClient::connect(s.socket()).unwrap();
}

/// Nautilus는 띄우지 않고, 확장이 쓰는 두 모듈만 흉내 내 메뉴와 부르는 명령을 본다.
#[test]
fn fr_arc_080_nautilus_extension_offers_the_right_menu() {
    let ext = Path::new(env!("CARGO_MANIFEST_DIR")).join("dist/file-managers/nautilus/x_archive.py");
    let code = r#"
import runpy, subprocess, sys, types
gi, repo = types.ModuleType("gi"), types.ModuleType("gi.repository")
class Item:
    def __init__(self, name, label): self.name, self.label = name, label
    def connect(self, _, f, *a): self.go = lambda: f(self, *a)
repo.GObject = types.SimpleNamespace(GObject=type("G", (), {}))
repo.Nautilus = types.SimpleNamespace(MenuProvider=type("M", (), {}), MenuItem=Item)
sys.modules.update({"gi": gi, "gi.repository": repo})
ran = []
subprocess.Popen = lambda a, **k: ran.append(a)
class File:
    def __init__(self, path, mime, scheme="file"): self.p, self.m, self.s = path, mime, scheme
    def get_uri_scheme(self): return self.s
    def get_mime_type(self): return self.m
    def get_location(self): return types.SimpleNamespace(get_path=lambda: self.p)
menu = runpy.run_path(sys.argv[1])["XArchiveMenu"]()
zipf, text = File("/a b.zip", "application/zip"), File("/c.txt", "text/plain")
names = lambda *a: [i.name for i in menu.get_file_items(*a)]
assert names([zipf]) == ["X::archive.extract." + n for n in ("smart", "here", "to")] + ["X::archive.browse.open"]
assert names(None, [zipf, text]) == ["X::archive.create.quick", "X::archive.create.custom"]
assert names([File("/x", "text/plain", "sftp")]) == []
menu.get_file_items([zipf])[0].go()
assert ran == [["x-agent", "--files", "archive.extract.smart", "/a b.zip"]], ran
"#;
    assert!(Command::new("python3").args(["-c", code]).arg(ext).status().unwrap().success());
}
