#![allow(clippy::result_large_err)] // x-core CommandError 크기 (lib.rs 주석 참고)
mod common;

use std::sync::Arc;

use x_core::{CommandError, Done, Grade, Invocation, ModuleFactory, ModuleInstance, Origin};
use x_i18n::{Catalog, Lang};
use x_mod_window::WindowModule;
use x_mod_window::geom::transfer;
use x_pal::{Display, DisplayId, Permission, Rect, WindowId, WindowInfo};
use x_pal_fake::{Fake, MAIN_WORK, Profile, WindowQuirk};

const W1: WindowId = WindowId(1);
const START: Rect = Rect::new(200, 200, 800, 600);

async fn start(fake: &Fake, config: &str) -> (Arc<dyn ModuleInstance>, common::TestEnv) {
    let te = common::env(fake.platform(), None);
    let cfg: toml::Value = toml::from_str(config).unwrap();
    let inst = WindowModule::default().start(common::ctx("window", &te.env, cfg)).await.unwrap();
    (inst, te)
}

async fn run(inst: &Arc<dyn ModuleInstance>, cmd: &str) -> Result<Done, CommandError> {
    inst.handle(Invocation::new(cmd, Origin::Hotkey)).await
}

async fn undo(done: Done) -> Result<(), CommandError> {
    (done.undo.expect("되돌리기 정보가 있어야 한다").run)().await
}

fn failed_key(r: Result<Done, CommandError>) -> String {
    match r {
        Err(CommandError::Failed { reason }) => reason.key,
        other => panic!("Failed가 아니다: {other:?}"),
    }
}

/// FR-WIN-008, FR-WIN-014, §13: Mod+← 세 번 → 1/2, 2/3, 1/3, 되돌리기 세 번 → 처음 프레임.
#[tokio::test]
async fn left_half_cycles_and_undo_restores() {
    let fake = Fake::new(Profile::Macos);
    let (inst, _te) = start(&fake, "").await;
    let d1 = run(&inst, "window.snap.left-half").await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(0, 25, 960, 1055));
    let d2 = run(&inst, "window.snap.left-half").await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(0, 25, 1280, 1055));
    let d3 = run(&inst, "window.snap.left-half").await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(0, 25, 640, 1055));
    // 순환은 처음으로 돈다.
    let d4 = run(&inst, "window.snap.left-half").await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(0, 25, 960, 1055));
    undo(d4).await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(0, 25, 640, 1055));
    undo(d3).await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(0, 25, 1280, 1055));
    undo(d2).await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(0, 25, 960, 1055));
    undo(d1).await.unwrap();
    assert_eq!(fake.frame(W1), START);
}

/// FR-WIN-001, 002, 003, 005, 010, 081: 모든 고정 위치의 자리. 간격을 두면 이웃한 두 창의 보이는 틈이
/// 정확히 `window.gap`이고 화면 가장자리는 `window.gap_outer`다.
#[tokio::test]
async fn fr_win_001_every_fixed_position_with_and_without_gaps() {
    // (커맨드, 열 시작, 열 끝, 행 시작, 행 끝) — 작업 영역의 6분의 1과 2분의 1 단위.
    let table = [
        ("left-half", 0, 3, 0, 2),
        ("right-half", 3, 6, 0, 2),
        ("top-half", 0, 6, 0, 1),
        ("bottom-half", 0, 6, 1, 2),
        ("top-left", 0, 3, 0, 1),
        ("top-right", 3, 6, 0, 1),
        ("bottom-left", 0, 3, 1, 2),
        ("bottom-right", 3, 6, 1, 2),
        ("first-third", 0, 2, 0, 2),
        ("center-third", 2, 4, 0, 2),
        ("last-third", 4, 6, 0, 2),
        ("first-two-thirds", 0, 4, 0, 2),
        ("last-two-thirds", 2, 6, 0, 2),
        ("top-left-sixth", 0, 2, 0, 1),
        ("top-center-sixth", 2, 4, 0, 1),
        ("top-right-sixth", 4, 6, 0, 1),
        ("bottom-left-sixth", 0, 2, 1, 2),
        ("bottom-center-sixth", 2, 4, 1, 2),
        ("bottom-right-sixth", 4, 6, 1, 2),
    ];
    for (gap, outer) in [(0, 0), (12, 20)] {
        let mut out = std::collections::HashMap::new();
        for (name, c0, c1, r0, r1) in table {
            let fake = Fake::new(Profile::Macos);
            let (inst, _te) = start(&fake, &format!("gap = {gap}\ngap_outer = {outer}")).await;
            run(&inst, &format!("window.snap.{name}")).await.unwrap();
            let f = fake.frame(W1);
            let w = MAIN_WORK;
            // 안쪽 변은 간격의 절반만큼, 바깥 변은 가장자리 간격만큼 들어온다. 나머지 픽셀은 1 px까지.
            let edge = |k: i32, n: i32, a: i32, len: i32, low: bool| match (k == 0, k == n) {
                (true, _) => a + outer,
                (_, true) => a + len - outer,
                _ => {
                    let mid = a + outer + (len - 2 * outer - (n - 1) * gap) * k / n + gap * (k - 1);
                    if low { mid + gap } else { mid }
                }
            };
            // 6칸이 아니라 실제로 나누는 칸 수로 센다.
            let cols = if (c0, c1) == (0, 6) {
                1
            } else if c0 % 3 == 0 && c1 % 3 == 0 {
                2
            } else {
                3
            };
            let (k0, k1) = (c0 * cols / 6, c1 * cols / 6);
            let rows = if (r0, r1) == (0, 2) { 1 } else { 2 };
            let (j0, j1) = (r0 * rows / 2, r1 * rows / 2);
            let want = [
                edge(k0, cols, w.x, w.w, true),
                edge(k1, cols, w.x, w.w, false),
                edge(j0, rows, w.y, w.h, true),
                edge(j1, rows, w.y, w.h, false),
            ];
            let got = [f.x, f.right(), f.y, f.bottom()];
            assert!(want.iter().zip(got).all(|(a, b)| (a - b).abs() <= 1), "{name} {gap}/{outer}: {got:?} ≠ {want:?}");
            out.insert(name, f);
        }
        for (a, b) in [("left-half", "right-half"), ("first-third", "center-third"), ("first-two-thirds", "last-third")]
        {
            assert_eq!(out[b].x - out[a].right(), gap, "{a} | {b}");
        }
        assert_eq!(out["bottom-half"].y - out["top-half"].bottom(), gap);
    }
}

/// FR-WIN-008: 오른쪽 절반은 오른쪽 변을 고정한 채 순환한다. 다른 커맨드나 사용자 이동은 순환을 끊는다.
#[tokio::test]
async fn cycle_keeps_anchor_and_resets() {
    let fake = Fake::new(Profile::Macos);
    let (inst, _te) = start(&fake, "gap = 10").await;
    run(&inst, "window.snap.right-half").await.unwrap();
    let a = fake.frame(W1);
    assert_eq!(a.right(), 1920 - 10);
    run(&inst, "window.snap.right-half").await.unwrap();
    let b = fake.frame(W1);
    assert_eq!(b.right(), 1920 - 10);
    assert!(b.w > a.w);
    // 사용자가 창을 옮기면 다음 실행은 1/2부터.
    fake.platform().windows.set_frame(W1, Rect::new(100, 100, 500, 500)).unwrap();
    run(&inst, "window.snap.right-half").await.unwrap();
    assert_eq!(fake.frame(W1), a);
    // 다른 커맨드 뒤에도 1/2부터.
    run(&inst, "window.snap.left-half").await.unwrap();
    run(&inst, "window.snap.right-half").await.unwrap();
    assert_eq!(fake.frame(W1), a);
}

/// FR-WIN-009: 빈 순환 목록이면 순환하지 않는다.
#[tokio::test]
async fn empty_cycle_disables_cycling() {
    let fake = Fake::new(Profile::Macos);
    let (inst, _te) = start(&fake, "[snap]\ncycle = []").await;
    run(&inst, "window.snap.left-half").await.unwrap();
    run(&inst, "window.snap.left-half").await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(0, 25, 960, 1055));
}

/// FR-WIN-007: restore는 자유 프레임(첫 배치 직전 프레임)으로 되돌린다.
#[tokio::test]
async fn restore_returns_to_free_frame() {
    let fake = Fake::new(Profile::Macos);
    let (inst, _te) = start(&fake, "").await;
    assert_eq!(failed_key(run(&inst, "window.snap.restore").await), "window.restore.no_free_frame");
    run(&inst, "window.snap.maximize").await.unwrap();
    assert_eq!(fake.frame(W1), MAIN_WORK);
    run(&inst, "window.snap.top-left").await.unwrap();
    run(&inst, "window.snap.center").await.unwrap();
    let d = run(&inst, "window.snap.restore").await.unwrap();
    assert_eq!(fake.frame(W1), START);
    undo(d).await.unwrap();
    assert_ne!(fake.frame(W1), START);
}

/// FR-WIN-006: 최대화, 거의 최대화, 가운데로.
#[tokio::test]
async fn maximize_almost_and_center() {
    let fake = Fake::new(Profile::Macos);
    let (inst, _te) = start(&fake, "[snap]\nalmost_maximize = \"90%\"").await;
    run(&inst, "window.snap.center").await.unwrap();
    let c = fake.frame(W1);
    assert_eq!((c.w, c.h), (800, 600));
    assert_eq!(c.x, (1920 - 800) / 2);
    run(&inst, "window.snap.almost-maximize").await.unwrap();
    let a = fake.frame(W1);
    assert_eq!(a.w, 1728);
    assert!((a.h - 950).abs() <= 1, "{a:?}");
    assert_eq!(a.x, (1920 - 1728) / 2);
}

/// FR-WIN-004: 세로가 긴 디스플레이에서는 3분할을 행으로 나눈다.
#[tokio::test]
async fn thirds_use_rows_on_portrait() {
    let fake = Fake::new(Profile::Macos);
    fake.set_displays(vec![Display {
        id: DisplayId("portrait".into()),
        frame: Rect::new(0, 0, 1080, 1920),
        work_area: Rect::new(0, 0, 1080, 1920),
        scale: 1.0,
        primary: true,
        builtin: false,
    }]);
    let (inst, _te) = start(&fake, "").await;
    run(&inst, "window.snap.first-third").await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(0, 0, 1080, 640));
    run(&inst, "window.snap.last-two-thirds").await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(0, 640, 1080, 1280));
}

/// FR-WIN-012: 제외 목록의 앱은 배치하지 않고 이유를 알린다. toggle과 그 되돌리기.
#[tokio::test]
async fn ignore_list_and_toggle() {
    let fake = Fake::new(Profile::Macos);
    let (inst, te) = start(&fake, "ignore = [\"com.example.editor\"]").await;
    assert_eq!(failed_key(run(&inst, "window.snap.left-half").await), "window.ignored");
    assert_eq!(fake.frame(W1), START);
    assert_eq!(te.env.bus.get("window.ignore.apps"), Some(serde_json::json!(["com.example.editor"])));

    let d = run(&inst, "window.ignore.toggle").await.unwrap();
    assert_eq!(d.result.as_ref().unwrap()["ignored"], false);
    run(&inst, "window.snap.left-half").await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(0, 25, 960, 1055));
    undo(d).await.unwrap();
    assert_eq!(failed_key(run(&inst, "window.snap.right-half").await), "window.ignored");

    // 다른 앱을 인자로 넣고 상태 저장소에 남는지.
    let inv = Invocation::new("window.ignore.toggle", Origin::Palette)
        .with_arg("app", x_core::ArgValue::Str("com.example.game".into()));
    inst.handle(inv).await.unwrap();
    assert_eq!(
        x_core::store::StateStore::get(&*te.store, "window", "ignore_added"),
        Some(serde_json::json!(["com.example.game"]))
    );
}

/// FR-WIN-015: 전체 화면, 대화상자, 옮길 수 없는 창은 배치하지 않는다. 창이 없으면 알린다.
#[tokio::test]
async fn refuses_unplaceable_windows() {
    let fake = Fake::new(Profile::Macos);
    let (inst, _te) = start(&fake, "").await;
    fake.with(|w| w.windows.get_mut(&W1).unwrap().fullscreen = true);
    assert_eq!(failed_key(run(&inst, "window.snap.maximize").await), "window.refuse.fullscreen");
    fake.with(|w| {
        let win = w.windows.get_mut(&W1).unwrap();
        win.fullscreen = false;
        win.is_dialog = true;
    });
    assert_eq!(failed_key(run(&inst, "window.snap.maximize").await), "window.refuse.dialog");
    fake.with(|w| {
        let win = w.windows.get_mut(&W1).unwrap();
        win.is_dialog = false;
        win.movable = false;
    });
    assert_eq!(failed_key(run(&inst, "window.snap.maximize").await), "window.refuse.not_movable");
    fake.focus_window(None);
    assert_eq!(failed_key(run(&inst, "window.snap.maximize").await), "window.no_window");
}

/// FR-WIN-013: 최소 크기를 강제하는 창은 기준 변을 맞춰 받아들이고 "부분 적용"을 한 번 알린다.
#[tokio::test]
async fn min_size_quirk_is_partial() {
    let fake = Fake::new(Profile::Macos);
    fake.set_quirk(W1, WindowQuirk { min_w: 1200, ..Default::default() });
    let (inst, _te) = start(&fake, "").await;
    let d = run(&inst, "window.snap.right-half").await.unwrap();
    assert_eq!(d.result.as_ref().unwrap()["partial"], true);
    let fb = d.feedback.as_ref().expect("부분 적용 피드백");
    assert_eq!(fb.text.key, "window.partial");
    // 오른쪽 변을 맞추고 작업 영역 안에 있다.
    let f = fake.frame(W1);
    assert_eq!(f.w, 1200);
    assert_eq!(f.right(), 1920);
    // 같은 앱에는 세션당 한 번만 알린다.
    let d2 = run(&inst, "window.snap.left-half").await.unwrap();
    assert_eq!(d2.result.as_ref().unwrap()["partial"], true);
    assert!(d2.feedback.is_none());
    assert_eq!(fake.frame(W1).x, 0);
}

/// FR-WIN-013, §8.5 `size-twice`: 첫 크기 요청을 무시하는 앱은 한 번 더 써서 맞춘다.
#[tokio::test]
async fn size_twice_retry_succeeds() {
    let fake = Fake::new(Profile::Macos);
    fake.set_quirk(W1, WindowQuirk { ignore_first_resize: true, ..Default::default() });
    let (inst, _te) = start(&fake, "").await;
    let d = run(&inst, "window.snap.left-half").await.unwrap();
    assert_eq!(d.result.as_ref().unwrap()["partial"], false);
    assert_eq!(fake.frame(W1), Rect::new(0, 25, 960, 1055));
    let sets = fake.calls().iter().filter(|c| matches!(c, x_pal_fake::Call::SetFrame(..))).count();
    assert_eq!(sets, 2);
}

/// FR-WIN-083, §11: Wayland(지원하지 않는 컴포지터)에서는 Unavailable.
#[tokio::test]
async fn wayland_is_unavailable() {
    let fake = Fake::new(Profile::LinuxWayland);
    let (inst, _te) = start(&fake, "").await;
    let r = run(&inst, "window.snap.left-half").await;
    assert!(matches!(r, Err(CommandError::Unavailable { .. })), "{r:?}");
}

fn two_displays() -> Vec<Display> {
    vec![
        Display {
            id: DisplayId("ext".into()),
            frame: Rect::new(1920, 0, 2560, 1440),
            work_area: Rect::new(1920, 0, 2560, 1440),
            scale: 1.0,
            primary: false,
            builtin: false,
        },
        Display {
            id: DisplayId("main".into()),
            frame: Rect::new(0, 0, 1920, 1080),
            work_area: MAIN_WORK,
            scale: 2.0,
            primary: true,
            builtin: true,
        },
    ]
}

/// FR-WIN-020, 021: 다음·이전 디스플레이. 비율 유지, 스냅된 창은 같은 위치를 다시 계산, 끝에서 처음으로.
#[tokio::test]
async fn display_next_previous_transfer() {
    let fake = Fake::new(Profile::Macos);
    fake.set_displays(two_displays());
    let (inst, _te) = start(&fake, "").await;
    let d = run(&inst, "window.display.next").await.unwrap();
    let expect = transfer(START, MAIN_WORK, Rect::new(1920, 0, 2560, 1440));
    assert_eq!(fake.frame(W1), expect);
    undo(d).await.unwrap();
    assert_eq!(fake.frame(W1), START);

    run(&inst, "window.snap.left-half").await.unwrap();
    run(&inst, "window.display.next").await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(1920, 0, 1280, 1440));
    // 오른쪽 끝에서 다음은 처음(왼쪽)으로 돈다.
    run(&inst, "window.display.next").await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(0, 25, 960, 1055));
    run(&inst, "window.display.previous").await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(1920, 0, 1280, 1440));
    // 옮긴 뒤에도 같은 커맨드를 반복하면 순환한다.
    run(&inst, "window.snap.left-half").await.unwrap();
    assert_eq!(fake.frame(W1), Rect::new(1920, 0, 1707, 1440));
}

/// FR-WIN-020: 디스플레이가 하나면 이유를 알린다.
#[tokio::test]
async fn display_next_single_display() {
    let fake = Fake::new(Profile::Macos);
    let (inst, _te) = start(&fake, "").await;
    assert_eq!(failed_key(run(&inst, "window.display.next").await), "window.display.only_one");
}

/// §11: 되돌리려는 창이 이미 닫혔으면 실패한다.
#[tokio::test]
async fn undo_on_closed_window_fails() {
    let fake = Fake::new(Profile::Macos);
    let (inst, _te) = start(&fake, "").await;
    let d = run(&inst, "window.snap.maximize").await.unwrap();
    fake.close_window(W1);
    match undo(d).await {
        Err(CommandError::Failed { reason }) => assert_eq!(reason.key, "window.undo.closed"),
        other => panic!("{other:?}"),
    }
}

/// §5: 키 자동 반복은 무시한다.
#[tokio::test]
async fn key_repeat_is_ignored() {
    let fake = Fake::new(Profile::Macos);
    let (inst, _te) = start(&fake, "").await;
    let mut inv = Invocation::new("window.snap.left-half", Origin::Hotkey);
    inv.context.repeat = true;
    let d = inst.handle(inv).await.unwrap();
    assert!(d.undo.is_none());
    assert_eq!(fake.frame(W1), START);
}

/// FR-WIN-011: `window` 인자로 대상 창을 고른다.
#[tokio::test]
async fn window_argument_selects_target() {
    let fake = Fake::new(Profile::Macos);
    fake.add_window(WindowInfo {
        id: WindowId(7),
        app_id: "com.example.chat".into(),
        pid: 7,
        frame: Rect::new(10, 40, 300, 300),
        fullscreen: false,
        movable: true,
        resizable: true,
        is_dialog: false,
        title: None,
    });
    let (inst, _te) = start(&fake, "").await;
    let inv = Invocation::new("window.snap.maximize", Origin::Cli)
        .with_arg("window", x_core::ArgValue::Str("app:com.example.chat".into()));
    inst.handle(inv).await.unwrap();
    assert_eq!(fake.frame(WindowId(7)), MAIN_WORK);
    assert_eq!(fake.frame(W1), START);
}

/// FR-WIN-025: 가상 데스크톱 이동은 공개 API가 없어 이유와 함께 거절한다.
#[tokio::test]
async fn fr_win_025_desktop_move_is_unsupported() {
    let fake = Fake::new(Profile::Macos);
    let (inst, _te) = start(&fake, "").await;
    for c in ["window.desktop.next", "window.desktop.previous"] {
        match run(&inst, c).await {
            Err(CommandError::Unavailable { reason, .. }) => assert_eq!(reason.key, "window.desktop.unsupported"),
            other => panic!("{c}: {other:?}"),
        }
    }
    assert_eq!(fake.frame(W1), START);
}

/// 매니페스트: §5 커맨드 전체, 문구 키(ko·en), 권한, macOS 가상 데스크톱 X 등급.
#[test]
fn manifest_is_complete_and_localized() {
    let m = WindowModule::default().manifest();
    assert_eq!(m.commands.len(), 49);
    assert!(m.commands.iter().all(|c| !c.planned));
    let cat = Catalog::builtin();
    assert!(cat.has(Lang::Ko, "module.window.title") && cat.has(Lang::En, "module.window.title"));
    for c in &m.commands {
        assert!(x_core::CommandId::is_valid(c.id.as_str()), "{}", c.id);
        for lang in Lang::ALL {
            assert!(cat.has(lang, &c.title.key), "{lang:?} {}", c.title.key);
            assert!(cat.has(lang, &c.description.key), "{lang:?} {}", c.description.key);
            for a in &c.args {
                assert!(cat.has(lang, &a.label.key), "{lang:?} {}", a.label.key);
            }
        }
        if c.id.as_str().starts_with("window.snap.") {
            assert!(c.permissions.contains(&Permission::Accessibility));
            assert_eq!(c.concurrency, x_core::Concurrency::Queue);
            assert_eq!(c.undo, x_core::UndoSupport::Supported);
            assert!(!c.keywords.is_empty());
        }
        if c.id.as_str().starts_with("window.desktop.") {
            assert_eq!(c.availability.macos, Grade::X);
        }
    }
    for key in [
        "window.no_window",
        "window.ignored",
        "window.partial",
        "window.refuse.fullscreen",
        "window.undo.closed",
        "window.restore.no_free_frame",
        "window.display.only_one",
        "window.desktop.unsupported",
    ] {
        assert!(cat.has(Lang::Ko, key) && cat.has(Lang::En, key), "{key}");
    }
}
