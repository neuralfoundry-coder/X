//! Wayland PAL을 화면 없이 도는 sway 위에서 시험한다.
//!
//! libwayland 관례대로 연결 대상은 환경 변수로만 정해진다. 시험은 sway를 띄우고 그 환경을 넣어 자기 자신을
//! 다시 실행한다.
#![cfg(target_os = "linux")]

mod common;

use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use common::{dirs, spawn, until};
use x_pal::*;
use x_pal_linux::{Buses, DisplayServer, Roots, Session, platform_with};

const CONFIG: &str = "output HEADLESS-1 mode 1600x900 position 0 0\noutput HEADLESS-2 mode 1280x720 position 1600 0 scale 2\ndefault_border none\nfocus_on_window_activation focus\nfor_window [app_id=\"org.test.a\"] floating enable\n";

/// sway 안에서 `name` 시험을 다시 실행한다. 안에서 돌고 있으면 참.
fn inside(name: &str) -> bool {
    if std::env::var_os("X_TEST_IN_SWAY").is_some() {
        return true;
    }
    let run = tempfile::tempdir().unwrap();
    let conf = run.path().join("config");
    std::fs::write(&conf, CONFIG).unwrap();
    let env = |c: &mut Command| {
        c.env("XDG_RUNTIME_DIR", run.path()).env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    };
    let mut c = Command::new("sway");
    env(&mut c);
    c.arg("-c").arg(&conf).envs([
        ("WLR_BACKENDS", "headless"),
        ("WLR_HEADLESS_OUTPUTS", "2"),
        ("WLR_LIBINPUT_NO_DEVICES", "1"),
        ("WLR_RENDERER", "pixman"),
    ]);
    let _sway = spawn(c.stdout(Stdio::null()).stderr(Stdio::null()));
    let find = |start: &str| {
        let e = std::fs::read_dir(run.path()).unwrap().flatten().map(|e| e.file_name().into_string().unwrap());
        e.into_iter().find(|n| n.starts_with(start) && !n.ends_with(".lock"))
    };
    let ipc = until("sway IPC", || find("sway-ipc"));
    let wl = until("wayland 소켓", || find("wayland-"));
    let mut c = Command::new(std::env::current_exe().unwrap());
    env(&mut c);
    let ok = c
        .args(["--exact", name, "--nocapture"])
        .env("X_TEST_IN_SWAY", "1")
        .env("WAYLAND_DISPLAY", wl)
        .env("SWAYSOCK", run.path().join(ipc))
        .env("XDG_CURRENT_DESKTOP", "sway")
        .status()
        .unwrap();
    assert!(ok.success());
    false
}

fn pal(d: &tempfile::TempDir) -> Platform {
    let no = Some("unix:path=/nonexistent".to_string());
    let s = Session::detect();
    assert_eq!(s.server, DisplayServer::Wayland);
    platform_with(&s, Roots::under(d.path()), Buses::with(no.clone(), no))
}

/// 시험용 GTK 창.
fn window(id: &str) -> common::Proc {
    let py = format!(
        "import gi\ngi.require_version('Gtk','4.0')\nfrom gi.repository import Gtk,GLib\nGLib.set_prgname('{id}')\na=Gtk.Application(application_id='{id}',flags=32)\na.connect('activate',lambda a:Gtk.ApplicationWindow(application=a,title='t').present())\na.run()"
    );
    let mut c = Command::new("python3");
    c.args(["-c", &py]).env("GDK_BACKEND", "wayland").env("GSK_RENDERER", "cairo").env("GTK_A11Y", "none");
    spawn(c.stdout(Stdio::null()).stderr(Stdio::null()))
}

#[test]
fn fr_win_085_sway_displays_windows_clipboard_and_reasons() {
    if !inside("fr_win_085_sway_displays_windows_clipboard_and_reasons") {
        return;
    }
    let d = dirs();
    let p = pal(&d);

    // 디스플레이: 논리 좌표와 배율.
    let v = p.displays.displays().unwrap();
    let at = |n: &str| v.iter().find(|x| x.id.0 == n).unwrap_or_else(|| panic!("{v:?}"));
    assert_eq!((at("HEADLESS-1").frame, at("HEADLESS-1").primary), (Rect::new(0, 0, 1600, 900), true));
    assert_eq!((at("HEADLESS-2").frame, at("HEADLESS-2").scale), (Rect::new(1600, 0, 640, 360), 2.0));

    // 창: 목록, 이동, 포커스, 이벤트.
    assert!(p.windows.capabilities().is_available());
    let (tx, rx) = mpsc::channel();
    p.windows.watch(Box::new(move |e| tx.send(e).unwrap_or(())));
    let find = |app: &str| p.windows.list().unwrap().into_iter().find(|w| w.app_id == app);
    let _a = window("org.test.a");
    let a = until("창 a", || find("org.test.a"));
    let b_proc = window("org.test.b");
    let b = until("창 b", || find("org.test.b"));
    assert_eq!(p.windows.frontmost_app().unwrap().as_deref(), Some("org.test.b"));
    let want = Rect::new(100, 80, 800, 600);
    p.windows.set_frame(a.id, want).unwrap();
    until("이동", || (p.windows.get(a.id).unwrap().frame == want).then_some(()));
    p.windows.focus(a.id).unwrap();
    until("포커스", || (p.windows.focused().unwrap()?.id == a.id).then_some(()));
    // 타일 창은 건드리지 않고 이유를 말한다 (FR-WIN-085).
    let tiled = p.windows.get(b.id).unwrap().frame;
    assert!(matches!(p.windows.set_frame(b.id, want), Err(PalError::Rejected { .. })));
    assert_eq!(p.windows.get(b.id).unwrap().frame, tiled);
    drop(b_proc);
    until("닫힘", || (p.windows.get(b.id) == Err(PalError::NotFound)).then_some(()));
    assert_eq!(p.windows.focus(b.id), Err(PalError::NotFound));
    let mut seen = Vec::new();
    until("창 이벤트", || {
        seen.extend(rx.try_iter());
        let has = |e: &WindowEvent| seen.contains(e);
        (has(&WindowEvent::Created(a.id))
            && has(&WindowEvent::Closed(b.id))
            && has(&WindowEvent::AppActivated("org.test.a".into())))
        .then_some(())
    });

    // 클립보드: 연결이 다른 두 PAL 사이.
    let q = pal(&d);
    let n = q.clipboard.change_count().unwrap();
    let big = vec![3u8; 3 << 20];
    p.clipboard
        .write(&ClipContent { text: Some("한글".into()), image_png: Some(big.clone()), ..Default::default() })
        .unwrap();
    until("변경 횟수", || (q.clipboard.change_count().unwrap() > n).then_some(()));
    let r = q.clipboard.read().unwrap();
    assert_eq!((r.text.as_deref(), r.image_png.map(|b| b.len()), r.from_self), (Some("한글"), Some(big.len()), true));
    let n = q.clipboard.change_count().unwrap();
    p.clipboard.write(&ClipContent { text: Some("비밀".into()), concealed: true, ..Default::default() }).unwrap();
    until("변경 횟수", || (q.clipboard.change_count().unwrap() > n).then_some(()));
    let r = q.clipboard.read().unwrap();
    assert!(r.concealed && r.text.is_none());

    // 떠 두었다가 되돌리기 (FR-LAU-066).
    let kept = ClipContent { text: Some("원래".into()), html: Some("<i>원래</i>".into()), ..Default::default() };
    q.clipboard.write(&kept).unwrap();
    let snap = q.clipboard.take_snapshot().unwrap();
    q.clipboard.write(&ClipContent { text: Some("잠깐".into()), transient: true, ..Default::default() }).unwrap();
    assert!(q.clipboard.formats().unwrap().transient);
    q.clipboard.restore(&snap).unwrap();
    let r = q.clipboard.read().unwrap();
    assert_eq!((r.text, r.html), (kept.text, kept.html));

    // 화면 읽기 (wlr-screencopy): 배율 2 디스플레이는 물리 픽셀로 온다 (FR-CAP-001, 026).
    assert!(p.capture.capabilities().is_available());
    let still = |id: &str, rect| {
        let t = CaptureTarget::Display { id: DisplayId(id.into()), rect };
        p.capture.still(&t, &CaptureOptions::default()).unwrap()
    };
    let i = still("HEADLESS-2", None);
    assert_eq!((i.w, i.h, i.scale), (1280, 720, 2.0));
    until("창 a가 찍힌다", || {
        let i = still("HEADLESS-1", Some(RectF::new(90.0, 70.0, 800.0, 600.0)));
        assert_eq!((i.w, i.h, i.scale), (800, 600, 1.0));
        let seen: std::collections::HashSet<[u8; 4]> = i.rgba.as_chunks::<4>().0.iter().copied().collect();
        (seen.len() > 1).then_some(())
    });
    assert!(p.capture.windows().unwrap().iter().any(|w| w.app_id == "org.test.a"));
    assert!(p.capture.pointer().is_err() && p.capture.pick().is_err());
    assert!(p.selection.read().unwrap().is_empty(), "Wayland의 선택은 복사 합성으로 읽는다");

    // 유휴: 컴포지터의 알림으로 안다.
    until("유휴", || (p.system_state.idle_seconds().unwrap() >= 1.0).then_some(()));

    // 포털도 데몬도 없으면 입력과 붙여넣기는 이유를 말한다.
    assert!(matches!(p.input.capabilities(), Capability::Blocked { .. }));
    assert!(!p.text.capabilities().is_available());
    std::thread::sleep(Duration::from_millis(50));
}

type Dict = std::collections::HashMap<String, zbus::zvariant::OwnedValue>;

/// 화면 공유 포털 흉내. 사용자가 고르는 창 대신 정해진 노드를 준다. PipeWire 연결은 진짜다.
struct Portal {
    node: std::sync::Arc<std::sync::atomic::AtomicU32>,
    at: std::sync::Arc<std::sync::atomic::AtomicI32>,
    asked: mpsc::Sender<(u32, u32)>,
}

impl Portal {
    async fn answer(
        &self,
        c: &zbus::Connection,
        h: &zbus::message::Header<'_>,
        o: &Dict,
        r: Dict,
    ) -> zbus::zvariant::OwnedObjectPath {
        let me = h.sender().unwrap().trim_start_matches(':').replace('.', "_");
        let t = <&str>::try_from(&o["handle_token"]).unwrap();
        let p = format!("/org/freedesktop/portal/desktop/request/{me}/{t}");
        let i = "org.freedesktop.portal.Request";
        c.emit_signal(None::<&str>, p.as_str(), i, "Response", &(0u32, r)).await.unwrap();
        p.try_into().unwrap()
    }
}

fn value<'a>(v: impl Into<zbus::zvariant::Value<'a>>) -> zbus::zvariant::OwnedValue {
    v.into().try_into().unwrap()
}

#[zbus::interface(name = "org.freedesktop.portal.ScreenCast")]
impl Portal {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        5
    }
    async fn create_session(
        &self,
        #[zbus(connection)] c: &zbus::Connection,
        #[zbus(header)] h: zbus::message::Header<'_>,
        o: Dict,
    ) -> zbus::zvariant::OwnedObjectPath {
        let r = Dict::from([("session_handle".into(), value("/org/test/session"))]);
        self.answer(c, &h, &o, r).await
    }
    async fn select_sources(
        &self,
        #[zbus(connection)] c: &zbus::Connection,
        #[zbus(header)] h: zbus::message::Header<'_>,
        _session: zbus::zvariant::OwnedObjectPath,
        o: Dict,
    ) -> zbus::zvariant::OwnedObjectPath {
        let n = |k: &str| u32::try_from(&o[k]).unwrap();
        self.asked.send((n("types"), n("cursor_mode"))).unwrap();
        self.answer(c, &h, &o, Dict::new()).await
    }
    async fn start(
        &self,
        #[zbus(connection)] c: &zbus::Connection,
        #[zbus(header)] h: zbus::message::Header<'_>,
        _session: zbus::zvariant::OwnedObjectPath,
        _parent: String,
        o: Dict,
    ) -> zbus::zvariant::OwnedObjectPath {
        let x = self.at.load(std::sync::atomic::Ordering::SeqCst);
        let s = Dict::from([("size".into(), value((1600i32, 900i32))), ("position".into(), value((x, 0i32)))]);
        self.answer(
            c,
            &h,
            &o,
            Dict::from([("streams".into(), value(vec![(self.node.load(std::sync::atomic::Ordering::SeqCst), s)]))]),
        )
        .await
    }
    async fn open_pipe_wire_remote(
        &self,
        _session: zbus::zvariant::OwnedObjectPath,
        _o: Dict,
    ) -> zbus::zvariant::OwnedFd {
        let p = std::path::Path::new(&std::env::var_os("XDG_RUNTIME_DIR").unwrap()).join("pipewire-0");
        let s = std::os::unix::net::UnixStream::connect(p).unwrap();
        std::os::fd::OwnedFd::from(s).into()
    }
}

/// 포털 흉내와 진짜 PipeWire로 화면 공유 녹화의 전 과정을 돌린다.
#[test]
fn fr_cap_050_055_records_through_the_screencast_portal() {
    if !inside("fr_cap_050_055_records_through_the_screencast_portal") {
        return;
    }
    let (bus, d) = (common::Bus::start(), dirs());
    let quiet = |c: &mut Command| {
        spawn(c.env("DBUS_SESSION_BUS_ADDRESS", &bus.address).stdout(Stdio::null()).stderr(Stdio::null()))
    };
    let _pw = quiet(&mut Command::new("pipewire"));
    let sock = std::path::Path::new(&std::env::var_os("XDG_RUNTIME_DIR").unwrap()).join("pipewire-0");
    until("PipeWire", || sock.exists().then_some(()));
    let _wp = quiet(Command::new("wireplumber").env("HOME", d.path()));
    // 왼쪽 반은 파랑, 오른쪽 반은 빨강.
    let src = "videotestsrc is-live=true pattern=red ! video/x-raw,format=BGRx,width=800,height=900,framerate=30/1 \
               ! videobox left=-800 fill=blue ! pipewiresink mode=provide \
               stream-properties=props,node.name=x-test-screen,media.class=Video/Source";
    // 받는 쪽이 떠나면 이 원본도 끝나므로 녹화마다 새로 띄운다.
    let play = || quiet(Command::new("gst-launch-1.0").arg("-q").args(src.split_whitespace()));
    let find = || {
        let o = Command::new("pw-cli").args(["ls", "Node"]).output().ok()?;
        let t = String::from_utf8_lossy(&o.stdout).into_owned();
        let head = &t[..t.find("x-test-screen")?];
        head[head.rfind("\tid ")? + 4..].split(',').next()?.parse::<u32>().ok()
    };
    let source = play();
    let node = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(until("노드", find)));
    let at = std::sync::Arc::new(std::sync::atomic::AtomicI32::new(0));
    let (asked, asks) = mpsc::channel();
    let server = bus.connect();
    let path = "/org/freedesktop/portal/desktop";
    server.object_server().at(path, Portal { node: node.clone(), at: at.clone(), asked }).unwrap();
    server.request_name("org.freedesktop.portal.Desktop").unwrap();

    let a = Some(bus.address.clone());
    let p = platform_with(&Session::detect(), Roots::under(d.path()), Buses::with(a.clone(), a));
    assert!(p.capture.record_capabilities().is_available());
    let spec = |target, name: &str| RecordSpec {
        target,
        options: CaptureOptions { cursor: true, ..Default::default() },
        path: d.path().join(name),
        codec: VideoCodec::H264,
        fps: 30,
        native_scale: true,
        system_audio: false,
        microphone: false,
        webcam: None,
        effects: false,
    };
    let area = |name| {
        let rect = Some(RectF::new(700.0, 100.0, 200.0, 120.0));
        spec(CaptureTarget::Display { id: DisplayId("HEADLESS-1".into()), rect }, name)
    };
    let s = area("a.mp4");
    let file = s.path.clone();
    let r = p.capture.record(s, Box::new(|_| {})).unwrap();
    assert_eq!(asks.recv().unwrap(), (1, 2), "화면만 고르게 하고 포인터를 넣는다");
    std::thread::sleep(Duration::from_millis(1200));
    r.stop().unwrap();
    let mut last = None;
    p.capture
        .video_frames(&file, 10, 4000, &mut |f| {
            last = Some(f);
            true
        })
        .unwrap();
    let f = last.unwrap();
    assert_eq!((f.w, f.h), (200, 120));
    let (l, r) = (f.get(40, 60), f.get(160, 60));
    assert!(l[2] > 180 && l[0] < 70 && r[0] > 180 && r[2] < 70, "고른 영역만 담긴다: {l:?} {r:?}");

    // 영역이 있는 화면이 아닌 다른 화면을 골랐으면 엉뚱한 곳을 녹화하지 않는다.
    at.store(1600, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(p.capture.record(area("b.mp4"), Box::new(|_| {})), Err(PalError::Rejected { .. })));

    drop(source);
    until("이전 노드가 없어진다", || find().is_none().then_some(()));
    let source = play();
    node.store(until("노드", find), std::sync::atomic::Ordering::SeqCst);
    // 창은 포털의 선택에 맡긴다. 공유가 끝나면 대상이 없어진 것으로 알린다.
    asks.recv().unwrap();
    let (tx, rx) = mpsc::channel();
    let s = spec(CaptureTarget::Window(1), "c.mp4");
    let file = s.path.clone();
    let r = p.capture.record(s, Box::new(move |e| drop(tx.send(e)))).unwrap();
    assert_eq!(asks.recv().unwrap(), (2, 2));
    std::thread::sleep(Duration::from_millis(1200));
    r.check();
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    let i = "org.freedesktop.portal.Session";
    server.emit_signal(None::<&str>, "/org/test/session", i, "Closed", &(Dict::new(),)).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    r.check();
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), RecordEvent::TargetGone);
    r.stop().unwrap();
    assert!(p.capture.video_info(&file).unwrap().duration_ms > 700);
    drop(source);
}
