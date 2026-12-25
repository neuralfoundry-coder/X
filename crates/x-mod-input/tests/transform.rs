//! 버튼·제스처·조건·장치와 안전 장치 (specs/07 FR-INP-005–069).

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{Harness, wait_until};
use parking_lot::Mutex;
use serde_json::json;
use x_core::bus::CoreEvent;
use x_core::store::Ledger;
use x_core::{ArgValue, CommandError, Invocation, ModuleFactory, ModuleInstance, Origin};
use x_mod_input::{InputModule, SIGNAL_STATE};
use x_pal::input::{Chord, Decision, EventMeta, EventOrigin, HookMsg, Key, Mods, MouseChord, RawEvent, device_key};
use x_pal::{Capability, DeviceClass, Display, DisplayId, InputDevice, PointerValues, Rect, SystemEvent, WindowId};
use x_pal_fake::{Call, Fake, Profile, input::Synth};

fn wheel(dy: f32) -> RawEvent {
    RawEvent::Scroll { dx: 0.0, dy, continuous: false, device: DeviceClass::Mouse }
}

fn button(button: u8, down: bool) -> RawEvent {
    RawEvent::MouseButton { button, down }
}

fn at(x: f32, y: f32) -> EventMeta {
    EventMeta { x, y, ..Default::default() }
}

fn device(id: &str, vp: (u16, u16), serial: Option<&str>) -> InputDevice {
    InputDevice {
        id: id.into(),
        class: DeviceClass::Mouse,
        vendor_id: Some(vp.0),
        product_id: Some(vp.1),
        name: id.into(),
        builtin: false,
        serial: serial.map(String::from),
    }
}

async fn start(h: &Harness, cfg: &str) -> Arc<dyn ModuleInstance> {
    InputModule.start(h.ctx("input", cfg)).await.expect("start")
}

fn cmd(id: &str, args: &[(&str, &str)]) -> Invocation {
    args.iter().fold(Invocation::new(id, Origin::Palette), |i, (k, v)| i.with_arg(k, ArgValue::Str(v.to_string())))
}

fn synth(h: &Harness) -> Vec<Synth> {
    h.fake.with(|w| w.input.synth.clone())
}

fn chord(mods: Mods, key: Key) -> Chord {
    Chord { mods, key }
}

/// FR-INP-050, 051: 뒤로는 ⌘[, 키 배정은 그 조합. 누름과 뗌이 짝을 이루고 원래 버튼은 막힌다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_050_051_back_and_custom_keys() {
    let h = Harness::new();
    let _m = start(&h, "[default.buttons]\nbutton4 = \"back\"\nmiddle = { keys = \"Mod+Tab\" }").await;
    for (b, c) in [(3, chord(Mods::CMD, Key::LeftBracket)), (2, chord(Mods::CMD, Key::Tab))] {
        h.fake.with(|w| w.input.synth.clear());
        assert_eq!(h.fake.inject(button(b, true), 1), Decision::Block);
        assert_eq!(h.fake.inject(button(b, false), 2), Decision::Block);
        let want = vec![Synth::Chord(c, true), Synth::Chord(c, false)];
        assert!(wait_until(|| synth(&h) == want).await, "{:?}", synth(&h));
    }
    // 배정하지 않은 버튼과 왼쪽 버튼은 그대로다.
    assert_eq!(h.fake.inject(button(4, true), 3), Decision::Pass);
    assert_eq!(h.fake.inject(button(0, true), 4), Decision::Pass);
}

/// FR-INP-052: 커맨드는 누를 때 부르고, hold는 뗄 때 끝을 알린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_052_command_press_and_hold() {
    let h = Harness::new();
    let released = Arc::new(Mutex::new(Vec::new()));
    let mut rx = h.env.bus.subscribe();
    let sink = released.clone();
    tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            if let CoreEvent::CommandReleased { command } = ev {
                sink.lock().push(command);
            }
        }
    });
    let cfg = "[default.buttons]\nbutton4 = { command = \"command.radial.show\", mode = \"hold\" }\n\
               button5 = { command = \"window.snap.maximize\", args = { gap = 4 } }";
    let _m = start(&h, cfg).await;
    let ids = || h.invoker.invoked.lock().iter().map(|i| i.command.0.clone()).collect::<Vec<_>>();
    h.fake.inject(button(3, true), 1);
    assert!(wait_until(|| ids() == ["command.radial.show"]).await);
    assert!(released.lock().is_empty());
    h.fake.inject(button(3, false), 2);
    assert!(wait_until(|| *released.lock() == ["command.radial.show"]).await);

    h.fake.inject(button(4, true), 3);
    h.fake.inject(button(4, false), 4);
    assert!(wait_until(|| ids().len() == 2).await);
    let inv = h.invoker.invoked.lock()[1].clone();
    assert_eq!((inv.origin, inv.args["gap"].clone()), (Origin::Hotkey, ArgValue::Int(4)));
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(released.lock().len(), 1, "press는 뗌을 알리지 않는다");
}

/// FR-INP-053: 비활성은 누름·뗌을 모두 막는다. 다른 버튼으로 바꾸면 이벤트의 버튼만 바뀐다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_053_disable_and_remap() {
    let h = Harness::new();
    let _m = start(&h, "[default.buttons]\nbutton4 = \"none\"\nbutton5 = \"middle\"").await;
    assert_eq!(h.fake.inject(button(3, true), 1), Decision::Block);
    assert_eq!(h.fake.inject(button(3, false), 2), Decision::Block);
    assert_eq!(h.fake.inject(button(4, true), 3), Decision::ReplaceButton { button: 2 });
    assert_eq!(h.fake.inject(RawEvent::ExtraButtonDrag { button: 4 }, 4), Decision::ReplaceButton { button: 2 });
    assert_eq!(h.fake.inject(button(4, false), 5), Decision::ReplaceButton { button: 2 });
}

/// FR-INP-055, 056: 임계 거리를 넘기면 방향별 동작이 한 번, 넘기지 않으면 원래 버튼.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_055_056_gesture() {
    let h = Harness::new();
    let cfg = "[default.gesture]\nbutton = \"button4\"\nup = { command = \"window.snap.maximize\" }\n\
               right = { keys = \"Mod+]\" }";
    let _m = start(&h, cfg).await;
    let drag = RawEvent::ExtraButtonDrag { button: 3 };
    let go = |x: f32, y: f32, t: u64| {
        assert_eq!(h.fake.inject_with(button(3, true), at(100.0, 100.0), t), Decision::Block);
        // 포인터는 계속 움직여야 하므로 끌기는 통과한다.
        assert_eq!(h.fake.inject_with(drag, at(100.0 + x, 100.0 + y), t + 1), Decision::Pass);
        h.fake.inject_with(drag, at(100.0 + 2.0 * x, 100.0 + 2.0 * y), t + 2);
        assert_eq!(h.fake.inject_with(button(3, false), at(100.0 + 2.0 * x, 100.0 + 2.0 * y), t + 3), Decision::Block);
    };
    go(3.0, -50.0, 10);
    assert!(wait_until(|| h.invoker.invoked.lock().len() == 1).await);
    assert_eq!(h.invoker.invoked.lock()[0].command.0, "window.snap.maximize");
    assert!(synth(&h).is_empty());

    let c = chord(Mods::CMD, Key::RightBracket);
    go(45.0, 5.0, 20);
    assert!(wait_until(|| synth(&h) == [Synth::Chord(c, true), Synth::Chord(c, false)]).await);

    // 배정하지 않은 방향은 아무 일도 없다. 임계 안에서 떼면 원래 클릭이다.
    go(-45.0, 5.0, 30);
    go(5.0, 5.0, 40);
    assert!(wait_until(|| synth(&h).last() == Some(&Synth::Click(3))).await);
    assert_eq!(synth(&h).len(), 3);
    assert_eq!(h.invoker.invoked.lock().len(), 1);
}

/// FR-INP-057(훅 부분): 수식키 + 버튼은 단축키로 온다. 입력 모듈이 꺼지면 멈춘다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_057_mouse_hotkey() {
    let h = Harness::new();
    let got = Arc::new(Mutex::new(Vec::new()));
    let sink = got.clone();
    h.env.input.subscribe(Arc::new(move |m| {
        if matches!(m, HookMsg::Hotkey { .. } | HookMsg::HotkeyReleased { .. }) {
            sink.lock().push(m);
        }
    }));
    let m = start(&h, "").await;
    let key = MouseChord { mods: Mods::CMD, button: 3 };
    h.env.input.set_mouse_hotkeys([(key, 7)].into()).unwrap();
    let meta = EventMeta { mods: Mods::CMD, ..Default::default() };
    assert_eq!(h.fake.inject_with(button(3, true), meta, 1), Decision::Block);
    assert_eq!(h.fake.inject(button(3, false), 2), Decision::Block);
    let want = [HookMsg::Hotkey { slot: 7, repeat: false }, HookMsg::HotkeyReleased { slot: 7 }];
    assert!(wait_until(|| *got.lock() == want).await);
    assert_eq!(h.fake.inject(button(3, true), 3), Decision::Pass, "수식키가 다르면 단축키가 아니다");
    m.stop().await;
    assert!(!h.env.input.installed());
}

/// FR-INP-031: 수식키 + 스크롤. 가로로 바꾸고, 빠르게 하고, 확대·축소는 ⌘= / ⌘-로 낸다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_031_modifier_scroll() {
    let h = Harness::new();
    let cfg = "[default.scroll.modifier]\nshift = \"horizontal\"\nalt = { fast = 5.0 }\nctrl = \"zoom\"";
    let _m = start(&h, cfg).await;
    let with = |mods| EventMeta { mods, ..Default::default() };
    assert_eq!(
        h.fake.inject_with(wheel(2.0), with(Mods::SHIFT), 1),
        Decision::RewriteScroll { dx: 2.0, dy: 0.0, clear: Mods::SHIFT }
    );
    assert_eq!(
        h.fake.inject_with(wheel(2.0), with(Mods::ALT), 2),
        Decision::RewriteScroll { dx: 0.0, dy: 10.0, clear: Mods::ALT }
    );
    assert_eq!(h.fake.inject_with(wheel(2.0), with(Mods::CMD), 3), Decision::Pass);
    assert_eq!(h.fake.inject_with(wheel(-2.0), with(Mods::CTRL), 4), Decision::Block);
    let c = chord(Mods::CMD, Key::Minus);
    let one = [Synth::Chord(c, true), Synth::Chord(c, false)];
    assert!(wait_until(|| synth(&h) == [one, one].concat()).await, "{:?}", synth(&h));
}

/// FR-INP-003, 005: 장치와 포인터가 있는 디스플레이로 규칙이 갈린다. 연결이 바뀌면 표를 다시 만든다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_003_005_device_and_display_conditions() {
    let h = Harness::new();
    let disp = |id: &str, x, builtin| {
        let frame = Rect::new(x, 0, 1000, 800);
        Display { id: DisplayId(id.into()), frame, work_area: frame, scale: 1.0, primary: builtin, builtin }
    };
    h.fake.set_displays(vec![disp("1", 0, true), disp("2", 1000, false)]);
    let cfg = "[[scheme]]\nname = \"dev\"\nif = { device = \"0001:0002\" }\nscroll = { speed = 2.0 }\n\
               [[scheme]]\nname = \"ext\"\nif = { display = \"external\" }\nscroll = { direction = \"standard\" }";
    let _m = start(&h, cfg).await;
    let scroll = |id: &str, x: f32| {
        let meta = EventMeta { device: device_key(id), x, y: 10.0, ..Default::default() };
        match h.fake.inject_with(wheel(1.0), meta, 1) {
            Decision::ReplaceScroll { dy, .. } => dy,
            _ => 1.0,
        }
    };
    assert_eq!((scroll("a", 10.0), scroll("a", 1010.0)), (1.0, -1.0));
    h.fake.set_devices(vec![device("a", (1, 2), None), device("b", (1, 3), None)]);
    assert!(wait_until(|| scroll("a", 10.0) == 2.0).await);
    assert_eq!((scroll("b", 10.0), scroll("a", 1010.0), scroll("b", 1010.0)), (1.0, -2.0, -1.0));
}

/// FR-INP-004, 043: 앱별 스크롤과 포인터 속도가 앱 전환 직후 바뀐다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_004_043_app_condition() {
    let h = Harness::new();
    let cfg = "[[scheme]]\nname = \"cad\"\nif = { app = \"com.example.cad\" }\n\
               scroll = { speed = 3.0 }\npointer = { speed = 0.2 }";
    let _m = start(&h, cfg).await;
    assert_eq!(h.fake.inject(wheel(1.0), 1), Decision::Pass);
    let mut other = h.fake.with(|w| w.windows[&WindowId(1)].clone());
    other.id = WindowId(2);
    other.app_id = "com.example.cad".into();
    h.fake.add_window(other);
    let t = std::time::Instant::now();
    h.fake.focus_window(Some(WindowId(2)));
    assert_eq!(h.fake.inject(wheel(1.0), 2), Decision::ReplaceScroll { dx: 0.0, dy: 3.0 });
    assert!(wait_until(|| h.fake.with(|w| w.pointer.speed) == Some(0.2)).await);
    assert!(t.elapsed() < Duration::from_millis(500));
    h.fake.focus_window(Some(WindowId(1)));
    assert!(wait_until(|| h.fake.with(|w| w.pointer.speed) == Some(0.5)).await);
}

/// FR-INP-042, 045: 장치별 속도. 장치마다 원래 값을 장부에 적고 되돌린다. 빠진 장치의 장부는 지운다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_042_per_device_pointer() {
    let h = Harness::new();
    h.fake.with(|w| w.devices = vec![device("a", (1, 2), None), device("b", (1, 3), None)]);
    let cfg =
        "[[scheme]]\nname = \"a\"\nif = { device = \"0001:0002\" }\npointer = { speed = 0.9, acceleration = \"off\" }";
    let m = start(&h, cfg).await;
    let of = |id: &str| h.fake.with(|w| w.input.device_pointer.get(id).copied());
    assert_eq!(of("a"), Some(PointerValues { speed: Some(0.9), acceleration: Some(false) }));
    assert_eq!((of("b"), h.fake.with(|w| w.pointer.speed)), (None, Some(0.5)));
    assert_eq!(h.store.entries("input")[0].kind, "pointer:a");

    m.handle(cmd("input.transform.toggle", &[])).await.unwrap();
    assert_eq!(of("a"), Some(PointerValues { speed: Some(0.5), acceleration: Some(true) }));
    assert!(h.store.entries("input").is_empty());

    m.handle(cmd("input.transform.toggle", &[])).await.unwrap();
    h.fake.set_devices(vec![device("b", (1, 3), None)]);
    assert!(wait_until(|| h.store.entries("input").is_empty()).await);
}

/// FR-INP-042, 044: 할 수 없는 OS에서는 이유를 남기고 나머지는 적용한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_042_044_unsupported_is_reported() {
    let h = Harness::with(Fake::new(Profile::Windows), Default::default());
    h.fake.set_capability("pointer.curve", Capability::unsupported("pal.pointer.curve"));
    h.fake.with(|w| w.devices = vec![device("a", (1, 2), None)]);
    let cfg = "[default.pointer]\nspeed = 0.8\nacceleration = \"curve\"\ncurve = [[0, 1], [10, 2]]\n\
               [[scheme]]\nname = \"a\"\nif = { device = \"0001:0002\" }\npointer = { speed = 0.9 }";
    let m = start(&h, cfg).await;
    assert_eq!(h.fake.with(|w| w.pointer.speed), Some(0.8));
    let shown = m.handle(cmd("input.scheme.show", &[])).await.unwrap().result.unwrap();
    assert_eq!(shown["pointer"]["notes"], json!(["pal.pointer.per_device", "pal.pointer.curve"]));
    assert!(h.fake.with(|w| w.input.curve.is_none()));
}

/// FR-INP-044: 곡선을 받는 플랫폼에서는 점을 넘기고, 끄면 지운다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_044_curve_applied_and_cleared() {
    let h = Harness::new();
    let m = start(&h, "[default.pointer]\nacceleration = \"curve\"\ncurve = [[0, 1], [10, 2.5]]").await;
    assert_eq!(h.fake.with(|w| w.input.curve.clone()), Some(vec![(0.0, 1.0), (10.0, 2.5)]));
    m.handle(cmd("input.transform.toggle", &[])).await.unwrap();
    assert_eq!(h.fake.with(|w| w.input.curve.clone()), None);
    assert!(h.store.entries("input").is_empty());
}

/// FR-INP-012: 별칭은 장치를 빼도 남고, 되돌릴 수 있다. 구분할 수 없는 같은 모델은 표시한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_012_device_alias_and_ambiguity() {
    let h = Harness::new();
    h.fake.with(|w| {
        w.devices = vec![device("p1", (1, 2), None), device("p2", (1, 2), None), device("q", (1, 3), Some("S"))]
    });
    let m = start(&h, "").await;
    let list = async || m.handle(cmd("input.device.list", &[])).await.unwrap().result.unwrap()["devices"].clone();
    let l = list().await;
    assert_eq!((&l[0]["ambiguous"], &l[2]["ambiguous"]), (&json!(true), &json!(false)));
    assert_eq!(l[2]["key"], json!("0001:0003:S"));

    let done = m.handle(cmd("input.device.alias", &[("device", "0001:0003:S"), ("alias", "책상")])).await.unwrap();
    h.fake.set_devices(Vec::new());
    let l = list().await;
    let q = l.as_array().unwrap().iter().find(|d| d["key"] == "0001:0003:S").unwrap().clone();
    assert_eq!((&q["alias"], &q["connected"]), (&json!("책상"), &json!(false)));
    (done.undo.unwrap().run)().await.unwrap();
    assert!(list().await.as_array().unwrap().iter().all(|d| d["alias"].is_null()));
    m.handle(cmd("input.device.forget", &[("device", "0001:0003:S")])).await.unwrap();
    for id in ["input.device.forget", "input.device.alias"] {
        let e = m.handle(cmd(id, &[("device", "0001:0003:S")])).await.unwrap_err();
        assert!(matches!(e, CommandError::InvalidArg { .. }));
    }
}

/// FR-INP-054: 커맨드로도 왼쪽 버튼·순환 매핑을 저장할 수 없다. 올바른 값은 적용되고 되돌려진다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_054_button_set_command() {
    let h = Harness::new();
    let m = start(&h, "[default.buttons]\nmiddle = \"button4\"").await;
    for (b, a) in [("left", "none"), ("right", "none"), ("button4", "middle"), ("button4", "nonsense")] {
        let e = m.handle(cmd("input.button.set", &[("button", b), ("action", a)])).await.unwrap_err();
        assert!(matches!(e, CommandError::InvalidArg { .. }), "{b} {a}");
    }
    let done = m.handle(cmd("input.button.set", &[("button", "button4"), ("action", "none")])).await.unwrap();
    assert_eq!(h.fake.inject(button(3, true), 1), Decision::Block);
    h.fake.inject(button(3, false), 2);
    (done.undo.unwrap().run)().await.unwrap();
    assert_eq!(h.fake.inject(button(3, true), 3), Decision::Pass);
}

/// FR-INP-010, §11: 잘못된 스킴은 건너뛰고 이유를 알린다. 기본 구획이 잘못되면 이전 표가 남는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_010_invalid_scheme_is_skipped_and_reported() {
    let h = Harness::new();
    let cfg = "[default.scroll]\nspeed = 2.0\n[[scheme]]\nname = \"bad\"\nbuttons = { left = \"none\" }\n\
               [[scheme]]\nname = \"ok\"\nscroll = { direction = \"standard\" }";
    let m = start(&h, cfg).await;
    let want = Decision::ReplaceScroll { dx: 0.0, dy: -2.0 };
    assert_eq!(h.fake.inject(wheel(1.0), 1), want);
    assert!(h.sink.huds.lock()[0].text.contains("bad"));
    assert_eq!(m.status()["invalid"][0]["field"], json!("buttons.left"));

    let bad: toml::Value = toml::from_str("[default.scroll]\nspeed = 99.0").unwrap();
    assert!(m.on_config_changed(&bad).await.is_err());
    assert_eq!(h.fake.inject(wheel(1.0), 2), want);
}

/// FR-INP-023: 실행 중에 OS의 스크롤 방향이 바뀌어도 최종 방향이 유지된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_023_follows_os_direction_change() {
    let h = Harness::new();
    h.fake.with(|w| w.natural_scroll = Some(true));
    let _m = start(&h, "[default.scroll]\ndirection = \"standard\"").await;
    assert!(h.env.input.installed());
    h.fake.set_natural_scroll(false);
    assert!(wait_until(|| !h.env.input.installed()).await);
    h.fake.set_natural_scroll(true);
    assert!(wait_until(|| h.env.input.installed()).await);
}

/// FR-INP-029: 앱 전환, 다른 창으로 이동, 버튼 누름, 장치 분리, 비상 해제는 남은 보간을 버린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_029_smoothing_is_cancelled() {
    let total = |h: &Harness| -> f64 {
        h.fake.calls().iter().map(|c| if let Call::SynthScroll(_, dy) = c { *dy } else { 0.0 }).sum()
    };
    for case in 0..5 {
        let h = Harness::new();
        h.fake.with(|w| {
            w.input.window_under_pointer = Some(1);
            w.devices = vec![device("a", (1, 2), None)];
        });
        let _m =
            start(&h, "[default.scroll]\nsmooth = true\nstep = 100\nduration_ms = 1000\neasing = \"linear\"").await;
        h.fake.inject(wheel(5.0), 1);
        assert!(wait_until(|| total(&h) > 0.0).await);
        match case {
            0 => h.fake.activate("com.example.other"),
            1 => h.fake.with(|w| w.input.window_under_pointer = Some(2)),
            2 => drop(h.fake.inject(button(0, true), 2)),
            3 => h.fake.set_devices(Vec::new()),
            _ => {
                for (key, t) in [(Key::LeftShift, 1), (Key::RightShift, 2)] {
                    h.fake.inject(RawEvent::Modifier { key, down: true, mods: Mods::SHIFT }, t);
                }
                h.fake.inject(RawEvent::KeyDown { key: Key::Escape, mods: Mods::SHIFT, repeat: false }, 3);
            }
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
        let sum = total(&h);
        assert!(sum < 500.0, "case {case}: {sum}");
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(total(&h), sum, "case {case}");
    }
}

/// FR-INP-028: 포인터가 있는 디스플레이의 프레임 간격으로 내보내고 첫 프레임부터 움직인다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_028_paced_by_display_refresh() {
    let count = async |frame_us: u64| {
        let h = Harness::new();
        h.fake.with(|w| w.input.frame_us = Some(frame_us));
        let _m = start(&h, "[default.scroll]\nsmooth = true\nstep = 200\nduration_ms = 400\neasing = \"linear\"").await;
        h.fake.inject(wheel(1.0), 1);
        let sum =
            || -> f64 { h.fake.calls().iter().map(|c| if let Call::SynthScroll(_, dy) = c { *dy } else { 0.0 }).sum() };
        assert!(wait_until(|| sum() == 200.0).await);
        h.fake.calls().iter().filter(|c| matches!(c, Call::SynthScroll(..))).count()
    };
    // 프레임보다 자주 내보내지 않는다. 시험 기계가 바쁘면 적을 수는 있다.
    let (slow, fast) = (count(50_000).await, count(8_333).await);
    assert!(slow <= 9, "{slow}");
    assert!(fast <= 50 && fast > slow, "{fast}");
}

/// §11: LinearMouse나 Mos가 함께 돌면 한 번 알린다. 변환이 없으면 알리지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warns_about_other_scroll_tools() {
    for (cfg, want) in [("[default.scroll]\nspeed = 2.0", true), ("", false)] {
        let h = Harness::new();
        h.fake.with(|w| {
            w.apps.push(x_pal::AppEntry {
                id: "com.lujjjh.LinearMouse".into(),
                name: "LinearMouse".into(),
                localized_names: Vec::new(),
                path: String::new(),
                running: true,
            })
        });
        let _m = start(&h, cfg).await;
        let told = h.sink.huds.lock().iter().filter(|h| h.text.contains("LinearMouse")).count();
        assert_eq!(told, want as usize);
    }
}

/// FR-INP-034: 전체 화면에서 끄기로 하면 변환을 멈추고, 나오면 다시 한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_034_fullscreen_off() {
    let h = Harness::new();
    let _m = start(&h, "fullscreen = \"off\"\n[default.scroll]\nspeed = 2.0").await;
    let transformed = || h.fake.inject(wheel(1.0), 1) != Decision::Pass;
    assert!(transformed());
    let mut full = h.fake.with(|w| w.windows[&WindowId(1)].clone());
    full.id = WindowId(2);
    full.fullscreen = true;
    h.fake.add_window(full);
    h.fake.focus_window(Some(WindowId(2)));
    assert!(wait_until(|| !transformed()).await);
    h.fake.focus_window(Some(WindowId(1)));
    assert!(wait_until(transformed).await);
}

/// FR-INP-062, §11: OS가 알리지 않고 끊은 훅은 깨어난 뒤 다시 설치하고 끊김으로 센다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_062_dead_hook_is_replaced_after_wake() {
    let h = Harness::new();
    let _m = start(&h, "[default.scroll]\nspeed = 2.0").await;
    let before = h.env.input.stats().reinstalls;
    h.fake.with(|w| w.input.hook_dead = true);
    h.fake.emit_system(SystemEvent::DidWake);
    assert!(wait_until(|| !h.fake.with(|w| w.input.hook_dead)).await);
    assert_eq!(h.env.input.stats().reinstalls, before + 1);
    assert_eq!(h.fake.inject(wheel(1.0), 1), Decision::ReplaceScroll { dx: 0.0, dy: 2.0 });
}

/// FR-INP-063: 풀고 나서 10분 안에 또 걸리면 진단을 권한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_063_second_trip_suggests_diagnosis() {
    let h = Harness::new();
    let m = start(&h, "[default.scroll]\nspeed = 2.0").await;
    let trip = async |n: usize| {
        for i in 0..3 {
            h.fake.simulate_hook_reinstall(100 + i);
        }
        assert!(wait_until(|| h.sink.huds.lock().len() == n).await);
        assert_eq!(h.env.bus.get(SIGNAL_STATE), Some(json!("tripped")));
    };
    trip(1).await;
    m.handle(cmd("input.transform.resume", &[])).await.unwrap();
    let n = h.sink.huds.lock().len();
    trip(n + 1).await;
    let huds = h.sink.huds.lock();
    assert_ne!(huds[0].text, huds.last().unwrap().text);
}

/// FR-INP-064, 069: 비상 해제, 장치 분리, 모듈 끄기에서 눌린 합성 키를 모두 뗀다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_069_held_keys_are_released() {
    for case in 0..3 {
        let h = Harness::new();
        h.fake.with(|w| w.devices = vec![device("a", (1, 2), None)]);
        let m = start(&h, "[default.buttons]\nbutton4 = { keys = \"Mod+Tab\" }").await;
        h.fake.inject(button(3, true), 1);
        let pressed = || h.fake.with(|w| w.input.pressed.len());
        assert!(wait_until(|| pressed() == 1).await);
        match case {
            0 => {
                for (key, t) in [(Key::LeftShift, 1), (Key::RightShift, 2)] {
                    h.fake.inject(RawEvent::Modifier { key, down: true, mods: Mods::SHIFT }, t);
                }
                h.fake.inject(RawEvent::KeyDown { key: Key::Escape, mods: Mods::SHIFT, repeat: false }, 3);
            }
            1 => h.fake.set_devices(Vec::new()),
            _ => m.stop().await,
        }
        assert!(wait_until(|| pressed() == 0).await, "case {case}");
    }
}

/// FR-INP-067, 068: 자기 합성과 다른 프로그램의 합성 입력은 변환하지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_067_068_synthetic_input_passes() {
    let h = Harness::new();
    let _m = start(&h, "[default.scroll]\nspeed = 2.0\n[default.buttons]\nmiddle = \"none\"").await;
    for origin in [EventOrigin::Own, EventOrigin::Foreign] {
        let meta = EventMeta { origin, ..Default::default() };
        for ev in [wheel(1.0), button(2, true), button(2, false)] {
            assert_eq!(h.fake.inject_with(ev, meta, 1), Decision::Pass, "{origin:?}");
        }
    }
    assert_eq!(h.fake.inject(button(2, true), 2), Decision::Block);
}

/// FR-INP-066: 합성 스레드가 밀리면 변환 없이 통과시킨다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_066_stalled_synth_passes_through() {
    let h = Harness::new();
    let _m = start(&h, "[default.scroll]\nspeed = 2.0").await;
    let shared = h.env.input.shared().clone();
    shared.synth_pending_us.store(1_000, Ordering::Release);
    assert_eq!(h.fake.inject(wheel(1.0), 50_000), Decision::ReplaceScroll { dx: 0.0, dy: 2.0 });
    assert_eq!(h.fake.inject(wheel(1.0), 200_000), Decision::Pass);
    shared.synth_drained();
    assert_eq!(h.fake.inject(wheel(1.0), 200_001), Decision::ReplaceScroll { dx: 0.0, dy: 2.0 });
}
