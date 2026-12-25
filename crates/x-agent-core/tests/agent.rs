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
}

impl ShellSink for Recorder {
    fn palette(&self, vm: PaletteVm) {
        self.palettes.lock().push(vm)
    }
    fn hud(&self, vm: HudVm) {
        self.huds.lock().push(vm)
    }
    fn status_items(&self, _: StatusItemsVm) {}
    fn panel(&self, _: PanelVm) {}
    fn settings(&self, _: SettingsVm) {}
    fn safe_mode(&self, _: SafeModeVm) {}
    fn request(&self, _: ShellRequest) {}
}

fn tmp_dirs(name: &str) -> Dirs {
    let p = std::env::temp_dir().join(format!("x-agent-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    Dirs::with_root(p)
}

async fn start(fake: &Fake, name: &str) -> (Arc<Agent>, Arc<Recorder>) {
    let rec = Arc::new(Recorder::default());
    let a = Agent::start_in(AgentOptions {
        platform: fake.platform(),
        permissions: None,
        shell: rec.clone(),
        system_lang: "ko".into(),
        dirs: Some(tmp_dirs(name)),
        control_api: false,
        watchdog: false,
    })
    .await
    .unwrap();
    (a, rec)
}

fn left_half() -> Rect {
    Rect::new(MAIN_WORK.x, MAIN_WORK.y, MAIN_WORK.w / 2, MAIN_WORK.h)
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(150)).await;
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
