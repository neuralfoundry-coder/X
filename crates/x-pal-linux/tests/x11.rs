//! X11 PAL을 실제 X 서버(Xvfb)와 창 관리자(openbox) 위에서 시험한다.
#![cfg(target_os = "linux")]

mod common;

use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{XServer, dirs, put, until};
use x_pal::drag::{DragMsg, DragTable};
use x_pal::input::*;
use x_pal::*;
use x_pal_linux::{Buses, Compositor, DisplayServer, Roots, Session, platform_with};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

fn pal(s: &XServer, d: &tempfile::TempDir) -> Platform {
    let no = Some("unix:path=/nonexistent".to_string());
    let session = Session {
        server: DisplayServer::X11,
        compositor: Compositor::Other,
        display: Some(s.display.clone()),
        sway_socket: None,
    };
    platform_with(&session, Roots::under(d.path()), Buses::with(no.clone(), no))
}

/// 시험용 앱: 창 하나.
struct App {
    c: RustConnection,
    root: Window,
    w: Window,
}

impl App {
    fn open(s: &XServer, class: &str, r: Rect) -> Self {
        let (c, n) = x11rb::connect(Some(&s.display)).unwrap();
        let root = c.setup().roots[n].root;
        let w = c.generate_id().unwrap();
        let ev = EventMask::KEY_PRESS | EventMask::KEY_RELEASE | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE;
        let aux = CreateWindowAux::new().event_mask(ev).background_pixel(0xff_ffff);
        c.create_window(
            0,
            w,
            root,
            r.x as i16,
            r.y as i16,
            r.w as u16,
            r.h as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &aux,
        )
        .unwrap();
        c.change_property8(
            PropMode::REPLACE,
            w,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            format!("{class}\0{class}\0").as_bytes(),
        )
        .unwrap();
        c.map_window(w).unwrap();
        c.sync().unwrap();
        Self { c, root, w }
    }

    fn id(&self) -> WindowId {
        WindowId(self.w.into())
    }

    fn atom(&self, n: &str) -> u32 {
        self.c.intern_atom(false, n.as_bytes()).unwrap().reply().unwrap().atom
    }

    /// 창 관리자에게 상태 변경을 부탁한다.
    fn state(&self, on: bool, a: &str, b: Option<&str>) {
        let d = [u32::from(on), self.atom(a), b.map_or(0, |b| self.atom(b)), 1, 0];
        let e = ClientMessageEvent::new(32, self.w, self.atom("_NET_WM_STATE"), d);
        let m = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        self.c.send_event(false, self.root, m, e).unwrap();
        self.c.sync().unwrap();
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) {
        self.c.xtest_fake_input(kind, detail, 0, self.root, x, y, 0).unwrap();
        self.c.sync().unwrap();
        // 사람이 누르는 간격만큼 둔다.
        std::thread::sleep(Duration::from_millis(15));
    }
    fn key(&self, k: Key, down: bool) {
        let code = x_ipc::inputd::key_to_evdev(k).unwrap() as u8 + 8;
        self.fake(if down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT }, code, 0, 0);
    }
    fn tap(&self, keys: &[Key]) {
        keys.iter().for_each(|k| self.key(*k, true));
        keys.iter().rev().for_each(|k| self.key(*k, false));
    }
    fn move_to(&self, x: i16, y: i16) {
        self.fake(MOTION_NOTIFY_EVENT, 0, x, y);
    }
    fn button(&self, b: u8, down: bool) {
        self.fake(if down { BUTTON_PRESS_EVENT } else { BUTTON_RELEASE_EVENT }, b, 0, 0);
    }

    /// 앱이 지금까지 받은 키와 버튼: `(누름, 키 이름 또는 버튼)`.
    fn seen(&self) -> Vec<(bool, String)> {
        std::thread::sleep(Duration::from_millis(80));
        self.c.sync().unwrap();
        let key = |d: u8| x_ipc::inputd::evdev_to_key(u16::from(d) - 8).map_or("?".into(), Key::name);
        std::iter::from_fn(|| self.c.poll_for_event().unwrap())
            .filter_map(|e| match e {
                Event::KeyPress(k) => Some((true, key(k.detail))),
                Event::KeyRelease(k) => Some((false, key(k.detail))),
                Event::ButtonPress(b) => Some((true, format!("b{}", b.detail))),
                Event::ButtonRelease(b) => Some((false, format!("b{}", b.detail))),
                _ => None,
            })
            .collect()
    }

    fn focused(self, p: &Platform) -> Self {
        until("창 목록", || {
            // openbox는 시작하면서 읽어 둔 요청을 다음 이벤트가 올 때에야 처리한다. 하나를 보내 깨운다.
            self.state(false, "_NET_WM_STATE_ABOVE", None);
            p.windows.list().unwrap().into_iter().find(|w| w.id == self.id())
        });
        // 창 관리자가 고른 자리 대신 정한 자리에 둔다.
        p.windows.set_frame(self.id(), Rect::new(50, 50, 600, 400)).unwrap();
        until("자리", || (p.windows.get(self.id()).unwrap().frame.x == 50).then_some(()));
        p.windows.focus(self.id()).unwrap();
        until("포커스", || p.windows.focused().unwrap().filter(|w| w.id == self.id()));
        until("입력 포커스", || {
            (self.c.get_input_focus().unwrap().reply().unwrap().focus == self.w).then_some(())
        });
        self.seen();
        self
    }
}

#[test]
fn fr_win_displays_report_geometry_and_changes() {
    let (s, d) = (XServer::start(true), dirs());
    let p = pal(&s, &d);
    let v = p.displays.displays().unwrap();
    assert_eq!(v.len(), 1);
    assert_eq!((v[0].frame, v[0].primary, v[0].builtin), (Rect::new(0, 0, 1600, 900), true, false));
    assert!(v[0].frame.contains(&v[0].work_area) && v[0].work_area.w > 0);
    assert_eq!(p.displays.identities().unwrap().len(), 1);
    assert_eq!(p.displays.mirrored(), Ok(false));

    // 위쪽 막대가 자리를 예약하면 작업 영역이 준다.
    let (tx, rx) = mpsc::channel();
    p.displays.watch(Box::new(move |()| tx.send(()).unwrap_or(())));
    let bar = App::open(&s, "bar", Rect::new(0, 0, 1600, 30));
    let ty = bar.atom("_NET_WM_WINDOW_TYPE");
    bar.c.unmap_window(bar.w).unwrap();
    bar.c
        .change_property32(PropMode::REPLACE, bar.w, ty, AtomEnum::ATOM, &[bar.atom("_NET_WM_WINDOW_TYPE_DOCK")])
        .unwrap();
    let strut = bar.atom("_NET_WM_STRUT_PARTIAL");
    bar.c
        .change_property32(
            PropMode::REPLACE,
            bar.w,
            strut,
            AtomEnum::CARDINAL,
            &[0, 0, 30, 0, 0, 0, 0, 0, 0, 1599, 0, 0],
        )
        .unwrap();
    bar.c.map_window(bar.w).unwrap();
    bar.c.sync().unwrap();
    until("작업 영역", || {
        (p.displays.displays().unwrap()[0].work_area == Rect::new(0, 30, 1600, 870)).then_some(())
    });
    rx.recv_timeout(Duration::from_secs(5)).expect("작업 영역 변화 알림");
    // 막대는 배치할 창이 아니다.
    assert!(p.windows.list().unwrap().iter().all(|w| w.id != bar.id()));
}

#[test]
fn fr_win_move_resize_focus_and_list_with_a_real_window_manager() {
    let (s, d) = (XServer::start(true), dirs());
    put(
        &d,
        "share/applications/org.test.One.desktop",
        "[Desktop Entry]\nType=Application\nName=One\nExec=one\nStartupWMClass=one\n",
    );
    let p = pal(&s, &d);
    until("창 관리자", || p.windows.capabilities().is_available().then_some(()));
    let (tx, rx) = mpsc::channel();
    p.windows.watch(Box::new(move |e| drop(tx.send(e))));
    let a = App::open(&s, "one", Rect::new(50, 50, 400, 300)).focused(&p);
    let b = App::open(&s, "two", Rect::new(500, 50, 400, 300)).focused(&p);
    assert_eq!(p.windows.frontmost_app().unwrap().as_deref(), Some("two"));
    assert_eq!(p.windows.get(a.id()).unwrap().app_id, "org.test.One");
    let ids: Vec<_> = p.windows.list().unwrap().iter().map(|w| w.id).collect();
    assert_eq!(ids, [b.id(), a.id()], "위에 있는 창부터");

    // 테두리를 포함한 바깥 사각형이 요청과 정확히 같아야 한다.
    for want in [Rect::new(0, 0, 800, 900), Rect::new(800, 0, 800, 450), Rect::new(100, 100, 640, 480)] {
        p.windows.set_frame(a.id(), want).unwrap();
        until("이동", || (p.windows.get(a.id()).unwrap().frame == want).then_some(()));
    }
    // 최대화된 창도 옮긴다.
    a.state(true, "_NET_WM_STATE_MAXIMIZED_HORZ", Some("_NET_WM_STATE_MAXIMIZED_VERT"));
    until("최대화", || (p.windows.get(a.id()).unwrap().frame.w >= 1590).then_some(()));
    let want = Rect::new(200, 150, 700, 500);
    p.windows.set_frame(a.id(), want).unwrap();
    until("최대화 해제 뒤 이동", || (p.windows.get(a.id()).unwrap().frame == want).then_some(()));
    // 전체 화면은 거절한다.
    a.state(true, "_NET_WM_STATE_FULLSCREEN", None);
    until("전체 화면", || p.windows.get(a.id()).unwrap().fullscreen.then_some(()));
    assert!(matches!(p.windows.set_frame(a.id(), want), Err(PalError::Rejected { .. })));
    a.state(false, "_NET_WM_STATE_FULLSCREEN", None);

    p.windows.focus(a.id()).unwrap();
    until("포커스", || (p.windows.frontmost_app().unwrap().as_deref() == Some("org.test.One")).then_some(()));
    let gone = b.id();
    drop(b);
    until("닫힘", || (p.windows.get(gone) == Err(PalError::NotFound)).then_some(()));
    assert_eq!(p.windows.focus(gone), Err(PalError::NotFound));

    let mut seen = Vec::new();
    until("창 이벤트", || {
        seen.extend(rx.try_iter());
        let has = |e: &WindowEvent| seen.contains(e);
        (has(&WindowEvent::Created(a.id()))
            && has(&WindowEvent::Moved(a.id()))
            && has(&WindowEvent::Closed(gone))
            && has(&WindowEvent::AppActivated("org.test.One".into())))
        .then_some(())
    });
}

/// X의 팔레트는 창 관리자를 거치지 않고 키를 받는다. 그동안에도 사용자가 쓰던 창이 활성 창이다.
#[test]
fn fr_win_011_the_active_window_survives_our_unmanaged_windows() {
    let (s, d) = (XServer::start(true), dirs());
    let p = pal(&s, &d);
    let app = App::open(&s, "app", Rect::new(100, 100, 300, 200)).focused(&p);
    let (c, w) = (&app.c, app.c.generate_id().unwrap());
    let on = CreateWindowAux::new().override_redirect(1);
    c.create_window(0, w, app.root, 0, 0, 50, 50, 0, WindowClass::INPUT_OUTPUT, 0, &on).unwrap();
    c.map_window(w).unwrap();
    c.set_input_focus(InputFocus::PARENT, w, x11rb::CURRENT_TIME).unwrap();
    c.sync().unwrap();
    let active = || {
        let a = app.atom("_NET_ACTIVE_WINDOW");
        c.get_property(false, app.root, a, AtomEnum::ANY, 0, 1).unwrap().reply().unwrap().value32()?.next()
    };
    until("창 관리자가 활성 창을 지운다", || (active().unwrap_or(0) == 0).then_some(()));
    assert_eq!(p.windows.focused().unwrap().map(|w| w.id), Some(app.id()));
    // 그 창이 닫히면 아무것도 남지 않는다.
    c.destroy_window(app.id().0 as u32).unwrap();
    c.sync().unwrap();
    until("없다", || p.windows.focused().unwrap().is_none().then_some(()));
}

#[test]
fn windows_without_a_manager_are_unsupported() {
    let (s, d) = (XServer::start(false), dirs());
    let p = pal(&s, &d);
    assert!(matches!(p.windows.capabilities(), Capability::Unsupported { .. }));
}

/// 에이전트처럼 큐를 바로바로 비우는 소비자. 100 ms 넘게 두면 판정기가 변환을 멈춘다 (FR-INP-066).
struct Hook {
    rx: mpsc::Receiver<HookMsg>,
    shared: Arc<HookShared>,
}

impl Hook {
    fn install(p: &Platform, t: HookTable) -> Self {
        let shared = HookShared::new(t);
        let (tx, mut q) = hook_queue();
        let (out, rx) = mpsc::channel();
        let s = shared.clone();
        std::thread::spawn(move || {
            while !q.is_abandoned() {
                while let Ok(m) = q.pop() {
                    let _ = out.send(m);
                }
                s.mark_drained(monotonic_us());
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        p.input.install(HookCore::new(shared.clone(), tx, EmergencyCombo::BothShiftEsc)).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        Self { rx, shared }
    }
    fn set(&self, p: &Platform, f: impl Fn(&mut HookTable)) {
        let mut t = HookTable::clone(&self.shared.table.load());
        f(&mut t);
        self.shared.table.store(Arc::new(t));
        p.input.refresh();
        std::thread::sleep(Duration::from_millis(100));
    }
    fn got(&self) -> Vec<HookMsg> {
        std::thread::sleep(Duration::from_millis(80));
        self.rx.try_iter().collect()
    }
}

fn chord(mods: Mods, key: Key) -> Chord {
    Chord { mods, key }
}

#[test]
fn fr_cmd_hotkeys_block_only_the_chord_and_pass_the_rest() {
    let (s, d) = (XServer::start(true), dirs());
    let p = pal(&s, &d);
    until("창 관리자", || p.windows.capabilities().is_available().then_some(()));
    let app = App::open(&s, "app", Rect::new(50, 50, 400, 300)).focused(&p);
    let c = chord(Mods::CTRL | Mods::ALT, Key::Left);
    let h = Hook::install(&p, HookTable { hotkeys: [(c, 7)].into(), ..Default::default() });

    app.tap(&[Key::LeftCtrl, Key::LeftAlt, Key::Left]);
    assert_eq!(h.got(), [HookMsg::Hotkey { slot: 7, repeat: false }, HookMsg::HotkeyReleased { slot: 7 }]);
    assert!(app.seen().iter().all(|(_, k)| k != "Left"), "단축키는 앱에 가지 않는다");
    // 수식키가 다르면 앱이 받는다.
    app.tap(&[Key::LeftCtrl, Key::Left]);
    assert_eq!(h.got(), []);
    assert_eq!(app.seen().iter().filter(|(_, k)| k == "Left").count(), 2);
    // CapsLock이 켜져 있어도 된다.
    app.tap(&[Key::CapsLock]);
    app.tap(&[Key::LeftCtrl, Key::LeftAlt, Key::Left]);
    assert_eq!(h.got().len(), 2);
    app.tap(&[Key::CapsLock]);
    // 길게 누르면 반복으로 온다.
    [Key::LeftCtrl, Key::LeftAlt, Key::Left].iter().for_each(|k| app.key(*k, true));
    std::thread::sleep(Duration::from_millis(900));
    [Key::Left, Key::LeftAlt, Key::LeftCtrl].iter().for_each(|k| app.key(*k, false));
    let r = h.got();
    assert_eq!(r[0], HookMsg::Hotkey { slot: 7, repeat: false });
    assert!(r[1..r.len() - 1].iter().all(|m| *m == HookMsg::Hotkey { slot: 7, repeat: true }) && r.len() > 3, "{r:?}");
    assert_eq!(r.last(), Some(&HookMsg::HotkeyReleased { slot: 7 }));
    app.seen();

    // 활성 앱이 직접 받기로 한 조합은 앱에 되돌린다 (FR-CMD-024).
    h.set(&p, |t| t.passthrough = [(3, Some(c))].into());
    h.shared.set_active_app_slot(3);
    app.tap(&[Key::LeftCtrl, Key::LeftAlt, Key::Left]);
    assert_eq!(h.got(), []);
    assert!(app.seen().contains(&(true, "Left".into())));
    h.shared.set_active_app_slot(0);

    // 멈춤과 제거.
    h.set(&p, |t| t.hotkeys_paused = true);
    app.tap(&[Key::LeftCtrl, Key::LeftAlt, Key::Left]);
    assert!(h.got().is_empty() && app.seen().contains(&(true, "Left".into())));
    h.set(&p, |t| t.hotkeys_paused = false);
    p.input.uninstall();
    app.tap(&[Key::LeftCtrl, Key::LeftAlt, Key::Left]);
    assert!(h.got().is_empty() && app.seen().contains(&(true, "Left".into())));
    assert!(!p.input.installed());
}

#[test]
fn fr_cmd_018_sequences_take_the_second_key_or_give_it_back() {
    let (s, d) = (XServer::start(true), dirs());
    let p = pal(&s, &d);
    until("창 관리자", || p.windows.capabilities().is_available().then_some(()));
    let app = App::open(&s, "app", Rect::new(50, 50, 400, 300)).focused(&p);
    let first = chord(Mods::CTRL, Key::K);
    let h = Hook::install(
        &p,
        HookTable {
            sequences: [(first, 1)].into(),
            sequence_next: [((1, Key::W), 9)].into(),
            sequence_timeout_us: 600_000,
            ..Default::default()
        },
    );
    app.tap(&[Key::LeftCtrl, Key::K]);
    app.tap(&[Key::W]);
    assert_eq!(
        h.got(),
        [
            HookMsg::SequenceStart { prefix: 1 },
            HookMsg::Hotkey { slot: 9, repeat: false },
            HookMsg::HotkeyReleased { slot: 9 }
        ]
    );
    assert!(app.seen().iter().all(|(_, k)| k != "K" && k != "W"));
    // 다른 키면 앱이 그 키를 받는다.
    app.tap(&[Key::LeftCtrl, Key::K]);
    app.tap(&[Key::X]);
    assert_eq!(h.got(), [HookMsg::SequenceStart { prefix: 1 }]);
    assert!(app.seen().contains(&(true, "X".into())));
    // 시간이 지나면 평소대로 돌아온다.
    app.tap(&[Key::LeftCtrl, Key::K]);
    std::thread::sleep(Duration::from_millis(900));
    app.tap(&[Key::W]);
    assert_eq!(h.got(), [HookMsg::SequenceStart { prefix: 1 }]);
    assert!(app.seen().contains(&(true, "W".into())));
}

#[test]
fn fr_inp_064_emergency_combo_releases_every_grab() {
    let (s, d) = (XServer::start(true), dirs());
    let p = pal(&s, &d);
    until("창 관리자", || p.windows.capabilities().is_available().then_some(()));
    let app = App::open(&s, "app", Rect::new(50, 50, 400, 300)).focused(&p);
    let c = chord(Mods::ALT, Key::Space);
    let h = Hook::install(&p, HookTable { hotkeys: [(c, 1)].into(), ..Default::default() });
    app.tap(&[Key::LeftShift, Key::RightShift, Key::Escape]);
    assert_eq!(h.got(), [HookMsg::Bypassed]);
    assert!(h.shared.bypass.load(Ordering::Acquire));
    app.seen();
    app.tap(&[Key::LeftAlt, Key::J]);
    app.tap(&[Key::F9]);
    assert!(app.seen().contains(&(true, "F9".into())), "키보드가 멈추지 않는다");
    // 다른 프로그램이 같은 조합을 잡을 수 있으면 그랩이 정말 풀린 것이다.
    let code = x_ipc::inputd::key_to_evdev(Key::Space).unwrap() as u8 + 8;
    app.c.grab_key(false, app.root, ModMask::M1, code, GrabMode::ASYNC, GrabMode::ASYNC).unwrap().check().unwrap();
    app.c.ungrab_key(code, app.root, ModMask::M1).unwrap().check().unwrap();
    // 풀면 다시 잡는다.
    h.shared.bypass.store(false, Ordering::Release);
    p.input.refresh();
    std::thread::sleep(Duration::from_millis(100));
    app.tap(&[Key::LeftAlt, Key::Space]);
    assert_eq!(h.got().len(), 2);
}

#[test]
fn fr_inp_067_own_synthetic_keys_do_not_trigger_hotkeys() {
    let (s, d) = (XServer::start(true), dirs());
    let p = pal(&s, &d);
    until("창 관리자", || p.windows.capabilities().is_available().then_some(()));
    let app = App::open(&s, "app", Rect::new(50, 50, 400, 300)).focused(&p);
    let paste = chord(Mods::CTRL, Key::V);
    let h = Hook::install(&p, HookTable { hotkeys: [(paste, 1)].into(), ..Default::default() });
    p.text.paste().unwrap();
    assert_eq!(h.got(), []);
    let v = app.seen();
    assert!(v.contains(&(true, "V".into())) && v.contains(&(false, "V".into())), "{v:?}");
    app.tap(&[Key::LeftCtrl, Key::V]);
    assert_eq!(h.got().len(), 2);
    // 눌러 둔 합성 키는 한 번에 뗀다 (FR-INP-069).
    app.seen();
    p.input.synthesize_chord(chord(Mods::SHIFT, Key::B), true).unwrap();
    p.input.release_synthesized();
    let v = app.seen();
    for k in ["LeftShift", "B"] {
        assert!(v.contains(&(true, k.into())) && v.contains(&(false, k.into())), "{v:?}");
    }
    // 스크롤과 클릭 합성.
    app.move_to(200, 200);
    p.input.synthesize_scroll(0.0, 60.0).unwrap();
    p.input.synthesize_scroll(0.0, 20.0).unwrap();
    p.input.synthesize_click(3).unwrap();
    let v: Vec<_> = app.seen().into_iter().filter(|e| e.0).map(|e| e.1).collect();
    assert_eq!(v, ["b4", "b4", "b8"]);
}

#[test]
fn fr_win_033_055_drags_are_seen_and_modifier_drag_is_taken() {
    let (s, d) = (XServer::start(true), dirs());
    let p = pal(&s, &d);
    until("창 관리자", || p.windows.capabilities().is_available().then_some(()));
    let app = App::open(&s, "app", Rect::new(50, 50, 600, 400)).focused(&p);
    let m = Mods::CTRL | Mods::CMD;
    let h = Hook::install(
        &p,
        HookTable {
            drag: DragTable { candidate: true, modifier: Some(m), ..Default::default() },
            ..Default::default()
        },
    );
    app.move_to(200, 200);
    app.button(1, true);
    app.move_to(240, 200);
    app.button(1, false);
    let at = |x, y| x_pal::Point { x, y };
    assert_eq!(
        h.got(),
        [
            HookMsg::Drag(DragMsg::Candidate { start: at(200, 200), at: at(240, 200) }),
            HookMsg::Drag(DragMsg::End { at: at(240, 200) })
        ]
    );
    assert_eq!(app.seen(), [(true, "b1".into()), (false, "b1".into())], "평범한 드래그는 앱이 그대로 받는다");

    app.key(Key::LeftCtrl, true);
    app.key(Key::LeftCmd, true);
    app.button(1, true);
    app.move_to(300, 260);
    app.button(1, false);
    app.key(Key::LeftCmd, false);
    app.key(Key::LeftCtrl, false);
    let got = h.got();
    assert_eq!(got.first(), Some(&HookMsg::Drag(DragMsg::Grab { button: 0, at: at(240, 200) })));
    assert_eq!(got.last(), Some(&HookMsg::Drag(DragMsg::End { at: at(300, 260) })));
    assert!(got.contains(&HookMsg::Drag(DragMsg::Move { at: at(300, 260) })));
    assert!(app.seen().iter().all(|(_, k)| !k.starts_with('b')), "수식키 드래그의 버튼은 앱에 가지 않는다");

    // 드래그 중 Esc는 취소이고 앱에 가지 않는다 (FR-WIN-035).
    app.key(Key::LeftCtrl, true);
    app.key(Key::LeftCmd, true);
    app.button(1, true);
    app.tap(&[Key::Escape]);
    app.button(1, false);
    app.key(Key::LeftCmd, false);
    app.key(Key::LeftCtrl, false);
    assert!(h.got().contains(&HookMsg::Drag(DragMsg::Cancel)));
    assert!(app.seen().iter().all(|(_, k)| k != "Esc" && !k.starts_with('b')));
}

/// 창 관리자가 포인터를 잡고 창을 끄는 동안에도 누름·이동·뗌과 창의 이동이 보인다.
#[test]
fn fr_win_033_title_bar_drags_are_seen_while_the_window_manager_grabs() {
    let (s, d) = (XServer::start(true), dirs());
    let p = pal(&s, &d);
    until("창 관리자", || p.windows.capabilities().is_available().then_some(()));
    let app = App::open(&s, "app", Rect::new(300, 300, 400, 300)).focused(&p);
    let moved = Arc::new(Mutex::new(0));
    let (m, id) = (moved.clone(), app.id());
    p.windows.watch(Box::new(move |e| *m.lock().unwrap() += u32::from(e == WindowEvent::Moved(id))));
    let drag = DragTable { candidate: true, ..Default::default() };
    let h = Hook::install(&p, HookTable { drag, ..Default::default() });
    let f = p.windows.get(app.id()).unwrap().frame;
    let (x, y) = (f.x + 200, f.y + 8);
    app.move_to(x as i16, y as i16);
    app.button(1, true);
    (1..=5).for_each(|i| app.move_to((x + i * 10) as i16, y as i16));
    until("끄는 중의 이동", || (*moved.lock().unwrap() > 1).then_some(()));
    app.button(1, false);
    let got = h.got();
    let start = x_pal::Point { x, y };
    assert!(matches!(got[0], HookMsg::Drag(DragMsg::Candidate { start: s, .. }) if s == start), "{got:?}");
    assert_eq!(got.last(), Some(&HookMsg::Drag(DragMsg::End { at: x_pal::Point { x: x + 50, y } })));
    // 끌기 시작 거리를 빼는지는 창 관리자마다 다르다.
    assert!((p.windows.get(app.id()).unwrap().frame.x - f.x - 50).abs() <= 2);
}

#[test]
fn fr_inp_081_wheel_transforms_need_the_daemon() {
    let (s, d) = (XServer::start(false), dirs());
    let p = pal(&s, &d);
    assert!(p.input.capabilities().is_available(), "단축키는 된다");
    assert!(matches!(
        p.input.transform_capabilities(),
        Capability::Blocked { remedy: Remedy::InstallCompanion(Companion::InputDaemon), .. }
    ));
}

#[test]
fn fr_lau_070_clipboard_round_trips_between_real_clients() {
    let (s, d) = (XServer::start(true), dirs());
    // 서로 다른 두 프로세스를 흉내 낸다: 연결이 따로인 PAL 둘.
    let (a, b) = (pal(&s, &d), pal(&s, &d));
    assert_eq!(a.clipboard.read().unwrap(), ClipContent::default());
    let n = b.clipboard.change_count().unwrap();
    let c = ClipContent { text: Some("한글 text\n줄".into()), ..Default::default() };
    a.clipboard.write(&c).unwrap();
    until("변경 횟수", || (b.clipboard.change_count().unwrap() > n).then_some(()));
    let r = b.clipboard.read().unwrap();
    assert_eq!((r.text, r.from_self, r.concealed), (c.text.clone(), true, false));

    // 파일과 이미지, 한 번에 못 보내는 큰 내용 (INCR).
    let big = vec![7u8; 9 << 20];
    let c = ClipContent { files: vec!["/tmp/가 나.txt".into()], image_png: Some(big.clone()), ..Default::default() };
    b.clipboard.write(&c).unwrap();
    let r = a.clipboard.read().unwrap();
    assert_eq!(r.files, c.files);
    assert_eq!(r.image_png.map(|p| p == big), Some(true));

    // 숨김 항목은 내용을 읽지 않는다 (FR-LAU-074).
    a.clipboard.write(&ClipContent { text: Some("암호".into()), concealed: true, ..Default::default() }).unwrap();
    let r = b.clipboard.read().unwrap();
    assert!(r.concealed && r.text.is_none());
    drop(a);
}

#[test]
fn fr_pwr_019_idle_time_and_nudge() {
    let (s, d) = (XServer::start(true), dirs());
    let p = pal(&s, &d);
    let app = App::open(&s, "app", Rect::new(50, 50, 400, 300));
    app.move_to(300, 300);
    std::thread::sleep(Duration::from_millis(1200));
    assert!(p.system_state.idle_seconds().unwrap() >= 1.0);
    let (tx, rx) = mpsc::channel();
    p.system_state.on_next_activity(Box::new(move || tx.send(()).unwrap_or(()))).unwrap();
    p.system_state.nudge_pointer().unwrap();
    rx.recv_timeout(Duration::from_secs(3)).expect("다음 입력 알림");
    assert!(p.system_state.idle_seconds().unwrap() < 1.0);
    let at = app.c.query_pointer(app.root).unwrap().reply().unwrap();
    assert_eq!((at.root_x, at.root_y), (300, 300), "포인터는 제자리로 돌아온다");
}

#[test]
fn fr_lau_096_fr_cap_060_keys_are_copied_without_being_taken() {
    let (s, d) = (XServer::start(true), dirs());
    let p = pal(&s, &d);
    let app = App::open(&s, "app", Rect::new(50, 50, 400, 300)).focused(&p);
    let mut t = HookTable { key_copy: true, ..Default::default() };
    t.hotkeys.insert(chord(Mods::CTRL, Key::J), 3);
    let h = Hook::install(&p, t);
    let copies = |v: Vec<HookMsg>| -> Vec<(Mods, Key)> {
        v.into_iter()
            .filter_map(|m| if let HookMsg::Key { key, mods, .. } = m { Some((mods, key)) } else { None })
            .collect()
    };
    app.tap(&[Key::A]);
    app.tap(&[Key::LeftShift, Key::B]);
    assert_eq!(copies(h.got()), [(Mods::NONE, Key::A), (Mods::SHIFT, Key::B)]);
    assert_eq!(app.seen().iter().filter(|e| e.0).count(), 3, "앱도 모두 받는다");
    // 단축키로 잡은 키는 한 번만 온다.
    app.tap(&[Key::LeftCtrl, Key::J]);
    let v = h.got();
    assert!(v.iter().any(|m| matches!(m, HookMsg::Hotkey { slot: 3, .. })), "{v:?}");
    assert_eq!(copies(v), [(Mods::CTRL, Key::J)]);
    // X가 넣은 키는 사본이 아니다.
    p.text.tap(Key::C, 2).unwrap();
    assert!(copies(h.got()).is_empty());
    app.move_to(200, 200);
    app.button(1, true);
    app.button(1, false);
    app.button(4, true);
    app.button(4, false);
    assert_eq!(h.got().iter().filter(|m| **m == HookMsg::KeyReset).count(), 1, "클릭은 입력을 끊고 스크롤은 아니다");
    // 제외한 앱에서는 넘기지 않는다.
    h.shared.set_active_app_slot(9);
    h.set(&p, |t| {
        t.key_copy_excluded.insert(9);
    });
    app.tap(&[Key::A]);
    assert!(copies(h.got()).is_empty());
    // 녹화 관찰.
    h.shared.observe.store(true, Ordering::Relaxed);
    h.set(&p, |t| t.key_copy = false);
    app.tap(&[Key::LeftCtrl, Key::K]);
    app.button(3, true);
    app.button(3, false);
    let v = h.got();
    assert_eq!(v, [HookMsg::ObservedKey { key: Key::K, mods: Mods::CTRL }, HookMsg::ObservedClick]);
    p.input.uninstall();
}

/// 글 한 칸짜리 GTK 앱. 글이 바뀔 때마다 파일에 적는다.
fn entry(s: &XServer, d: &tempfile::TempDir, text: &str) -> (common::Proc, std::path::PathBuf) {
    let out = d.path().join("entry.txt");
    let py = format!(
        "import gi\ngi.require_version('Gtk','4.0')\nfrom gi.repository import Gtk\nout={:?}\n\
         def save(e,*a): open(out+'.t','w').write(e.get_text()); import os; os.rename(out+'.t',out)\n\
         def go(a):\n w=Gtk.ApplicationWindow(application=a,title='t'); e=Gtk.Entry(text={text:?}); w.set_child(e); \
         e.connect('changed',save); w.present(); e.grab_focus(); e.select_region(0,-1); save(e)\n\
         a=Gtk.Application(application_id='org.test.entry',flags=32)\na.connect('activate',go)\na.run()",
        out.to_str().unwrap()
    );
    let mut c = std::process::Command::new("python3");
    c.args(["-c", &py]).env("DISPLAY", &s.display).env("GDK_BACKEND", "x11").env("GSK_RENDERER", "cairo");
    c.env("GTK_A11Y", "none").env("GTK_IM_MODULE", "gtk-im-context-simple");
    (common::spawn(c.stderr(std::process::Stdio::null())), out)
}

#[test]
fn fr_lau_062_066_selection_copy_and_typing_in_a_real_app() {
    let (s, d) = (XServer::start(true), dirs());
    let p = pal(&s, &d);
    let (_app, out) = entry(&s, &d, "고른 글 text");
    until("창", || p.windows.focused().unwrap());
    // 접근성 대신 PRIMARY로 읽는다. 클립보드는 그대로다.
    let n = p.clipboard.change_count().unwrap();
    // GTK는 모두 고르기(Ctrl+A)를 PRIMARY로 내놓지 않는다. 그때는 모듈이 복사 합성으로 넘어간다.
    p.text.tap(Key::Home, 1).unwrap();
    let all = chord(Mods::SHIFT, Key::End);
    p.input.synthesize_chord(all, true).unwrap();
    p.input.synthesize_chord(all, false).unwrap();
    until("선택", || (p.selection.read().unwrap().text.as_deref() == Some("고른 글 text")).then_some(()));
    assert_eq!(p.clipboard.change_count().unwrap(), n);
    // 다른 앱이 앞에 있으면 남아 있는 선택을 쓰지 않는다.
    let other = App::open(&s, "other", Rect::new(500, 400, 200, 100)).focused(&p);
    assert!(p.selection.read().unwrap().is_empty());
    let first = p.windows.list().unwrap().into_iter().find(|w| w.id != other.id()).unwrap();
    p.windows.focus(first.id).unwrap();
    until("포커스", || (p.windows.focused().unwrap()?.id == first.id).then_some(()));

    // 복사 합성과 원래 클립보드 되돌리기 (FR-LAU-066).
    let before = ClipContent {
        text: Some("원래".into()),
        html: Some("<b>원래</b>".into()),
        rtf: Some(b"{\\rtf1 x}".to_vec()),
        ..Default::default()
    };
    p.clipboard.write(&before).unwrap();
    let snap = p.clipboard.take_snapshot().unwrap();
    let n = p.clipboard.change_count().unwrap();
    p.text.copy().unwrap();
    until("복사", || (p.clipboard.change_count().unwrap() != n).then_some(()));
    assert_eq!(p.clipboard.read().unwrap().text.as_deref(), Some("고른 글 text"));
    assert!(!p.clipboard.formats().unwrap().from_self);
    p.clipboard.restore(&snap).unwrap();
    let r = p.clipboard.read().unwrap();
    assert_eq!((r.text, r.html, r.rtf), (before.text, before.html, before.rtf));

    // 쓴 직후의 횟수로 자기가 쓴 것인지 가린다 (FR-LAU-074).
    p.clipboard.write(&ClipContent { text: Some("붙임".into()), transient: true, ..Default::default() }).unwrap();
    let n = p.clipboard.change_count().unwrap();
    let f = p.clipboard.formats().unwrap();
    assert!(f.from_self && f.transient && !f.concealed);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(p.clipboard.change_count().unwrap(), n, "횟수가 늦게 오르지 않는다");

    // 글자 넣기: 자판에 없는 글자, 한 번에 얹을 수 있는 것보다 많은 글자.
    let is = |want: &str| until(want, || (std::fs::read_to_string(&out).ok()? == want).then_some(()));
    let long = "한글 é→! Ab가나다라마바사아자차카타파하 xyz";
    p.text.type_text(long).unwrap();
    is(long);
    p.text.tap(Key::Backspace, 4).unwrap();
    is("한글 é→! Ab가나다라마바사아자차카타파하");
    p.text.tap(Key::Left, 1).unwrap();
    p.text.paste().unwrap();
    is("한글 é→! Ab가나다라마바사아자차카타파붙임하");
    // 빌려 쓴 키 번호는 돌려놓는다.
    let k = p.text.input_state().unwrap();
    assert_eq!((k.layout, k.secure), (InputLayout::Latin, false));
    // 빈 클립보드도 그대로 되돌린다.
    p.clipboard.restore(&ClipSnapshot::default()).unwrap();
    assert_eq!(p.clipboard.read().unwrap(), ClipContent::default());
}

#[test]
fn fr_cap_002_004_090_stills_of_displays_and_windows() {
    let (s, d) = (XServer::start(false), dirs());
    let p = pal(&s, &d);
    let open = |class: &str, r: Rect, color: u32, pid: u32| {
        let a = App::open(&s, class, r);
        a.c.change_property32(PropMode::REPLACE, a.w, a.atom("_NET_WM_PID"), AtomEnum::CARDINAL, &[pid]).unwrap();
        a.c.change_window_attributes(a.w, &ChangeWindowAttributesAux::new().background_pixel(color)).unwrap();
        a.c.clear_area(true, a.w, 0, 0, 0, 0).unwrap();
        a.c.sync().unwrap();
        a
    };
    let me = std::process::id();
    let red = open("red", Rect::new(100, 100, 300, 200), 0xff_0000, 1);
    let _green = open("green", Rect::new(200, 150, 300, 200), 0x00_ff00, 1);
    // X의 창이 두 창에 걸쳐 있다.
    let own = open("x", Rect::new(150, 120, 100, 100), 0x00_00ff, me);
    let id = p.displays.displays().unwrap()[0].id.clone();
    let o = CaptureOptions::default();
    let shot = |rect: Option<RectF>, o: &CaptureOptions| {
        p.capture.still(&CaptureTarget::Display { id: id.clone(), rect }, o).unwrap()
    };
    std::thread::sleep(Duration::from_millis(100));
    let i = shot(None, &o);
    assert_eq!((i.w, i.h), (1600, 900));
    let (r, g, b, k) = ([255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [0, 0, 0, 255]);
    assert_eq!((i.get(110, 110), i.get(300, 300), i.get(10, 10)), (r, g, k));
    // X의 창이 있던 자리에는 아래 창이 보인다 (FR-CAP-090).
    assert_eq!((i.get(160, 130), i.get(230, 200)), (r, g));
    // 고정 창은 남긴다 (FR-CAP-091).
    let i = shot(None, &CaptureOptions { keep_own: vec![own.w], ..Default::default() });
    assert_eq!(i.get(160, 130), b);
    // 영역은 전역 좌표다. 화면 밖은 잘린다.
    let i = shot(Some(RectF::new(390.0, 140.0, 20.0, 20.0)), &o);
    assert_eq!((i.w, i.h, i.get(0, 0), i.get(19, 19)), (20, 20, r, g));
    let edge = shot(Some(RectF::new(1590.0, 890.0, 50.0, 50.0)), &o);
    assert_eq!((edge.w, edge.h), (10, 10));
    // 포인터 (FR-CAP-092).
    red.c.xtest_fake_input(MOTION_NOTIFY_EVENT, 0, 0, red.root, 700, 500, 0).unwrap();
    red.c.sync().unwrap();
    assert_eq!(p.capture.pointer().unwrap(), x_pal::Point { x: 700, y: 500 });
    let near = Some(RectF::new(680.0, 480.0, 40.0, 40.0));
    let with = shot(near, &CaptureOptions { cursor: true, ..Default::default() });
    assert_ne!(with, shot(near, &o));
    // 가려진 창도 자기 내용으로 채운다 (FR-CAP-002).
    let w = p.capture.still(&CaptureTarget::Window(red.w), &o).unwrap();
    assert_eq!((w.w, w.h), (300, 200));
    assert!(w.rgba.as_chunks::<4>().0.iter().all(|c| *c == r));
    red.c.unmap_window(red.w).unwrap();
    red.c.sync().unwrap();
    assert_eq!(p.capture.still(&CaptureTarget::Window(red.w), &o), Err(PalError::NotFound));
}

/// 실제 X 서버의 영역과 창을 GStreamer로 녹화하고 다시 풀어 본다.
#[test]
fn fr_cap_050_055_records_an_area_and_a_moving_window() {
    let (srv, d) = (XServer::start(false), dirs());
    let p = pal(&srv, &d);
    assert!(p.capture.record_capabilities().is_available());
    let win = App::open(&srv, "red", Rect::new(100, 100, 300, 200));
    win.c.change_window_attributes(win.w, &ChangeWindowAttributesAux::new().background_pixel(0xff_0000)).unwrap();
    win.c.clear_area(true, win.w, 0, 0, 0, 0).unwrap();
    win.c.sync().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let t = tempfile::tempdir().unwrap();
    let id = p.displays.displays().unwrap()[0].id.clone();
    let spec = |target, name: &str| RecordSpec {
        target,
        options: CaptureOptions::default(),
        path: t.path().join(name),
        codec: VideoCodec::H264,
        fps: 30,
        native_scale: true,
        system_audio: false,
        microphone: false,
        webcam: None,
        effects: false,
    };
    let color = |path: &std::path::Path, x: u32, y: u32| {
        let mut last = None;
        p.capture
            .video_frames(path, 10, 4000, &mut |f| {
                last = Some(f.get(x, y));
                true
            })
            .unwrap();
        last.unwrap()
    };
    let red = |c: [u8; 4]| c[0] > 180 && c[1] < 70 && c[2] < 70;
    // 영역.
    let s =
        spec(CaptureTarget::Display { id: id.clone(), rect: Some(RectF::new(150.0, 150.0, 400.0, 300.0)) }, "area.mp4");
    let path = s.path.clone();
    let r = p.capture.record(s, Box::new(|_| {})).unwrap();
    std::thread::sleep(Duration::from_millis(1200));
    r.check();
    r.stop().unwrap();
    let i = p.capture.video_info(&path).unwrap();
    assert_eq!((i.w, i.h, i.audio_tracks), (400, 300, 0));
    assert!((800..2000).contains(&i.duration_ms), "{i:?}");
    assert!(red(color(&path, 100, 60)) && !red(color(&path, 380, 280)));
    // 창은 옮겨도 그 창만 담긴다. 닫히면 파일을 마무리하고 알린다.
    let s = spec(CaptureTarget::Window(win.w), "window.mp4");
    let path = s.path.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let r = p.capture.record(s, Box::new(move |e| drop(tx.send(e)))).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    win.c.configure_window(win.w, &ConfigureWindowAux::new().x(600).y(400)).unwrap();
    win.c.sync().unwrap();
    std::thread::sleep(Duration::from_millis(700));
    r.check();
    assert!(rx.try_recv().is_err());
    win.c.destroy_window(win.w).unwrap();
    win.c.sync().unwrap();
    let end = std::time::Instant::now() + Duration::from_secs(5);
    let got = loop {
        r.check();
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(e) => break e,
            Err(_) => assert!(std::time::Instant::now() < end),
        }
    };
    assert_eq!(got, RecordEvent::TargetGone);
    r.stop().unwrap();
    let i = p.capture.video_info(&path).unwrap();
    assert_eq!((i.w, i.h), (300, 200));
    assert!(red(color(&path, 150, 100)));
    // 카메라가 없으면 녹화를 시작하지 않는다.
    let mut s = spec(CaptureTarget::Display { id, rect: None }, "cam.mp4");
    s.webcam = Some(WebcamSpec { shape: WebcamShape::Circle, cx: 0.5, cy: 0.5, size: 0.2, mirror: true });
    assert!(matches!(p.capture.record(s, Box::new(|_| {})), Err(PalError::Unsupported { .. })));
}

#[test]
fn fr_cap_011_windows_are_listed_front_to_back_without_own() {
    let (s, d) = (XServer::start(true), dirs());
    let p = pal(&s, &d);
    let a = App::open(&s, "a", Rect::new(50, 50, 400, 300)).focused(&p);
    let own = App::open(&s, "x", Rect::new(80, 80, 200, 200)).focused(&p);
    let pid = [std::process::id()];
    own.c.change_property32(PropMode::REPLACE, own.w, own.atom("_NET_WM_PID"), AtomEnum::CARDINAL, &pid).unwrap();
    own.c.sync().unwrap();
    let b = App::open(&s, "b", Rect::new(200, 200, 300, 200)).focused(&p);
    let v = p.capture.windows().unwrap();
    assert_eq!(v.iter().map(|w| w.id).collect::<Vec<_>>(), [b.w, a.w]);
    assert_eq!(v[0].frame, p.windows.get(b.id()).unwrap().frame);
    // 창 관리자의 테두리도 창의 일부다.
    let i = p.capture.still(&CaptureTarget::Window(b.w), &CaptureOptions::default()).unwrap();
    assert_eq!((i.w as i32, i.h as i32), (v[0].frame.w, v[0].frame.h));
}

#[test]
fn fr_cap_065_067_text_and_codes_are_recognized() {
    let (s, d) = (XServer::start(false), dirs());
    let p = pal(&s, &d);
    let langs = p.capture.ocr_languages().unwrap();
    assert!(langs.contains(&"ko".into()) && langs.contains(&"en".into()), "{langs:?}");
    let spec = TextSpec {
        text: "화면 캡처 Hello World".into(),
        font: String::new(),
        size: 36.0,
        bold: false,
        color: [0, 0, 0, 255],
    };
    let img = p.capture.rasterize_text(&spec).unwrap();
    // 여백이 없으면 인식기가 첫 글자를 놓친다.
    let mut page = PixelImage::filled(img.w + 80, img.h + 80, 1.0, [255, 255, 255, 255]);
    for y in 0..img.h {
        for x in 0..img.w {
            let c = img.get(x, y);
            let v = 255 - c[3];
            page.set(x + 40, y + 40, [v, v, v, 255]);
        }
    }
    let v = p.capture.ocr(&page, &["ko".into(), "en".into()]).unwrap();
    let text: String = v.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join(" ");
    assert!(text.contains("Hello") && text.contains("화면"), "{text}");
    assert!(p.capture.ocr(&page, &["ja".into()]).is_err(), "자료가 없는 언어");
    assert!(p.capture.codes(&page).unwrap().is_empty());

    let png = include_bytes!("../../x-pal-macos/src/capture/testdata/qr.png");
    let mut r = png::Decoder::new(std::io::Cursor::new(&png[..]));
    r.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut r = r.read_info().unwrap();
    let mut b = vec![0; r.output_buffer_size().unwrap()];
    let i = r.next_frame(&mut b).unwrap();
    let n = b.len() / (i.width * i.height) as usize;
    let rgba = b.chunks(n).flat_map(|c| [c[0], c[0], c[0], 255]).collect();
    let v = p.capture.codes(&PixelImage { w: i.width, h: i.height, scale: 1.0, rgba }).unwrap();
    assert_eq!(v.len(), 1);
    assert!(v[0].kind == "qr" && !v[0].text.is_empty() && v[0].rect.w > 50.0, "{v:?}");
}
