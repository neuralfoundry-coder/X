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
