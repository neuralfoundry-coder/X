#![allow(clippy::result_large_err)]
//! 드래그 스냅, 구역 세트, 규칙, 배치, 방사형 메뉴 (specs/02 §4.3–4.7). 훅과 창 이벤트는 가짜로 넣는다.
mod common;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use x_core::store::StateStore;
use x_core::{
    ArgValue, CommandError, Done, Invocation, Invoker, ModuleFactory, ModuleInstance, Origin, Outcome, OutcomeStatus,
};
use x_mod_window::WindowModule;
use x_pal::drag::{PointerEvent, PointerPhase};
use x_pal::input::{Decision, Key, Mods, RawEvent, monotonic_us};
use x_pal::{Display, DisplayId, EdgeTiling, FrameOrder, Point, Rect, WindowId, WindowInfo};
use x_pal_fake::{Call, Fake, MAIN_WORK, Profile};
use x_viewmodel::ShellRequest;

/// FR-WIN-084: 이 앱만 허용되지 않으면 `Blocked`로 끝나고 그 앱을 알린다. 권한 전체가 없으면 앱 탓으로 적지 않는다.
#[tokio::test]
async fn fr_win_084_app_not_allowed_is_blocked_and_reported() {
    let blocked = |key: &str| x_pal::PalError::Blocked {
        reason: key.into(),
        remedy: x_pal::Remedy::GrantPermission(x_pal::Permission::Accessibility),
    };
    let r = start("").await;
    let seen = || r.te.env.bus.get(x_mod_window::CONTROL_OBSERVED);
    r.fake.fail_next("windows", blocked("pal.windows.accessibility"));
    assert!(r.run("window.snap.left-half", json!({})).await.is_err());
    assert_eq!(seen(), None);
    r.fake.fail_next("windows", blocked(x_pal::app_control::NOT_ALLOWED));
    let e = r.run("window.snap.left-half", json!({})).await.unwrap_err();
    let CommandError::Unavailable { capability: x_pal::Capability::Blocked { reason, .. }, .. } = &e else {
        panic!("{e:?}")
    };
    assert_eq!(reason.key, x_pal::app_control::NOT_ALLOWED);
    assert_eq!(seen().unwrap()["ok"], false);
    r.run("window.snap.left-half", json!({})).await.unwrap();
    assert_eq!(seen().unwrap()["ok"], true);
}

const W1: WindowId = WindowId(1);
const START: Rect = Rect::new(200, 200, 800, 600);
const MOD: Mods = Mods(Mods::CTRL.0 | Mods::ALT.0);

/// 코어 디스패처를 흉내 낸다: 설정 쓰기는 모듈에 다시 알리고, 창 커맨드는 모듈로 보낸다.
#[derive(Default)]
struct Router {
    inst: OnceLock<Arc<dyn ModuleInstance>>,
    config: Mutex<toml::Table>,
    calls: Mutex<Vec<Invocation>>,
}

#[async_trait]
impl Invoker for Router {
    async fn invoke(&self, inv: Invocation) -> Result<Outcome, CommandError> {
        self.calls.lock().push(inv.clone());
        let inst = self.inst.get().expect("모듈").clone();
        let mut result = None;
        if inv.command.as_str() == "settings.config.set" {
            assert_eq!(inv.origin, Origin::Internal);
            let key = inv.str_arg("key").unwrap().strip_prefix("window.").unwrap().to_string();
            let doc: toml::Table = format!("v = {}", inv.str_arg("value").unwrap()).parse().unwrap();
            let cfg = {
                let mut c = self.config.lock();
                let mut t = &mut *c;
                let mut parts: Vec<&str> = key.split('.').collect();
                let last = parts.pop().unwrap();
                for p in parts {
                    t = t.entry(p).or_insert(toml::Value::Table(Default::default())).as_table_mut().unwrap();
                }
                t.insert(last.into(), doc["v"].clone());
                toml::Value::Table(c.clone())
            };
            inst.on_config_changed(&cfg).await.unwrap();
        } else {
            result = inst.handle(inv).await?.result;
        }
        Ok(Outcome { status: OutcomeStatus::Done, result, message: None, undoable: false, undo_token: None })
    }
}

struct H {
    fake: Fake,
    inst: Arc<dyn ModuleInstance>,
    te: common::TestEnv,
    router: Arc<Router>,
    dir: PathBuf,
}

impl Drop for H {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn start_on(fake: Fake, config: &str) -> H {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("x-win-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut te = common::env(fake.platform(), None);
    let router = Arc::new(Router::default());
    te.env.invoker = router.clone();
    te.env.bus.set("config.dir", json!(dir));
    let cfg: toml::Table = config.parse().unwrap();
    *router.config.lock() = cfg.clone();
    let inst = WindowModule::default().start(common::ctx("window", &te.env, toml::Value::Table(cfg))).await.unwrap();
    let _ = router.inst.set(inst.clone());
    H { fake, inst, te, router, dir }
}

async fn start(config: &str) -> H {
    start_on(Fake::new(Profile::Macos), config).await
}

fn inv(cmd: &str, args: Value) -> Invocation {
    let mut i = Invocation::new(cmd, Origin::Hotkey);
    for (k, v) in args.as_object().unwrap() {
        let v = match v {
            Value::Bool(b) => ArgValue::Bool(*b),
            Value::Number(n) => ArgValue::Int(n.as_i64().unwrap()),
            v => ArgValue::Str(v.as_str().unwrap().into()),
        };
        i = i.with_arg(k, v);
    }
    i
}

async fn undo(d: Done) {
    (d.undo.expect("되돌리기").run)().await.unwrap();
}

/// 조건이 될 때까지 기다린다.
async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..400 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("시간 안에 되지 않음: {what}");
}

/// 처리될 시간을 준 뒤에도 일어나지 않아야 하는 일을 볼 때.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(60)).await;
}

impl H {
    async fn run(&self, cmd: &str, args: Value) -> Result<Done, CommandError> {
        self.inst.handle(inv(cmd, args)).await
    }

    fn last_view(&self, kind: &str) -> Option<Value> {
        self.te.sink.views.lock().iter().rev().find(|(k, _)| k == kind).map(|(_, v)| v.clone())
    }

    fn phase(&self) -> Option<String> {
        self.last_view("overlay.session").map(|v| v["phase"].as_str().unwrap().to_string())
    }

    fn pointer(&self, phase: PointerPhase, button: u8, x: i32, y: i32, mods: Mods) -> Decision {
        self.fake.inject_pointer(PointerEvent { phase, button, at: Point { x, y }, mods }, monotonic_us())
    }

    /// 셸 흉내: 포인터 위치의 영역을 표에서 찾는다.
    fn zone_at(&self, x: i64, y: i64, layer: &str) -> (Value, Option<Value>) {
        let t = self.last_view("overlay.zones").expect("영역 표");
        let hit = t["zones"].as_array().unwrap().iter().find(|z| {
            let r = &z["trigger"];
            let g = |k: &str| r[k].as_i64().unwrap();
            z["layer"] == layer && (g("x")..g("x") + g("w")).contains(&x) && (g("y")..g("y") + g("h")).contains(&y)
        });
        (t["generation"].clone(), hit.cloned())
    }

    /// 제목줄을 잡고 끌기 시작해 창이 따라 움직인 상태까지.
    async fn begin_drag(&self, id: WindowId) {
        let f = self.fake.frame(id);
        let (x, y) = (f.x + f.w / 4, f.y + 10);
        self.pointer(PointerPhase::Down, 0, x, y, Mods::NONE);
        self.pointer(PointerPhase::Drag, 0, x + 6, y, Mods::NONE);
        settle().await;
        self.fake.user_move(id, Rect::new(f.x + 20, f.y, f.w, f.h));
        until("드래그 시작", || self.phase().as_deref() == Some("begin")).await;
    }

    async fn drop_at(&self, x: i64, y: i64, layer: &str) -> Result<Done, CommandError> {
        self.pointer(PointerPhase::Up, 0, x as i32, y as i32, Mods::NONE);
        until("놓음", || self.phase().as_deref() == Some("release")).await;
        let (generation, zone) = self.zone_at(x, y, layer);
        match zone {
            Some(z) => {
                let cmd = z["command"].as_str().unwrap().to_string();
                self.run(&cmd, json!({ "generation": generation, "zone": z["id"] })).await
            }
            None => self.run("window.drag.drop", json!({ "generation": generation })).await,
        }
    }
}

fn window(id: u64, app: &str, frame: Rect) -> WindowInfo {
    WindowInfo {
        id: WindowId(id),
        app_id: app.into(),
        pid: id as i32,
        frame,
        fullscreen: false,
        movable: true,
        resizable: true,
        is_dialog: false,
        title: None,
    }
}

fn display(id: &str, frame: Rect, primary: bool) -> Display {
    let work_area = Rect::new(frame.x, frame.y + 25, frame.w, frame.h - 25);
    Display { id: DisplayId(id.into()), frame, work_area, scale: 1.0, primary, builtin: primary }
}

fn two() -> Vec<Display> {
    vec![display("main", Rect::new(0, 0, 1920, 1080), true), display("left", Rect::new(-1600, 0, 1600, 1000), false)]
}

/// FR-WIN-030, 032: 표를 미리 넘기고, 끄는 동안 코어를 부르지 않고, 놓은 자리에 배치하고 되돌린다.
#[tokio::test]
async fn fr_win_030_drag_to_edge_snaps_and_undoes() {
    let h = start("").await;
    assert!(h.zone_at(960, 0, "base").1.is_some(), "시작할 때 이미 표가 있다");
    h.begin_drag(W1).await;
    assert_eq!(h.te.env.bus.get("window.drag.active"), Some(json!(true)));
    let views = h.te.sink.views.lock().len();
    for x in 0..50 {
        h.pointer(PointerPhase::Drag, 0, 400 - x * 8, 540, Mods::NONE);
    }
    settle().await;
    assert_eq!(h.te.sink.views.lock().len(), views, "프레임마다의 판정에 코어가 끼지 않는다");
    let (_, z) = h.zone_at(0, 540, "base");
    let d = h.drop_at(0, 540, "base").await.unwrap();
    let f = h.fake.frame(W1);
    assert_eq!(f, Rect::new(0, 25, 960, 1055));
    let p = &z.unwrap()["preview"];
    assert_eq!((p["x"].as_i64(), p["w"].as_i64()), (Some(0), Some(960)), "미리보기와 결과가 같다");
    assert_eq!(h.te.env.bus.get("window.drag.active"), Some(json!(false)));
    undo(d).await;
    assert_eq!(h.fake.frame(W1), START, "끌기 전 자리로");
}

/// FR-WIN-033: 창이 따라 움직이지 않거나 크기가 바뀌면(가장자리 크기 조절) 세션을 열지 않는다.
#[tokio::test]
async fn fr_win_033_only_real_window_moves_start_a_session() {
    let h = start("").await;
    let drag = || {
        h.pointer(PointerPhase::Down, 0, 400, 400, Mods::NONE);
        h.pointer(PointerPhase::Drag, 0, 420, 400, Mods::NONE);
    };
    drag();
    settle().await;
    h.pointer(PointerPhase::Up, 0, 0, 540, Mods::NONE);
    settle().await;
    assert_eq!(h.phase(), None, "글자 선택");
    drag();
    settle().await;
    h.fake.user_move(W1, Rect::new(210, 200, 790, 600));
    h.fake.user_move(W1, Rect::new(230, 200, 790, 600));
    settle().await;
    assert_eq!(h.phase(), None, "창 크기 조절");
}

/// FR-WIN-035: Esc와 영역 밖에서는 스냅하지 않는다. 취소 뒤에 온 놓음도 무시한다.
#[tokio::test]
async fn fr_win_035_escape_and_outside_do_not_snap() {
    let h = start("").await;
    h.begin_drag(W1).await;
    let moved = h.fake.frame(W1);
    let d = h.drop_at(900, 500, "base").await.unwrap();
    assert!(d.undo.is_none());
    assert_eq!(h.fake.frame(W1), moved);

    h.te.sink.views.lock().retain(|(k, _)| k != "overlay.session");
    h.begin_drag(W1).await;
    let moved = h.fake.frame(W1);
    let esc = RawEvent::KeyDown { key: Key::Escape, mods: Mods::NONE, repeat: false };
    assert_eq!(h.fake.inject(esc, monotonic_us()), Decision::Pass);
    until("취소", || h.phase().as_deref() == Some("cancel")).await;
    let (g, z) = h.zone_at(0, 540, "base");
    let d = h.run("window.drag.drop", json!({ "generation": g, "zone": z.unwrap()["id"] })).await.unwrap();
    assert_eq!(d.result.unwrap()["ignored"], "session");
    assert_eq!(h.fake.frame(W1), moved);
}

/// FR-WIN-024: 디스플레이가 바뀌면 표를 새로 만들고 진행 중인 드래그를 취소하고 옛 세대의 놓음을 무시한다.
#[tokio::test]
async fn fr_win_024_display_change_rebuilds_table() {
    let h = start("").await;
    h.begin_drag(W1).await;
    let (old, z) = h.zone_at(0, 540, "base");
    h.fake.set_displays(two());
    until("새 표", || h.zone_at(0, 540, "base").0 != old).await;
    assert_eq!(h.phase().as_deref(), Some("cancel"));
    assert!(h.zone_at(-1600, 540, "base").1.is_some());
    assert_eq!(h.zone_at(0, 540, "base").1.unwrap()["dwell_ms"], 150, "이제 맞닿은 변이다");
    let before = h.fake.frame(W1);
    let d = h.run("window.drag.drop", json!({ "generation": old, "zone": z.unwrap()["id"] })).await.unwrap();
    assert_eq!(d.result.unwrap()["ignored"], "generation");
    assert_eq!(h.fake.frame(W1), before);
    // 이벤트가 없으면 다시 만들지 않는다.
    let (now, _) = h.zone_at(0, 540, "base");
    settle().await;
    assert_eq!(h.zone_at(0, 540, "base").0, now);
}

/// FR-WIN-036: 스냅된 창을 끌어내면 원래 크기로 돌아오고 포인터의 가로 비율을 지킨다. 끌 수 있다.
#[tokio::test]
async fn fr_win_036_dragging_away_restores_free_size() {
    for (cfg, restores) in [("", true), ("[snap]\nrestore_on_drag = false", false)] {
        let h = start(cfg).await;
        h.run("window.snap.maximize", json!({})).await.unwrap();
        h.begin_drag(W1).await;
        settle().await;
        let f = h.fake.frame(W1);
        if restores {
            assert_eq!((f.w, f.h), (START.w, START.h));
            // 끌기 시작한 포인터(486)와 창이 움직인 거리(20)를 더한 곳이 1/4 지점 근처다.
            let rel = (506 - f.x) as f32 / f.w as f32;
            assert!((rel - 0.25).abs() < 0.02, "{rel}");
        } else {
            assert_eq!((f.w, f.h), (MAIN_WORK.w, MAIN_WORK.h));
        }
        // 다시 스냅해도 원래 크기의 기억은 남는다.
        h.drop_at(0, 540, "base").await.unwrap();
        h.run("window.snap.restore", json!({})).await.unwrap();
        assert_eq!(h.fake.frame(W1), START);
    }
}

/// FR-WIN-012, 080: 제외 앱과 `no-drag` 앱에는 드래그 스냅이 붙지 않는다.
#[tokio::test]
async fn fr_win_012_ignored_app_has_no_drag_snap() {
    for cfg in ["ignore = [\"com.example.editor\"]", "[quirk.\"com.example.editor\"]\nflags = [\"no-drag\"]"] {
        let h = start(cfg).await;
        h.pointer(PointerPhase::Down, 0, 400, 210, Mods::NONE);
        h.pointer(PointerPhase::Drag, 0, 420, 210, Mods::NONE);
        settle().await;
        h.fake.user_move(W1, Rect::new(220, 200, 800, 600));
        settle().await;
        assert_eq!(h.phase(), None, "{cfg}");
    }
}

fn tiling(enabled: Option<bool>) -> Fake {
    let f = Fake::new(Profile::Macos);
    f.window_extra(|x| x.tiling = EdgeTiling { enabled, settings_url: Some("fake:tiling".into()) });
    f
}

/// FR-WIN-038, 039: OS 타일링이 켜져 있으면 묻고, 답하기 전에는 X의 드래그 스냅이 꺼져 있다.
#[tokio::test]
async fn fr_win_038_asks_once_when_os_tiling_is_on() {
    let h = start_on(tiling(Some(true)), "").await;
    let off = |h: &H| h.last_view("overlay.zones").unwrap()["zones"].as_array().unwrap().is_empty();
    assert!(off(&h));
    assert!(!h.te.env.input.installed(), "훅도 걸지 않는다");
    h.fake.focus_window(Some(W1));
    settle().await;
    let prompts = h.te.sink.views.lock().iter().filter(|(k, _)| k == "overlay.prompt").count();
    assert_eq!(prompts, 1);
    // X를 고르면 설정 화면을 열어 주고, OS 쪽이 꺼질 때까지 기다린다.
    h.run("window.drag.native", json!({ "choice": "x" })).await.unwrap();
    assert!(off(&h), "OS 미리보기와 함께 보이지 않는다");
    assert!(matches!(&h.te.sink.requests.lock()[..], [ShellRequest::OpenUrl { url }] if url == "fake:tiling"));
    assert_eq!(h.inst.status()["drag_snap"], "waiting_for_os_setting");
    assert_eq!(h.router.config.lock()["drag"]["native"].as_str(), Some("x"), "답을 저장한다");
    h.fake.window_extra(|x| x.tiling.enabled = Some(false));
    h.fake.focus_window(Some(W1));
    until("OS 쪽이 꺼진 것을 알아챔", || !off(&h)).await;
    assert!(h.te.env.input.installed());
}

/// FR-WIN-039: OS에 맡겨도 단축키 스냅은 동작한다. 읽을 수 없으면 추측하지 않고 묻는다.
#[tokio::test]
async fn fr_win_039_os_choice_keeps_shortcuts() {
    let h = start_on(tiling(None), "").await;
    let body = h.last_view("overlay.prompt").unwrap()["body"].as_str().unwrap().to_string();
    assert!(body.contains("확인할 수 없습니다"), "{body}");
    h.run("window.drag.native", json!({ "choice": "os" })).await.unwrap();
    assert_eq!(h.inst.status()["drag_snap"], "off");
    h.run("window.snap.left-half", json!({})).await.unwrap();
    assert_eq!(h.fake.frame(W1), Rect::new(0, 25, 960, 1055));
}

/// `window.drag.toggle`: 설정에 쓰고 훅 구독까지 풀고, 되돌린다.
#[tokio::test]
async fn drag_toggle_releases_hook() {
    let h = start("").await;
    assert!(h.te.env.input.installed());
    let d = h.run("window.drag.toggle", json!({})).await.unwrap();
    assert!(!h.te.env.input.installed(), "필요 없으면 구독하지 않는다");
    assert_eq!(h.router.config.lock()["drag"]["enabled"].as_bool(), Some(false));
    undo(d).await;
    assert!(h.te.env.input.installed());
    h.inst.stop().await;
    assert!(!h.te.env.input.installed());
}

/// FR-WIN-055, 058: 수식키 + 왼쪽 버튼으로 옮기고, 가장자리에서 놓으면 스냅한다. Esc는 되돌린다.
#[tokio::test]
async fn fr_win_055_modifier_drag_moves_and_snaps() {
    let h = start("[modifier_drag]\nenabled = true").await;
    assert_eq!(h.pointer(PointerPhase::Down, 0, 600, 500, MOD), Decision::Block);
    h.pointer(PointerPhase::Drag, 0, 700, 450, MOD);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(h.pointer(PointerPhase::Drag, 0, 710, 440, MOD), Decision::Block);
    until("이동", || h.fake.frame(W1) == Rect::new(310, 140, 800, 600)).await;
    assert_eq!(h.phase().as_deref(), Some("begin"));
    let d = h.drop_at(1919, 540, "base").await.unwrap();
    assert_eq!(h.fake.frame(W1), Rect::new(960, 25, 960, 1055));
    undo(d).await;
    assert_eq!(h.fake.frame(W1), START);

    h.pointer(PointerPhase::Down, 0, 600, 500, MOD);
    tokio::time::sleep(Duration::from_millis(30)).await;
    h.pointer(PointerPhase::Drag, 0, 900, 500, MOD);
    until("이동", || h.fake.frame(W1).x == 500).await;
    let esc = RawEvent::KeyDown { key: Key::Escape, mods: MOD, repeat: false };
    assert_eq!(h.fake.inject(esc, monotonic_us()), Decision::Block);
    until("되돌림", || h.fake.frame(W1) == START).await;
}

/// FR-WIN-056, 057: 오른쪽 버튼은 가까운 모서리로 크기를 바꾼다. 기본은 꺼짐이고 예외 앱은 통과한다.
#[tokio::test]
async fn fr_win_056_modifier_right_drag_resizes_nearest_corner() {
    let h = start("[modifier_drag]\nenabled = true").await;
    assert_eq!(h.pointer(PointerPhase::Down, 1, 250, 250, MOD), Decision::Block);
    h.pointer(PointerPhase::Up, 1, 200, 220, MOD);
    until("크기", || h.fake.frame(W1) == Rect::new(150, 170, 850, 630)).await;
    assert_eq!(h.phase(), None, "크기 조절에는 드래그 스냅이 없다");

    let h = start("").await;
    assert_eq!(h.pointer(PointerPhase::Down, 0, 600, 500, MOD), Decision::Pass, "기본 꺼짐");
    let h = start("[modifier_drag]\nenabled = true\nignore = [\"com.example.editor\"]").await;
    h.te.env.input.set_active_app("com.example.editor");
    assert_eq!(h.pointer(PointerPhase::Down, 0, 600, 500, MOD), Decision::Pass, "예외 앱");
}

const ZONES: &str = r#"
gap = 10
[[zone_set]]
name = "집"
columns = 4
rows = 2
zones = [[0, 0, 1, 2], [1, 0, 3, 1], [1, 1, 3, 1]]
"#;

/// FR-WIN-062, 063: 디스플레이별로 켜고 번호로 배치한다. 켠 상태는 재시작해도 남는다.
#[tokio::test]
async fn fr_win_063_zone_snap_uses_active_set() {
    let two_sets = format!("{ZONES}\n[[zone_set]]\nname = \"b\"\ncolumns = 1\nrows = 1\nzones = [[0, 0, 1, 1]]");
    let h = start(&two_sets).await;
    let e = h.run("window.zone.snap", json!({ "index": 1 })).await;
    assert!(matches!(&e, Err(CommandError::Failed { reason }) if reason.key == "window.zone.no_active"), "{e:?}");
    let d = h.run("window.zone.activate", json!({ "set": "집" })).await.unwrap();
    let placed = h.run("window.zone.snap", json!({ "index": 2 })).await.unwrap();
    let f = h.fake.frame(W1);
    assert_eq!((f.y, f.right()), (35, 1910), "간격 규칙이 스냅과 같다");
    undo(placed).await;
    assert_eq!(h.fake.frame(W1), START);
    for (args, name) in [(json!({ "index": 9 }), "index"), (json!({ "index": 1, "set": "없음" }), "set")] {
        let e = h.run("window.zone.snap", args).await;
        assert!(matches!(&e, Err(CommandError::InvalidArg { name: n, .. }) if n == name), "{e:?}");
    }
    let saved = StateStore::get(h.te.store.as_ref(), "window", "active_zone_sets").unwrap();
    assert_eq!(saved, json!({ "main": "집" }));
    undo(d).await;
    assert_eq!(StateStore::get(h.te.store.as_ref(), "window", "active_zone_sets").unwrap(), json!({}));
}

/// FR-WIN-040, 064: 구역 레이어는 따로 넘어가고, 경계에서 놓으면 합친 자리에 놓인다.
#[tokio::test]
async fn fr_win_040_modifier_layer_drops_into_zone() {
    let h = start(ZONES).await;
    assert!(h.zone_at(1000, 200, "modifier").1.is_some(), "하나뿐인 세트는 고르지 않아도 쓴다 (커맨드와 같다)");
    h.run("window.zone.activate", json!({ "set": "" })).await.unwrap();
    assert!(h.zone_at(1000, 200, "modifier").1.is_none(), "끄면 없다");
    assert!(h.run("window.zone.snap", json!({ "index": 1 })).await.is_err(), "커맨드도 같다");
    h.run("window.zone.activate", json!({ "set": "집" })).await.unwrap();
    assert_eq!(h.last_view("overlay.zones").unwrap()["modifiers"], json!(["shift"]));
    h.begin_drag(W1).await;
    // 구역 영역은 변 스냅 커맨드로 놓을 수 없다 (Pro 판정을 거쳐야 한다).
    let (g, z) = h.zone_at(1000, 200, "modifier");
    assert_eq!(z.as_ref().unwrap()["command"], "window.zone.drop");
    let id = z.unwrap()["id"].clone();
    h.pointer(PointerPhase::Up, 0, 1000, 200, Mods::NONE);
    until("놓음", || h.phase().as_deref() == Some("release")).await;
    let d = h.run("window.drag.drop", json!({ "generation": g, "zone": id })).await.unwrap();
    assert_eq!(d.result.unwrap()["ignored"], "no_zone");

    h.te.sink.views.lock().retain(|(k, _)| k != "overlay.session");
    h.begin_drag(W1).await;
    h.drop_at(1000, 552, "modifier").await.unwrap();
    let f = h.fake.frame(W1);
    assert_eq!((f.y, f.bottom(), f.right()), (35, 1070, 1910), "두 영역을 합쳤다");
}

/// FR-WIN-060, 061: 편집기를 열고 저장하면 설정에 남고 바로 켜진다. 잘못된 정의는 받지 않는다.
#[tokio::test]
async fn fr_win_061_editor_saves_zone_set() {
    let h = start("").await;
    h.run("window.zone.edit", json!({})).await.unwrap();
    let vm = h.last_view("overlay.grid").unwrap();
    assert_eq!((vm["columns"].as_i64(), vm["area"]["y"].as_i64()), (Some(3), Some(25)));
    let save = |def: Value| h.run("window.zone.save", json!({ "definition": def.to_string(), "display": "main" }));
    for bad in [
        json!({ "name": "", "columns": 2, "rows": 1, "zones": [[0, 0, 1, 1]] }),
        json!({ "name": "a", "columns": 25, "rows": 1, "zones": [[0, 0, 1, 1]] }),
        json!({ "name": "a", "columns": 2, "rows": 1, "zones": [[1, 0, 2, 1]] }),
        json!({ "name": "a", "columns": 2, "rows": 1, "zones": [] }),
        json!({ "name": "a" }),
    ] {
        assert!(matches!(save(bad.clone()).await, Err(CommandError::InvalidArg { .. })), "{bad}");
    }
    assert!(h.router.calls.lock().is_empty(), "잘못된 정의는 설정에 닿지 않는다");
    // 겹치는 영역도 된다.
    save(json!({ "name": "새 \"세트\"", "columns": 2, "rows": 2, "gap": 6, "zones": [[0, 0, 2, 2], [0, 0, 1, 1]] }))
        .await
        .unwrap();
    assert_eq!(h.router.config.lock()["gap"].as_integer(), Some(6));
    h.run("window.zone.snap", json!({ "index": 2 })).await.unwrap();
    assert_eq!(h.fake.frame(W1).x, 6);
    assert!(h.zone_at(1500, 900, "modifier").1.is_some());
}

/// FR-WIN-065: 새 창에 한 번만. 이미 열린 창, 제외 앱, 사용자가 옮긴 뒤에는 건드리지 않는다.
#[tokio::test]
async fn fr_win_065_rule_places_new_window_once() {
    let rules = r#"
        ignore = ["com.skip"]
        rule = [
          { app = "com.example.editor", place = "maximize" },
          { app = "com.chat", place = "right-half", display = "left" },
          { app = "com.chat", title = "통화*", place = "center" },
          { app = "com.skip", place = "maximize" },
        ]"#;
    let fake = Fake::new(Profile::Macos);
    fake.set_displays(two());
    let h = start_on(fake, rules).await;
    settle().await;
    assert_eq!(h.fake.frame(W1), START, "열려 있던 창은 그대로");
    let f = Rect::new(100, 100, 400, 300);
    h.fake.add_window(window(10, "com.chat", f));
    until("규칙", || h.fake.frame(WindowId(10)) == Rect::new(-800, 25, 800, 975)).await;
    let mut call = window(11, "com.chat", f);
    call.title = Some("통화 중".into());
    h.fake.add_window(call);
    until("제목 규칙", || h.fake.frame(WindowId(11)).x == 760).await;
    h.fake.add_window(window(12, "com.skip", f));
    h.fake.user_move(WindowId(10), f);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(h.fake.frame(WindowId(10)), f, "옮긴 뒤에는 다시 적용하지 않는다");
    assert_eq!(h.fake.frame(WindowId(12)), f);
    let calls = h.router.calls.lock();
    assert!(calls.iter().all(|c| matches!(c.origin, Origin::Rule(_))), "티어 판정을 거치도록 규칙 출처로 부른다");
    assert_eq!(calls.len(), 2);
}

/// FR-WIN-066: 열려 있는 창에 다시 적용하고 한 번에 되돌린다. 적용할 수 없는 규칙은 실패로 센다.
#[tokio::test]
async fn fr_win_066_rule_apply_reapplies_and_undoes() {
    let h = start(
        r#"rule = [{ app = "com.example.editor", place = "maximize" }, { app = "com.b", place = "left-half" }, { app = "com.c", place = "zone:1" }]"#,
    )
    .await;
    let f = Rect::new(100, 100, 400, 300);
    h.fake.put_window(window(5, "com.b", f));
    h.fake.put_window(window(6, "com.c", f));
    let d = h.run("window.rule.apply", json!({})).await.unwrap();
    assert_eq!(d.result.clone().unwrap(), json!({ "moved": 2, "failed": 1 }));
    assert_eq!(h.fake.frame(W1), MAIN_WORK);
    undo(d).await;
    assert_eq!((h.fake.frame(W1), h.fake.frame(WindowId(5))), (START, f));
    let d = h.run("window.rule.apply", json!({ "app": "com.b" })).await.unwrap();
    assert_eq!(d.result.unwrap()["moved"], 1);
    assert_eq!(h.fake.frame(W1), START);
    let e = start("").await.run("window.rule.apply", json!({})).await;
    assert!(matches!(e, Err(CommandError::Failed { .. })));
}

/// FR-WIN-070, 071, 075: 저장 → 흐트러뜨림 → 적용 → 되돌리기. 저장하지 않은 창은 그대로다.
#[tokio::test]
async fn fr_win_071_layout_save_apply_undo() {
    let h = start("").await;
    h.fake.put_window(window(2, "com.b", Rect::new(480, 230, 960, 500)));
    h.run("window.snap.left-half", json!({})).await.unwrap();
    h.run("window.layout.save", json!({ "name": "업무" })).await.unwrap();
    let file = std::fs::read_to_string(h.dir.join("layouts.toml")).unwrap();
    assert!(file.contains("com.b") && !file.contains("title"), "창 제목은 저장하지 않는다: {file}");
    let e = h.run("window.layout.save", json!({ "name": "업무" })).await;
    assert!(matches!(&e, Err(CommandError::Failed { reason }) if reason.key == "window.layout.exists"));

    let (a, b, c) = (Rect::new(5, 50, 300, 300), Rect::new(9, 60, 310, 320), Rect::new(1, 70, 333, 333));
    h.fake.user_move(W1, a);
    h.fake.user_move(WindowId(2), b);
    h.fake.put_window(window(3, "com.other", c));
    let d = h.run("window.layout.apply", json!({ "name": "업무" })).await.unwrap();
    assert_eq!(d.result.clone().unwrap()["moved"], 2);
    assert_eq!(h.fake.frame(W1), Rect::new(0, 25, 960, 1055), "스냅 위치는 위치로 저장한다");
    assert!(h.fake.frame(WindowId(2)).approx_eq(&Rect::new(480, 230, 960, 500), 1));
    assert_eq!(h.fake.frame(WindowId(3)), c);
    assert_eq!(h.te.env.bus.get("window.layout.active"), Some(json!("업무")));
    undo(d).await;
    assert_eq!((h.fake.frame(W1), h.fake.frame(WindowId(2))), (a, b));
    let e = h.run("window.layout.apply", json!({ "name": "없음" })).await;
    assert!(matches!(e, Err(CommandError::InvalidArg { .. })));
}

/// FR-WIN-073: 저장한 디스플레이가 없으면 주 디스플레이에 비율로 맞춘다.
#[tokio::test]
async fn fr_win_073_layout_follows_missing_display() {
    let fake = Fake::new(Profile::Macos);
    fake.set_displays(two());
    let h = start_on(fake, "").await;
    h.fake.user_move(W1, Rect::new(-1600, 25, 800, 975));
    h.run("window.layout.save", json!({ "name": "d" })).await.unwrap();
    h.fake.set_displays(vec![two().remove(0)]);
    settle().await;
    h.run("window.layout.apply", json!({ "name": "d" })).await.unwrap();
    assert_eq!(h.fake.frame(W1), Rect::new(0, 25, 960, 1055));
}

/// FR-WIN-074: 앱을 실행해 창을 기다리고, 뜨지 않은 앱과 다른 Space의 창은 이유와 함께 건너뛴다.
#[tokio::test(start_paused = true)]
async fn fr_win_074_launches_missing_apps_and_reports_timeout() {
    let h = start("[layout]\nlaunch_timeout_s = 3").await;
    for (id, app) in [(2, "com.b"), (3, "com.slow"), (4, "com.space")] {
        h.fake.put_window(window(id, app, Rect::new(0, 25, 960, 1055)));
    }
    h.run("window.layout.save", json!({ "name": "w" })).await.unwrap();
    for id in 2..=4 {
        h.fake.close_window(WindowId(id));
    }
    h.fake.window_extra(|x| x.elsewhere.insert("com.space".into()));
    let fake = h.fake.clone();
    let opener = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        fake.add_window(window(20, "com.b", Rect::new(50, 50, 200, 200)));
    });
    let d = h.run("window.layout.apply", json!({ "name": "w" })).await.unwrap();
    opener.await.unwrap();
    let launched: Vec<_> =
        h.fake.calls().into_iter().filter_map(|c| if let Call::Launch(a) = c { Some(a) } else { None }).collect();
    assert_eq!(launched, ["com.b", "com.slow"]);
    assert_eq!(h.fake.frame(WindowId(20)), Rect::new(0, 25, 960, 1055));
    let r = d.result.unwrap();
    assert_eq!(r["moved"], 2);
    let mut skipped: Vec<_> =
        r["skipped"].as_array().unwrap().iter().map(|s| (s["app"].clone(), s["reason"].clone())).collect();
    skipped.sort_by_key(|s| s.0.to_string());
    assert_eq!(skipped, [(json!("com.slow"), json!("launch_timeout")), (json!("com.space"), json!("other_space"))]);
    // launch=false면 실행하지 않는다.
    let n = h.fake.calls().iter().filter(|c| matches!(c, Call::Launch(_))).count();
    h.run("window.layout.apply", json!({ "name": "w", "launch": false })).await.unwrap();
    assert_eq!(h.fake.calls().iter().filter(|c| matches!(c, Call::Launch(_))).count(), n);
}

/// FR-WIN-076: 구성을 떠날 때의 배치를 기억하고, 돌아와 `auto`를 적용하면 그 자리로 간다.
#[tokio::test(start_paused = true)]
async fn fr_win_076_auto_layout_per_display_configuration() {
    let fake = Fake::new(Profile::Macos);
    fake.set_displays(two());
    let h = start_on(fake, "").await;
    let e = h.run("window.layout.apply", json!({ "name": "auto" })).await;
    assert!(matches!(&e, Err(CommandError::Failed { reason }) if reason.key == "window.layout.no_auto"));
    let docked = Rect::new(-1600, 25, 800, 975);
    h.fake.user_move(W1, docked);
    tokio::time::sleep(Duration::from_secs(5)).await;
    // 모니터를 뽑으면 OS가 창을 주 디스플레이로 옮긴다.
    h.fake.set_displays(vec![two().remove(0)]);
    h.fake.user_move(W1, Rect::new(0, 25, 700, 700));
    tokio::time::sleep(Duration::from_secs(5)).await;
    h.fake.set_displays(two());
    tokio::time::sleep(Duration::from_secs(5)).await;
    h.run("window.layout.apply", json!({ "name": "auto" })).await.unwrap();
    assert_eq!(h.fake.frame(W1), docked);
    let e = h.run("window.layout.save", json!({ "name": "auto" })).await;
    assert!(matches!(e, Err(CommandError::InvalidArg { .. })), "예약된 이름");
}

/// FR-WIN-077: 목록·이름 바꾸기·삭제를 커맨드와 설정 화면으로. 망가진 파일은 덮어쓰지 않는다.
#[tokio::test]
async fn fr_win_077_layout_list_rename_delete() {
    let h = start("").await;
    for n in ["a", "b"] {
        h.run("window.layout.save", json!({ "name": n })).await.unwrap();
    }
    let e = h.run("window.layout.rename", json!({ "name": "a", "to": "b" })).await;
    assert!(matches!(e, Err(CommandError::Failed { .. })), "이미 있는 이름");
    let d = h.run("window.layout.rename", json!({ "name": "a", "to": "집" })).await.unwrap();
    let names = |v: Value| v.as_array().unwrap().iter().map(|l| l["name"].clone()).collect::<Vec<_>>();
    let list = || h.run("window.layout.list", json!({}));
    assert_eq!(names(list().await.unwrap().result.unwrap()), [json!("집"), json!("b")]);
    undo(d).await;
    h.run("window.layout.delete", json!({ "name": "b" })).await.unwrap();
    assert!(h.run("window.layout.delete", json!({ "name": "b" })).await.is_err());
    let rows = || h.te.env.bus.get("ui.settings.window").unwrap();
    assert_eq!(rows()[0]["rows"][0]["key"], "module:window:layout:a");
    h.inst.on_intent("settings", json!({ "key": "layout:a", "value": "c" })).await;
    assert_eq!(rows()[0]["rows"][0]["label"], "c");
    h.inst.on_intent("settings", json!({ "key": "layout:c", "value": "" })).await;
    assert_eq!(rows(), json!([]));
    std::fs::write(h.dir.join("layouts.toml"), "망가짐 [[").unwrap();
    assert!(h.run("window.layout.save", json!({ "name": "z" })).await.is_err());
    assert_eq!(std::fs::read_to_string(h.dir.join("layouts.toml")).unwrap(), "망가짐 [[");
}

/// FR-WIN-045, 047, 050: 항목 표와 미리보기를 넘기고, 대상 창을 고정하고, 크기를 순환한다.
#[tokio::test]
async fn fr_win_045_radial_menu_places_captured_window() {
    let h = start("").await;
    h.run("window.radial.show", json!({ "menu": "window" })).await.unwrap();
    let vm = h.last_view("overlay.radial").unwrap();
    assert_eq!(
        (vm["visible"].as_bool(), vm["hold"].as_bool(), vm["dead_zone"].as_i64()),
        (Some(true), Some(true), Some(24))
    );
    let items = vm["items"].as_array().unwrap();
    assert_eq!(items.len(), 8);
    assert_eq!(items[0]["preview"], json!({ "x": 960, "y": 25, "w": 960, "h": 1055 }), "오른쪽");
    assert_eq!(items[6]["preview"]["h"], 1055, "위는 최대화");
    // 열린 동안 활성 창이 바뀌어도 대상은 그대로다.
    h.fake.add_window(window(2, "com.b", Rect::new(0, 0, 100, 100)));
    h.fake.focus_window(Some(WindowId(2)));
    // 다시 누르거나 휠을 돌리면 크기가 바뀐다.
    h.run("window.radial.show", json!({})).await.unwrap();
    let g = vm["generation"].clone();
    assert_eq!(h.last_view("overlay.radial").unwrap()["items"][4]["preview"]["w"], 1280);
    h.run("window.radial.size", json!({ "generation": g, "delta": 1 })).await.unwrap();
    assert_eq!(h.last_view("overlay.radial").unwrap()["items"][4]["preview"]["w"], 640);
    let d = h.run("window.radial.choose", json!({ "generation": g, "item": 4 })).await.unwrap();
    assert_eq!(h.fake.frame(W1), Rect::new(0, 25, 640, 1055));
    assert_eq!(h.last_view("overlay.radial").unwrap()["visible"], false);
    undo(d).await;
    assert_eq!(h.fake.frame(W1), START);
}

/// FR-WIN-046, 048, 049: 취소, 방향별 커맨드 변경, 단축키가 아니면 클릭 방식.
#[tokio::test]
async fn fr_win_046_radial_cancel_and_custom_items() {
    let cfg = "[radial.items]\nup = \"window.display.next\"\ndown = \"\"";
    let fake = Fake::new(Profile::Macos);
    fake.set_displays(two());
    let h = start_on(fake, cfg).await;
    let mut show = inv("window.radial.show", json!({}));
    show.origin = Origin::Palette;
    h.inst.handle(show).await.unwrap();
    let vm = h.last_view("overlay.radial").unwrap();
    assert_eq!(vm["hold"], false, "뗀 시점을 알 수 없다");
    assert_eq!(vm["items"][2]["enabled"], false);
    let g = vm["generation"].clone();
    // 다시 누르면 같은 메뉴에서 셸이 가리키던 항목을 답하게 한다.
    assert_eq!(vm["commit"], false);
    h.run("window.radial.show", json!({})).await.unwrap();
    let again = h.last_view("overlay.radial").unwrap();
    assert_eq!((&again["generation"], &again["commit"]), (&g, &json!(true)));
    let d = h.run("window.radial.choose", json!({ "generation": g })).await.unwrap();
    assert_eq!(d.result.unwrap()["cancelled"], true);
    assert_eq!(h.fake.frame(W1), START);
    let d = h.run("window.radial.choose", json!({ "generation": g, "item": 0 })).await.unwrap();
    assert_eq!(d.result.unwrap()["ignored"], "closed", "이미 닫힌 메뉴의 답");
    h.run("window.radial.show", json!({})).await.unwrap();
    let g = h.last_view("overlay.radial").unwrap()["generation"].clone();
    h.run("window.radial.choose", json!({ "generation": g, "item": 6 })).await.unwrap();
    assert!(h.fake.frame(W1).x < 0, "옆 디스플레이로");
    let calls = h.router.calls.lock();
    assert_eq!((calls[0].command.as_str(), calls[0].str_arg("window")), ("window.display.next", Some("1")));
}

/// FR-WIN-023: 순환이 끝나면 옆 디스플레이의 반대쪽 절반으로. 기본은 꺼짐.
#[tokio::test]
async fn fr_win_023_cycle_crosses_display() {
    let run4 = |cfg: &'static str| async move {
        let fake = Fake::new(Profile::Macos);
        fake.set_displays(two());
        let h = start_on(fake, cfg).await;
        let mut out = Vec::new();
        for _ in 0..5 {
            h.run("window.snap.left-half", json!({})).await.unwrap();
            out.push(h.fake.frame(W1));
        }
        out
    };
    let off = run4("").await;
    assert_eq!(off[3], off[0]);
    let on = run4("[snap]\ncross_display = true").await;
    assert_eq!(on[2], Rect::new(0, 25, 640, 1055));
    assert_eq!(on[3], Rect::new(-800, 25, 800, 975), "왼쪽 디스플레이의 오른쪽 절반");
    assert_eq!(on[4], Rect::new(-1600, 25, 800, 975), "이어서 그 디스플레이의 왼쪽 절반");
}

/// FR-WIN-016: 켜면 중간 프레임을 거쳐 같은 자리에 놓인다. 기본과 "줄임"에서는 바로 놓는다.
#[tokio::test(start_paused = true)]
async fn fr_win_016_animation_is_optional() {
    for (cfg, animated) in [
        ("", false),
        ("[animation]\nenabled = true", true),
        ("animation = { enabled = true }\npreview = { motion = \"reduced\" }", false),
    ] {
        let h = start(cfg).await;
        h.run("window.snap.left-half", json!({})).await.unwrap();
        assert_eq!(h.fake.frame(W1), Rect::new(0, 25, 960, 1055));
        let writes = h.fake.window_extra(|x| x.orders.len());
        assert_eq!(writes > 1, animated, "{cfg}: {writes}");
        assert!(writes < 20);
    }
}

/// FR-WIN-080: 보정 표의 쓰기 순서와 대기가 실행기에 전달된다.
#[tokio::test(start_paused = true)]
async fn fr_win_080_quirks_reach_executor() {
    let h = start("[quirk.\"com.example.editor\"]\nflags = [\"position-last\", \"settle-ms=400\"]").await;
    let t = tokio::time::Instant::now();
    h.run("window.snap.maximize", json!({})).await.unwrap();
    assert!(t.elapsed() >= Duration::from_millis(400));
    assert_eq!(h.fake.window_extra(|x| x.orders.clone()), [(W1, FrameOrder::PositionLast)]);
}

/// FR-WIN-082: 제어가 막힌 창이면 이유와 해결 방법을 담아 실패한다.
#[tokio::test]
async fn fr_win_082_blocked_window_reports_remedy() {
    let h = start("").await;
    h.fake.fail_next(
        "windows",
        x_pal::PalError::Blocked {
            reason: "pal.windows.accessibility".into(),
            remedy: x_pal::Remedy::GrantPermission(x_pal::Permission::Accessibility),
        },
    );
    let e = h.run("window.snap.left-half", json!({})).await;
    let Err(CommandError::Unavailable { capability: x_pal::Capability::Blocked { remedy, .. }, .. }) = &e else {
        panic!("{e:?}")
    };
    assert_eq!(*remedy, x_pal::Remedy::GrantPermission(x_pal::Permission::Accessibility));
    assert_eq!(h.fake.frame(W1), START);
}

/// 창 포커스 이동: 그 방향에서 가장 가까운 보이는 창.
#[tokio::test]
async fn focus_moves_to_nearest_window() {
    let h = start("").await;
    for (id, x) in [(2, 1100), (3, 1500), (4, 1050)] {
        h.fake.put_window(window(id, "com.b", Rect::new(x, 200, 300, 600)));
    }
    h.fake.window_extra(|x| x.hidden.insert(WindowId(4)));
    let d = h.run("window.focus.right", json!({})).await.unwrap();
    assert_eq!(d.result.unwrap()["window"], 2);
    let e = h.run("window.focus.up", json!({})).await;
    assert!(matches!(&e, Err(CommandError::Failed { reason }) if reason.key == "window.focus.none"), "{e:?}");
}

/// 상태 조회와 설정 변경이 겹쳐도 멈추지 않는다 (잠금 순서).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_win_024_status_and_table_rebuild_do_not_deadlock() {
    let h = start("").await;
    let (a, b, c) = (h.inst.clone(), h.inst.clone(), h.inst.clone());
    let rebuild = |i: Arc<dyn ModuleInstance>| async move {
        for _ in 0..300 {
            i.on_config_changed(&toml::Value::Table(Default::default())).await.unwrap();
        }
    };
    let status = tokio::task::spawn_blocking(move || (0..200_000).for_each(|_| drop(c.status())));
    let all = async { tokio::join!(tokio::spawn(rebuild(a)), tokio::spawn(rebuild(b)), status) };
    let (a, b, c) = tokio::time::timeout(Duration::from_secs(60), all).await.expect("교착");
    a.and(b).and(c).unwrap();
}

/// FR-WIN-007: 누르기만 한 수식키 드래그는 기억을 지우지 않고, 사용자가 옮긴 뒤의 디스플레이 이동은 새로 기억한다.
#[tokio::test]
async fn fr_win_007_free_frame_survives_click_and_follows_user() {
    let h = start("[modifier_drag]\nenabled = true\nmodifier = \"Ctrl+Alt\"").await;
    h.run("window.snap.left-half", json!({})).await.unwrap();
    h.pointer(PointerPhase::Down, 0, 500, 500, MOD);
    h.pointer(PointerPhase::Up, 0, 500, 500, MOD);
    settle().await;
    h.run("window.snap.restore", json!({})).await.unwrap();
    assert_eq!(h.fake.frame(W1), START, "누르기만 했다");

    let fake = Fake::new(Profile::Macos);
    fake.set_displays(two());
    let h = start_on(fake, "").await;
    h.run("window.snap.left-half", json!({})).await.unwrap();
    let mine = Rect::new(300, 300, 700, 500);
    h.fake.user_move(W1, mine);
    h.run("window.display.next", json!({})).await.unwrap();
    h.run("window.display.next", json!({})).await.unwrap();
    h.run("window.snap.restore", json!({})).await.unwrap();
    assert_eq!(h.fake.frame(W1), mine, "X가 옮기기 직전의 자리");
}

/// FR-WIN-038, 039: 쓰던 중에 OS 타일링이 켜지면 바로 멈추고 다시 묻는다. 앱 전환을 기다리지 않는다.
#[tokio::test]
async fn fr_win_039_os_tiling_turned_on_later_asks_again() {
    let h = start("[drag]\nnative = \"x\"").await;
    assert!(h.zone_at(0, 540, "base").1.is_some());
    assert!(h.last_view("overlay.prompt").is_none());
    h.fake.window_extra(|x| x.tiling.enabled = Some(true));
    h.pointer(PointerPhase::Down, 0, 400, 210, Mods::NONE);
    h.pointer(PointerPhase::Drag, 0, 420, 210, Mods::NONE);
    until("질문", || h.last_view("overlay.prompt").is_some()).await;
    h.fake.user_move(W1, Rect::new(220, 200, 800, 600));
    settle().await;
    assert_eq!(h.phase(), None, "OS 미리보기와 겹치지 않는다");
    assert!(h.zone_at(0, 540, "base").1.is_none());
    h.fake.activate("com.b");
    settle().await;
    let n = h.te.sink.views.lock().iter().filter(|(k, _)| k == "overlay.prompt").count();
    assert_eq!(n, 1, "한 번만 묻는다");
}

/// FR-WIN-024: 작업 영역만 바뀐 것(Dock 크기)은 알림이 없으므로 끌기 시작할 때 표를 고친다.
#[tokio::test]
async fn fr_win_024_dock_resize_is_seen_when_drag_starts() {
    let h = start("").await;
    let (old, _) = h.zone_at(0, 540, "base");
    h.fake.with(|w| w.displays[0].work_area.h -= 100);
    h.begin_drag(W1).await;
    assert_ne!(h.zone_at(0, 540, "base").0, old);
    h.drop_at(0, 540, "base").await.unwrap();
    assert_eq!(h.fake.frame(W1).h, 955);
}

/// FR-WIN-071, 072: 식별자가 앞선 창이 최소화돼 있어도 저장할 때 보이던 창에 맞춘다.
#[tokio::test]
async fn fr_win_072_minimized_window_does_not_take_the_place() {
    let h = start("").await;
    let r = Rect::new(400, 300, 500, 400);
    h.fake.put_window(window(2, "com.b", Rect::new(9, 30, 300, 300)));
    h.fake.put_window(window(3, "com.b", r));
    h.fake.window_extra(|x| x.hidden.insert(WindowId(2)));
    h.run("window.layout.save", json!({ "name": "m" })).await.unwrap();
    h.fake.user_move(WindowId(3), Rect::new(10, 40, 600, 600));
    let d = h.run("window.layout.apply", json!({ "name": "m" })).await.unwrap();
    assert_eq!(d.result.unwrap()["skipped"], json!([]));
    assert!(h.fake.frame(WindowId(3)).approx_eq(&r, 1));
}

/// FR-WIN-075: 도중에 취소하면 오류로 버리지 않고 옮긴 만큼으로 끝낸다. 그래야 되돌릴 수 있다.
#[tokio::test]
async fn fr_win_075_cancelled_apply_finishes_with_what_it_moved() {
    let h = start("").await;
    h.run("window.layout.save", json!({ "name": "c" })).await.unwrap();
    let mut i = inv("window.layout.apply", json!({ "name": "c" }));
    i.context.progress = x_core::Progress::new(Box::new(|_| {}));
    i.context.progress.cancel();
    let d = h.inst.handle(i).await.unwrap();
    assert_eq!(d.result.unwrap()["moved"], 0, "취소한 뒤에는 옮기지 않는다");
}

/// 모듈을 껐다 켜도 구독이 쌓이지 않고, 새 인스턴스가 이벤트를 받는다.
#[tokio::test]
async fn fr_win_030_restart_does_not_pile_up_subscriptions() {
    let fake = Fake::new(Profile::Macos);
    let te = common::env(fake.platform(), None);
    let module = WindowModule::default();
    for _ in 0..3 {
        let ctx = common::ctx("window", &te.env, toml::Value::Table(Default::default()));
        let inst = module.start(ctx).await.unwrap();
        assert_eq!(fake.with(|w| w.window_listeners.len()), 1);
        te.sink.views.lock().clear();
        fake.set_displays(two());
        until("새 표", || te.sink.views.lock().iter().any(|(k, _)| k == "overlay.zones")).await;
        inst.stop().await;
    }
}
