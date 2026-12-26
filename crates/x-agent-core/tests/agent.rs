//! 에이전트 통합 테스트 (15 §2.3): 가짜 PAL 위에서 표면 간 동등성, 되돌리기, 비상 해제.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use x_agent_core::{Agent, AgentOptions};
use x_config::Dirs;
use x_core::Origin;
use x_pal::input::{Decision, Key, Mods, RawEvent};
use x_pal::{Rect, WindowId};
use x_pal_fake::{Fake, MAIN_WORK, Profile};
use x_viewmodel::*;

#[derive(Default)]
struct Recorder {
    huds: Mutex<Vec<HudVm>>,
    palettes: Mutex<Vec<PaletteVm>>,
    panels: Mutex<Vec<PanelVm>>,
    safe_modes: Mutex<Vec<SafeModeVm>>,
    requests: Mutex<Vec<ShellRequest>>,
    settings: Mutex<Vec<SettingsVm>>,
}

impl ShellSink for Recorder {
    fn palette(&self, vm: PaletteVm) {
        self.palettes.lock().push(vm)
    }
    fn hud(&self, vm: HudVm) {
        self.huds.lock().push(vm)
    }
    fn status_items(&self, _: StatusItemsVm) {}
    fn panel(&self, vm: PanelVm) {
        self.panels.lock().push(vm)
    }
    fn settings(&self, vm: SettingsVm) {
        self.settings.lock().push(vm)
    }
    fn safe_mode(&self, vm: SafeModeVm) {
        self.safe_modes.lock().push(vm)
    }
    fn request(&self, r: ShellRequest) {
        self.requests.lock().push(r)
    }
}

fn tmp_dirs(name: &str) -> Dirs {
    // 테스트는 동시에 돈다. 이름이 같아도 서로의 폴더를 지우지 않게 번호를 붙인다.
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("x-agent-test-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    Dirs::with_root(p)
}

async fn start(fake: &Fake, name: &str) -> (Arc<Agent>, Arc<Recorder>) {
    start_with(fake, tmp_dirs(name)).await
}

async fn start_with(fake: &Fake, dirs: Dirs) -> (Arc<Agent>, Arc<Recorder>) {
    let rec = Arc::new(Recorder::default());
    let a = Agent::start_in(AgentOptions {
        paid_tiers: true,
        require_terms: false,
        platform: fake.platform(),
        permissions: None,
        shell: rec.clone(),
        system_lang: "ko".into(),
        dirs: Some(dirs),
        control_api: false,
        watchdog: false,
        log_level: None,
    })
    .await
    .unwrap();
    (a, rec)
}

fn left_half() -> Rect {
    Rect::new(MAIN_WORK.x, MAIN_WORK.y, MAIN_WORK.w / 2, MAIN_WORK.h)
}

async fn settle() {
    let slow = std::env::var("X_TEST_SLOW").ok().and_then(|v| v.parse().ok()).unwrap_or(1u32);
    tokio::time::sleep(Duration::from_millis(300) * slow).await;
}

/// 모듈을 끈다. 멈추는 것이 있으면 먼저 묻는 시트에서 끈다 (FR-SET-058).
async fn turn_off(a: &Arc<Agent>, module: &str) {
    let args = serde_json::json!({ "module": module });
    a.invoke_async("settings.module.disable", args, Origin::Settings, true).await.unwrap();
    if a.manager().is_enabled(module) {
        a.on_shell_intent(serde_json::json!({ "view": "sheet_button", "id": "module-disable", "button": "disable" }))
            .await;
    }
    assert!(!a.manager().is_enabled(module), "{module}");
}

/// 18 §6 확인 항목: 단축키, 팔레트, 제어 API가 같은 결과를 낸다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn left_half_via_three_surfaces() {
    for surface in ["hotkey", "palette", "cli"] {
        let fake = Fake::new(Profile::Macos);
        let (a, _rec) = start(&fake, surface).await;
        match surface {
            "hotkey" => {
                let d = fake.inject(
                    RawEvent::KeyDown { key: Key::Left, mods: Mods::CTRL | Mods::ALT, repeat: false },
                    x_pal::input::monotonic_us(),
                );
                assert_eq!(d, Decision::Block, "Mod+← 는 가로채야 한다");
            }
            "palette" => {
                a.invoke_async("window.snap.left-half", serde_json::json!({}), Origin::Palette, false).await.unwrap();
            }
            _ => {
                a.invoke_async("window.snap.left-half", serde_json::json!({}), Origin::Cli, false).await.unwrap();
            }
        }
        settle().await;
        assert_eq!(fake.frame(WindowId(1)), left_half(), "{surface}");
        a.shutdown();
    }
}

/// FR-WIN-008, FR-CMD-032: 세 번 순환, 세 번 되돌리기.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cycle_and_undo() {
    let fake = Fake::new(Profile::Macos);
    let (a, _) = start(&fake, "undo").await;
    let original = fake.frame(WindowId(1));
    let mut widths = Vec::new();
    for _ in 0..3 {
        a.invoke_async("window.snap.left-half", serde_json::json!({}), Origin::Hotkey, false).await.unwrap();
        widths.push(fake.frame(WindowId(1)).w);
    }
    assert_eq!(widths[0], MAIN_WORK.w / 2);
    assert!(widths[1] > widths[0] && widths[2] < widths[0], "1/2 → 2/3 → 1/3: {widths:?}");
    for _ in 0..3 {
        a.invoke_async("command.history.undo", serde_json::json!({}), Origin::Hotkey, false).await.unwrap();
    }
    assert_eq!(fake.frame(WindowId(1)), original);
    a.shutdown();
}

/// 07 §6.1 규칙 7: 비상 해제 후 단축키가 가로채지지 않고, resume으로 돌아온다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emergency_release_and_resume() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "bypass").await;
    let t = x_pal::input::monotonic_us;
    fake.inject(RawEvent::Modifier { key: Key::LeftShift, down: true, mods: Mods::SHIFT }, t());
    fake.inject(RawEvent::Modifier { key: Key::RightShift, down: true, mods: Mods::SHIFT }, t());
    fake.inject(RawEvent::KeyDown { key: Key::Escape, mods: Mods::SHIFT, repeat: false }, t());
    fake.inject(RawEvent::Modifier { key: Key::LeftShift, down: false, mods: Mods::NONE }, t());
    fake.inject(RawEvent::Modifier { key: Key::RightShift, down: false, mods: Mods::NONE }, t());
    settle().await;
    let d = fake.inject(RawEvent::KeyDown { key: Key::Left, mods: Mods::CTRL | Mods::ALT, repeat: false }, t());
    assert_eq!(d, Decision::Pass);
    assert!(rec.huds.lock().iter().any(|h| h.action.as_ref().is_some_and(|x| x.command == "input.transform.resume")));
    a.invoke_async("input.transform.resume", serde_json::json!({}), Origin::Panel, false).await.unwrap();
    settle().await;
    let d = fake.inject(RawEvent::KeyDown { key: Key::Left, mods: Mods::CTRL | Mods::ALT, repeat: false }, t());
    assert_eq!(d, Decision::Block);
    a.shutdown();
}

/// FR-CMD-004: Wayland 프로파일에서는 이유와 함께 실패하고 크래시가 없다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wayland_reports_unavailable() {
    let fake = Fake::new(Profile::LinuxWayland);
    let (a, _) = start(&fake, "wayland").await;
    let r = a.invoke_async("window.snap.left-half", serde_json::json!({}), Origin::Cli, false).await;
    assert!(matches!(r, Err(x_core::CommandError::Unavailable { .. })), "{r:?}");
    a.shutdown();
}

/// 최소 팔레트가 아니라 런처 팔레트가 뜨고, 한글 검색으로 커맨드를 찾는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn palette_korean_search_finds_window_command() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "palette").await;
    a.invoke_async("launcher.palette.toggle", serde_json::json!({}), Origin::Hotkey, false).await.unwrap();
    a.palette_intent(serde_json::json!({"intent": "query_changed", "text": "왼쪽", "composing": false}));
    tokio::time::sleep(Duration::from_millis(400)).await;
    let last = rec.palettes.lock().last().cloned().expect("팔레트 뷰 모델");
    assert!(last.visible);
    assert!(
        last.rows().any(|r| r.id.contains("window.snap.left-half")),
        "rows: {:?}",
        last.rows().map(|r| (&r.id, &r.title)).collect::<Vec<_>>()
    );
    a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_commands_have_strings() {
    let fake = Fake::new(Profile::Macos);
    let (a, _) = start(&fake, "strings").await;
    let missing: Vec<String> = a
        .dispatcher()
        .registry()
        .all()
        .filter(|e| a.localizer().render(&e.spec.title) == e.spec.title.key)
        .map(|e| e.spec.id.to_string())
        .collect();
    assert!(missing.is_empty(), "제목 문자열이 없는 커맨드: {missing:?}");
    a.shutdown();
}

const NONE: fn() -> serde_json::Value = || serde_json::json!({});

fn bypass(fake: &Fake) {
    let t = x_pal::input::monotonic_us;
    fake.inject(RawEvent::Modifier { key: Key::LeftShift, down: true, mods: Mods::SHIFT }, t());
    fake.inject(RawEvent::Modifier { key: Key::RightShift, down: true, mods: Mods::SHIFT }, t());
    fake.inject(RawEvent::KeyDown { key: Key::Escape, mods: Mods::SHIFT, repeat: false }, t());
    fake.inject(RawEvent::Modifier { key: Key::LeftShift, down: false, mods: Mods::NONE }, t());
    fake.inject(RawEvent::Modifier { key: Key::RightShift, down: false, mods: Mods::NONE }, t());
}

/// FR-CMD-041: 팔레트에서 확인이 필요한 커맨드를 고르면 확인 버튼이 있는 HUD가 마지막으로 남고,
/// 그 버튼을 누르면 실행된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_041_palette_confirmation_keeps_button() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "confirm").await;
    a.invoke_async("launcher.palette.toggle", NONE(), Origin::Hotkey, false).await.unwrap();
    a.palette_intent(serde_json::json!({"intent": "query_changed", "text": "command.keymap", "composing": false}));
    let id = {
        let reg = a.dispatcher().registry();
        reg.all()
            .find(|e| {
                e.spec.risk == x_core::Risk::Confirm
                    && e.spec.args.iter().all(|x| !x.required)
                    && e.spec.id.as_str().starts_with("launcher.")
            })
            .map(|e| (e.spec.id.to_string(), a.localizer().render(&e.spec.title)))
            .expect("확인이 필요한 런처 커맨드")
    };
    a.palette_intent(serde_json::json!({"intent": "query_changed", "text": id.1, "composing": false}));
    settle().await;
    let row = rec.palettes.lock().last().unwrap().rows().find(|r| r.id.contains(&id.0)).map(|r| r.id.clone());
    a.palette_intent(serde_json::json!({"intent": "activate_row", "id": row.expect("커맨드 행")}));
    settle().await;
    let hud = rec.huds.lock().last().cloned().expect("확인 HUD");
    let action = hud.action.expect("확인 버튼");
    assert_eq!(action.command, id.0);
    let args = serde_json::from_str(&action.args_json).unwrap();
    let r = a.invoke_async(&action.command, args, Origin::Hud, false).await;
    assert!(!matches!(r, Err(x_core::CommandError::NeedsConfirmation)), "{r:?}");
    a.shutdown();
}

/// FR-CMD-041: 확인 표식은 HUD 버튼에서만 통한다. URL이 인자로 흉내 내도 확인을 건너뛰지 못한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_041_url_cannot_forge_confirmation() {
    let fake = Fake::new(Profile::Macos);
    let (a, _) = start(&fake, "forge").await;
    let forged = serde_json::json!({ "__confirmed": true });
    let r = a.invoke_async("window.snap.left-half", forged, Origin::Url("x".into()), false).await;
    assert!(matches!(r, Err(x_core::CommandError::NeedsConfirmation)), "{r:?}");
    a.shutdown();
}

/// FR-CMD-041: 반복 실행은 이전 확인을 물려받지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_041_repeat_asks_again() {
    let fake = Fake::new(Profile::Macos);
    let (a, _) = start(&fake, "repeat").await;
    a.invoke_async("launcher.clipboard.clear", NONE(), Origin::Palette, true).await.unwrap();
    let r = a.invoke_async("command.history.repeat", NONE(), Origin::Palette, false).await;
    assert!(matches!(r, Err(x_core::CommandError::NeedsConfirmation)), "{r:?}");
    a.shutdown();
}

/// FR-INP-063: 해제를 풀면 재시작 뒤에도 풀린 상태이고, 입력 모듈이 꺼져 있어도 풀 수 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_063_resume_survives_restart_and_disabled_module() {
    let fake = Fake::new(Profile::Macos);
    let dirs = tmp_dirs("resume");
    let (a, _) = start_with(&fake, dirs.clone()).await;
    bypass(&fake);
    settle().await;
    assert_eq!(a.status_json()["input"]["bypassed"], true);
    a.invoke_async("input.transform.resume", NONE(), Origin::Panel, false).await.unwrap();
    settle().await;
    a.shutdown();
    settle().await;

    let fake = Fake::new(Profile::Macos);
    let (a, _) = start_with(&fake, dirs).await;
    assert_eq!(a.status_json()["input"]["bypassed"], false);
    turn_off(&a, "input").await;
    bypass(&fake);
    settle().await;
    assert_eq!(a.status_json()["input"]["bypassed"], true);
    a.invoke_async("input.transform.resume", NONE(), Origin::Hud, false).await.unwrap();
    assert_eq!(a.status_json()["input"]["bypassed"], false);
    a.shutdown();
}

/// FR-SET-065: 설정 파일에서 모듈을 끄고 켜면 실행 중에 반영된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_065_enabled_key_applies_live() {
    let fake = Fake::new(Profile::Macos);
    let (a, _) = start(&fake, "enabled").await;
    for (value, on) in [("false", false), ("true", true)] {
        a.config().set("window.enabled", value, x_config::Target::Config).unwrap();
        a.invoke_async("settings.config.reload", NONE(), Origin::Settings, false).await.unwrap();
        let r = a.invoke_async("window.snap.left-half", NONE(), Origin::Hotkey, false).await;
        assert_eq!(r.is_ok(), on, "window.enabled = {value}: {r:?}");
    }
    a.shutdown();
}

/// FR-SET-103: 안전 모드에서도 단축키로 팔레트가 뜨고, 모듈을 하나씩 다시 켤 수 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_103_safe_mode_palette_and_module_switch() {
    let fake = Fake::new(Profile::Macos);
    let dirs = tmp_dirs("safe");
    dirs.ensure().unwrap();
    std::fs::write(dirs.safe_mode_marker(), "1").unwrap();
    let (a, rec) = start_with(&fake, dirs).await;
    let off =
        |r: &Recorder, id: &str| r.safe_modes.lock().last().unwrap().modules.iter().any(|m| m.id == id && !m.enabled);
    assert!(off(&rec, "window"));
    let t = x_pal::input::monotonic_us();
    let d = fake.inject(RawEvent::KeyDown { key: Key::Space, mods: Mods::ALT, repeat: false }, t);
    assert_eq!(d, Decision::Block);
    settle().await;
    assert!(rec.palettes.lock().last().is_some_and(|p| p.visible), "최소 팔레트");

    let r = a.invoke_async("window.snap.left-half", NONE(), Origin::Hotkey, false).await;
    assert!(matches!(r, Err(x_core::CommandError::ModuleDisabled { .. })), "{r:?}");
    a.settings_intent(serde_json::json!({"intent": "set_module_enabled", "module": "window", "enabled": true}));
    settle().await;
    assert!(!off(&rec, "window"));
    a.invoke_async("window.snap.left-half", NONE(), Origin::Hotkey, false).await.unwrap();
    assert!(off(&rec, "power"), "나머지는 그대로 꺼져 있다");
    a.shutdown();
}

/// FR-LAU-012, 060: 런처와 최소 팔레트가 번갈아 떠도 세대가 뒤로 가지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_lau_012_generation_never_goes_back() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "generation").await;
    for i in 0..5 {
        a.invoke_async("launcher.palette.toggle", NONE(), Origin::Hotkey, false).await.unwrap();
        a.palette_intent(serde_json::json!({"intent": "query_changed", "text": format!("q{i}"), "composing": false}));
        settle().await;
        a.palette_intent(serde_json::json!({"intent": "close"}));
    }
    turn_off(&a, "launcher").await;
    a.invoke_async("command.palette.toggle", NONE(), Origin::Hotkey, false).await.unwrap();
    settle().await;
    let gens: Vec<u64> = rec.palettes.lock().iter().map(|p| p.generation).collect();
    assert!(gens.windows(2).all(|w| w[0] <= w[1]), "{gens:?}");
    assert!(rec.palettes.lock().last().unwrap().visible);
    a.shutdown();
}

/// FR-LAU-031: 빠르게 이어진 의도가 순서대로 처리된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_lau_031_intents_keep_order() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "order").await;
    a.invoke_async("launcher.palette.toggle", NONE(), Origin::Hotkey, false).await.unwrap();
    let mut text = String::new();
    for i in 0..60 {
        text.push(char::from(b'a' + (i % 26) as u8));
        a.palette_intent(serde_json::json!({"intent": "query_changed", "text": text, "composing": false}));
    }
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(rec.palettes.lock().last().unwrap().query, text);
    a.shutdown();
}

/// FR-LAU-060: 액션 패널의 선택과 필터가 뷰 모델에 나오고, 행을 눌러 실행할 수 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_lau_060_action_panel_select_filter_click() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "actions").await;
    a.invoke_async("launcher.palette.toggle", NONE(), Origin::Hotkey, false).await.unwrap();
    a.palette_intent(serde_json::json!({"intent": "query_changed", "text": "왼쪽", "composing": false}));
    a.palette_intent(serde_json::json!({"intent": "toggle_actions"}));
    a.palette_intent(serde_json::json!({"intent": "move", "delta": 1}));
    // 검색 결과가 온 뒤에야 패널이 열린다. 느린 기기에서는 고정 대기로 모자란다.
    let mut vm = None;
    for _ in 0..1000 {
        vm = rec.palettes.lock().last().cloned().filter(|v| v.actions.is_some() && v.selected == 1);
        if vm.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let vm = vm.expect("액션 패널");
    let actions = vm.actions.expect("액션 패널");
    assert_eq!(vm.selected, 1);
    assert_eq!(vm.query, "", "입력란은 액션 필터가 된다");
    a.palette_intent(serde_json::json!({"intent": "query_changed", "text": "ID", "composing": false}));
    settle().await;
    let vm = rec.palettes.lock().last().cloned().unwrap();
    assert_eq!(vm.query, "ID", "친 글자가 원래 질의로 되돌아가지 않는다");
    a.palette_intent(serde_json::json!({"intent": "query_changed", "text": "", "composing": false}));
    a.palette_intent(serde_json::json!({"intent": "activate_row", "id": actions[1].id}));
    settle().await;
    assert!(!rec.palettes.lock().last().unwrap().visible || rec.palettes.lock().last().unwrap().actions.is_none());
    a.shutdown();
}

/// FR-MON-034, 041: 타일이 주는 커맨드와 인자를 그대로 부르면 성공하고, 모듈을 끄면 타일이 사라진다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mon_041_panel_tiles_follow_module() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "tiles").await;
    a.invoke_async("monitor.panel.toggle", NONE(), Origin::Hotkey, false).await.unwrap();
    settle().await;
    let panel = rec.panels.lock().last().cloned().expect("X 패널");
    assert!(panel.visible, "monitor.panel.toggle이 X 패널을 연다");
    let tile = panel.tiles.iter().find(|t| t.id == "monitor.cpu").expect("CPU 타일");
    let args = serde_json::from_str(&tile.args_json).unwrap();
    a.invoke_async(&tile.command, args, Origin::Panel, false).await.unwrap();
    turn_off(&a, "monitor").await;
    settle().await;
    assert!(rec.panels.lock().last().unwrap().tiles.iter().all(|t| !t.id.starts_with("monitor.")));
    a.shutdown();
}

/// FR-INP-040: 포인터 속도는 `"system"`이나 0.0–1.0 숫자다. 설정 창이 글자로 보낸 숫자도 받는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_040_pointer_speed_from_config() {
    let fake = Fake::new(Profile::Macos);
    let (a, _) = start(&fake, "speed").await;
    let key = "input.default.pointer.speed";
    for v in ["0.7", "\"0.7\""] {
        a.config().set(key, v, x_config::Target::Config).unwrap();
        assert_eq!(a.config().get(key).and_then(|v| v.as_float()), Some(0.7), "{v}");
    }
    assert!(a.config().set(key, "1.5", x_config::Target::Config).is_err(), "범위 밖");
    a.config().set(key, "\"system\"", x_config::Target::Config).unwrap();
    assert!(a.config().issues().iter().all(|i| !i.is_error()));
    a.shutdown();
}

/// 입력 커맨드가 바꾼 값은 실제 설정 파일에 남고, 뒤에 설정에서 바꾼 값이 이긴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_010_commands_write_the_config_file() {
    let fake = Fake::new(Profile::Macos);
    let dirs = tmp_dirs("input-write");
    std::fs::create_dir_all(&dirs.config).unwrap();
    let file = dirs.config.join("config.toml");
    let src = "# 메모\n[window]\ngap = 4\n\n[[input.scheme]]\nname = \"mouse\"\nif = { device-class = \"mouse\" }\n\
               [input.scheme.scroll]\nspeed = 2.0\n";
    std::fs::write(&file, src).unwrap();
    let (a, _) = start_with(&fake, dirs).await;
    let run = async |id: &str, args| a.invoke_async(id, args, Origin::Panel, false).await.unwrap();
    run("input.scheme.toggle", serde_json::json!({"name": "mouse"})).await;
    run("input.exception.toggle", serde_json::json!({"app": "com.example.a"})).await;
    run("input.pointer.set", serde_json::json!({"speed": 0.3})).await;
    let doc: toml::Table = std::fs::read_to_string(&file).unwrap().parse().unwrap();
    let scheme = &doc["input"]["scheme"][0];
    assert_eq!(scheme["enabled"].as_bool(), Some(false));
    assert_eq!(scheme["scroll"]["speed"].as_float(), Some(2.0));
    assert_eq!(doc["input"]["exceptions"][0].as_str(), Some("com.example.a"));
    assert_eq!(doc["window"]["gap"].as_integer(), Some(4));
    assert_eq!(fake.with(|w| w.pointer.speed), Some(0.3));
    run("input.pointer.set", serde_json::json!({"speed": 0.7})).await;
    assert_eq!(fake.with(|w| w.pointer.speed), Some(0.7));
    assert!(a.config().issues().iter().all(|i| !i.is_error()));
    a.shutdown();
}

/// FR-SET-053: 구획 초기화는 확인을 받고, "일반"과 단축키 화면에서도 실제로 되돌린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_053_section_reset() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "reset").await;
    let set = |k: &str, v: &str| a.config().set(k, v, x_config::Target::Config).unwrap();
    set("settings.backup.history_count", "50");
    set("command.activity_retention_days", "7");
    set("window.gap", "8");
    a.settings_intent(serde_json::json!({"intent": "reset_section", "section": "general"}));
    settle().await;
    let get = |k: &str| a.config().get(k).and_then(|v| v.as_integer());
    assert_eq!(get("settings.backup.history_count"), Some(50), "확인 전에는 바꾸지 않는다");
    let action = rec.huds.lock().last().unwrap().action.clone().expect("확인 버튼");
    let args = serde_json::from_str(&action.args_json).unwrap();
    a.invoke_async(&action.command, args, Origin::Hud, false).await.unwrap();
    assert_eq!(get("settings.backup.history_count"), Some(30));
    assert_eq!(get("command.activity_retention_days"), Some(30));
    assert_eq!(get("window.gap"), Some(8), "다른 구획은 그대로");

    let cmd = "keymap.window.snap.left-half";
    a.settings_intent(serde_json::json!({"intent": "set_value", "key": cmd, "toml_value": "\"Ctrl+Alt+Y\""}));
    settle().await;
    let bound = || std::fs::read_to_string(a.config().file_path(x_config::ConfigFile::Keymap)).unwrap_or_default();
    assert!(bound().contains("left-half"));
    a.invoke_async("settings.config.reset", NONE(), Origin::Settings, true).await.unwrap();
    assert!(!bound().contains("left-half"), "전체 초기화는 단축키도 되돌린다");
    assert_eq!(get("window.gap"), Some(0));
    a.shutdown();
}

/// FR-WIN-012: 제외한 앱이 활성이면 창 단축키를 앱에 넘긴다. 입력 모듈이 꺼져 있어도 같다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_win_012_ignored_app_receives_snap_keys() {
    let fake = Fake::new(Profile::Macos);
    let dirs = tmp_dirs("ignored");
    dirs.ensure().unwrap();
    std::fs::write(
        dirs.config.join("config.toml"),
        "[window]\nignore = [\"com.example.game\"]\n[input]\nenabled = false\n",
    )
    .unwrap();
    let (a, _) = start_with(&fake, dirs).await;
    let press = || {
        let t = x_pal::input::monotonic_us();
        fake.inject(RawEvent::KeyDown { key: Key::Left, mods: Mods::CTRL | Mods::ALT, repeat: false }, t)
    };
    assert_eq!(press(), Decision::Block);
    fake.activate("com.example.game");
    assert_eq!(press(), Decision::Pass);
    fake.activate("com.example.editor");
    assert_eq!(press(), Decision::Block);
    a.shutdown();
}

/// FR-CMD-003, 021: 실행할 수 없는 커맨드(꺼진 모듈)는 이유를 알리고 단축키를 가로채지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_003_unavailable_commands_do_not_take_hotkeys() {
    let fake = Fake::new(Profile::Macos);
    let dirs = tmp_dirs("planned");
    dirs.ensure().unwrap();
    std::fs::write(dirs.config.join("keymap.toml"), "[bindings]\n\"monitor.panel.toggle\" = \"Ctrl+Alt+Y\"\n").unwrap();
    std::fs::write(dirs.config.join("config.toml"), "[monitor]\nenabled = false\n").unwrap();
    let (a, _) = start_with(&fake, dirs).await;
    let t = x_pal::input::monotonic_us();
    let d = fake.inject(RawEvent::KeyDown { key: Key::Y, mods: Mods::CTRL | Mods::ALT, repeat: false }, t);
    assert_eq!(d, Decision::Pass);
    let r = a.invoke_async("monitor.panel.toggle", NONE(), Origin::Palette, false).await;
    assert!(matches!(r, Err(x_core::CommandError::ModuleDisabled { .. })), "{r:?}");
    a.shutdown();
}

/// 화면 모드와 백업 보관 설정이 실제로 쓰인다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_059_core_settings_take_effect() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "core-settings").await;
    a.settings_intent(serde_json::json!({"intent": "set_value", "key": "settings.theme", "toml_value": "\"dark\""}));
    a.settings_intent(
        serde_json::json!({"intent": "set_value", "key": "settings.backup.history_count", "toml_value": "10"}),
    );
    settle().await;
    assert!(rec.requests.lock().contains(&ShellRequest::SetTheme { theme: "dark".into() }));
    for i in 0..15 {
        a.config().set("window.gap", &i.to_string(), x_config::Target::Config).unwrap();
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    assert!(a.config().backups().len() <= 10, "{}", a.config().backups().len());
    a.shutdown();
}

const COMMANDS: &str = r#"
[[preset]]
name = "left"
title = "내 왼쪽"
command = "window.snap.left-half"
[[preset]]
name = "wipe"
command = "launcher.clipboard.clear"
[[macro]]
name = "tidy"
steps = [{ command = "user.preset.left" }, { command = "power.awake.start", args = { duration = "1h" } }]
[[macro]]
name = "broken"
steps = [{ command = "window.snap.right-half" }, { command = "window.snap.left-half", args = { window = "app:none" } }, { command = "power.awake.start" }]
"#;

async fn with_commands(fake: &Fake, name: &str) -> (Arc<Agent>, Arc<Recorder>) {
    let dirs = tmp_dirs(name);
    dirs.ensure().unwrap();
    std::fs::write(dirs.config.join("commands.toml"), COMMANDS).unwrap();
    std::fs::write(dirs.config.join("keymap.toml"), "[bindings]\n\"user.preset.left\" = \"Ctrl+Alt+Y\"\n").unwrap();
    start_with(fake, dirs).await
}

/// FR-CMD-006: 프리셋이 단축키와 팔레트 검색에서 커맨드처럼 동작하고, 파일을 고치면 바로 반영된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_006_preset_hotkey_search_reload() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = with_commands(&fake, "preset").await;
    let press = || {
        let t = x_pal::input::monotonic_us();
        fake.inject(RawEvent::KeyDown { key: Key::Y, mods: Mods::CTRL | Mods::ALT, repeat: false }, t)
    };
    assert_eq!(press(), Decision::Block);
    settle().await;
    assert_eq!(fake.frame(x_pal::WindowId(1)), left_half());
    a.invoke_async("launcher.palette.toggle", NONE(), Origin::Hotkey, false).await.unwrap();
    a.palette_intent(serde_json::json!({"intent": "query_changed", "text": "내 왼쪽", "composing": false}));
    settle().await;
    assert!(rec.palettes.lock().last().unwrap().rows().any(|r| r.title == "내 왼쪽"));

    std::fs::write(a.config().file_path(x_config::ConfigFile::Commands), "").unwrap();
    a.invoke_async("settings.config.reload", NONE(), Origin::Settings, false).await.unwrap();
    assert_eq!(press(), Decision::Pass, "없어진 프리셋의 단축키는 놓아 준다");
    a.shutdown();
}

/// FR-CMD-007: 매크로는 Pro이고, 되돌리기 한 번이 전체를 되돌리며, 실패하면 멈추고 끝난 단계도 되돌릴 수 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_007_macro_runs_undoes_and_stops() {
    let fake = Fake::new(Profile::Macos);
    let (a, _) = with_commands(&fake, "macro").await;
    let before = fake.frame(x_pal::WindowId(1));
    let run = |id: &'static str, args: serde_json::Value| a.invoke_async(id, args, Origin::Palette, false);
    let by_name = serde_json::json!({"name": "tidy"});
    let r = run("command.macro.run", by_name.clone()).await;
    assert!(matches!(r, Err(x_core::CommandError::ProRequired)), "{r:?}");
    assert_eq!(fake.frame(x_pal::WindowId(1)), before);
    a.dispatcher().set_policy(x_command::Policy { pro: true });

    run("command.macro.run", by_name).await.unwrap();
    assert_eq!(fake.frame(x_pal::WindowId(1)), left_half());
    assert_eq!(fake.active_assertions().len(), 1);
    run("command.history.undo", NONE()).await.unwrap();
    assert_eq!(fake.frame(x_pal::WindowId(1)), before);
    assert!(fake.active_assertions().is_empty());

    let r = run("user.macro.broken", NONE()).await;
    assert!(matches!(r, Err(x_core::CommandError::Failed { .. })), "{r:?}");
    assert!(fake.active_assertions().is_empty(), "실패한 뒤 단계는 실행하지 않는다");
    assert_ne!(fake.frame(x_pal::WindowId(1)), before);
    run("command.history.undo", NONE()).await.unwrap();
    assert_eq!(fake.frame(x_pal::WindowId(1)), before);
    a.shutdown();
}

/// FR-CMD-042, 041: URL은 출처별로 "항상 허용"할 수 있고, 확인이 필요한 커맨드에는 그 선택지가 없다.
/// 명령줄은 화면에서 허용해야 실행된다. 설정에서 철회할 수 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_042_trust_by_source_and_revoke() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = with_commands(&fake, "trust").await;
    let url = |id: &'static str, src: &str| a.invoke_async(id, NONE(), Origin::Url(src.into()), false);
    let asks = |r: &Result<_, _>| matches!(r, Err(x_core::CommandError::NeedsConfirmation));
    let hud = || rec.huds.lock().last().cloned().unwrap();
    let press = |act: ActionVm| {
        let args = serde_json::from_str(&act.args_json).unwrap();
        let a = a.clone();
        async move { a.invoke_async(&act.command, args, Origin::Hud, false).await }
    };

    assert!(asks(&url("user.preset.left", "com.example.mail").await));
    assert!(hud().text.contains("com.example.mail") && hud().text.contains("내 왼쪽"), "{}", hud().text);
    press(hud().secondary.expect("항상 허용")).await.unwrap();
    assert_eq!(fake.frame(x_pal::WindowId(1)), left_half());
    url("user.preset.left", "com.example.mail").await.unwrap();
    assert!(asks(&url("user.preset.left", "com.example.other").await), "출처가 다르면 다시 묻는다");
    assert!(asks(&url("window.snap.right-half", "com.example.mail").await), "커맨드가 다르면 다시 묻는다");
    assert!(asks(&url("window.snap.right-half", "unknown").await));
    assert!(hud().secondary.is_none(), "출처를 모르면 항상 허용을 권하지 않는다");
    assert!(asks(&url("user.preset.wipe", "com.example.mail").await));
    assert!(hud().secondary.is_none(), "확인이 필요한 커맨드는 매번 묻는다");

    // 다른 표면은 허용 표식을 흉내 낼 수 없다.
    let forged = serde_json::json!({"__trust": "cli:"});
    let cli = |args| a.invoke_async("user.preset.wipe", args, Origin::Cli, false);
    assert!(matches!(cli(forged).await, Err(x_core::CommandError::Denied { .. })));
    assert!(matches!(cli(NONE()).await, Err(x_core::CommandError::Denied { .. })));
    press(hud().action.expect("허용")).await.unwrap();
    cli(NONE()).await.unwrap();

    a.settings_intent(
        serde_json::json!({"intent": "set_value", "key": "trust:cli::launcher.clipboard.clear", "toml_value": "false"}),
    );
    settle().await;
    assert!(matches!(cli(NONE()).await, Err(x_core::CommandError::Denied { .. })), "철회하면 다시 거부한다");
    a.shutdown();
}

/// FR-MON-072: 확인 창은 대상 프로세스를 고정해 묻고, 그 사이 PID가 재사용되면 종료하지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mon_072_confirmation_carries_the_pinned_process() {
    let fake = Fake::new(Profile::Macos);
    let proc_ =
        |name: &str, at| x_pal::ProcessSample { pid: 4242, name: name.into(), started_us: at, ..Default::default() };
    fake.with(|w| w.processes = vec![proc_("victim", 5)]);
    let (a, rec) = start(&fake, "pinned").await;
    let ask =
        || a.invoke_async("monitor.process.force-quit", serde_json::json!({"process": "4242"}), Origin::Palette, false);
    let ok = || {
        let act = rec.huds.lock().last().cloned().unwrap().action.unwrap();
        let args = serde_json::from_str(&act.args_json).unwrap();
        let a = a.clone();
        async move { a.invoke_async(&act.command, args, Origin::Hud, false).await }
    };
    let killed = || fake.calls().iter().any(|c| matches!(c, x_pal_fake::Call::Terminate(..)));
    assert!(matches!(ask().await, Err(x_core::CommandError::NeedsConfirmation)));
    assert!(rec.huds.lock().last().unwrap().text.contains("victim"));
    fake.with(|w| w.processes = vec![proc_("bystander", 9)]);
    assert!(ok().await.is_err());
    assert!(!killed());
    assert!(ask().await.is_err());
    ok().await.unwrap();
    assert!(killed());
    a.shutdown();
}

/// FR-CMD-037: 활동 기록에는 커맨드, 표면, 결과만 남고 인자 값은 남지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_037_activity_has_no_argument_values() {
    let fake = Fake::new(Profile::Macos);
    let (a, _) = start(&fake, "activity").await;
    let args = serde_json::json!({"while-app": ["com.example.secret-app"]});
    assert!(a.invoke_async("power.awake.start", args, Origin::Hotkey, false).await.is_err());
    let log = a.invoke_async("command.history.show", NONE(), Origin::Palette, false).await.unwrap().result.unwrap();
    let text = log.to_string();
    assert!(text.contains("power.awake.start") && text.contains("hotkey") && text.contains("failed"), "{text}");
    assert!(!text.contains("secret-app"), "{text}");
    a.shutdown();
}

/// FR-CMD-018: 순차 단축키의 첫 조합이 다음 키를 HUD로 알려주고, 이어서 누르면 실행된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_018_sequence_shows_hint_and_runs() {
    let fake = Fake::new(Profile::Macos);
    let dirs = tmp_dirs("sequence");
    dirs.ensure().unwrap();
    std::fs::write(
        dirs.config.join("keymap.toml"),
        "[chords]\n\"Ctrl+Alt+W\" = { L = \"window.snap.left-half\" }\n\"Ctrl+Alt+Y\" = { L = \"monitor.panel.toggle\" }\n",
    )
    .unwrap();
    std::fs::write(dirs.config.join("config.toml"), "[monitor]\nenabled = false\n").unwrap();
    let (a, rec) = start_with(&fake, dirs).await;
    let press = |key, mods| {
        let t = x_pal::input::monotonic_us();
        fake.inject(RawEvent::KeyDown { key, mods, repeat: false }, t)
    };
    let m = Mods::CTRL | Mods::ALT;
    assert_eq!(press(Key::W, m), Decision::Block);
    settle().await;
    let hud = rec.huds.lock().last().cloned().expect("다음 키 안내");
    assert!(hud.text.starts_with("L "), "{}", hud.text);
    assert_eq!(press(Key::L, Mods::NONE), Decision::Block);
    settle().await;
    assert_eq!(fake.frame(x_pal::WindowId(1)), left_half());
    assert_eq!(press(Key::Y, m), Decision::Pass, "실행할 것이 없으면 첫 조합도 놓아 준다");
    a.shutdown();
}

/// FR-SET-103: 다시 켠 모듈이 또 크래시하면 그 모듈만 끄고 안전 모드 창에 적는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_103_blamed_module_is_turned_off() {
    let fake = Fake::new(Profile::Macos);
    let dirs = tmp_dirs("blamed");
    dirs.ensure().unwrap();
    std::fs::write(dirs.safe_mode_marker(), "1").unwrap();
    let (a, rec) = start_with(&fake, dirs.clone()).await;
    let ids: Vec<_> = rec.safe_modes.lock().last().unwrap().buttons.iter().map(|b| b.id.clone()).collect();
    assert_eq!(ids, ["diagnostics", "all", "start"], "되돌릴 이전 버전이 없으면 버튼도 없다");
    a.on_shell_intent(serde_json::json!({"intent": "set_module_enabled", "module": "window", "enabled": true})).await;
    // 정상 종료 없이 끝난 것처럼 실행 표식과 기록을 되살린다.
    let state = std::fs::read(dirs.data.join("launches.json")).unwrap();
    a.shutdown();
    drop(a);
    std::fs::write(dirs.data.join("launches.json"), state).unwrap();
    std::fs::write(dirs.data.join("running"), "1").unwrap();
    std::fs::create_dir_all(dirs.data.join("previous/X.app")).unwrap();
    let (a, rec) = start_with(&fake, dirs).await;
    let vm = rec.safe_modes.lock().last().unwrap().clone();
    assert!(vm.note.as_deref().is_some_and(|n| n.contains("창")), "{:?}", vm.note);
    assert!(!a.manager().is_enabled("window") && a.manager().is_enabled("power"));
    assert!(vm.buttons.iter().any(|b| b.id == "rollback"), "FR-SET-104");
    // 모듈을 하나씩 올리는 일이라 시간이 아니라 처리가 끝나기를 기다린다.
    a.on_shell_intent(serde_json::json!({"view": "sheet_button", "id": "safe-mode", "button": "all"})).await;
    assert!(a.manager().is_available("power") && !a.manager().is_available("window"));
}

/// FR-ARC-082: 압축 모듈이 꺼져 있으면 놓은 파일을 조용히 버리지 않고 켜는 버튼을 보인다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_arc_082_drop_on_disabled_module_offers_to_enable() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "archive-off").await;
    a.invoke_async("settings.module.disable", serde_json::json!({"module": "archive"}), Origin::Settings, true)
        .await
        .unwrap();
    rec.huds.lock().clear();
    a.module_intent("archive", "files", serde_json::json!({"paths": ["/없는/자료.zip"], "action": "drop"}));
    settle().await;
    let hud = rec.huds.lock().last().cloned().expect("안내 HUD");
    let action = hud.action.expect("켜기 버튼");
    assert_eq!(action.command, "settings.module.enable");
    a.invoke_async(&action.command, serde_json::from_str(&action.args_json).unwrap(), Origin::Hud, false)
        .await
        .unwrap();
    a.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_cap_042_capture_loads_on_demand_and_takes_intents() {
    let fake = Fake::new(Profile::Macos);
    let dirs = tmp_dirs("capture");
    let (a, _) = start_with(&fake, dirs.clone()).await;
    assert!(a.manager().loaded("capture").is_none(), "쓰기 전에는 올리지 않는다");
    a.module_intent("capture", "pin", serde_json::json!({"id": 1, "action": "close"}));
    let args = serde_json::json!({"after": "pin"});
    a.invoke_async("capture.screenshot.screen", args, Origin::Palette, false).await.unwrap();
    let count = |a: &Agent| a.manager().env().bus.get("capture.pin.count");
    assert_eq!(count(&a), Some(serde_json::json!(1)));
    a.shutdown();
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(a);
    // 되살릴 고정 창이 있으면 시작할 때 올린다.
    let (a, _) = start_with(&fake, dirs).await;
    for _ in 0..500 {
        if count(&a) == Some(serde_json::json!(1)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(count(&a), Some(serde_json::json!(1)));
    a.module_intent("capture", "pin", serde_json::json!({"id": 1, "action": "close"}));
    for _ in 0..500 {
        if count(&a) == Some(serde_json::json!(0)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("의도가 모듈에 닿지 않았다");
}

/// FR-PWR-036: 배터리가 없는 기기에서는 충전·배터리 커맨드가 목록에 없고 잠자기 방지는 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_pwr_036_battery_commands_are_not_listed_without_a_battery() {
    for present in [true, false] {
        let fake = Fake::new(Profile::Macos);
        fake.with(|w| w.battery.present = present);
        let (a, _) = start(&fake, &format!("nobattery-{present}")).await;
        settle().await;
        let listed =
            |id: &str| a.dispatcher().registry().visible(x_pal::OsKind::Macos).any(|e| e.spec.id.as_str() == id);
        assert_eq!(listed("power.battery.show"), present);
        assert_eq!(listed("power.charge.set-limit"), present);
        assert!(listed("power.awake.toggle"));
        assert_eq!(listed("power.charge.discharge"), present);
        assert!(!listed("power.charge.calibrate"), "macOS 등급 X");
        a.shutdown();
    }
}

/// FR-MON-062: 알림을 누르면 담긴 커맨드가 실행된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mon_062_notification_click_runs_its_command() {
    let fake = Fake::new(Profile::Macos);
    let (a, _) = start(&fake, "notify").await;
    let mut n = x_pal::Notification { id: "t".into(), command: "power.awake.toggle".into(), ..Default::default() };
    fake.platform().notifications.post(&n).unwrap();
    fake.click_last_notification();
    settle().await;
    assert_eq!(fake.active_assertions().len(), 1);
    n.command.clear();
    fake.platform().notifications.post(&n).unwrap();
    fake.click_last_notification();
    settle().await;
    assert_eq!(fake.active_assertions().len(), 1, "커맨드가 없으면 아무 일도 없다");
    a.shutdown();
}

/// FR-MON-072: 확인 문구가 무엇을 끝낼지 말한다. 확인 전에는 아무것도 끝내지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mon_072_confirmation_names_the_process() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "confirm").await;
    let args = serde_json::json!({ "process": "sample" });
    assert!(a.invoke_async("monitor.process.quit", args, Origin::Palette, false).await.is_err());
    let hud = rec.huds.lock().last().unwrap().clone();
    assert!(hud.text.starts_with("sample"), "{}", hud.text);
    assert!(hud.action.unwrap().args_json.contains("__confirmed"));
    a.shutdown();
}

fn titles(vm: &PaletteVm) -> Vec<String> {
    vm.sections.iter().flat_map(|s| &s.rows).map(|r| r.title.clone()).collect()
}

/// 개별 설정을 이름으로 찾아 설정 창의 그 위치를 연다. UI 언어와 관계없이 찾는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_are_searchable_from_palette_fr_lau_049_035() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "lau-settings").await;
    for q in ["초성 검색", "Initial Consonant", "launcher.search.choseong"] {
        a.invoke_async("launcher.palette.open", serde_json::json!({ "query": q }), Origin::Hotkey, false)
            .await
            .unwrap();
        settle().await;
        let vm = rec.palettes.lock().last().cloned().unwrap();
        assert!(titles(&vm).contains(&"초성 검색".to_string()), "{q}: {:?}", titles(&vm));
    }
    let row = "prov:settings:launcher.search.choseong";
    a.palette_intent(serde_json::json!({ "intent": "activate_row", "id": row }));
    settle().await;
    let vm = rec.settings.lock().last().cloned().unwrap();
    assert!(vm.visible);
    assert_eq!((vm.page.id.as_str(), vm.page.highlight.as_deref()), ("launcher", Some("launcher.search.choseong")));
    assert!(vm.page.sections.iter().flat_map(|s| &s.rows).any(|r| r.key == "launcher.search.choseong"));
    a.shutdown();
}

/// 설정 폴더의 스니펫 파일을 읽고, 단축키로 팔레트를 여닫는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launcher_reads_user_files_and_toggles_fr_lau_090_001() {
    let fake = Fake::new(Profile::Macos);
    let dirs = tmp_dirs("lau-files");
    std::fs::create_dir_all(&dirs.config).unwrap();
    std::fs::write(dirs.config.join("snippets.toml"), "[[snippet]]\nname = \"주소\"\nbody = \"b\"\nkeyword = \";a\"\n")
        .unwrap();
    let (a, rec) = start_with(&fake, dirs).await;
    let toggle = || a.invoke_async("launcher.palette.toggle", serde_json::json!({}), Origin::Hotkey, false);
    toggle().await.unwrap();
    assert!(rec.palettes.lock().last().unwrap().visible);
    toggle().await.unwrap();
    assert!(!rec.palettes.lock().last().unwrap().visible);
    a.invoke_async("launcher.snippets.show", serde_json::json!({}), Origin::Hotkey, false).await.unwrap();
    assert_eq!(titles(rec.palettes.lock().last().unwrap()), ["주소"]);
    a.shutdown();
}

/// FR-WIN-060, 061: 편집기가 저장한 구역 세트가 디스패처를 거쳐 설정 파일에 남고 다시 읽힌다. Pro가 필요하다.
/// 설정 쓰기 커맨드는 바깥에서 부를 수 없다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_win_060_zone_set_is_saved_to_config() {
    let fake = Fake::new(Profile::Macos);
    let dirs = tmp_dirs("zones");
    let (a, _) = start_with(&fake, dirs.clone()).await;
    let set = serde_json::json!({ "key": "window.gap", "value": "9" });
    for o in [Origin::Cli, Origin::Url("x".into()), Origin::Palette] {
        let r = a.invoke_async("settings.config.set", set.clone(), o, true).await;
        assert!(matches!(r, Err(x_core::CommandError::Denied { .. })), "{r:?}");
    }
    let def = r#"{"name":"집","columns":4,"rows":1,"gap":4,"zones":[[0,0,1,1],[1,0,3,1]]}"#;
    let save = || a.invoke_async("window.zone.save", serde_json::json!({ "definition": def }), Origin::Hud, false);
    let r = save().await;
    assert!(matches!(r, Err(x_core::CommandError::ProRequired)), "{r:?}");
    a.dispatcher().set_policy(x_command::Policy { pro: true });
    save().await.unwrap();
    let file = std::fs::read_to_string(dirs.config.join("config.toml")).unwrap();
    assert!(file.contains("집"), "{file}");
    assert_eq!(a.config().get("window.gap").and_then(|v| v.as_integer()), Some(4));
    a.invoke_async("window.zone.snap", serde_json::json!({ "index": 2 }), Origin::Palette, false).await.unwrap();
    let f = fake.frame(WindowId(1));
    assert!(f.x > MAIN_WORK.w / 5 && f.right() == MAIN_WORK.w, "{f:?}");
    a.shutdown();

    // 다시 띄워도 세트와 켠 상태가 남는다.
    let fake = Fake::new(Profile::Macos);
    let (a, _) = start_with(&fake, dirs).await;
    a.dispatcher().set_policy(x_command::Policy { pro: true });
    a.invoke_async("window.zone.snap", serde_json::json!({ "index": 2 }), Origin::Palette, false).await.unwrap();
    assert_eq!(fake.frame(WindowId(1)), f);
    a.shutdown();
}

/// FR-WIN-070: 배치는 설정 디렉터리의 `layouts.toml`에 두고, 적용은 `command.history.undo`로 되돌린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_win_070_layout_lives_next_to_config() {
    let fake = Fake::new(Profile::Macos);
    let dirs = tmp_dirs("layouts");
    let (a, _) = start_with(&fake, dirs.clone()).await;
    let run = |id: &'static str, args| a.invoke_async(id, args, Origin::Palette, false);
    let name = serde_json::json!({ "name": "업무" });
    run("window.snap.left-half", NONE()).await.unwrap();
    run("window.layout.save", name.clone()).await.unwrap();
    assert!(dirs.config.join("layouts.toml").is_file());
    run("window.snap.maximize", NONE()).await.unwrap();
    run("window.layout.apply", name).await.unwrap();
    assert_eq!(fake.frame(WindowId(1)), left_half());
    run("command.history.undo", NONE()).await.unwrap();
    assert_eq!(fake.frame(WindowId(1)), MAIN_WORK);
    a.shutdown();
}

/// FR-WIN-083: 창을 다룰 수 없는 환경이면 배치 커맨드만 이유와 함께 비활성이다. 모듈은 켜져 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_win_083_unsupported_environment_disables_placement() {
    let fake = Fake::new(Profile::LinuxWayland);
    let (a, _) = start(&fake, "wayland").await;
    let check = |id: &str| a.dispatcher().availability(&x_core::CommandId::new(id));
    for id in ["window.snap.left-half", "window.display.next", "window.layout.apply", "window.radial.show"] {
        match check(id) {
            Err(x_core::CommandError::Unavailable { reason, .. }) => {
                assert_eq!(reason.key, "pal.windows.wayland_unsupported", "{id}")
            }
            r => panic!("{id}: {r:?}"),
        }
    }
    assert!(check("window.layout.list").is_ok());
    // 권한만 없는 경우는 실행해 보고 안내해야 하므로 비활성이 아니다.
    fake.set_capability(
        "windows",
        x_pal::Capability::blocked(
            "pal.windows.accessibility",
            x_pal::Remedy::GrantPermission(x_pal::Permission::Accessibility),
        ),
    );
    assert!(check("window.snap.left-half").is_ok());
    a.shutdown();
}

/// 방사형 메뉴의 기본 단축키가 실제로 메뉴를 연다 (FR-WIN-045).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_win_045_radial_hotkey_opens_menu() {
    let fake = Fake::new(Profile::Macos);
    let (a, _) = start(&fake, "radial").await;
    let d = fake.inject(
        RawEvent::KeyDown { key: Key::Space, mods: Mods::CTRL | Mods::ALT, repeat: false },
        x_pal::input::monotonic_us(),
    );
    assert_eq!(d, Decision::Block);
    settle().await;
    let choose = serde_json::json!({ "generation": 1, "item": 4 });
    a.invoke_async("window.radial.choose", choose, Origin::Hud, false).await.unwrap();
    assert_eq!(fake.frame(WindowId(1)), left_half());
    a.invoke_async("command.history.undo", NONE(), Origin::Palette, false).await.unwrap();
    assert_ne!(fake.frame(WindowId(1)), left_half());
    a.shutdown();
}

/// FR-MON-037, 030, 080: 위젯을 접으면 모니터가 읽기를 멈춘다. 위젯과 애니메이션을 켜고 끄는 커맨드는 설정에 남는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mon_037_collapsing_widgets_stops_sampling() {
    let fake = Fake::new(Profile::Macos);
    // 배터리에서는 주기가 두 배라 아래에서 기다리는 시간보다 길다.
    fake.with(|w| {
        w.on_ac = Some(true);
        w.battery.on_ac = Some(true);
    });
    let (a, _) = start(&fake, "collapse").await;
    settle().await;
    let timed = || a.manager().env().accounting.get("monitor").wakeups;
    let run = |id: &'static str, args| a.invoke_async(id, args, Origin::Palette, false);
    let cpu = || a.config().get("monitor.widgets.cpu.enabled").and_then(|v| v.as_bool());
    run("monitor.widget.toggle", serde_json::json!({ "metric": "cpu" })).await.unwrap();
    assert_eq!(cpu(), Some(true));
    let idle = timed();
    tokio::time::sleep(std::time::Duration::from_millis(2_600)).await;
    assert!(timed() > idle, "켠 위젯은 읽는다");
    run("menubar.widgets.toggle", NONE()).await.unwrap();
    settle().await;
    let before = timed();
    tokio::time::sleep(std::time::Duration::from_millis(2_600)).await;
    assert_eq!(timed(), before);

    run("monitor.runner.toggle", NONE()).await.unwrap();
    assert_eq!(a.config().get("monitor.runner.enabled").and_then(|v| v.as_bool()), Some(true));
    run("monitor.widget.toggle", serde_json::json!({ "metric": "cpu" })).await.unwrap();
    assert_eq!(cpu(), Some(false));
    a.shutdown();
}

/// FR-ARC-081: 압축 설정 화면의 버튼이 형식을 고르는 창을 띄운다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_arc_081_settings_page_has_an_association_button() {
    let fake = Fake::new(Profile::Macos);
    let (a, rec) = start(&fake, "archive-settings").await;
    a.invoke_async("settings.window.open", serde_json::json!({ "path": "archive" }), Origin::Palette, false)
        .await
        .unwrap();
    settle().await;
    let vm = rec.settings.lock().last().cloned().unwrap();
    let buttons: Vec<_> = vm
        .page
        .sections
        .iter()
        .flat_map(|s| &s.rows)
        .filter_map(|r| {
            if let ControlVm::Button { label, command, .. } = &r.control { Some((label, command)) } else { None }
        })
        .collect();
    let got: Vec<_> = buttons.iter().map(|(l, c)| (l.as_str(), c.as_deref().unwrap_or_default())).collect();
    // 뒤의 것은 모든 모듈 화면에 있는 영수증 링크다 (FR-SET-057).
    assert_eq!(got, [("형식 고르기…", "archive.association.set"), ("자세히", "settings.window.open")]);
    a.shutdown();
}
