//! 여러 창 정렬 (specs/02 §4.9).
#![allow(clippy::result_large_err)]
mod common;

use std::sync::Arc;

use x_core::store::MemoryStore;
use x_core::{CommandError, Done, Invocation, ModuleFactory, ModuleInstance, Origin};
use x_mod_window::WindowModule;
use x_pal::{Display, DisplayId, PalError, Rect, WindowId, WindowInfo};
use x_pal_fake::{Fake, MAIN_WORK, Profile};

type Module = Arc<dyn ModuleInstance>;

/// 앱 a의 창 1·2·3과 앱 b의 창 4·5. 번호가 작을수록 앞이고 1이 활성이다.
fn five() -> Fake {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.windows.clear());
    for (i, app) in [(1, "a"), (2, "a"), (3, "a"), (4, "b"), (5, "b")] {
        fake.put_window(WindowInfo {
            id: WindowId(i),
            app_id: app.into(),
            pid: if app == "a" { 10 } else { 20 },
            frame: Rect::new(100 + i as i32 * 20, 100, 500, 400),
            fullscreen: false,
            movable: true,
            resizable: true,
            is_dialog: false,
            title: Some(format!("창 {i}")),
        });
    }
    fake.focus_window(Some(WindowId(1)));
    fake
}

async fn start(fake: &Fake, cfg: &str, store: Option<Arc<MemoryStore>>) -> (Module, common::TestEnv) {
    let te = common::env(fake.platform(), store);
    let cfg: toml::Value = toml::from_str(cfg).unwrap();
    (WindowModule::default().start(common::ctx("window", &te.env, cfg)).await.unwrap(), te)
}

async fn run(m: &Module, cmd: &str) -> Result<Done, CommandError> {
    m.handle(Invocation::new(cmd, Origin::Hotkey)).await
}

fn key(r: Result<Done, CommandError>) -> String {
    match r {
        Err(CommandError::Failed { reason }) => reason.key,
        other => panic!("{other:?}"),
    }
}

fn frames(f: &Fake) -> Vec<Rect> {
    (1..=5).map(|i| f.frame(WindowId(i))).collect()
}

/// FR-WIN-090: 앞의 앱만 격자·가로·세로·겹치기로 놓고, 한 번에 되돌린다.
#[tokio::test]
async fn fr_win_090_aligns_the_front_app() {
    let f = five();
    let was = frames(&f);
    let (m, _te) = start(&f, "", None).await;
    let done = run(&m, "window.align.grid").await.unwrap();
    let (w, h) = (MAIN_WORK.w, MAIN_WORK.h);
    let now = frames(&f);
    assert_eq!((now[0].x, now[0].w, now[1].x), (0, w / 2, w / 2));
    assert_eq!((now[2].x, now[2].w), (0, w), "남은 창이 마지막 줄을 채운다");
    assert_eq!(now[3..], was[3..], "다른 앱은 그대로다");
    assert!(now[0].h.abs_diff(h / 2) <= 1);
    (done.undo.unwrap().run)().await.unwrap();
    assert_eq!(frames(&f), was);
    run(&m, "window.align.columns").await.unwrap();
    assert!(frames(&f)[..3].iter().all(|r| r.h == h && r.w == w / 3));
    run(&m, "window.align.rows").await.unwrap();
    assert!(frames(&f)[..3].iter().all(|r| r.w == w));
    run(&m, "window.align.stack").await.unwrap();
    assert!(frames(&f)[..3].iter().all(|r| *r == MAIN_WORK));
}

/// FR-WIN-091: 모든 앱을 놓을 때 같은 앱의 창이 이웃하고, 수를 넘으면 앞의 것만 놓는다.
#[tokio::test]
async fn fr_win_091_all_apps_and_the_limit() {
    let f = five();
    let (m, _te) = start(&f, "", None).await;
    run(&m, "window.align.all-columns").await.unwrap();
    let now = frames(&f);
    assert!(now.windows(2).all(|p| p[0].right() == p[1].x));
    run(&m, "window.align.by-app").await.unwrap();
    let now = frames(&f);
    assert!(now[0] == now[1] && now[1] == now[2] && now[3] == now[4] && now[0] != now[3]);
    let f = five();
    let was = frames(&f);
    let (m, _te) = start(&f, "[align]\nmax_windows = 2\n", None).await;
    let done = run(&m, "window.align.all-columns").await.unwrap();
    assert_eq!(done.feedback.unwrap().text.key, "window.align.some");
    let now = frames(&f);
    assert_eq!(now[2..], was[2..]);
    assert_eq!(now[0].right(), now[1].x);
}

/// FR-WIN-092: 앱마다 마지막 정렬을 기억하고, 정렬 전 자리와 맞바꾼다.
#[tokio::test]
async fn fr_win_092_last_layout_and_restore_toggle() {
    let f = five();
    let was = frames(&f);
    let store = Arc::new(MemoryStore::default());
    let (m, _te) = start(&f, "", Some(store.clone())).await;
    assert_eq!(key(run(&m, "window.align.restore").await), "window.align.nothing");
    run(&m, "window.align.rows").await.unwrap();
    let rows = frames(&f);
    run(&m, "window.align.restore").await.unwrap();
    assert_eq!(frames(&f), was);
    run(&m, "window.align.restore").await.unwrap();
    assert_eq!(frames(&f), rows, "한 번 더 부르면 정렬한 자리로 돌아온다");
    run(&m, "window.align.restore").await.unwrap();
    let (m, _te) = start(&f, "", Some(store)).await;
    run(&m, "window.align.last").await.unwrap();
    assert_eq!(frames(&f), rows, "다시 켜도 기억한다");
}

/// FR-WIN-092: 앱의 창을 모두 다음 디스플레이에 정렬한다.
#[tokio::test]
async fn fr_win_092_next_display() {
    let f = five();
    let (m, _te) = start(&f, "", None).await;
    assert_eq!(key(run(&m, "window.align.next-display").await), "window.display.only_one");
    let right = Rect::new(MAIN_WORK.w, 0, 1000, 800);
    f.with(|w| {
        let first = w.displays[0].clone();
        w.displays.push(Display {
            id: DisplayId("side".into()),
            frame: right,
            work_area: right,
            primary: false,
            ..first
        });
    });
    run(&m, "window.align.next-display").await.unwrap();
    assert!(frames(&f)[..3].iter().all(|r| r.x >= right.x && r.right() <= right.right()));
}

/// FR-WIN-093: 번호로 가고, 겹친 창은 번호나 방향키로 차례로 넘긴다.
#[tokio::test]
async fn fr_win_093_slots_and_stacks() {
    let f = five();
    let (m, _te) = start(&f, "", None).await;
    let front = || f.with(|w| w.focused.unwrap().0);
    assert_eq!(key(run(&m, "window.focus.slot-1").await), "window.align.not_aligned");
    run(&m, "window.align.grid").await.unwrap();
    run(&m, "window.focus.slot-3").await.unwrap();
    assert_eq!(front(), 3);
    assert_eq!(key(run(&m, "window.focus.slot-4").await), "window.align.empty_slot");
    let at = run(&m, "window.focus.where").await.unwrap().feedback.unwrap().text;
    assert_eq!(at.key, "window.align.at");
    run(&m, "window.focus.slot-1").await.unwrap();
    run(&m, "window.align.stack").await.unwrap();
    run(&m, "window.focus.right").await.unwrap();
    assert_eq!(front(), 2);
    run(&m, "window.focus.left").await.unwrap();
    assert_eq!(front(), 1);
    assert_eq!(key(run(&m, "window.focus.left").await), "window.focus.none");
    // 앱별로 모으면 번호는 앱이고, 같은 번호를 다시 부르면 그 앱의 다음 창이다.
    run(&m, "window.align.by-app").await.unwrap();
    for want in [4, 5, 4] {
        run(&m, "window.focus.slot-2").await.unwrap();
        assert_eq!(front(), want);
    }
}

/// FR-WIN-090: 전체 화면·대화상자·제외한 앱은 건드리지 않고, 응답 없는 창이 있어도 나머지는 놓는다.
#[tokio::test]
async fn fr_win_090_skips_what_it_must() {
    let f = five();
    f.with(|w| {
        w.windows.get_mut(&WindowId(2)).unwrap().fullscreen = true;
        w.windows.get_mut(&WindowId(3)).unwrap().is_dialog = true;
    });
    let was = frames(&f);
    let (m, _te) = start(&f, "ignore = [\"b\"]\n", None).await;
    run(&m, "window.align.all-grid").await.unwrap();
    let now = frames(&f);
    assert_eq!(now[0], MAIN_WORK);
    assert_eq!(now[1..], was[1..]);
    f.fail_next("windows", PalError::Timeout);
    assert!(run(&m, "window.align.grid").await.is_err());
}

/// 창 제목은 화면에만 보이고, 읽기는 앞의 앱만 센다.
#[tokio::test]
async fn fr_win_094_reads_titles_of_the_front_app() {
    let f = five();
    let (m, _te) = start(&f, "", None).await;
    let t = run(&m, "window.focus.read").await.unwrap().feedback.unwrap().text;
    let text = x_i18n::Catalog::builtin().render(x_i18n::Lang::Ko, &t);
    assert!(text.contains("창 3개") && text.contains("1 창 1, 2 창 2") && !text.contains("창 4"), "{text}");
}

/// FR-WIN-095: 가운데 2/3와 가로 띠.
#[tokio::test]
async fn fr_win_095_new_positions() {
    let f = five();
    let (m, _te) = start(&f, "", None).await;
    run(&m, "window.snap.center-two-thirds").await.unwrap();
    let r = f.frame(WindowId(1));
    assert_eq!((r.x, r.w, r.h), (MAIN_WORK.w / 6, MAIN_WORK.w * 2 / 3, MAIN_WORK.h));
    run(&m, "window.snap.row-4").await.unwrap();
    let r = f.frame(WindowId(1));
    assert_eq!((r.w, r.bottom()), (MAIN_WORK.w, MAIN_WORK.bottom()));
    assert!(r.h.abs_diff(MAIN_WORK.h / 4) <= 1);
}
