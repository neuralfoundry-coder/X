//! 설정 파일 → 입력 모듈 → 설정 창의 입력 페이지 (specs/07 §6, §7).

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::json;
use x_agent_core::{Agent, AgentOptions};
use x_config::{ConfigFile, Dirs, Target};
use x_core::Origin;
use x_core::bus::CoreEvent;
use x_pal::input::{Decision, EventMeta, Key, Mods, RawEvent, monotonic_us};
use x_pal::{DeviceClass, InputDevice};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::*;

#[derive(Default)]
struct Sink(Mutex<Option<SettingsVm>>);
impl ShellSink for Sink {
    fn palette(&self, _: PaletteVm) {}
    fn hud(&self, _: HudVm) {}
    fn status_items(&self, _: StatusItemsVm) {}
    fn panel(&self, _: PanelVm) {}
    fn settings(&self, vm: SettingsVm) {
        *self.0.lock() = Some(vm);
    }
    fn safe_mode(&self, _: SafeModeVm) {}
    fn request(&self, _: ShellRequest) {}
}

async fn start(name: &str, config: &str) -> (Arc<Agent>, Arc<Sink>, Fake) {
    let root = std::env::temp_dir().join(format!("x-agent-input-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dirs = Dirs::with_root(root);
    let path = x_config::ConfigStore::new(dirs.clone(), Default::default(), "macos").file_path(ConfigFile::Config);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, config).unwrap();
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| {
        w.devices = vec![InputDevice {
            id: "m".into(),
            class: DeviceClass::Mouse,
            vendor_id: Some(0x46d),
            product_id: Some(0xc52b),
            name: "Mouse".into(),
            builtin: false,
            serial: Some("S1".into()),
        }]
    });
    let sink = Arc::new(Sink::default());
    let a = Agent::start_in(AgentOptions {
        paid_tiers: true,
        platform: fake.platform(),
        permissions: None,
        shell: sink.clone(),
        system_lang: "ko".into(),
        dirs: Some(dirs),
        control_api: false,
        watchdog: false,
        log_level: None,
    })
    .await
    .unwrap();
    (a, sink, fake)
}

async fn until(mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..200 {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    f()
}

const CONFIG: &str = r#"
[input.default.scroll.modifier]
shift = "horizontal"
alt = { fast = 4.0 }
[input.default.buttons]
button4 = "none"
button5 = { command = "command.radial.show", mode = "hold" }
[input.default.gesture]
button = "middle"
up = { command = "window.snap.maximize" }
[input.scheme_enabled]
off = false
[[input.scheme]]
name = "마우스"
origin = "import:linearmouse"
if = { device-class = "mouse" }
scroll = { direction = "standard" }
[[input.scheme]]
name = "off"
scroll = { speed = 9.0 }
"#;

/// FR-INP-001, 010, 031, 050–055: 명세 §6의 설정 파일이 오류 없이 읽혀 훅까지 간다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_001_config_file_reaches_the_hook() {
    let (a, _, fake) = start("file", CONFIG).await;
    let issues: Vec<_> =
        a.config().issues().into_iter().filter(|i| i.key.as_deref().is_some_and(|k| k.starts_with("input"))).collect();
    assert!(issues.is_empty(), "{issues:?}");
    let wheel = RawEvent::Scroll { dx: 0.0, dy: 1.0, continuous: false, device: DeviceClass::Mouse };
    let go = |ev, mods| fake.inject_with(ev, EventMeta { mods, ..Default::default() }, monotonic_us());
    assert_eq!(go(wheel, Mods::NONE), Decision::ReplaceScroll { dx: 0.0, dy: -1.0 });
    assert_eq!(go(wheel, Mods::ALT), Decision::RewriteScroll { dx: 0.0, dy: -4.0, clear: Mods::ALT });
    assert_eq!(go(wheel, Mods::SHIFT), Decision::RewriteScroll { dx: -1.0, dy: 0.0, clear: Mods::SHIFT });
    for b in [2, 3, 4] {
        assert_eq!(go(RawEvent::MouseButton { button: b, down: true }, Mods::NONE), Decision::Block, "{b}");
    }
    a.shutdown();
}

/// FR-INP-009, 012, 065: 장치·별칭, 적용 중인 스킴과 출처, 비상 해제 조합이 보인다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_inp_009_012_065_settings_page() {
    let (a, sink, _) = start("page", CONFIG).await;
    let row = |prefix: &str| -> Option<SettingRowVm> {
        let vm = sink.0.lock();
        let page = &vm.as_ref()?.page;
        page.sections.iter().flat_map(|s| &s.rows).find(|r| r.key.starts_with(prefix)).cloned()
    };
    a.invoke_async("settings.window.open", json!({"path": "input"}), Origin::Palette, false).await.unwrap();
    assert!(until(|| row("input-device:").is_some()).await);
    assert_eq!(row("input-device:").unwrap().key, "input-device:046d:c52b:S1");
    let applied = row("input-applied:mouse").unwrap();
    assert_eq!(applied.control, ControlVm::Info { value: "default ← 마우스".into() });
    assert!(applied.description.contains("direction: 마우스"), "{}", applied.description);
    assert!(row("input-scheme:마우스").unwrap().description.contains("linearmouse"));
    let last = sink.0.lock().as_ref().unwrap().page.sections.last().unwrap().rows[0].clone();
    assert_eq!(
        (last.key.as_str(), last.control),
        ("input-emergency", ControlVm::Info { value: "양쪽 Shift를 누른 채 Esc".into() })
    );

    let set = |key: &str, v: &str| a.settings_intent(json!({"intent": "set_value", "key": key, "toml_value": v}));
    set("input-device:046d:c52b:S1", "\"책상\"");
    assert!(until(|| row("input-device:").unwrap().control == ControlVm::Text { value: "책상".into() }).await);
    set("input-scheme:마우스", "false");
    assert!(until(|| row("input-scheme:마우스").unwrap().control == ControlVm::Toggle { on: false }).await);

    // 모듈이 꺼져 있어도 조합은 보인다. 설정에서 고른 조합을 따른다.
    a.config().set("input.safety.bypass", "\"esc-x5\"", Target::Config).unwrap();
    a.settings_intent(json!({"intent": "set_module_enabled", "module": "input", "enabled": false}));
    let want = ControlVm::Info { value: "Esc를 2초 안에 다섯 번".into() };
    assert!(until(|| row("input-emergency").unwrap().control == want && row("input-device:").is_none()).await);
    a.shutdown();
}

/// FR-CMD-019: 단축키를 떼면 그 커맨드의 끝을 알린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_019_hotkey_release_event() {
    let (a, _, fake) = start("release", "").await;
    let mut rx = a.manager().env().bus.subscribe();
    let (key, mods) = (Key::Left, Mods::CTRL | Mods::ALT);
    assert_eq!(fake.inject(RawEvent::KeyDown { key, mods, repeat: false }, monotonic_us()), Decision::Block);
    assert_eq!(fake.inject(RawEvent::KeyUp { key, mods }, monotonic_us()), Decision::Block);
    let got = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(CoreEvent::CommandReleased { command }) = rx.recv().await {
                return command;
            }
        }
    });
    assert_eq!(got.await.unwrap(), "window.snap.left-half");
    a.shutdown();
}
