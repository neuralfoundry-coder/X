//! 메뉴바와 상태 항목 호스트의 에이전트 통합 (specs/03).

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use x_agent_core::{Agent, AgentOptions};
use x_config::Dirs;
use x_core::{CommandError, Origin};
use x_pal::input::{Decision, Key, Mods, RawEvent};
use x_pal::{BarEvent, Capability, ItemKey};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::*;

#[derive(Default)]
struct Rec {
    huds: Mutex<Vec<HudVm>>,
    palettes: Mutex<Vec<PaletteVm>>,
    panels: Mutex<Vec<PanelVm>>,
    status: Mutex<Vec<StatusItemsVm>>,
    settings: Mutex<Vec<SettingsVm>>,
    views: Mutex<Vec<(String, Value)>>,
}

impl ShellSink for Rec {
    fn palette(&self, vm: PaletteVm) {
        self.palettes.lock().push(vm)
    }
    fn hud(&self, vm: HudVm) {
        self.huds.lock().push(vm)
    }
    fn status_items(&self, vm: StatusItemsVm) {
        self.status.lock().push(vm)
    }
    fn panel(&self, vm: PanelVm) {
        self.panels.lock().push(vm)
    }
    fn settings(&self, vm: SettingsVm) {
        self.settings.lock().push(vm)
    }
    fn safe_mode(&self, _: SafeModeVm) {}
    fn request(&self, _: ShellRequest) {}
    fn view(&self, kind: &str, vm: Value) {
        self.views.lock().push((kind.into(), vm))
    }
}

fn dirs(name: &str) -> Dirs {
    let p = std::env::temp_dir().join(format!("x-agent-mnb-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    Dirs::with_root(p)
}

async fn start(fake: &Fake, d: &Dirs) -> (Arc<Agent>, Arc<Rec>) {
    let rec = Arc::new(Rec::default());
    let a = Agent::start_in(AgentOptions {
        paid_tiers: true,
        require_terms: false,
        platform: fake.platform(),
        permissions: None,
        shell: rec.clone(),
        system_lang: "ko".into(),
        dirs: Some(d.clone()),
        control_api: false,
        watchdog: false,
        log_level: None,
    })
    .await
    .unwrap();
    (a, rec)
}

fn fake() -> Fake {
    let f = Fake::new(Profile::Macos);
    f.set_bar_items(&[("com.a", "0", "가"), ("com.vpn", "0", "사내 VPN")]);
    f
}

async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..400 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("시간 초과: {what}");
}

async fn run(a: &Arc<Agent>, id: &str, args: Value) -> Result<x_core::Outcome, CommandError> {
    a.invoke_async(id, args, Origin::Panel, false).await
}

/// 모듈을 끈다. 멈추는 것이 있으면 먼저 묻는 시트에서 끈다 (FR-SET-058).
async fn turn_off(a: &Arc<Agent>, module: &str) {
    run(a, "settings.module.disable", json!({ "module": module })).await.unwrap();
    if a.manager().is_enabled(module) {
        a.on_shell_intent(json!({ "view": "sheet_button", "id": "module-disable", "button": "disable" })).await;
    }
    assert!(!a.manager().is_enabled(module), "{module}");
}

async fn set(a: &Arc<Agent>, key: &str, v: &str) {
    a.settings_intent(json!({"intent": "set_value", "key": key, "toml_value": v}));
    let want: toml::Table = toml::from_str(&format!("v = {v}")).unwrap();
    until(key, || a.config().get(key).as_ref() == want.get("v")).await;
    tokio::time::sleep(Duration::from_millis(60)).await;
}

fn ids(r: &Rec) -> Vec<String> {
    r.status.lock().last().map(|s| s.items.iter().map(|i| i.id.clone()).collect()).unwrap_or_default()
}

const MANAGE: &str = r#"schema = 1
[menubar]
manage_others = true
mode = "sections"
bar = { use = "never" }
items = [{ app = "com.vpn", item = "0", section = "hidden" }]
"#;

/// 다른 앱 항목 관리가 켜지고 동의도 끝난 상태로 띄운다.
async fn managing(f: &Fake, d: &Dirs) -> (Arc<Agent>, Arc<Rec>) {
    d.ensure().unwrap();
    std::fs::write(d.config.join("config.toml"), MANAGE).unwrap();
    let (a, r) = start(f, d).await;
    a.manager().env().bus.set(
        "compat.menubar.table",
        json!({"version": 9, "entries": [{"backend": "fake", "min": [27, 2, 1], "max": [27, 2, 1]}]}),
    );
    a.module_intent("menubar", "menubar.consent", json!({"action": "consent", "kind": "manage", "accept": true}));
    until("숨김", || f.bar_visible() == ["com.a#0"]).await;
    (a, r)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mnb_001_002_only_the_x_icon_until_a_widget_is_turned_on() {
    let (a, r) = start(&fake(), &dirs("one")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let last = r.status.lock().last().cloned().unwrap();
    assert!(last.main_visible && last.items.is_empty(), "첫 실행: {:?}", ids(&r));
    set(&a, "monitor.widgets.cpu.enabled", "true").await;
    until("켠 위젯", || !ids(&r).is_empty()).await;
    set(&a, "monitor.widgets.cpu.enabled", "false").await;
    turn_off(&a, "menubar").await;
    until("위젯 없음", || ids(&r).is_empty()).await;
    assert!(r.status.lock().last().unwrap().main_visible);
    a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mnb_003_collapse_works_with_module_off() {
    let (a, r) = start(&fake(), &dirs("collapse")).await;
    set(&a, "monitor.widgets.cpu.enabled", "true").await;
    until("위젯", || !ids(&r).is_empty()).await;
    run(&a, "menubar.widgets.toggle", json!({})).await.unwrap();
    until("접힘", || ids(&r).is_empty()).await;
    assert_eq!(a.manager().env().bus.get("menubar.own.collapsed"), Some(json!(true)));
    run(&a, "monitor.panel.toggle", json!({})).await.unwrap();
    until("값은 패널에서 본다", || {
        r.panels.lock().last().is_some_and(|p| p.tiles.iter().any(|t| t.id == "monitor.cpu"))
    })
    .await;
    turn_off(&a, "menubar").await;
    run(&a, "menubar.widgets.toggle", json!({})).await.unwrap();
    until("펼침", || !ids(&r).is_empty()).await;
    a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mnb_004_icon_can_be_hidden_but_not_during_emergency() {
    let f = fake();
    let (a, r) = start(&f, &dirs("icon")).await;
    set(&a, "menubar.own.icon", "\"none\"").await;
    let shown = || r.status.lock().last().unwrap().main_visible;
    until("감춤", || !shown()).await;
    // 비상 해제: 양쪽 Shift + Esc
    for key in [Key::LeftShift, Key::RightShift] {
        f.inject(RawEvent::Modifier { key, down: true, mods: Mods::SHIFT }, x_core::monotonic_us());
    }
    f.inject(RawEvent::KeyDown { key: Key::Escape, mods: Mods::SHIFT, repeat: false }, x_core::monotonic_us());
    until("비상 해제 표시", shown).await;
    a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mnb_006_hidden_icon_is_explained_once() {
    let f = fake();
    let (a, r) = start(&f, &dirs("occluded")).await;
    let told = || r.huds.lock().iter().filter(|h| h.text.contains("가려져")).count();
    a.settings_intent(json!({"intent": "status_icon", "visible": false}));
    a.settings_intent(json!({"intent": "status_icon", "visible": true}));
    tokio::time::sleep(Duration::from_millis(5300)).await;
    assert_eq!(told(), 0, "잠깐 가려진 것은 무시한다");
    for _ in 0..2 {
        a.settings_intent(json!({"intent": "status_icon", "visible": false}));
    }
    tokio::time::sleep(Duration::from_millis(5300)).await;
    assert_eq!(told(), 1);
    let hud = r.huds.lock().last().cloned().unwrap();
    assert_eq!(hud.action.unwrap().command, "menubar.system.open-settings");
    a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mnb_010_os_settings_open_with_module_off() {
    let f = fake();
    let (a, _) = start(&f, &dirs("os")).await;
    turn_off(&a, "menubar").await;
    run(&a, "menubar.system.open-settings", json!({})).await.unwrap();
    assert_eq!(f.bar(|b| b.os_settings_opened), 1);
    a.shutdown();
}

async fn page(a: &Arc<Agent>, r: &Rec) -> SettingsPageVm {
    r.settings.lock().clear();
    run(a, "settings.window.open", json!({"path": "menubar"})).await.unwrap();
    until("설정 화면", || !r.settings.lock().is_empty()).await;
    r.settings.lock().last().unwrap().page.clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mnb_011_012_087_settings_page_explains() {
    let f = fake();
    f.set_capability("menubar", Capability::unsupported("pal.common.unsupported"));
    let (a, r) = start(&f, &dirs("page")).await;
    let p = page(&a, &r).await;
    assert!(!p.availability[0].reason.is_empty(), "빈 화면이 아니라 이유가 있다");
    let os = &p.availability[1];
    assert!(os.reason.contains("«") && os.reason.contains("보조 바"));
    assert_eq!(os.remedy_command.as_deref(), Some("menubar.system.open-settings"));
    // FR-MNB-002: 첫 구획에 모든 모듈의 위젯과 순서
    let own: Vec<_> = p.sections[0].rows.iter().map(|r| r.key.as_str()).collect();
    assert!(own.contains(&"menubar.own.order") && own.contains(&"monitor.widgets.cpu.enabled"), "{own:?}");
    // FR-MNB-087: specs/03 §12의 네 줄
    let data = &p.sections[p.sections.len() - 2];
    assert_eq!(data.rows.len(), 4);
    assert!(data.rows.iter().all(|r| !r.label.starts_with("menubar.") && !r.description.starts_with("menubar.")));
    a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mnb_050_minimal_palette_finds_items() {
    let f = fake();
    let d = dirs("palette");
    let (a, r) = managing(&f, &d).await;
    turn_off(&a, "launcher").await;
    run(&a, "command.palette.toggle", json!({})).await.unwrap();
    a.palette_intent(json!({"intent": "query_changed", "text": "사내", "composing": false}));
    let row = || r.palettes.lock().last().and_then(|p| p.rows().find(|x| x.title == "사내 VPN").cloned());
    until("항목 행", || row().is_some()).await;
    a.palette_intent(json!({"intent": "activate_row", "id": row().unwrap().id}));
    until("클릭", || f.bar(|b| b.activated.len() == 1 && b.visible_when_activated == [true])).await;
    a.shutdown();
}

/// 런처의 루트 검색에서 메뉴바 항목을 찾아 클릭을 대행한다. 모듈을 끄면 나오지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launcher_root_finds_menubar_items_fr_lau_046() {
    let f = fake();
    let d = dirs("launcher-root");
    let (a, r) = managing(&f, &d).await;
    let row = || r.palettes.lock().last().and_then(|p| p.rows().find(|x| x.title == "사내 VPN").cloned());
    run(&a, "launcher.palette.open", json!({})).await.unwrap();
    a.palette_intent(json!({"intent": "query_changed", "text": "사내", "composing": false}));
    until("항목 행", || row().is_some()).await;
    assert_eq!(row().unwrap().source, "메뉴바");
    a.palette_intent(json!({"intent": "activate_row", "id": row().unwrap().id}));
    until("클릭", || f.bar(|b| b.activated.len() == 1)).await;
    turn_off(&a, "menubar").await;
    run(&a, "launcher.palette.open", json!({})).await.unwrap();
    a.palette_intent(json!({"intent": "query_changed", "text": "사내", "composing": false}));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(row().is_none());
    a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mnb_054_shortcut_runs_the_item() {
    let f = fake();
    let d = dirs("shortcut");
    let (a, _) = managing(&f, &d).await;
    let bind = |chord: &str| {
        a.module_intent("menubar", "menubar.editor", json!({"action": "shortcut", "id": "com.a#0", "chord": chord}));
    };
    let file = |n: &str| std::fs::read_to_string(d.config.join(n)).unwrap_or_default();
    bind("Ctrl+Alt+Shift+V");
    until("프리셋", || file("commands.toml").contains("com.a#0") && file("keymap.toml").contains("user.preset.")).await;
    until("단축키", || {
        let mods = Mods::CTRL | Mods::ALT | Mods::SHIFT;
        let ev = RawEvent::KeyDown { key: Key::parse("v").unwrap(), mods, repeat: false };
        f.inject(ev, x_core::monotonic_us()) == Decision::Block
    })
    .await;
    until("클릭", || f.bar(|b| b.activated.iter().any(|x| x.0 == ItemKey::new("com.a", "0")))).await;
    bind("");
    until("지움", || !file("commands.toml").contains("com.a#0")).await;
    a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_shortcut_is_left_to_apps_until_there_is_something_to_reveal() {
    let f = fake();
    let press = |f: &Fake| {
        let ev = RawEvent::KeyDown { key: Key::parse("b").unwrap(), mods: Mods::CTRL | Mods::ALT, repeat: false };
        f.inject(ev, x_core::monotonic_us())
    };
    let (a, _) = start(&f, &dirs("modb-off")).await;
    assert_eq!(press(&f), Decision::Pass);
    a.shutdown();
    let f = fake();
    let (a, _) = managing(&f, &dirs("modb-on")).await;
    until("가로챔", || press(&f) == Decision::Block).await;
    until("드러남", || f.bar_visible().len() == 2).await;
    a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mnb_082_show_all_with_module_disabled() {
    let f = fake();
    let (a, r) = managing(&f, &dirs("showall")).await;
    run(&a, "menubar.items.show-all", json!({})).await.unwrap();
    assert_eq!(f.bar_visible().len(), 2);
    assert!(r.huds.lock().iter().any(|h| h.text.contains("모든 항목을 표시")));
    turn_off(&a, "menubar").await;
    // 꺼진 뒤 무언가 남아 있어도 코어가 직접 치운다.
    f.bar(|b| b.divider = true);
    run(&a, "menubar.items.show-all", json!({})).await.unwrap();
    assert!(!f.bar(|b| b.divider));
    a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mnb_081_disabling_module_restores() {
    let f = fake();
    let (a, _) = managing(&f, &dirs("disable")).await;
    turn_off(&a, "menubar").await;
    assert!(f.bar_visible().len() == 2 && !f.bar(|b| b.divider));
    a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_mnb_086_crash_restart_restores_even_when_disabled() {
    let f = fake();
    let d = dirs("crash");
    let (a, _) = managing(&f, &d).await;
    // shutdown 없이 버린다: 시작 표식이 남아 다음 시작이 크래시로 본다.
    std::mem::forget(a);
    std::fs::write(d.config.join("config.toml"), "schema = 1\n[menubar]\nenabled = false\n").unwrap();
    let (b, _) = start(&f, &d).await;
    assert!(f.bar_visible().len() == 2 && !f.bar(|b| b.divider), "모듈이 꺼져 있어도 되돌린다");
    f.emit_bar(BarEvent::ItemsChanged);
    b.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_can_only_be_written_from_inside() {
    let (a, _) = start(&fake(), &dirs("internal")).await;
    let args = json!({"key": "menubar.manage_others", "value": "true"});
    for o in [Origin::Cli, Origin::Rule("r".into()), Origin::Panel] {
        let r = a.invoke_async("settings.config.set", args.clone(), o, true).await;
        assert!(matches!(r, Err(CommandError::Denied { .. })));
    }
    a.shutdown();
}

/// 값이 있는 정보를 X 아이콘에 차례로 보인다. 경고는 고정하고, 설정으로 고르고 끄고 간격을 바꾼다 (FR-MNB-007).
#[tokio::test(flavor = "multi_thread")]
async fn fr_mnb_007_icon_cycles_information() {
    let d = dirs("cycle");
    let f = fake();
    f.with(|w| {
        w.battery.present = true;
        w.battery.percent = Some(78.0);
    });
    let (a, rec) = start(&f, &d).await;
    let last = || rec.status.lock().last().cloned().unwrap();
    let settle = || tokio::time::sleep(Duration::from_millis(400));
    let frames = |vm: &StatusItemsVm| -> Vec<(String, String)> {
        vm.main_cycle.iter().map(|c| (c.icon.clone(), c.text.clone())).collect()
    };
    let has = |icon: &str, text: &str| frames(&last()).contains(&(icon.into(), text.into()));
    settle().await;
    assert!(has("icon.power.battery.75", "78%"), "{:?}", last().main_cycle);
    assert!(last().main_badge.contains("78%"), "도구 설명에도 값이 있다: {}", last().main_badge);
    assert_eq!(last().main_cycle_ms, 500);
    assert!(last().main_cycle.iter().all(|c| c.icon == "icon.x" || !c.text.is_empty()), "값 없는 그림을 끼우지 않는다");

    a.invoke_async("power.awake.start", json!({}), Origin::Hotkey, true).await.unwrap();
    a.invoke_async("command.hotkeys.pause", json!({}), Origin::Panel, true).await.unwrap();
    settle().await;
    assert!(has("icon.power.awake", "∞") && has("icon.command", ""));
    assert!(last().items.iter().all(|i| i.id != "power.awake"), "항목 수는 늘지 않는다");

    let set = |k: &str, v: &str| {
        a.settings_intent(json!({ "intent": "set_value", "key": format!("menubar.own.{k}"), "toml_value": v }))
    };
    set("cycle_items", "[\"awake\"]");
    set("cycle_seconds", "2.0");
    settle().await;
    assert_eq!(frames(&last()), [("icon.x".into(), String::new()), ("icon.power.awake".into(), "∞".into())]);
    assert_eq!(last().main_cycle_ms, 2000);
    set("cycle", "false");
    settle().await;
    assert!(last().main_cycle.is_empty() && last().main_icon == "icon.power.awake");
    a.shutdown();
}
