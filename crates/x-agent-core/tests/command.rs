//! 커맨드 시스템 통합 테스트 (specs/10): 스크립트, 제어 API, 치트시트, 방사형 메뉴, 패널.

mod support;

#[cfg(unix)]
use std::time::Duration;

use serde_json::json;
use support::*;
use x_control::ControlClient;
use x_core::Origin;
#[cfg(unix)]
use x_core::{CommandError, OutcomeStatus};
#[cfg(unix)]
use x_pal::ProcessIdentity;
use x_pal::input::{Decision, Key, Mods, RawEvent};
use x_pal::{KeyLayout, WindowId};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::*;

/// 셸 스크립트를 쓰는 시험은 유닉스에서만 돈다. Windows에는 실행 권한과 `#!`가 없다.
#[cfg(unix)]
fn script(d: &x_config::Dirs, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let dir = d.config.join("scripts");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn press(f: &Fake, key: Key, mods: Mods) -> Decision {
    f.inject(RawEvent::KeyDown { key, mods, repeat: false }, x_pal::input::monotonic_us())
}

const MOD: fn() -> Mods = || Mods::CTRL | Mods::ALT;

/// FR-CMD-052: 처음에는 내용을 보여 주고 묻는다. 파일이 바뀌면 다시 묻는다.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_052_script_trust_follows_content() {
    let d = dirs("trust");
    script(&d, "hello.sh", "#!/bin/sh\n# x: title = 인사\n# x: output = clipboard\necho one\n");
    let r = start(Fake::new(Profile::Macos), d).await;
    let clip = || r.fake.with(|w| w.clipboard.text.clone());

    assert!(r.run("user.script.hello", json!({}), Origin::Palette).await.is_err());
    let s = r.rec.sheet();
    assert!(s.visible && s.code.as_deref().unwrap().contains("echo one"), "내용을 보여 준다");
    assert_eq!(clip(), None, "허용 전에는 실행하지 않는다");
    // 취소하면 다음에 다시 묻는다.
    r.button("script-trust", "cancel").await;
    assert!(r.run("user.script.hello", json!({}), Origin::Palette).await.is_err());
    r.button("script-trust", "trust").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(clip().as_deref(), Some("one"), "허용하면 이어서 실행한다");
    // 허용한 뒤에는 바로 실행된다. 명령줄에서도 같다.
    assert_eq!(r.run("user.script.hello", json!({}), Origin::Cli).await.unwrap().status, OutcomeStatus::Done);

    script(&r.dirs, "hello.sh", "#!/bin/sh\n# x: output = clipboard\necho two\n");
    assert!(r.run("user.script.hello", json!({}), Origin::Palette).await.is_err(), "바뀐 파일은 다시 묻는다");
    assert!(r.rec.sheet().code.unwrap().contains("echo two"));
    assert_eq!(clip().as_deref(), Some("one"));
    r.a.shutdown();
}

/// 확인 표식만으로는 스크립트를 신뢰한 것이 되지 않는다. 허용 창이 떠 있는 동안 바뀐 내용도 실행하지 않는다.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_052_confirm_is_not_trust() {
    let d = dirs("swap");
    script(&d, "a.sh", "#!/bin/sh\n# x: output = clipboard\necho safe\n");
    let r = start(Fake::new(Profile::Macos), d).await;
    let hud = r.run("user.script.a", json!({"__confirmed": true}), Origin::Hud).await;
    assert!(matches!(hud, Err(CommandError::Denied { .. })), "{hud:?}");
    script(&r.dirs, "a.sh", "#!/bin/sh\n# x: output = clipboard\necho evil\n");
    r.button("script-trust", "trust").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(r.fake.with(|w| w.clipboard.text.clone()), None);
    r.a.shutdown();
}

/// FR-CMD-050, 051: 검색·다시 읽기, 출력 방식, 실패 사유.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_051_script_outputs() {
    let d = dirs("outputs");
    script(&d, "full.sh", "#!/bin/sh\n# x: title = 전체 출력\n# x: output = palette\necho a; echo b\n");
    script(&d, "hud.sh", "#!/bin/sh\necho 한줄\n");
    script(&d, "none.sh", "#!/bin/sh\n# x: output = none\necho 안보임\n");
    script(&d, "bad.sh", "#!/bin/sh\necho 이유 >&2; exit 4\n");
    let r = start(Fake::new(Profile::Macos), d).await;
    for n in ["full", "hud", "none", "bad"] {
        let id = format!("user.script.{n}");
        let _ = r.run(&id, json!({}), Origin::Cli).await;
        r.button("script-trust", "trust").await;
    }
    r.run("user.script.full", json!({}), Origin::Palette).await.unwrap();
    let s = r.rec.sheet();
    assert_eq!((s.id.as_str(), s.code.as_deref()), ("script-output", Some("a\nb")));
    r.run("user.script.hud", json!({}), Origin::Hotkey).await.unwrap();
    assert_eq!(r.rec.hud().text, "한줄");
    r.run("user.script.none", json!({}), Origin::Hotkey).await.unwrap();
    assert!(!r.rec.huds.lock().iter().any(|h| h.text.contains("안보임")));
    let e = r.run("user.script.bad", json!({}), Origin::Hotkey).await.unwrap_err();
    assert_eq!(e.message().key, "command.script.failed");
    assert!(r.rec.hud().text.contains("이유") && r.rec.hud().text.contains('4'));
    // 새 파일은 다시 읽으면 나타난다.
    script(&r.dirs, "later.sh", "#!/bin/sh\n");
    let o = r.run("command.script.reload", json!({}), Origin::Cli).await.unwrap();
    assert_eq!(o.result.unwrap()["count"], 5);
    assert!(r.a.dispatcher().registry().get(&"user.script.later".into()).is_some());
    r.a.shutdown();
}

/// FR-CMD-034, 045: 제어 API의 진행 알림과 취소, 모르는 클라이언트의 승인.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_034_045_control_api() {
    let d = dirs("api");
    script(&d, "slow.sh", "#!/bin/sh\nsleep 20\n");
    let me = std::process::id() as i32;
    let fake = Fake::new(Profile::Macos);
    let as_cli = |own_cli| ProcessIdentity { path: "/Applications/Other.app/other".into(), own_cli };
    fake.with(|w| w.host.processes.insert(me, as_cli(true)));
    let r = start_with(fake, d, |o| o.control_api = true).await;
    let sock = r.dirs.control_socket();
    let call = |method: &'static str, p: serde_json::Value| {
        let sock = sock.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                let mut n = Vec::new();
                let r = ControlClient::connect(&sock).unwrap().call_with(method, p, |x| n.push(x));
                (r, n)
            })
            .await
            .unwrap()
        }
    };
    let _ = call("command.run", json!({"id": "user.script.slow"})).await;
    r.button("script-trust", "trust").await;
    let job = tokio::spawn(call("command.run", json!({"id": "user.script.slow"})));
    tokio::time::sleep(Duration::from_millis(400)).await;
    let run = r.a.dispatcher().active_runs()[0].run;
    let (c, _) = call("command.cancel", json!({ "run": run })).await;
    assert_eq!(c.unwrap()["cancelled"], true);
    let (res, notes) = job.await.unwrap();
    assert!(res.is_err());
    assert_eq!((notes[0].method.as_str(), &notes[0].params["run"]), ("progress", &json!(run)));

    // 다른 프로그램: OS 권한을 쓰는 커맨드는 HUD로 승인을 받는다.
    let snap = json!({"id": "window.snap.left-half"});
    assert!(call("command.run", snap.clone()).await.0.is_ok(), "xctl은 바로 실행");
    r.fake.with(|w| w.host.processes.insert(me, as_cli(false)));
    assert!(call("command.run", snap.clone()).await.0.is_err());
    let hud = r.rec.hud();
    assert!(hud.text.contains("/Applications/Other.app/other"), "{}", hud.text);
    let always = hud.secondary.expect("항상 허용");
    r.run(&always.command, serde_json::from_str(&always.args_json).unwrap(), Origin::Hud).await.unwrap();
    assert!(call("command.run", snap.clone()).await.0.is_ok(), "허용한 뒤에는 바로 실행");
    // 확인하지 못한 상대에게는 "항상 허용"을 주지 않는다.
    r.fake.with(|w| w.host.processes.clear());
    assert!(call("command.run", snap).await.0.is_err());
    assert!(r.rec.hud().secondary.is_none());
    r.a.shutdown();
}

/// FR-CMD-026: 유효한 단축키만, 검색해서, 고르면 실행된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_026_cheatsheet() {
    let d = dirs("cheat");
    std::fs::write(d.config.join("config.toml"), "[monitor]\nenabled = false\n").unwrap();
    std::fs::write(d.config.join("keymap.toml"), "[chords]\n\"Mod+W\" = { L = \"window.snap.left-half\" }\n").unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    r.run("command.keymap.show", json!({}), Origin::Hotkey).await.unwrap();
    let vm: CheatSheetVm = r.rec.view_of(VIEW_CHEATSHEET).unwrap();
    let rows: Vec<_> = vm.groups.iter().flat_map(|g| &g.rows).collect();
    assert!(rows.iter().any(|x| x.command == "window.snap.left-half" && x.keys == "⌃⌥←"));
    assert!(rows.iter().any(|x| x.command == "window.snap.left-half" && x.keys == "⌃⌥W L"), "순차 단축키");
    assert!(!rows.iter().any(|x| x.command.starts_with("monitor.")), "꺼진 모듈의 단축키는 뺀다");
    r.intent(json!({"view": "cheatsheet_search", "text": "왼쪽 절반"})).await;
    let vm: CheatSheetVm = r.rec.view_of(VIEW_CHEATSHEET).unwrap();
    assert!(!vm.groups.is_empty() && vm.groups.iter().flat_map(|g| &g.rows).all(|x| x.title.contains("왼쪽")));
    r.intent(json!({"view": "cheatsheet_run", "command": "window.snap.left-half"})).await;
    let vm: CheatSheetVm = r.rec.view_of(VIEW_CHEATSHEET).unwrap();
    assert!(!vm.visible);
    assert_eq!(r.fake.frame(WindowId(1)).w, x_pal_fake::MAIN_WORK.w / 2);
    r.a.shutdown();
}

/// FR-CMD-016: 방향을 가리키고 놓으면 실행, 가운데에서 놓으면 취소.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_016_radial_menu() {
    let d = dirs("radial");
    std::fs::write(
        d.config.join("config.toml"),
        "[[command.radial]]\nname = \"tools\"\nitems = { left = \"window.snap.left-half\", right = { command = \"power.awake.start\", args = { duration = \"1h\" } } }\n",
    )
    .unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    let before = r.fake.frame(WindowId(1));
    let open = || r.run("command.radial.show", json!({"menu": "tools"}), Origin::Hotkey);
    open().await.unwrap();
    let radial = || r.rec.view_of::<overlay::RadialVm>(overlay::kind::RADIAL).unwrap();
    // 오른쪽에서 시계 방향: 0은 오른쪽, 4는 왼쪽.
    let on: Vec<_> = radial().items.iter().enumerate().filter(|(_, i)| i.enabled).map(|(n, _)| n).collect();
    assert_eq!((on, radial().hold), (vec![0, 4], true));
    let choose = async |g: u64, item: Option<u8>| {
        let args = item.map_or(json!({"generation": g}), |i| json!({"generation": g, "item": i}));
        r.run("command.radial.choose", args, Origin::Hud).await.unwrap();
        settle().await;
    };
    choose(radial().generation, None).await;
    assert!(!radial().visible);
    assert_eq!(r.fake.frame(WindowId(1)), before, "가운데에서 놓으면 취소");
    open().await.unwrap();
    choose(radial().generation - 1, Some(4)).await;
    assert_eq!(r.fake.frame(WindowId(1)), before, "지난 메뉴의 답은 버린다");
    choose(radial().generation, Some(4)).await;
    assert_ne!(r.fake.frame(WindowId(1)), before);
    let e = r.run("command.radial.show", json!({"menu": "none"}), Origin::Hotkey).await.unwrap_err();
    assert_eq!(e.message().key, "command.radial.none");
    r.a.shutdown();
}

/// FR-CMD-062–064, 066: 타일 구성, 검색, 보일 때만 갱신, 아이콘이 없으면 작은 창.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_062_063_064_066_panel() {
    let r = start(Fake::new(Profile::Macos), dirs("panel")).await;
    let ids = |vm: &PanelVm| vm.tiles.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
    let shown = r.rec.panels.lock().len();
    r.run("power.awake.toggle", json!({}), Origin::Hotkey).await.unwrap();
    settle().await;
    assert_eq!(r.rec.panels.lock().len(), shown, "닫혀 있으면 갱신을 보내지 않는다");

    r.run("command.panel.toggle", json!({}), Origin::Hotkey).await.unwrap();
    settle().await;
    let vm = r.rec.panel_vm();
    assert!(vm.visible && !vm.as_window && ids(&vm).contains(&"power.awake".to_string()));
    assert!(!ids(&vm).contains(&"settings".to_string()), "위쪽 버튼과 겹치는 타일은 처음에 보이지 않는다");
    assert!(vm.available.iter().any(|(id, _)| id == "settings"));
    // 할 일이 없는 압축과 입력 변환은 처음에 보이지 않는다. 더할 수는 있다.
    for quiet in ["archive", "input.transform"] {
        assert!(!ids(&vm).contains(&quiet.to_string()), "{quiet}");
    }
    assert!(vm.available.iter().any(|(id, _)| id == "input.transform"));
    let n = r.rec.panels.lock().len();
    r.run("power.awake.toggle", json!({}), Origin::Hotkey).await.unwrap();
    settle().await;
    assert!(r.rec.panels.lock().len() > n, "열려 있으면 갱신한다");

    // 빼고, 옮기고, 다시 더한다. 구성은 파일에 남는다.
    r.intent(json!({"view": "panel_tile_remove", "id": "power.awake"})).await;
    let vm = r.rec.panel_vm();
    assert!(!ids(&vm).contains(&"power.awake".to_string()));
    assert!(vm.available.iter().any(|(id, _)| id == "power.awake"));
    r.intent(json!({"view": "panel_tile_move", "id": "settings", "before": ids(&vm)[0]})).await;
    assert_eq!(ids(&r.rec.panel_vm())[0], "settings");
    r.intent(json!({"view": "panel_tile_add", "id": "power.awake"})).await;
    assert_eq!(ids(&r.rec.panel_vm()).last().unwrap(), "power.awake");
    assert!(r.config_text("config.toml").contains("\"launcher.clipboard\""), "보이지 않는 타일도 구성에 남는다");

    r.intent(json!({"view": "panel_search", "text": "왼쪽 절반"})).await;
    let vm = r.rec.panel_vm();
    assert_eq!(vm.results[0].id, "window.snap.left-half");
    r.intent(json!({"view": "panel_run", "command": "window.snap.left-half"})).await;
    assert!(!r.rec.panel_vm().visible);
    assert_eq!(r.fake.frame(WindowId(1)).w, x_pal_fake::MAIN_WORK.w / 2);

    r.intent(json!({"intent": "status_icon", "visible": false})).await;
    r.run("command.panel.toggle", json!({}), Origin::Hotkey).await.unwrap();
    let vm = r.rec.panel_vm();
    assert!(vm.visible && vm.as_window && vm.query.is_empty(), "다시 열면 검색은 비어 있다");
    r.a.shutdown();
}

/// 전체 화면 앱에서만 단축키를 멈추고, 사용자가 멈춘 것은 그대로 둔다 (specs/10 §8.7).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_in_fullscreen() {
    let d = dirs("fullscreen");
    std::fs::write(d.config.join("config.toml"), "[command]\npause_in_fullscreen = true\n").unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    let full = |on: bool| r.fake.with(|w| w.windows.get_mut(&WindowId(1)).unwrap().fullscreen = on);
    settle().await;
    assert_eq!(press(&r.fake, Key::Left, MOD()), Decision::Block);
    full(true);
    r.fake.activate("com.example.game");
    settle().await;
    assert_eq!(press(&r.fake, Key::Left, MOD()), Decision::Pass);
    // 전체 화면 안에서 사용자가 멈추면, 나와도 멈춰 있다.
    r.run("command.hotkeys.pause", json!({}), Origin::Palette).await.unwrap();
    full(false);
    r.fake.activate("com.example.editor");
    settle().await;
    assert_eq!(press(&r.fake, Key::Left, MOD()), Decision::Pass);
    r.run("command.hotkeys.pause", json!({}), Origin::Palette).await.unwrap();
    assert_eq!(press(&r.fake, Key::Left, MOD()), Decision::Block);
    r.a.shutdown();
}

/// 문자 기준이면 드보락에서 같은 글자를 누를 때 동작한다. 배열이 바뀌면 따라간다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn character_key_mode() {
    let d = dirs("layout");
    std::fs::write(d.config.join("config.toml"), "[command]\nkey_mode = \"character\"\n").unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    // 미국 배열: Mod+U = 왼쪽 위. 드보락의 U는 F 자리에 있다.
    assert_eq!(press(&r.fake, Key::U, MOD()), Decision::Block);
    r.fake.with(|w| w.host.layout = KeyLayout::Dvorak);
    r.intent(json!({"view": "key_layout_changed"})).await;
    r.fake.with(|w| w.windows.get_mut(&WindowId(1)).unwrap().frame = x_pal::Rect::new(200, 200, 800, 600));
    assert_eq!(press(&r.fake, Key::F, MOD()), Decision::Block);
    settle().await;
    let f = r.fake.frame(WindowId(1));
    assert_eq!((f.x, f.y, f.w), (0, x_pal_fake::MAIN_WORK.y, x_pal_fake::MAIN_WORK.w / 2), "왼쪽 위");
    r.a.shutdown();
}

/// 보안 입력 상태를 신호와 메뉴바 배지로 알린다 (specs/10 §8.4).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secure_input_is_reported() {
    let r = start(Fake::new(Profile::Macos), dirs("secure")).await;
    let sig = || r.a.manager().env().bus.get("command.secure-input.active");
    assert_eq!(sig(), Some(json!(false)));
    r.fake.with(|w| w.host.secure_input = true);
    r.fake.activate("com.example.bank");
    settle().await;
    assert_eq!(sig(), Some(json!(true)));
    assert!(!r.rec.status.lock().last().unwrap().main_badge.is_empty());
    r.fake.with(|w| w.host.secure_input = false);
    r.fake.activate("com.example.editor");
    settle().await;
    assert_eq!(sig(), Some(json!(false)));
    r.a.shutdown();
}

/// FR-CMD-005: 별칭이 정확히 맞으면 가장 먼저 나온다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_005_alias_comes_first() {
    let d = dirs("alias");
    std::fs::write(d.config.join("keymap.toml"), "[aliases]\nse = \"window.snap.left-half\"\n").unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    r.run("command.panel.toggle", json!({}), Origin::Hotkey).await.unwrap();
    r.intent(json!({"view": "panel_search", "text": "se"})).await;
    assert_eq!(r.rec.panel_vm().results[0].id, "window.snap.left-half");
    r.a.shutdown();
}

/// FR-CMD-019, FR-INP-057: keymap.toml의 마우스 버튼으로 실행한다. 방사형 메뉴는 누르고 있는 동안 뜬다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_019_mouse_button_binding_and_hold() {
    let d = dirs("mouse");
    std::fs::write(
        d.config.join("config.toml"),
        "[[command.radial]]\nname = \"m\"\nitems = { right = \"window.snap.right-half\" }\n",
    )
    .unwrap();
    std::fs::write(
        d.config.join("keymap.toml"),
        "[bindings]\n\"window.snap.left-half\" = \"Mod+Mouse4\"\n\"command.radial.show\" = \"Mouse5\"\n\"window.snap.maximize\" = \"Mouse2\"\n",
    )
    .unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    settle().await;
    let button = |b: u8, down: bool, mods: Mods| {
        let ev = RawEvent::MouseButton { button: b, down };
        let meta = x_pal::input::EventMeta { mods, ..Default::default() };
        r.fake.inject_with(ev, meta, x_pal::input::monotonic_us())
    };
    let half = x_pal_fake::MAIN_WORK.w / 2;
    assert_eq!(button(4, true, Mods::NONE), Decision::Pass, "수식키가 다르면 통과");
    assert_eq!(button(2, true, Mods::NONE), Decision::Pass, "오른쪽 버튼은 배정할 수 없다");
    assert_eq!(button(4, true, MOD()), Decision::Block);
    assert_eq!(button(4, false, MOD()), Decision::Block);
    settle().await;
    assert_eq!((r.fake.frame(WindowId(1)).x, r.fake.frame(WindowId(1)).w), (0, half));

    let radial = || r.rec.view_of::<overlay::RadialVm>(overlay::kind::RADIAL).unwrap();
    assert_eq!(button(5, true, Mods::NONE), Decision::Block);
    settle().await;
    assert!(radial().visible);
    button(5, false, Mods::NONE);
    settle().await;
    assert!(radial().commit, "떼면 셸에 가리키는 것을 묻는다");
    let args = json!({"generation": radial().generation, "item": 0});
    r.run("command.radial.choose", args, Origin::Hud).await.unwrap();
    settle().await;
    assert!(!radial().visible, "고르면 닫힌다");
    assert_eq!(r.fake.frame(WindowId(1)).x, half, "가리키던 방향을 실행한다");
    r.a.shutdown();
}

/// FR-CMD-019: 트랙패드 쓸기로 실행한다. 입력 모듈을 끄면 듣지도 않고, 못 듣는 환경이면 이유를 보인다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_019_trackpad_swipe_binding() {
    use x_command::{SwipeChord, SwipeDir};
    let swipe = |mods, fingers| SwipeChord { mods, fingers, dir: SwipeDir::Left };
    let keymap = "[bindings]\n\"window.snap.left-half\" = \"Mod+Swipe3Left\"\n";
    let d = dirs("swipe");
    std::fs::write(d.config.join("keymap.toml"), keymap).unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    settle().await;
    let before = r.fake.frame(WindowId(1));
    assert!(r.fake.swipe(swipe(Mods::NONE, 3)) && r.fake.swipe(swipe(MOD(), 4)));
    settle().await;
    assert_eq!(r.fake.frame(WindowId(1)), before, "수식키나 손가락 수가 다르다");
    r.fake.swipe(swipe(MOD(), 3));
    settle().await;
    assert_eq!((r.fake.frame(WindowId(1)).x, r.fake.frame(WindowId(1)).w), (0, x_pal_fake::MAIN_WORK.w / 2));
    r.run("settings.module.disable", json!({"module": "input"}), Origin::Internal).await.unwrap();
    settle().await;
    assert!(!r.fake.swipe(swipe(MOD(), 3)), "입력 모듈이 꺼지면 듣지 않는다");
    r.a.shutdown();

    // 권한이 없어 실패한 뒤 허용하면, 배정이 그대로여도 다시 듣는다.
    let d = dirs("swipe-late");
    std::fs::write(d.config.join("keymap.toml"), keymap).unwrap();
    let fake = Fake::new(Profile::Macos);
    let denied = x_pal::Capability::unsupported("pal.input.swipe_unsupported");
    fake.with(|w| w.caps.insert("input", denied));
    let r = start(fake, d).await;
    settle().await;
    assert!(!r.fake.swipe(swipe(MOD(), 3)));
    r.fake.with(|w| w.caps.remove("input"));
    r.run("settings.config.reload", json!({}), Origin::Cli).await.unwrap();
    settle().await;
    assert!(r.fake.swipe(swipe(MOD(), 3)), "허용한 뒤에는 듣는다");
    r.a.shutdown();

    let d = dirs("swipe-win");
    std::fs::write(d.config.join("keymap.toml"), keymap).unwrap();
    let r = start(Fake::new(Profile::Windows), d).await;
    settle().await;
    let text = serde_json::to_string(&r.page("keymap").await).unwrap();
    assert!(text.contains("트랙패드 제스처를 단축키로 쓸 수 없는"), "이유를 보인다");
    r.a.shutdown();
}

/// FR-CMD-020, 021, 024: 키로 찾기, 앱별 예외와 별칭, 마우스 조합 배정, 시스템 단축키와의 충돌 표시.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_020_keymap_page() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| {
        w.host.shortcuts = vec![x_pal::SystemShortcut {
            chord: x_pal::input::Chord { mods: MOD(), key: Key::Left },
            name: "공간 이동".into(),
        }]
    });
    let r = start(fake, dirs("keymap")).await;
    r.page("keymap").await;
    let find = |r: &Rig, key: &str| {
        let p = r.settings_vm().page;
        rows(&p.sections).into_iter().filter(|x| x.key.starts_with(key)).cloned().collect::<Vec<_>>()
    };
    r.set("keymap-find", "\"Ctrl+Alt+Left\"").await;
    let text = serde_json::to_string(&r.settings_vm().page.sections[0]).unwrap();
    assert!(text.contains("왼쪽 절반") && text.contains("공간 이동"), "{text}");
    r.set("keymap-find", "\"Ctrl+Alt+Shift+F9\"").await;
    assert!(serde_json::to_string(&r.settings_vm().page.sections[0]).unwrap().contains("아무 데도"));

    r.set("exception-add", "\"com.example.vm\"").await;
    r.set("exception-add", "\"com.example.b: Cmd+K\"").await;
    let km = r.a.config().keymap();
    let l = km["exceptions"].as_array().unwrap();
    assert_eq!((l[0]["passthrough"][0].as_str(), l[1]["passthrough"][0].as_str()), (Some("*"), Some("Cmd+K")));
    r.set("exception-add", "\"com.example.b: 이상함\"").await;
    assert_eq!(r.a.config().keymap()["exceptions"].as_array().unwrap().len(), 2, "틀린 조합은 저장하지 않는다");
    r.set("exception:0", "true").await;
    assert_eq!(r.a.config().keymap()["exceptions"].as_array().unwrap().len(), 1);

    r.set("alias-add", "\"lh = window.snap.left-half\"").await;
    assert_eq!(r.a.config().keymap()["aliases"]["lh"].as_str(), Some("window.snap.left-half"));
    r.set("alias-add", "\"zz = no.such.command\"").await;
    assert!(r.a.config().keymap()["aliases"].get("zz").is_none());
    assert_eq!(find(&r, "alias:").len(), 1);

    // 마우스 조합. 같은 조합을 두 번 쓰지 못한다.
    r.set("keymap.window.snap.maximize", "\"Ctrl+Mouse4\"").await;
    let set = |r: &Rig, c: &str| r.a.config().keymap()["bindings"].get(c).and_then(|v| v.as_str()).map(String::from);
    assert_eq!(set(&r, "window.snap.maximize").as_deref(), Some("Ctrl+Mouse4"));
    r.set("keymap.window.snap.restore", "\"Ctrl+Mouse4\"").await;
    assert_ne!(set(&r, "window.snap.restore").as_deref(), Some("Ctrl+Mouse4"));
    r.a.shutdown();
}

/// FR-CMD-040, 041, 042, 027: 화면에서 프리셋·매크로·방사형 메뉴를 만들고 지운다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_040_edit_user_commands() {
    let r = start(Fake::new(Profile::Macos), dirs("useredit")).await;
    r.page("keymap").await;
    r.set("user-new", "true").await;
    r.sheet_set("user-command", "name", "\"집중 시간\"").await;
    r.sheet_set("user-command", "step.0", "\"power.awake.start duration=30m\"").await;
    r.button("user-command", "save").await;
    let file = r.config_text("commands.toml");
    assert!(file.contains("title = \"집중 시간\"") && file.contains("[[preset]]"), "{file}");
    let id = {
        let reg = r.a.dispatcher().registry();
        let e = reg.visible(x_pal::OsKind::Macos).find(|e| e.spec.id.as_str().starts_with("user.preset.")).unwrap();
        e.spec.id.clone()
    };
    r.run(id.as_str(), json!({}), Origin::Palette).await.unwrap();
    assert!(!r.fake.active_assertions().is_empty());

    r.set("user-new", "true").await;
    r.sheet_set("user-command", "name", "\"tidy\"").await;
    r.sheet_set("user-command", "step.0", "\"window.snap.left-half\"").await;
    r.sheet_set("user-command", "add", "true").await;
    r.sheet_set("user-command", "step.1", "\"no.such\"").await;
    r.button("user-command", "save").await;
    assert!(r.rec.sheet().visible && r.rec.sheet().error.is_some(), "틀린 단계는 저장하지 않는다");
    r.sheet_set("user-command", "step.1", "\"power.awake.stop\"").await;
    r.button("user-command", "save").await;
    assert!(r.config_text("commands.toml").contains("[[macro]]"));
    r.set("user-delete:macro:tidy", "true").await;
    assert!(!r.config_text("commands.toml").contains("tidy"));

    r.set("radial-new", "true").await;
    r.sheet_set("radial-edit", "name", "\"wheel\"").await;
    r.sheet_set("radial-edit", "step.0", "\"window.snap.maximize\"").await;
    r.button("radial-edit", "save").await;
    let menus = r.a.config().get("command.radial").unwrap();
    assert_eq!(menus[0]["name"].as_str(), Some("wheel"));
    r.set("radial:wheel", "true").await;
    r.button("radial-edit", "delete").await;
    assert!(r.a.config().get("command.radial").unwrap().as_array().unwrap().is_empty());

    // 창 모듈의 메뉴도 같은 편집기로 고친다 (FR-WIN-048).
    r.set("radial-window", "true").await;
    assert_eq!(
        row(&r.rec.sheet().sections, "step.0").control,
        ControlVm::Text { value: "window.snap.maximize".into() }
    );
    r.sheet_set("radial-edit", "step.0", "\"window.display.next\"").await;
    r.sheet_set("radial-edit", "step.4", "\"\"").await;
    r.button("radial-edit", "save").await;
    let items = r.a.config().get("window.radial.items").unwrap();
    assert_eq!((items["up"].as_str(), items["down"].as_str()), (Some("window.display.next"), Some("")));
    r.set("radial-window", "true").await;
    r.sheet_set("radial-edit", "reset", "true").await;
    r.button("radial-edit", "save").await;
    assert!(!r.config_text("config.toml").contains("window.display.next"));
    r.a.shutdown();
}

/// FR-SET-069, 070: `xctl config export|import --dry-run`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_set_070_control_api_bundles() {
    let d = dirs("apibundle");
    std::fs::write(d.config.join("config.toml"), "[window]\ngap = 6\n").unwrap();
    let r = start_with(Fake::new(Profile::Macos), d, |o| o.control_api = true).await;
    // `xctl`로 부른 것이다. 다른 프로그램은 fr_cmd_042_outside_path_is_shown_and_always_asked가 본다.
    let me = ProcessIdentity { path: "/usr/local/bin/xctl".into(), own_cli: true };
    r.fake.with(|w| w.host.processes.insert(std::process::id() as i32, me));
    r.a.set_import_for_test(&r.dirs.data, std::sync::Arc::new(x_import::handle));
    let sock = r.dirs.control_socket();
    let call = |method: &'static str, p: serde_json::Value| {
        let sock = sock.clone();
        async move {
            tokio::task::spawn_blocking(move || ControlClient::connect(&sock).unwrap().call_with(method, p, |_| {}))
                .await
                .unwrap()
        }
    };
    let out = r.dirs.data.join("a.xbundle");
    call("config.export", json!({ "path": out })).await.unwrap();
    r.set("window.gap", "1").await;
    let v = call("config.import", json!({"path": out, "dry_run": true})).await.unwrap();
    let v = v["changes"].as_array().unwrap().iter().find(|c| c["key"] == "window.gap").cloned().unwrap();
    assert_eq!((v["value"].as_i64(), v["current"].as_i64()), (Some(6), Some(1)));
    assert_eq!(r.a.config().get("window.gap").unwrap().as_integer(), Some(1), "보여 주기만 한다");
    assert!(call("config.import", json!({"path": "/nope.xbundle", "dry_run": true})).await.is_err());
    r.a.shutdown();
}

/// 최소 팔레트가 필수 인자를 차례로 받는다. 틀린 값은 이유를 보이고 남는다. 패널 검색에서도 같다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_011_063_required_arguments_are_asked() {
    for launcher in [false, true] {
        let cfg = format!("[launcher]\nenabled = {launcher}\n[power]\nenabled = true\n");
        let d = dirs(&format!("args-{launcher}"));
        std::fs::write(d.config.join("config.toml"), &cfg).unwrap();
        let r = start(Fake::new(Profile::Macos), d).await;
        let last = || r.rec.palettes.lock().last().cloned().unwrap();
        let send = async |i: serde_json::Value| {
            r.a.palette_intent(i);
            settle().await;
        };
        if launcher {
            r.a.panel(true);
            r.intent(json!({"view": "panel_run", "command": "settings.module.enable"})).await;
        } else {
            r.run("command.palette.toggle", json!({}), Origin::Hotkey).await.unwrap();
            send(json!({"intent": "query_changed", "text": "settings.module.enable", "composing": false})).await;
            send(json!({"intent": "activate", "secondary": false})).await;
        }
        assert!(matches!(last().mode, PaletteMode::Args { .. }) && last().visible, "{:?}", last().mode);
        assert!(last().sections[0].rows.len() > 5, "고를 수 있는 값을 보인다");
        send(json!({"intent": "query_changed", "text": "없는 모듈", "composing": false})).await;
        send(json!({"intent": "activate", "secondary": false})).await;
        assert!(last().visible && last().message.is_some(), "틀린 값");
        send(json!({"intent": "query_changed", "text": "monitor", "composing": false})).await;
        send(json!({"intent": "activate", "secondary": false})).await;
        assert!(!last().visible);
        assert!(r.a.manager().is_enabled("monitor"));
        r.a.shutdown();
    }
}

/// 레지스트리는 모듈을 올리지 않고도 모든 커맨드를 안다. 커맨드마다 두 언어의 이름과 설명, 아이콘이 있고,
/// 바꾸는 신호는 어느 모듈이 선언한 것이다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_001_002_047_every_command_is_declared() {
    let d = dirs("declared");
    std::fs::write(d.config.join("config.toml"), "[window]\nenabled = false\n").unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    assert!(r.a.manager().loaded("window").is_none());
    let cat = x_i18n::Catalog::builtin();
    let reg = r.a.dispatcher().registry();
    let known: Vec<_> = r.a.manager().manifests().iter().flat_map(|m| m.signals.clone()).collect();
    let mut signals = 0;
    for m in r.a.manager().manifests() {
        for c in &m.commands {
            let c = &reg.get(&c.id).unwrap_or_else(|| panic!("{} 없음", c.id)).spec;
            assert!(!c.icon.is_empty(), "{}", c.id);
            if !c.hidden {
                for lang in x_i18n::Lang::ALL {
                    assert!(cat.has(lang, &c.title.key) && cat.has(lang, &c.description.key), "{lang:?} {}", c.id);
                }
            }
            for s in &c.affects_signals {
                assert!(known.contains(&s.as_str()), "{}: 선언하지 않은 신호 {s}", c.id);
                signals += 1;
            }
        }
    }
    assert!(signals > 5 && reg.get(&"window.snap.left-half".into()).is_some());
    r.a.shutdown();
}

/// 예외로 둔 앱이 앞에 있으면 단축키를 가로채지 않는다. 조합을 적은 예외는 그 조합만 넘긴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_024_exceptions_pass_through() {
    let d = dirs("pass");
    let km = "[bindings]\n\"window.snap.maximize\" = \"Ctrl+Alt+Y\"\n\"window.snap.center\" = \"Ctrl+Alt+0\"\n\
              [[exceptions]]\napps = [\"com.example.all\"]\npassthrough = [\"*\"]\n\
              [[exceptions]]\napps = [\"com.example.one\"]\npassthrough = [\"Ctrl+Alt+Y\"]\n";
    std::fs::write(d.config.join("keymap.toml"), km).unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    let mut taken = Vec::new();
    for app in ["com.example.other", "com.example.all", "com.example.one"] {
        r.fake.activate(app);
        settle().await;
        taken.push([Key::Y, Key::Num0].map(|k| press(&r.fake, k, MOD()) != Decision::Pass));
    }
    assert_eq!(taken, [[true, true], [false, false], [false, true]]);
    r.a.shutdown();
}

/// FR-CMD-061: 타일의 크기·커맨드·상세 유무는 모듈을 올리지 않고 매니페스트로 알 수 있고, 신호는 상태만 전한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_061_tiles_are_declared_in_manifests() {
    let r = start(Fake::new(Profile::Macos), dirs("tile-specs")).await;
    let cat = x_i18n::Catalog::builtin();
    let mut n = 0;
    for m in r.a.manager().manifests() {
        for t in &m.tiles {
            n += 1;
            assert!(matches!(t.size, (1, 1) | (2, 1) | (2, 2)), "{}", t.id);
            for c in &t.commands {
                assert!(m.commands.iter().any(|s| s.id.as_str() == *c), "{}: 없는 커맨드 {c}", t.id);
            }
            for lang in x_i18n::Lang::ALL {
                assert!(cat.has(lang, &t.title.key), "{lang:?} {}", t.title.key);
            }
        }
    }
    assert!(n > 8, "{n}");
    r.run("command.panel.toggle", json!({}), Origin::Hotkey).await.unwrap();
    let up = |id: &str, command: &str| json!({"id": id, "subtitle": "s", "state": "on", "command": command});
    let bus = &r.a.manager().env().bus;
    // 전원 모듈이 막 로드되며 자기 상태를 다시 내면 덮어쓰므로, 우리 값이 보일 때까지 다시 넣는다.
    let mut vm = r.rec.panel_vm();
    for _ in 0..20 {
        bus.set("ui.tiles.power", json!([up("power.battery", "settings.uninstall"), up("power.made-up", "")]));
        settle().await;
        vm = r.rec.panel_vm();
        if vm.tiles.iter().any(|t| t.subtitle == "s") {
            break;
        }
    }
    let b = vm.tiles.iter().find(|t| t.id == "power.battery").unwrap();
    assert_eq!((b.command.as_str(), b.detail, b.subtitle.as_str()), ("power.battery.show", true, "s"));
    assert!(!vm.tiles.iter().any(|t| t.id == "power.made-up"), "선언하지 않은 타일");
    r.a.shutdown();
}

/// 꺼진 모듈의 타일은 없고, 규칙이 한 일은 아래쪽에 한 줄로 보인다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_061_065_tiles_and_automation_line() {
    let r = start(Fake::new(Profile::Macos), dirs("tiles")).await;
    let _ = r.run("window.snap.center", json!({}), Origin::Panel).await;
    r.run("command.panel.toggle", json!({}), Origin::Hotkey).await.unwrap();
    assert_eq!(r.rec.panel_vm().automation, "");
    let has = |vm: &PanelVm| vm.tiles.iter().any(|t| t.id == "power.awake");
    // 모듈은 부팅이 끝난 뒤에도 타일을 낸다.
    settle().await;
    assert!(has(&r.rec.panel_vm()));
    let _ = r.run("window.snap.maximize", json!({}), Origin::Rule("회의".into())).await;
    // 기록은 백그라운드에서 쓴다. 느린 기계에서도 보일 때까지 기다린다.
    for _ in 0..20 {
        settle().await;
        if !r.rec.panel_vm().automation.is_empty() {
            break;
        }
    }
    let line = r.rec.panel_vm().automation;
    assert!(line.contains("최대화"), "{line}");
    r.a.on_shell_intent(json!({"intent": "set_module_enabled", "module": "power", "enabled": false})).await;
    if r.a.manager().is_enabled("power") {
        r.button("module-disable", "disable").await;
    }
    assert!(!has(&r.rec.panel_vm()));
    r.a.shutdown();
}

/// 상세 화면의 조작은 셸이 보내는 모양 그대로(값이 없으면 빈 글) 디스패처를 지나야 한다 (FR-MON-040, 043).
/// 모듈만 따로 시험하면 디스패처의 인자 검사에 막히는 것을 놓친다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mon_040_sheet_controls_work_through_the_dispatcher() {
    let r = start(Fake::new(Profile::Macos), dirs("sheet")).await;
    r.a.on_shell_intent(json!({"intent": "set_module_enabled", "module": "monitor", "enabled": true})).await;
    settle().await;
    r.run("monitor.detail.show", json!({"metric": "cpu"}), Origin::Panel).await.unwrap();
    settle().await;
    let sheet = || r.rec.view_of::<sheet::SheetVm>(sheet::SHEET_KIND).unwrap();
    let press = |id: &str| json!({"sheet": sheet().id, "id": id, "value": ""});
    assert!(sheet().visible);
    let hour = sheet().tabs.iter().find(|t| !t.selected && !t.locked).unwrap().id.clone();
    r.run(&sheet().command, press(&hour), Origin::Panel).await.unwrap();
    settle().await;
    assert!(sheet().tabs.iter().find(|t| t.id == hour).unwrap().selected, "기간을 바꾼다");
    r.run(&sheet().command, press(sheet::SHEET_CLOSED), Origin::Panel).await.unwrap();
    settle().await;
    assert!(!sheet().visible, "뒤로 가면 닫힌다");
    r.a.shutdown();
}
