mod common;

use std::sync::Arc;

use common::{Harness, wait_until};
use serde_json::json;
use x_core::{ArgValue, Invocation, ModuleFactory, ModuleInstance, Origin, RecoveryContext, RecoveryReason};
use x_i18n::{Catalog, Lang};
use x_mod_input::{InputModule, LEDGER_POINTER, SIGNAL_STATE, STATE_SAFETY};
use x_pal::DeviceClass;
use x_pal::input::{Decision, Key, Mods, RawEvent};
use x_pal_fake::Call;

fn wheel(dy: f32) -> RawEvent {
    RawEvent::Scroll { dx: 0.0, dy, continuous: false, device: DeviceClass::Mouse }
}

fn pad(dy: f32) -> RawEvent {
    RawEvent::Scroll { dx: 0.0, dy, continuous: true, device: DeviceClass::Trackpad }
}

async fn start(h: &Harness, cfg: &str) -> Arc<dyn ModuleInstance> {
    h.start(cfg).await
}

async fn run(m: &Arc<dyn ModuleInstance>, inv: Invocation) -> x_core::Done {
    m.handle(inv).await.expect("command")
}

fn state(h: &Harness) -> Option<serde_json::Value> {
    h.env.bus.get(SIGNAL_STATE)
}

#[test]
fn manifest_lists_spec_commands_with_strings() {
    let m = InputModule.manifest();
    let ids: Vec<_> = m.commands.iter().map(|c| c.id.as_str().to_string()).collect();
    for id in [
        "input.transform.toggle",
        "input.transform.resume",
        "input.smooth.toggle",
        "input.direction.set",
        "input.pointer.set",
        "input.scheme.toggle",
        "input.scheme.show",
        "input.exception.toggle",
        "input.device.list",
        "input.device.alias",
        "input.device.forget",
        "input.button.set",
    ] {
        assert!(ids.contains(&id.to_string()), "{id}");
    }
    assert!(matches!(m.load, x_core::LoadPolicy::Eager));
    let c = Catalog::builtin();
    for lang in Lang::ALL {
        assert!(c.has(lang, &m.title.key));
        for cmd in &m.commands {
            assert!(c.has(lang, &cmd.title.key), "{}", cmd.title.key);
            assert!(c.has(lang, &cmd.description.key), "{}", cmd.description.key);
            for a in &cmd.args {
                assert!(c.has(lang, &a.label.key), "{}", a.label.key);
            }
        }
    }
}

/// 모든 기본값은 OS 동작 그대로: 바꿀 것이 없으면 훅을 설치하지 않는다 (specs/07 §6, §8.1).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_config_installs_no_hook() {
    let h = Harness::new();
    let _m = start(&h, "").await;
    assert!(!h.env.input.installed());
    assert_eq!(state(&h), Some(json!("on")));
    assert_eq!(h.fake.inject(wheel(1.0), 10), Decision::Pass);
}

/// FR-INP-023: 값은 최종 방향이다. OS가 자연스러운 방향(macOS 기본 가정)이면
/// "standard"만 뒤집고 "natural"은 그대로 둔다. 트랙패드는 마우스 스킴의 영향을 받지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direction_inversion_is_final_direction() {
    let h = Harness::new();
    let cfg = r#"
[[scheme]]
name = "mouse"
if = { device-class = "mouse" }
scroll = { direction = "standard" }
"#;
    let m = start(&h, cfg).await;
    assert!(h.env.input.installed());
    assert_eq!(h.fake.inject(wheel(1.0), 10), Decision::ReplaceScroll { dx: 0.0, dy: -1.0 });
    assert_eq!(h.fake.inject(pad(3.0), 11), Decision::Pass);

    // natural로 바꾸면 OS와 같으므로 변환이 없다 → 훅 제거.
    run(
        &m,
        Invocation::new("input.direction.set", Origin::Palette)
            .with_arg("direction", ArgValue::Str("natural".into()))
            .with_arg("scheme", ArgValue::Str("mouse".into())),
    )
    .await;
    assert!(!h.env.input.installed());

    // OS가 표준 방향이라고 알려 주면 natural이 뒤집는다.
    let h2 = Harness::new();
    let _m2 = start(&h2, "os_natural = false\n[default.scroll]\ndirection = \"natural\"").await;
    assert_eq!(h2.fake.inject(wheel(1.0), 10), Decision::ReplaceScroll { dx: 0.0, dy: -1.0 });
    assert_eq!(h2.fake.inject(pad(2.0), 11), Decision::ReplaceScroll { dx: 0.0, dy: -2.0 });
}

/// FR-INP-033: 현재 앱을 예외에 넣으면 그 앱에서는 변환이 없다. 되돌리기로 원래대로.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_app_exception() {
    let h = Harness::new();
    let m = start(&h, "[default.scroll]\ndirection = \"standard\"\nspeed = 2.0").await;
    assert_eq!(h.fake.inject(wheel(1.0), 10), Decision::ReplaceScroll { dx: 0.0, dy: -2.0 });

    // 가짜 PAL의 활성 앱은 com.example.editor
    let done = run(&m, Invocation::new("input.exception.toggle", Origin::Palette)).await;
    assert_eq!(h.fake.inject(wheel(1.0), 20), Decision::Pass);

    // 다른 앱으로 바꾸면 다시 변환된다.
    let mut other = h.fake.with(|w| w.windows[&x_pal::WindowId(1)].clone());
    other.id = x_pal::WindowId(2);
    other.app_id = "com.example.other".into();
    h.fake.add_window(other);
    h.fake.focus_window(Some(x_pal::WindowId(2)));
    assert_eq!(h.fake.inject(wheel(1.0), 30), Decision::ReplaceScroll { dx: 0.0, dy: -2.0 });
    h.fake.focus_window(Some(x_pal::WindowId(1)));
    assert_eq!(h.fake.inject(wheel(1.0), 40), Decision::Pass);

    (done.undo.expect("undo").run)().await.unwrap();
    assert_eq!(h.fake.inject(wheel(1.0), 50), Decision::ReplaceScroll { dx: 0.0, dy: -2.0 });
}

/// FR-INP-024, 030: 휠 입력을 차단하고 합성 스레드가 나눠 내보낸 합이 요청한 거리와 같다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn smoothing_emits_synth_scroll_summing_to_request() {
    let h = Harness::new();
    let _m = start(&h, "[default.scroll]\nsmooth = true\nstep = 40\nduration_ms = 120").await;
    assert_eq!(h.fake.inject(wheel(2.0), 1_000), Decision::Block);
    let sum = || {
        h.fake
            .calls()
            .iter()
            .filter_map(|c| match c {
                Call::SynthScroll(dx, dy) => Some((*dx, *dy)),
                _ => None,
            })
            .fold((0.0, 0.0), |a, d| (a.0 + d.0, a.1 + d.1))
    };
    assert!(wait_until(|| sum().1 == 80.0).await, "sum = {:?}", sum());
    let n = h.fake.calls().iter().filter(|c| matches!(c, Call::SynthScroll(..))).count();
    assert!(n > 2, "여러 프레임에 나눠야 한다: {n}");
    assert_eq!(sum().0, 0.0);
    // 끝난 뒤에는 더 내보내지 않는다(합성 스레드는 잠든다).
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(sum().1, 80.0);
    // 트랙패드(연속 값)는 보간하지 않는다 (FR-INP-027).
    assert_eq!(h.fake.inject(pad(2.0), 500_000), Decision::ReplaceScroll { dx: 0.0, dy: 2.0 });
}

/// FR-INP-064, 045: 비상 해제 → 변환 중단, 포인터 원래대로, 상태 "bypassed" 유지. resume으로 복귀.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emergency_bypass_then_resume() {
    let h = Harness::new();
    let cfg = "[default.scroll]\ndirection = \"standard\"\n[default.pointer]\nspeed = 0.8";
    let m = start(&h, cfg).await;
    assert_eq!(h.fake.with(|w| w.pointer.speed), Some(0.8));
    assert_eq!(state(&h), Some(json!("on")));

    let shift = Mods::SHIFT;
    h.fake.inject(RawEvent::Modifier { key: Key::LeftShift, down: true, mods: shift }, 1);
    h.fake.inject(RawEvent::Modifier { key: Key::RightShift, down: true, mods: shift }, 2);
    assert_eq!(h.fake.inject(RawEvent::KeyDown { key: Key::Escape, mods: shift, repeat: false }, 3), Decision::Pass);

    assert!(wait_until(|| state(&h) == Some(json!("bypassed"))).await);
    assert!(h.env.input.bypassed());
    assert_eq!(h.fake.inject(wheel(1.0), 10), Decision::Pass);
    assert!(wait_until(|| h.fake.with(|w| w.pointer.speed) == Some(0.5)).await);
    assert_eq!(x_core::store::StateStore::get(h.store.as_ref(), "input", STATE_SAFETY), Some(json!("bypassed")));
    assert!(wait_until(|| !h.sink.huds.lock().is_empty()).await);
    let hud = h.sink.huds.lock()[0].clone();
    assert_eq!(hud.action.unwrap().command, "input.transform.resume");

    run(&m, Invocation::new("input.transform.resume", Origin::Hud)).await;
    assert!(!h.env.input.bypassed());
    assert_eq!(state(&h), Some(json!("on")));
    assert_eq!(h.fake.inject(wheel(1.0), 20), Decision::ReplaceScroll { dx: 0.0, dy: -1.0 });
    assert_eq!(h.fake.with(|w| w.pointer.speed), Some(0.8));
    assert_eq!(x_core::store::StateStore::get(h.store.as_ref(), "input", STATE_SAFETY), None);
}

/// FR-INP-063: 60초 안에 훅이 3번 끊기면 자동 차단. 재시작을 넘어 유지하고 resume으로만 풀린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_reinstalls_trip() {
    let h = Harness::new();
    let cfg = "[default.scroll]\ndirection = \"standard\"";
    let m = start(&h, cfg).await;
    assert!(h.env.input.installed());
    for i in 0..3 {
        h.fake.simulate_hook_reinstall(100 + i);
    }
    assert!(wait_until(|| state(&h) == Some(json!("tripped"))).await);
    assert!(!h.env.input.installed());
    assert!(h.env.input.bypassed(), "단축키와 창 드래그도 함께 멈춘다");
    assert_eq!(x_core::store::StateStore::get(h.store.as_ref(), "input", STATE_SAFETY), Some(json!("tripped")));
    assert!(wait_until(|| !h.sink.huds.lock().is_empty()).await);
    assert_eq!(h.sink.huds.lock()[0].action.as_ref().unwrap().command, "input.transform.resume");
    m.stop().await;

    // 재시작해도 멈춘 상태로 뜬다.
    let h2 = Harness::with(h.fake.clone(), h.store.clone());
    let m2 = start(&h2, cfg).await;
    assert_eq!(state(&h2), Some(json!("tripped")));
    assert!(!h2.env.input.installed());
    assert!(h2.env.input.bypassed());
    run(&m2, Invocation::new("input.transform.resume", Origin::Palette)).await;
    assert_eq!(state(&h2), Some(json!("on")));
    assert!(h2.env.input.installed());
    assert!(!h2.env.input.bypassed());
}

/// 두 번은 차단하지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_reinstalls_do_not_trip() {
    let h = Harness::new();
    let _m = start(&h, "[default.scroll]\ndirection = \"standard\"").await;
    h.fake.simulate_hook_reinstall(1);
    h.fake.simulate_hook_reinstall(2);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(state(&h), Some(json!("on")));
    assert!(h.env.input.installed());
}

/// FR-INP-045: 포인터를 바꾸기 전에 원래 값을 장부에 적고, recover()가 장부만으로 되돌린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pointer_recover_restores_original() {
    let h = Harness::new();
    let m = start(&h, "[default.pointer]\nspeed = 0.8\nacceleration = \"off\"").await;
    assert_eq!(h.fake.with(|w| w.pointer), x_pal::PointerValues { speed: Some(0.8), acceleration: Some(false) });
    let entries = x_core::store::Ledger::entries(h.store.as_ref(), "input");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, LEDGER_POINTER);

    // 같은 실행 중 다시 바꿔도 장부의 원래 값은 처음 값이다.
    run(&m, Invocation::new("input.pointer.set", Origin::Palette).with_arg("speed", ArgValue::Float(0.3))).await;
    assert_eq!(h.fake.with(|w| w.pointer.speed), Some(0.3));
    m.stop().await;

    let ctx = RecoveryContext {
        module: "input",
        platform: h.fake.platform(),
        ledger: h.store.clone(),
        state: h.store.clone(),
    };
    InputModule.recover(ctx, RecoveryReason::Disabled).await.unwrap();
    assert_eq!(h.fake.with(|w| w.pointer), x_pal::PointerValues { speed: Some(0.5), acceleration: Some(true) });
    assert!(x_core::store::Ledger::entries(h.store.as_ref(), "input").is_empty());
}

/// input.transform.toggle은 실행 상태만 바꾸고 되돌릴 수 있다. 끄면 포인터도 원래대로.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transform_toggle_and_undo() {
    let h = Harness::new();
    let m = start(&h, "[default.scroll]\ndirection = \"standard\"\n[default.pointer]\nspeed = 0.9").await;
    let done = run(&m, Invocation::new("input.transform.toggle", Origin::Palette)).await;
    assert_eq!(state(&h), Some(json!("off")));
    assert!(!h.env.input.installed());
    assert_eq!(h.fake.with(|w| w.pointer.speed), Some(0.5));
    (done.undo.unwrap().run)().await.unwrap();
    assert_eq!(state(&h), Some(json!("on")));
    assert!(h.env.input.installed());
    assert_eq!(h.fake.with(|w| w.pointer.speed), Some(0.9));
}

/// 스킴 켜고 끄기, 스킴 보기(FR-INP-009), 잘못된 이름.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scheme_toggle_and_show() {
    let h = Harness::new();
    let cfg = r#"
[[scheme]]
name = "mouse"
if = { device-class = "mouse" }
scroll = { direction = "standard", smooth = true }
"#;
    let m = start(&h, cfg).await;
    let shown = run(&m, Invocation::new("input.scheme.show", Origin::Palette)).await.result.unwrap();
    assert_eq!(shown["scroll"]["mouse"]["matched"], json!(["default", "mouse"]));
    assert_eq!(shown["scroll"]["mouse"]["origins"]["direction"], json!("mouse"));
    assert_eq!(shown["scroll"]["trackpad"]["matched"], json!(["default"]));

    run(&m, Invocation::new("input.scheme.toggle", Origin::Palette).with_arg("name", ArgValue::Str("mouse".into())))
        .await;
    assert!(!h.env.input.installed());
    let err = m
        .handle(Invocation::new("input.scheme.toggle", Origin::Palette).with_arg("name", ArgValue::Str("nope".into())))
        .await
        .unwrap_err();
    assert!(matches!(err, x_core::CommandError::InvalidArg { .. }));
}

/// input.mouse.connected 신호와 장치 목록.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_list_and_mouse_signal() {
    let h = Harness::new();
    h.fake.with(|w| {
        w.devices.push(x_pal::InputDevice {
            id: "m1".into(),
            class: DeviceClass::Mouse,
            vendor_id: Some(0x1234),
            product_id: Some(0xabcd),
            name: "Mouse".into(),
            builtin: false,
            serial: None,
        })
    });
    let m = start(&h, "").await;
    assert_eq!(h.env.bus.get(x_mod_input::SIGNAL_MOUSE), Some(json!(true)));
    let r = run(&m, Invocation::new("input.device.list", Origin::Cli)).await.result.unwrap();
    assert_eq!(r["devices"][0]["class"], json!("mouse"));
}

/// FR-INP-023: OS의 스크롤 방향을 실제로 읽는다. 자연스러운 스크롤을 끈 macOS에서도 방향이 맞다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_023_reads_os_direction() {
    let h = Harness::new();
    h.fake.with(|w| w.natural_scroll = Some(false));
    let _m = start(&h, "[default.scroll]\ndirection = \"natural\"").await;
    assert_eq!(h.fake.inject(wheel(1.0), 10), Decision::ReplaceScroll { dx: 0.0, dy: -1.0 });

    let h = Harness::new();
    h.fake.with(|w| w.natural_scroll = Some(false));
    let _m = start(&h, "[default.scroll]\ndirection = \"standard\"").await;
    assert!(!h.env.input.installed(), "OS와 같은 방향이면 변환이 없다");
}

/// FR-INP-045: 원래 값이 없던 포인터 설정은 없던 상태로 되돌린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_045_restores_absent_pointer_value() {
    let h = Harness::new();
    let absent = x_pal::PointerValues { speed: None, acceleration: None };
    h.fake.with(|w| w.pointer = absent);
    let m = start(&h, "[default.pointer]\nspeed = 0.8").await;
    assert_eq!(h.fake.with(|w| w.pointer.speed), Some(0.8));
    run(&m, Invocation::new("input.transform.toggle", Origin::Palette)).await;
    assert_eq!(h.fake.with(|w| w.pointer), absent);
}

fn cmd(id: &str, args: &[(&str, ArgValue)]) -> Invocation {
    args.iter().fold(Invocation::new(id, Origin::Palette), |i, (k, v)| i.with_arg(k, v.clone()))
}

fn s(v: &str) -> ArgValue {
    ArgValue::Str(v.into())
}

/// §5: 커맨드로 바꾼 값은 설정 파일에 적힌다. 뒤에 설정 창에서 바꾸면 그 값이 이긴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_040_commands_write_config_and_settings_win() {
    let h = Harness::new();
    let m = start(&h, "").await;
    let speed = || h.fake.with(|w| w.pointer.speed);
    let done = run(&m, cmd("input.pointer.set", &[("speed", ArgValue::Float(0.3))])).await;
    assert_eq!(speed(), Some(0.3));
    assert_eq!(h.invoker.config.lock()["default"]["pointer"]["speed"].as_float(), Some(0.3));
    assert!(x_core::store::StateStore::get(h.store.as_ref(), "input", "overlay").is_none());
    h.invoker.set("input.default.pointer.speed", "0.7").await;
    assert_eq!(speed(), Some(0.7), "설정 창의 값이 옛 커맨드 값에 가려지면 안 된다");
    (done.undo.unwrap().run)().await.unwrap();
    assert_eq!(h.invoker.config.lock()["default"]["pointer"]["speed"].as_str(), Some("system"));
    assert_eq!(speed(), Some(0.5));

    // 적지 못하면 값도 그대로이고 이유를 알린다.
    *h.invoker.reject.lock() = Some("input.default.pointer.acceleration");
    let both = cmd("input.pointer.set", &[("speed", ArgValue::Float(0.9)), ("acceleration", ArgValue::Bool(false))]);
    assert!(m.handle(both).await.is_err());
    assert_eq!(speed(), Some(0.5));
}

/// 스킴을 가리킨 커맨드는 그 스킴만 고친다. 프로필이 덮어쓰는 `scheme_enabled`가 있으면 그것을 고친다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_010_scheme_commands_write_config() {
    let h = Harness::new();
    let cfg = r#"
[[scheme]]
name = "사무실 1.0"
if = { device-class = "mouse" }
scroll = { speed = 2.0 }
[[scheme]]
name = "other"
if = { device-class = "trackpad" }
"#;
    let m = start(&h, cfg).await;
    let scheme = |i: usize| h.invoker.config.lock()["scheme"][i].clone();
    let name = ("name", s("사무실 1.0"));
    let done = run(&m, cmd("input.scheme.toggle", std::slice::from_ref(&name))).await;
    assert_eq!(scheme(0)["enabled"].as_bool(), Some(false));
    assert_eq!(scheme(0)["scroll"]["speed"].as_float(), Some(2.0));
    assert_eq!(scheme(1).get("enabled"), None);
    assert_eq!(h.fake.inject(wheel(1.0), 1), Decision::Pass);
    run(&m, cmd("input.smooth.toggle", &[("scheme", s("other")), ("on", ArgValue::Bool(true))])).await;
    (done.undo.unwrap().run)().await.unwrap();
    assert_eq!(scheme(0).get("enabled"), None);
    assert_eq!(scheme(1)["scroll"]["smooth"].as_bool(), Some(true), "뒤에 한 변경은 되돌리지 않는다");
    assert_eq!(h.fake.inject(wheel(1.0), 2), Decision::ReplaceScroll { dx: 0.0, dy: 2.0 });

    h.invoker.set("input.scheme_enabled", "{ \"사무실 1.0\" = true }").await;
    run(&m, cmd("input.scheme.toggle", &[name])).await;
    assert_eq!(h.invoker.config.lock()["scheme_enabled"]["사무실 1.0"].as_bool(), Some(false));
    assert_eq!(h.fake.inject(wheel(1.0), 3), Decision::Pass);
}

/// 내장 예외도 뺄 수 있고, 다른 내장 예외는 남는다. 되돌리면 내장 목록을 다시 쓴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_033_exceptions_are_written_to_config() {
    let h = Harness::new();
    let m = start(&h, "").await;
    let list = || h.invoker.config.lock()["exceptions"].as_array().unwrap().clone();
    run(&m, cmd("input.exception.toggle", &[("app", s("com.example.a"))])).await;
    assert_eq!(list(), [toml::Value::from("com.example.a")]);
    let done = run(&m, cmd("input.exception.toggle", &[("app", s("com.utmapp.UTM"))])).await;
    assert!(!list().contains(&"com.utmapp.UTM".into()));
    assert!(list().contains(&"com.vmware.fusion".into()) && list().contains(&"com.example.a".into()));
    assert_eq!(h.invoker.config.lock()["builtin_exceptions"].as_bool(), Some(false));
    (done.undo.unwrap().run)().await.unwrap();
    assert_eq!(list(), [toml::Value::from("com.example.a")]);
    assert_eq!(h.invoker.config.lock()["builtin_exceptions"].as_bool(), Some(true));
}

/// 예전 판이 상태 저장소에 둔 값은 설정 파일로 옮기고 지운다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_040_old_overlay_moves_to_config() {
    let h = Harness::new();
    let old = json!({ "default_pointer": { "speed": 0.3 }, "exceptions": { "com.example.a": true } });
    x_core::store::StateStore::set(h.store.as_ref(), "input", "overlay", old);
    let _m = start(&h, "").await;
    assert_eq!(h.fake.with(|w| w.pointer.speed), Some(0.3));
    let left = || x_core::store::StateStore::get(h.store.as_ref(), "input", "overlay");
    assert!(wait_until(|| left().is_none()).await);
    assert_eq!(h.invoker.config.lock()["default"]["pointer"]["speed"].as_float(), Some(0.3));
    assert_eq!(h.invoker.config.lock()["exceptions"][0].as_str(), Some("com.example.a"));
    h.invoker.set("input.default.pointer.speed", "0.7").await;
    assert_eq!(h.fake.with(|w| w.pointer.speed), Some(0.7));
}
