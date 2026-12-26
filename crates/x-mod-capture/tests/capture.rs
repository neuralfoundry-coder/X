//! 가짜 PAL 위에서 모듈 전체를 돌린다. 실제 화면은 찍지 않는다.
// 워커를 유닉스 소켓과 스레드로 흉내 낸다. Windows의 종단 시험은 `bins/x-worker/tests/windows.rs`.
#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::{TestEnv, ctx, env};
use serde_json::{Value, json};
use x_core::store::{MemoryStore, StateStore};
use x_core::{ArgValue, CmdResult, CommandError, Invocation, ModuleFactory, ModuleInstance, Origin, UndoSupport};
use x_i18n::{Catalog, Lang};
use x_mod_capture::{PINS_KEY, RECORDING_KEY, image};
use x_pal::input::{Key, Mods, RawEvent};
use x_pal::*;
use x_pal_fake::{Fake, Profile, screen_pattern};
use x_viewmodel::ShellRequest;
use x_viewmodel::frames;

struct T {
    dir: PathBuf,
    fake: Fake,
    te: TestEnv,
    m: Arc<dyn ModuleInstance>,
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn start_in(dir: PathBuf, fake: Fake, store: Option<Arc<MemoryStore>>, cfg: &str, pro: bool) -> T {
    let te = env(fake.platform(), store, &dir);
    if pro {
        te.env.bus.set(x_core::module::SIGNAL_PRO, json!(true));
    }
    let mut c: toml::Table = toml::from_str(cfg).unwrap();
    c.entry("save_dir").or_insert(dir.join("saved").to_string_lossy().into_owned().into());
    let m = common::module(&fake).start(ctx("capture", &te.env, c.into())).await.unwrap();
    T { dir, fake, te, m }
}

async fn start(name: &str, cfg: &str) -> T {
    start_pro(name, cfg, false).await
}

async fn start_pro(name: &str, cfg: &str, pro: bool) -> T {
    let dir = std::env::temp_dir().join(format!("x-cap-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    start_in(dir, Fake::new(Profile::Macos), None, cfg, pro).await
}

const FAST: &str = "[area]\nmagnifier = false\n[record]\ncountdown = \"0s\"\n";

impl T {
    async fn run(&self, inv: Invocation) -> CmdResult {
        self.m.handle(inv).await
    }
    async fn cmd(&self, id: &str) -> CmdResult {
        self.run(Invocation::new(id, Origin::Hotkey)).await
    }
    async fn intent(&self, surface: &str, v: Value) {
        self.m.on_intent(surface, v).await;
    }
    fn last(&self, kind: &str) -> Option<Value> {
        self.te.sink.views.lock().iter().rev().find(|v| v.0 == kind).map(|v| v.1.clone())
    }
    /// 조건에 맞는 최신 뷰가 올 때까지 기다린다.
    async fn view(&self, kind: &str, ok: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..15_000 {
            if let Some(v) = self.last(kind).filter(|v| ok(v)) {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("{kind} 뷰가 오지 않았다. 마지막: {:?}\nHUD: {:?}", self.last(kind), self.huds());
    }
    fn huds(&self) -> Vec<String> {
        self.te.sink.huds.lock().iter().map(|h| h.text.clone()).collect()
    }
    async fn hud(&self, part: &str) {
        for _ in 0..15_000 {
            if self.huds().iter().any(|h| h.contains(part)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("HUD '{part}'가 없다: {:?}", self.huds());
    }
    fn signal(&self, id: &str) -> Value {
        self.te.env.bus.get(id).unwrap_or(Value::Null)
    }
    async fn select(&self, outcome: Value) {
        let v = self.view("capture.overlay", |v| v["visible"] == json!(true)).await;
        self.intent("overlay", json!({ "session": v["session"], "outcome": outcome })).await;
    }
    async fn area(&self, x: f64, y: f64, w: f64, h: f64) {
        self.select(json!({"outcome":"area","display":"main","rect":{"x":x,"y":y,"w":w,"h":h},"action":null})).await;
    }
    async fn thumb(&self) -> Value {
        self.view("capture.thumbs", |v| !v["items"].as_array().unwrap().is_empty()).await["items"][0].clone()
    }
    fn clip(&self) -> PixelImage {
        let png = self.fake.with(|w| w.clipboard.image_png.clone()).expect("클립보드에 이미지가 없다");
        image::decode_png(&png).unwrap()
    }
    fn saved(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.dir.join("saved"))
            .map(|d| d.map(|e| e.unwrap().file_name().into_string().unwrap()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }
    fn blobs(&self) -> usize {
        std::fs::read_dir(self.dir.join("data/blobs/capture")).map(|d| d.count()).unwrap_or(0)
    }
}

fn failure(r: CmdResult) -> String {
    match r {
        Err(CommandError::Failed { reason }) => reason.key,
        other => panic!("실패가 아니다: {other:?}"),
    }
}

fn arg(id: &str, k: &str, v: &str) -> Invocation {
    Invocation::new(id, Origin::Hotkey).with_arg(k, ArgValue::Str(v.into()))
}

// ───────────────────────────── 선언 ─────────────────────────────

#[test]
fn every_command_and_text_has_translations() {
    let c = Catalog::builtin();
    let m = x_mod_capture::CaptureModule::default().manifest();
    let mut keys: Vec<String> = Vec::new();
    for s in &m.commands {
        keys.extend([s.title.key.clone(), s.description.key.clone()]);
        keys.extend(s.args.iter().map(|a| a.label.key.clone()));
    }
    // 소스에 적힌 문구 키도 모두 있어야 한다.
    let re = regex::Regex::new(r#""(capture\.(?:action|ask|done|editor|error|external|hint|history|mode|permission|pin|ratio|record|redact|scroll|thumb|undo|upload|warn)\.[a-z_-]+)""#).unwrap();
    let ids: Vec<&str> = m.commands.iter().map(|s| s.id.as_str()).chain(m.signals.iter().copied()).collect();
    for src in ["editor", "instance", "recorder", "surfaces", "uploader"] {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(format!("{src}.rs"));
        for k in re.captures_iter(&std::fs::read_to_string(p).unwrap()) {
            keys.push(k[1].to_string());
        }
    }
    for l in Lang::ALL {
        for k in keys.iter().filter(|k| !ids.contains(&k.as_str())) {
            assert_ne!(&c.text(l, k), k, "{l:?}에 {k}가 없다");
        }
    }
    let close = m.commands.iter().find(|c| c.id.as_str() == "capture.pin.close-all").unwrap();
    assert_eq!(close.undo, UndoSupport::Supported);
}

// ───────────────────────────── 찍기 ─────────────────────────────

#[tokio::test]
async fn fr_cap_001_area_capture_reaches_clipboard_and_thumbnail() {
    let t = start("area", FAST).await;
    t.cmd("capture.screenshot.area").await.unwrap();
    assert_eq!(t.signal("capture.selection.active"), json!(true));
    t.area(100.0, 50.0, 40.0, 30.0).await;
    let th = t.thumb().await;
    assert_eq!(t.signal("capture.selection.active"), json!(false));
    let img = t.clip();
    assert_eq!((img.w, img.h, img.scale), (80, 60, 2.0), "물리 픽셀, 144 dpi");
    assert_eq!(img.get(0, 0), screen_pattern(200, 100));
    assert_eq!(img.get(79, 59), screen_pattern(279, 159));
    assert!(t.saved().is_empty(), "FR-CAP-024: save가 없으면 파일을 만들지 않는다");
    assert!(th["file"].is_null());
    assert_eq!(t.blobs(), 2, "기록에는 남는다");
    assert!(t.huds().is_empty(), "썸네일이 결과다");
}

#[tokio::test]
async fn fr_cap_002_003_092_window_capture_passes_shadow_option() {
    let t = start("window", FAST).await;
    let mut win = PixelImage::filled(100, 80, 2.0, [9, 9, 9, 255]);
    win.set(0, 0, [0, 0, 0, 0]);
    t.fake.with(|w| w.capture.window_images.insert(11, win.clone()));
    t.cmd("capture.screenshot.window").await.unwrap();
    let init: Value = serde_json::from_str(t.last("capture.overlay").unwrap()["init"].as_str().unwrap()).unwrap();
    assert_eq!((init["mode"].clone(), init["windows"][0]["id"].clone()), (json!("window"), json!(11)));
    t.select(json!({"outcome":"window","id":11,"action":null})).await;
    t.thumb().await;
    assert_eq!(t.clip(), win, "둥근 모서리 바깥은 투명하게 남는다");
    let (target, o) = t.fake.with(|w| w.capture.stills.last().cloned().unwrap());
    assert_eq!((target, o.shadow, o.cursor), (CaptureTarget::Window(11), true, false));
    let mut c: toml::Table = toml::from_str(FAST).unwrap();
    c.insert("include".into(), toml::from_str::<toml::Value>("window_shadow = false\ncursor = true").unwrap());
    t.m.on_config_changed(&c.into()).await.unwrap();
    t.cmd("capture.screenshot.window").await.unwrap();
    t.select(json!({"outcome":"window","id":11,"action":null})).await;
    t.view("capture.thumbs", |v| v["items"].as_array().unwrap().len() == 2).await;
    let o = t.fake.with(|w| w.capture.stills.last().cloned().unwrap()).1;
    assert!(!o.shadow && o.cursor, "FR-CAP-092");
}

fn second_display() -> Vec<Display> {
    let d = |id: &str, x: i32, scale: f32, primary| Display {
        id: DisplayId(id.into()),
        frame: Rect::new(x, 0, 300, 200),
        work_area: Rect::new(x, 0, 300, 200),
        scale,
        primary,
        builtin: primary,
    };
    vec![d("main", 0, 2.0, true), d("ext", 300, 1.0, false)]
}

#[tokio::test]
async fn fr_cap_004_screen_under_pointer_by_id_and_all() {
    let t = start("screen", "after_capture = [\"save\"]\nname_template = \"{mode} {w}x{h} {seq}\"").await;
    t.fake.set_displays(second_display());
    t.fake.with(|w| w.capture.pointer = Point { x: 350, y: 10 });
    let r = t.cmd("capture.screenshot.screen").await.unwrap().result.unwrap();
    assert_eq!((r["width"].clone(), r["height"].clone()), (json!(300), json!(200)), "포인터가 있는 배율 1 화면");
    let r = t.run(arg("capture.screenshot.screen", "display", "main")).await.unwrap().result.unwrap();
    assert_eq!(r["width"], json!(600));
    let r = t.run(arg("capture.screenshot.screen", "display", "all")).await.unwrap().result.unwrap();
    assert_eq!(r.as_array().unwrap().len(), 2);
    assert_eq!(t.saved().len(), 4, "디스플레이마다 파일 하나: {:?}", t.saved());
    assert!(t.saved().iter().any(|f| f == "전체 화면 600x400 2.png"), "{:?}", t.saved());
    assert!(t.run(arg("capture.screenshot.screen", "display", "9")).await.is_err());
}

#[tokio::test]
async fn fr_cap_005_repeat_survives_restart() {
    let t = start("repeat", FAST).await;
    assert_eq!(failure(t.cmd("capture.screenshot.repeat").await), "capture.error.no_area");
    t.cmd("capture.screenshot.area").await.unwrap();
    t.area(10.0, 20.0, 30.0, 40.0).await;
    t.thumb().await;
    let dir = std::env::temp_dir().join(format!("x-cap-repeat2-{}", std::process::id()));
    let t2 = start_in(dir, Fake::new(Profile::Macos), Some(t.te.store.clone()), FAST, false).await;
    t2.cmd("capture.screenshot.repeat").await.unwrap();
    assert_eq!(t2.last("capture.overlay"), None, "고르는 과정이 없다");
    let img = t2.clip();
    assert_eq!((img.w, img.h, img.get(0, 0)), (60, 80, screen_pattern(20, 40)));
    // 그 디스플레이가 없어졌으면 다른 곳을 찍지 않는다.
    t2.fake.set_displays(second_display().split_off(1));
    assert_eq!(failure(t2.cmd("capture.screenshot.repeat").await), "capture.error.area_gone");
}

#[tokio::test(start_paused = true)]
async fn fr_cap_006_countdown_then_capture_or_cancel() {
    let t = start("delay", FAST).await;
    let inv = Invocation::new("capture.screenshot.screen", Origin::Hotkey).with_arg("delay", ArgValue::Int(3));
    let t0 = tokio::time::Instant::now();
    t.run(inv.clone()).await.unwrap();
    assert!(t0.elapsed() >= Duration::from_secs(3));
    let seen: Vec<Value> =
        t.te.sink
            .views
            .lock()
            .iter()
            .filter(|v| v.0 == "capture.countdown")
            .map(|v| if v.1["visible"] == json!(true) { v.1["seconds"].clone() } else { json!("off") })
            .collect();
    assert_eq!(seen, [json!(3), json!(2), json!(1), json!("off")]);
    // 영역은 먼저 고르고 센다. 세는 동안 Esc로 취소한다.
    let n = t.fake.with(|w| w.capture.stills.len());
    t.run(Invocation::new("capture.screenshot.area", Origin::Hotkey).with_arg("delay", ArgValue::Int(5)))
        .await
        .unwrap();
    t.area(0.0, 0.0, 10.0, 10.0).await;
    t.view("capture.countdown", |v| v["seconds"] == json!(4)).await;
    t.intent("countdown", json!({ "id": "cancel" })).await;
    t.view("capture.countdown", |v| v["visible"] == json!(false)).await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(t.fake.with(|w| w.capture.stills.len()), n, "취소하면 찍지 않는다");
    let bad = inv.with_arg("delay", ArgValue::Int(61));
    assert!(matches!(t.run(bad).await, Err(CommandError::InvalidArg { .. })));
}

#[tokio::test]
async fn fr_cap_008_freeze_crops_the_first_image() {
    let t = start("freeze", "[area]\nfreeze = true\n").await;
    t.cmd("capture.screenshot.area").await.unwrap();
    let v = t.view("capture.overlay", |v| v["visible"] == json!(true)).await;
    assert_eq!(v["freeze"], json!(true));
    assert!(v["displays"][0]["image"]["id"].as_u64().is_some());
    // 고르는 동안 화면이 바뀌어도 멈춘 화면이 찍힌다.
    t.fake.with(|w| w.capture.screen = Some(PixelImage::filled(3840, 2160, 2.0, [1, 1, 1, 255])));
    let n = t.fake.with(|w| w.capture.stills.len());
    t.area(5.0, 5.0, 10.0, 10.0).await;
    t.thumb().await;
    assert_eq!(t.clip().get(0, 0), screen_pattern(10, 10));
    assert_eq!(t.fake.with(|w| w.capture.stills.len()), n);
}

#[tokio::test]
async fn fr_cap_008_frozen_window_is_cut_from_the_first_image() {
    let t = start("freeze-window", "[area]\nfreeze = true\n").await;
    t.fake.set_displays(second_display());
    // 두 화면에 걸친 창은 많이 걸친 쪽에서 자른다.
    t.fake.with(|w| w.capture.windows[0].frame = Rect::new(20, 30, 100, 50));
    t.cmd("capture.screenshot.window").await.unwrap();
    t.view("capture.overlay", |v| v["visible"] == json!(true)).await;
    t.fake.with(|w| w.capture.screen = Some(PixelImage::filled(600, 400, 2.0, [1, 1, 1, 255])));
    let n = t.fake.with(|w| w.capture.stills.len());
    t.select(json!({"outcome":"window","id":11,"action":null})).await;
    t.thumb().await;
    let img = t.clip();
    assert_eq!((img.w, img.h, img.get(0, 0)), (200, 100, screen_pattern(40, 60)));
    assert_eq!(t.fake.with(|w| w.capture.stills.len()), n, "다시 찍지 않는다");
}

#[tokio::test]
async fn selection_toggles_switches_and_cancels_on_display_change() {
    let t = start("toggle", FAST).await;
    t.cmd("capture.screenshot.area").await.unwrap();
    let s = t.last("capture.overlay").unwrap()["session"].clone();
    t.cmd("capture.text.recognize").await.unwrap();
    assert_eq!(t.last("capture.overlay").unwrap()["session"], s, "다른 커맨드는 선택을 유지한다");
    assert!(matches!(t.cmd("capture.text.recognize").await, Err(CommandError::Cancelled)));
    assert_eq!(t.last("capture.overlay").unwrap()["visible"], json!(false));
    t.cmd("capture.screenshot.area").await.unwrap();
    t.fake.set_displays(second_display());
    t.view("capture.overlay", |v| v["visible"] == json!(false)).await;
    assert_eq!(t.signal("capture.selection.active"), json!(false));
    // 늦게 온 옛 선택은 무시한다.
    t.intent("overlay", json!({"session": s, "outcome": {"outcome":"window","id":11,"action":null}})).await;
    assert!(t.last("capture.thumbs").is_none_or(|v| v["items"] == json!([])));
}

#[tokio::test]
async fn fr_cap_012_elements_are_offered_and_optional() {
    let t = start("elements", "[area]\nmagnifier = false\nsnap = \"element\"\n").await;
    t.fake.with(|w| w.capture.elements = vec![Rect::new(210, 210, 50, 20)]);
    let init =
        |t: &T| serde_json::from_str::<Value>(t.last("capture.overlay").unwrap()["init"].as_str().unwrap()).unwrap();
    t.cmd("capture.screenshot.area").await.unwrap();
    assert_eq!(init(&t)["elements"][0]["w"], json!(50.0));
    let _ = t.cmd("capture.screenshot.area").await;
    t.fake.set_capability("capture_elements", Capability::unsupported("x"));
    t.cmd("capture.screenshot.area").await.unwrap();
    assert_eq!(init(&t)["elements"], json!([]), "읽지 못하면 창 맞춤만 쓴다");
}

#[tokio::test]
async fn fr_cap_017_toolbar_actions() {
    let t = start("toolbar", "[area]\nconfirm = \"adjust\"\nmagnifier = false\n").await;
    t.cmd("capture.screenshot.area").await.unwrap();
    let v = t.last("capture.overlay").unwrap();
    let ids: Vec<&str> = v["toolbar"].as_array().unwrap().iter().map(|b| b["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["copy", "save", "annotate", "pin", "ocr", "record"]);
    let rect = json!({"x":10.0,"y":10.0,"w":20.0,"h":20.0});
    t.select(json!({"outcome":"area","display":"main","rect":rect,"action":"save"})).await;
    t.hud("파일로 저장").await;
    assert_eq!(t.saved().len(), 1);
    t.cmd("capture.screenshot.area").await.unwrap();
    t.select(json!({"outcome":"area","display":"main","rect":rect,"action":"pin"})).await;
    t.view("capture.pins", |v| v["items"].as_array().unwrap().len() == 1).await;
}

// ───────────────────────────── 캡처 후 동작 ─────────────────────────────

#[tokio::test]
async fn fr_cap_020_after_argument_overrides_config() {
    let t = start("after", "").await;
    t.run(arg("capture.screenshot.screen", "after", "save,editor")).await.unwrap();
    assert_eq!(t.saved().len(), 1);
    assert!(t.fake.with(|w| w.clipboard.image_png.is_none()), "copy를 빼면 클립보드를 건드리지 않는다");
    assert_eq!(t.last("capture.editor").unwrap()["visible"], json!(true));
    assert!(t.last("capture.thumbs").is_none());
    assert!(matches!(
        t.run(arg("capture.screenshot.screen", "after", "print")).await,
        Err(CommandError::InvalidArg { .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn fr_cap_021_thumbnails_time_out_hover_and_stack() {
    let t = start("thumbs", "").await;
    t.fake.set_displays(second_display());
    let count = |t: &T| t.last("capture.thumbs").unwrap()["items"].as_array().unwrap().len();
    t.cmd("capture.screenshot.screen").await.unwrap();
    let id = t.thumb().await["id"].clone();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(count(&t), 1);
    t.intent("thumb", json!({"id": id, "action": "enter"})).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(count(&t), 1, "포인터가 올라가 있는 동안 남는다");
    t.intent("thumb", json!({"id": id, "action": "leave"})).await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!(count(&t), 0);
    for _ in 0..7 {
        t.cmd("capture.screenshot.screen").await.unwrap();
    }
    assert_eq!(count(&t), 5);
    t.m.on_config_changed(&toml::from_str("[thumbnail]\ntimeout = \"0s\"").unwrap()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(8)).await;
    t.cmd("capture.screenshot.screen").await.unwrap();
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(count(&t), 1, "0초면 스스로 닫지 않는다");
}

#[tokio::test]
async fn fr_cap_022_thumbnail_actions() {
    let t = start("thumb-actions", "after_capture = [\"thumbnail\"]").await;
    t.fake.with(|w| w.capture.ocr = vec![OcrLine { text: "안녕".into(), ..Default::default() }]);
    t.cmd("capture.screenshot.screen").await.unwrap();
    let th = t.thumb().await;
    let id = th["id"].clone();
    let b: Vec<&str> = th["buttons"].as_array().unwrap().iter().map(|b| b["id"].as_str().unwrap()).collect();
    assert_eq!(b, ["annotate", "pin", "copy", "save", "ocr", "upload", "close"]);
    assert!(th["buttons"][5]["disabled"].is_string(), "업로드는 Pro");
    let act = |a: &'static str| json!({ "id": id, "action": a });
    // 포인터를 올리면 끌어낼 파일이 준비된다.
    t.intent("thumb", act("enter")).await;
    let f = t.view("capture.thumbs", |v| v["items"][0]["file"].is_string()).await["items"][0]["file"].clone();
    assert!(image::decode_png(&std::fs::read(f.as_str().unwrap()).unwrap()).is_ok());
    t.intent("thumb", act("copy")).await;
    t.hud("클립보드에 복사").await;
    assert_eq!(t.clip().w, 3840);
    t.intent("thumb", act("save")).await;
    t.hud("파일로 저장").await;
    assert_eq!(t.saved().len(), 1);
    t.intent("thumb", act("ocr")).await;
    t.hud("안녕 · 2자").await;
    t.intent("thumb", act("pin")).await;
    t.view("capture.pins", |v| v["items"].as_array().unwrap().len() == 1).await;
    t.view("capture.thumbs", |v| v["items"] == json!([])).await;
}

#[tokio::test]
async fn fr_cap_024_save_dir_failure_keeps_the_rest() {
    let t = start("nosave", "after_capture = [\"copy\", \"save\", \"thumbnail\"]\nsave_dir = \"/dev/null/x\"").await;
    t.cmd("capture.screenshot.screen").await.unwrap();
    assert_eq!(t.clip().w, 3840);
    assert_eq!(t.blobs(), 2);
    t.hud("저장 위치에 쓸 수 없습니다").await;
}

#[tokio::test]
async fn fr_cap_025_026_format_and_scale_from_config() {
    let t = start("format", "after_capture = [\"save\", \"copy\"]\nformat = \"jpeg\"\nscale = \"1x\"").await;
    let r = t.cmd("capture.screenshot.screen").await.unwrap().result.unwrap();
    let p = r["path"].as_str().unwrap();
    assert!(p.ends_with(".jpg"));
    assert_eq!(&std::fs::read(p).unwrap()[..2], [0xFF, 0xD8]);
    assert_eq!((t.clip().w, t.clip().scale), (1920, 1.0));
}

#[tokio::test]
async fn fr_cap_025_tall_images_fall_back_to_png() {
    let t = start("tall", "after_capture = [\"save\"]\nformat = \"webp\"\n").await;
    t.fake.with(|w| w.capture.sequence = [PixelImage::filled(8, 20_000, 1.0, [9, 9, 9, 255])].into());
    let r = t.cmd("capture.screenshot.screen").await.unwrap().result.unwrap();
    let p = r["path"].as_str().unwrap();
    assert!(p.ends_with(".png"), "WebP은 16,383 px까지다: {p}");
    assert_eq!(image::decode_png(&std::fs::read(p).unwrap()).unwrap().h, 20_000);
}

#[tokio::test]
async fn fr_cap_027_clipboard_has_image_and_file_reference() {
    let t = start("clipfile", "after_capture = [\"copy\", \"save\"]").await;
    let r = t.cmd("capture.screenshot.screen").await.unwrap().result.unwrap();
    let c = t.fake.with(|w| w.clipboard.clone());
    assert!(c.image_png.is_some());
    assert_eq!(c.files, [r["path"].as_str().unwrap()]);
}

#[tokio::test]
async fn clipboard_failure_still_saves() {
    let t = start("clipfail", "after_capture = [\"copy\", \"save\"]").await;
    t.fake.set_capability("clipboard", Capability::unsupported("x"));
    t.cmd("capture.screenshot.screen").await.unwrap();
    assert_eq!(t.saved().len(), 1);
    t.hud("클립보드에 넣지 못했습니다").await;
}

#[tokio::test]
async fn black_capture_is_reported() {
    let t = start("black", "").await;
    t.fake.with(|w| w.capture.screen = Some(PixelImage::filled(3840, 2160, 2.0, [0, 0, 0, 255])));
    t.cmd("capture.screenshot.screen").await.unwrap();
    t.hud("대부분 검은색").await;
}

// ───────────────────────────── 스크롤 ─────────────────────────────

fn long_page() -> PixelImage {
    let mut p = PixelImage::filled(200, 1000, 2.0, [255; 4]);
    for y in 0..1000u32 {
        for x in 0..180u32 {
            let v = ((u64::from(y / 2 + 1) * 0x9E37_79B9) ^ (u64::from(x / 5) * 0x85EB_CA6B)).wrapping_mul(0xC2B2_AE35);
            if (v >> 17) & 3 == 0 {
                p.set(x, y, [0, 0, 0, 255]);
            }
        }
    }
    p
}

#[tokio::test(start_paused = true)]
async fn fr_cap_007_auto_scroll_until_the_end() {
    let t = start("scroll", FAST).await;
    let page = long_page();
    let at = |y: i64| image::crop(&page, 0, y, 200, 300);
    t.fake.with(|w| w.capture.sequence = [0, 150, 300, 450].map(at).into());
    t.cmd("capture.screenshot.scroll").await.unwrap();
    t.area(0.0, 0.0, 100.0, 150.0).await;
    t.thumb().await;
    let img = t.clip();
    assert_eq!((img.w, img.h), (200, 750));
    assert_eq!(img.get(100, 700), page.get(100, 700));
    assert!(t.fake.calls().iter().any(|c| matches!(c, x_pal_fake::Call::SynthScroll(_, dy) if *dy < 0.0)));
    assert_eq!(t.last("capture.scroll").unwrap()["visible"], json!(false));
}

#[tokio::test(start_paused = true)]
async fn fr_cap_007_lost_overlap_keeps_what_was_stitched() {
    let t = start("scroll-lost", FAST).await;
    let page = long_page();
    let at = |y: i64| image::crop(&page, 0, y, 200, 300);
    t.fake.with(|w| w.capture.sequence = [0, 100, 690].map(at).into());
    t.cmd("capture.screenshot.scroll").await.unwrap();
    t.area(0.0, 0.0, 100.0, 150.0).await;
    t.hud("400 px에서 멈췄습니다").await;
    assert_eq!(t.clip().h, 400);
}

#[tokio::test(start_paused = true)]
async fn fr_cap_007_scroll_goes_to_the_selected_area() {
    let t = start("scroll-at", FAST).await;
    let page = long_page();
    let at = |y: i64| image::crop(&page, 0, y, 200, 300);
    t.fake.with(|w| w.capture.sequence = [0, 150, 300, 450].map(at).into());
    let scrolls = |t: &T| t.fake.calls().iter().filter(|c| matches!(c, x_pal_fake::Call::SynthScroll(..))).count();
    // 고른 뒤 포인터는 다른 창 위에 있다.
    t.fake.with(|w| w.capture.pointer = Point { x: 900, y: 700 });
    t.cmd("capture.screenshot.scroll").await.unwrap();
    t.area(0.0, 0.0, 100.0, 150.0).await;
    for _ in 0..1000 {
        if scrolls(&t) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(t.fake.with(|w| w.capture.pointer), Point { x: 50, y: 75 }, "영역 안에서 스크롤한다");
    // 정지 버튼을 누르러 나가면 그 아래 창을 스크롤하지 않는다.
    t.fake.with(|w| w.capture.pointer = Point { x: 900, y: 700 });
    let hint = |v: &Value| v["text"].as_str().is_some_and(|s| s.contains("영역 안으로"));
    t.view("capture.scroll", hint).await;
    let n = scrolls(&t);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(scrolls(&t), n);
    t.fake.with(|w| w.capture.pointer = Point { x: 50, y: 75 });
    t.thumb().await;
    assert_eq!(t.clip().h, 750, "돌아오면 이어 간다");
}

// ───────────────────────────── 고정 ─────────────────────────────

#[tokio::test]
async fn fr_cap_040_pin_appears_where_it_was_taken() {
    let t = start("pin", FAST).await;
    t.cmd("capture.pin.area").await.unwrap();
    t.area(100.0, 50.0, 40.0, 30.0).await;
    let v = t.view("capture.pins", |v| !v["items"].as_array().unwrap().is_empty()).await;
    assert_eq!(v["items"][0]["frame"], json!({"x":100.0,"y":50.0,"w":40.0,"h":30.0}));
    assert_eq!(t.signal("capture.pin.count"), json!(1));
}

#[tokio::test]
async fn fr_cap_041_043_pin_resize_opacity_click_through() {
    let t = start("pin-edit", FAST).await;
    t.cmd("capture.pin.area").await.unwrap();
    t.area(100.0, 50.0, 40.0, 30.0).await;
    t.view("capture.pins", |v| !v["items"].as_array().unwrap().is_empty()).await;
    let pin = |t: &T| t.last("capture.pins").unwrap()["items"][0].clone();
    t.intent("pin", json!({"id":1,"action":"moved","x":10.0,"y":20.0,"w":80.0})).await;
    assert_eq!(pin(&t)["frame"], json!({"x":10.0,"y":20.0,"w":80.0,"h":60.0}), "비율을 유지한다");
    t.intent("pin", json!({"id":1,"action":"zoom","factor":0.5})).await;
    assert_eq!(pin(&t)["frame"], json!({"x":30.0,"y":35.0,"w":40.0,"h":30.0}), "가운데를 두고 줄인다");
    t.intent("pin", json!({"id":1,"action":"opacity","value":0.01})).await;
    assert_eq!(pin(&t)["opacity"], json!(0.1));
    t.intent("pin", json!({"id":1,"action":"click-through"})).await;
    assert_eq!(pin(&t)["click_through"], json!(true));
    t.cmd("capture.pin.click-through").await.unwrap();
    assert_eq!(pin(&t)["click_through"], json!(false), "마우스로 닿을 수 없어도 되돌릴 수 있다");
}

#[tokio::test]
async fn fr_cap_042_pins_restore_undo_and_limit() {
    // 기록을 꺼도 고정 창은 재시작 뒤에 돌아온다.
    let cfg = "after_capture = [\"pin\"]\n[history]\nenabled = false\n";
    let t = start("pin-restore", cfg).await;
    t.fake.set_displays(second_display());
    for _ in 0..3 {
        t.cmd("capture.screenshot.screen").await.unwrap();
    }
    t.intent("pin", json!({"id":2,"action":"opacity","value":0.5})).await;
    t.intent("pin", json!({"id":1,"action":"close"})).await;
    t.m.stop().await;
    assert!(t.te.store.get("capture", PINS_KEY).is_some(), "내려가도 목록은 남는다");
    let te = env(t.fake.platform(), Some(t.te.store.clone()), &t.dir);
    let m = common::module(&t.fake).start(ctx("capture", &te.env, toml::from_str(cfg).unwrap())).await.unwrap();
    let pins = |te: &TestEnv| {
        te.sink.views.lock().iter().rev().find(|v| v.0 == "capture.pins").unwrap().1["items"]
            .as_array()
            .unwrap()
            .clone()
    };
    assert_eq!(pins(&te).iter().map(|p| p["opacity"].as_f64().unwrap()).collect::<Vec<_>>(), [0.5, 1.0]);
    let id = pins(&te)[0]["image"]["id"].as_u64().unwrap();
    assert_eq!(frames::get(id).unwrap().w, 600);

    let run = |c: &str| m.handle(Invocation::new(c, Origin::Hotkey));
    let undo = run("capture.pin.close-all").await.unwrap().undo.unwrap();
    assert!(pins(&te).is_empty());
    (undo.run)().await.unwrap();
    assert_eq!(pins(&te).len(), 2);
    assert_eq!(pins(&te)[0]["opacity"], json!(0.5));
    for _ in 0..18 {
        run("capture.screenshot.screen").await.unwrap();
    }
    assert_eq!(pins(&te).len(), 20);
    run("capture.screenshot.screen").await.unwrap();
    assert_eq!(pins(&te).len(), 20);
    assert!(te.sink.huds.lock().iter().any(|h| h.text.contains("20개까지")));
}

#[tokio::test]
async fn fr_cap_090_091_093_own_windows_excluded_except_pins() {
    let t = start("own", FAST).await;
    t.cmd("capture.pin.area").await.unwrap();
    t.area(0.0, 0.0, 10.0, 10.0).await;
    t.view("capture.pins", |v| !v["items"].as_array().unwrap().is_empty()).await;
    t.intent("pin", json!({"id":1,"action":"window","number":77})).await;
    t.cmd("capture.screenshot.screen").await.unwrap();
    assert_eq!(t.fake.with(|w| w.capture.stills.last().unwrap().1.keep_own.clone()), [77]);
    t.m.on_config_changed(&toml::from_str("[include]\npins = false\ndesktop_icons = false").unwrap()).await.unwrap();
    t.cmd("capture.screenshot.screen").await.unwrap();
    let o = t.fake.with(|w| w.capture.stills.last().unwrap().1.clone());
    assert!(o.keep_own.is_empty());
    assert!(o.hide_desktop_icons, "FR-CAP-093");
}

// ───────────────────────────── 편집기 ─────────────────────────────

async fn draw_rect(t: &T) {
    t.intent("editor", json!({"intent":"tool","id":"rect"})).await;
    t.intent("editor", json!({"intent":"down","x":10.0,"y":10.0,"zoom":1.0,"clicks":1})).await;
    t.intent("editor", json!({"intent":"drag","x":100.0,"y":80.0})).await;
    t.intent("editor", json!({"intent":"up"})).await;
}

#[tokio::test]
async fn fr_cap_033_annotations_reopen_from_history() {
    let t = start("reopen", "after_capture = [\"editor\"]").await;
    t.cmd("capture.screenshot.screen").await.unwrap();
    draw_rect(&t).await;
    assert_eq!(t.last("capture.editor").unwrap()["prims"].as_array().unwrap().len(), 1);
    t.intent("editor", json!({"intent":"close"})).await;
    assert_eq!(t.last("capture.editor").unwrap()["visible"], json!(false));
    t.cmd("capture.last.annotate").await.unwrap();
    let v = t.last("capture.editor").unwrap();
    assert_eq!((v["visible"].clone(), v["prims"].as_array().unwrap().len()), (json!(true), 1));
    // 내보낼 때만 합친다.
    t.cmd("capture.last.copy").await.unwrap();
    assert_ne!(t.clip().get(20, 10), screen_pattern(20, 10));
    assert_eq!(t.clip().get(40, 40), screen_pattern(40, 40));
}

#[tokio::test]
async fn fr_cap_031_tool_values_survive_restart() {
    let t = start("tools", "after_capture = [\"editor\"]").await;
    t.cmd("capture.screenshot.screen").await.unwrap();
    t.intent("editor", json!({"intent":"tool","id":"line"})).await;
    t.intent("editor", json!({"intent":"color","color":[1,2,3,255]})).await;
    let dir = t.dir.with_extension("2");
    let t2 =
        start_in(dir, Fake::new(Profile::Macos), Some(t.te.store.clone()), "after_capture = [\"editor\"]", false).await;
    t2.cmd("capture.screenshot.screen").await.unwrap();
    t2.intent("editor", json!({"intent":"tool","id":"line"})).await;
    assert_eq!(t2.last("capture.editor").unwrap()["color"], json!([1, 2, 3, 255]));
}

#[tokio::test]
async fn fr_cap_038_open_file_or_clipboard_image() {
    let t = start("open", "").await;
    assert_eq!(failure(t.cmd("capture.editor.open").await), "capture.error.no_clipboard_image");
    let img = PixelImage::filled(50, 40, 1.0, [5, 6, 7, 255]);
    t.fake.with(|w| {
        w.capture.decoded = Some(img);
        w.clipboard.image_png = Some(vec![1]);
    });
    t.cmd("capture.editor.open").await.unwrap();
    assert_eq!(t.last("capture.editor").unwrap()["image"]["w"], json!(50));
    let f = t.dir.join("a.heic");
    std::fs::write(&f, b"x").unwrap();
    t.run(arg("capture.editor.open", "path", f.to_str().unwrap())).await.unwrap();
    assert_eq!(failure(t.run(arg("capture.editor.open", "path", "/none")).await), "capture.error.open_image");
}

#[tokio::test]
async fn fr_cap_084_suggestions_only_for_pro_and_only_on_approval() {
    let words = vec![(0, 7, RectF::new(100.0, 100.0, 80.0, 20.0))];
    let line = OcrLine { text: "a@b.com".into(), rect: RectF::new(100.0, 100.0, 80.0, 20.0), words };
    for pro in [false, true] {
        let t = start_pro(&format!("suggest-{pro}"), "after_capture = [\"editor\"]", pro).await;
        t.fake.with(|w| w.capture.ocr = vec![line.clone()]);
        t.cmd("capture.screenshot.screen").await.unwrap();
        if !pro {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(t.last("capture.editor").unwrap()["suggestions"], json!([]));
            continue;
        }
        let v = t.view("capture.editor", |v| v["suggestions"] != json!([])).await;
        assert_eq!(v["suggestions"][0]["label"], json!("이메일"));
        t.cmd("capture.last.copy").await.unwrap();
        assert_eq!(t.clip().get(140, 110), screen_pattern(140, 110), "승인 전에는 그대로");
        t.intent("editor", json!({"intent":"accept_all"})).await;
        t.cmd("capture.last.copy").await.unwrap();
        assert_eq!(t.clip().get(140, 110), [0, 0, 0, 255]);
    }
}

#[tokio::test]
async fn fr_cap_085_discard_original_after_export() {
    let cfg = "after_capture = [\"editor\"]\n[redact]\nsuggest = false\ndiscard_original = true\n";
    let t = start_pro("discard", cfg, true).await;
    t.fake.set_displays(second_display());
    t.cmd("capture.screenshot.screen").await.unwrap();
    t.intent("editor", json!({"intent":"tool","id":"redact"})).await;
    t.intent("editor", json!({"intent":"down","x":10.0,"y":10.0,"zoom":1.0,"clicks":1})).await;
    t.intent("editor", json!({"intent":"drag","x":60.0,"y":60.0})).await;
    t.intent("editor", json!({"intent":"up"})).await;
    t.intent("editor", json!({"intent":"action","id":"copy"})).await;
    t.view("capture.editor", |v| v["prims"] == json!([])).await;
    t.intent("editor", json!({"intent":"close"})).await;
    t.cmd("capture.last.annotate").await.unwrap();
    let id = t.last("capture.editor").unwrap()["image"]["id"].as_u64().unwrap();
    assert_eq!(frames::get(id).unwrap().pixel(30, 30), Some([0, 0, 0, 255]), "기록의 원본도 가려졌다");
    assert_eq!(t.blobs(), 2);
}

// ───────────────────────────── 가린 캡처가 밖으로 나가는 길 (FR-CAP-036, 085) ─────────────────────────────

/// (10, 10)–(60, 60)을 단색으로 가린다.
async fn redact(t: &T) {
    t.intent("editor", json!({"intent":"tool","id":"redact"})).await;
    t.intent("editor", json!({"intent":"down","x":10.0,"y":10.0,"zoom":1.0,"clicks":1})).await;
    t.intent("editor", json!({"intent":"drag","x":60.0,"y":60.0})).await;
    t.intent("editor", json!({"intent":"up"})).await;
}

const BLACK: [u8; 4] = [0, 0, 0, 255];

impl T {
    fn drags(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for d in std::fs::read_dir(self.dir.join("cache/capture/drag")).into_iter().flatten().flatten() {
            out.extend(std::fs::read_dir(d.path()).into_iter().flatten().flatten().map(|f| f.path()));
        }
        out
    }
    async fn drag_file(&self, id: &Value) -> PathBuf {
        self.intent("thumb", json!({ "id": id, "action": "enter" })).await;
        let v = self.view("capture.thumbs", |v| v["items"][0]["file"].is_string()).await;
        v["items"][0]["file"].as_str().unwrap().into()
    }
    async fn no_drags(&self) {
        for _ in 0..1000 {
            if self.drags().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("끌어내기 파일이 남았다: {:?}", self.drags());
    }
}

fn pixel(p: &Path) -> [u8; 4] {
    image::decode_png(&std::fs::read(p).unwrap()).unwrap().get(30, 30)
}

#[tokio::test]
async fn fr_cap_022_036_edit_invalidates_the_drag_file() {
    let cfg = "after_capture = [\"thumbnail\", \"save\"]\n[redact]\nsuggest = false\n";
    let t = start("drag-edit", cfg).await;
    t.fake.set_displays(second_display());
    t.cmd("capture.screenshot.screen").await.unwrap();
    let th = t.thumb().await;
    let saved = PathBuf::from(th["file"].as_str().unwrap());
    assert!(saved.starts_with(t.dir.join("saved")), "고치기 전에는 저장한 파일을 끌어낸다");
    t.cmd("capture.last.annotate").await.unwrap();
    redact(&t).await;
    assert!(t.last("capture.thumbs").unwrap()["items"][0]["file"].is_null(), "가린 순간 원본 파일은 끌어낼 수 없다");
    let f = t.drag_file(&th["id"]).await;
    assert_ne!(f, saved);
    assert_eq!(pixel(&f), BLACK);
    assert!(saved.exists(), "사용자가 저장한 파일은 건드리지 않는다");
    // 만들어 둔 임시 파일도 다시 고치면 버린다.
    t.intent("editor", json!({"intent":"action","id":"undo"})).await;
    assert!(t.last("capture.thumbs").unwrap()["items"][0]["file"].is_null());
    assert!(!f.exists(), "옛 내용의 평문 사본을 남기지 않는다");
    let f = t.drag_file(&th["id"]).await;
    assert_eq!(pixel(&f), screen_pattern(30, 30));
    t.intent("editor", json!({"intent":"action","id":"redo"})).await;
    assert!(!f.exists());
    t.intent("editor", json!({"intent":"close"})).await;
    // 썸네일 그림도 가린 모습으로 바뀐다.
    let v = t.view("capture.thumbs", |v| v["items"][0]["image"] != th["image"]).await;
    let id = v["items"][0]["image"]["id"].as_u64().unwrap();
    assert!(frames::get(id).unwrap().pixel(20, 20).is_some_and(|p| p[0] < 40 && p[1] < 40 && p[2] < 40));
}

#[tokio::test]
async fn fr_cap_036_edit_while_the_drag_file_is_being_made() {
    let t = Arc::new(start("drag-race", "after_capture = [\"thumbnail\"]\n[redact]\nsuggest = false\n").await);
    t.cmd("capture.screenshot.screen").await.unwrap();
    let id = t.thumb().await["id"].clone();
    t.cmd("capture.last.annotate").await.unwrap();
    for _ in 0..5 {
        // 4K 이미지를 압축하는 동안 가린다.
        let (t2, id2) = (t.clone(), id.clone());
        let j = tokio::spawn(async move { t2.intent("thumb", json!({ "id": id2, "action": "enter" })).await });
        tokio::time::sleep(Duration::from_millis(3)).await;
        redact(&t).await;
        j.await.unwrap();
        for f in t.drags() {
            assert_eq!(pixel(&f), BLACK, "가리기 전 이미지로 만든 파일이 남았다");
        }
        t.intent("editor", json!({"intent":"action","id":"undo"})).await;
    }
}

#[tokio::test]
async fn fr_cap_036_every_way_out_uses_the_redacted_image() {
    let t = start_pro("exits", "after_capture = [\"thumbnail\"]\n[redact]\nsuggest = false\n", true).await;
    t.fake.set_displays(second_display());
    t.cmd("capture.screenshot.screen").await.unwrap();
    let id = t.thumb().await["id"].clone();
    t.cmd("capture.last.annotate").await.unwrap();
    redact(&t).await;
    t.intent("editor", json!({"intent":"close"})).await;
    t.cmd("capture.last.copy").await.unwrap();
    assert_eq!(t.clip().get(30, 30), BLACK);
    t.cmd("capture.last.save").await.unwrap();
    assert_eq!(pixel(&t.dir.join("saved").join(&t.saved()[0])), BLACK);
    t.cmd("capture.last.pin").await.unwrap();
    let pin = t.last("capture.pins").unwrap()["items"][0].clone();
    assert_eq!(frames::get(pin["image"]["id"].as_u64().unwrap()).unwrap().pixel(30, 30), Some(BLACK));
    t.intent("pin", json!({"id": pin["id"], "action": "copy"})).await;
    assert_eq!(t.clip().get(30, 30), BLACK);
    // 가린 글자를 읽어 내보내지 않는다.
    t.fake.with(|w| w.capture.ocr = vec![OcrLine { text: "글".into(), ..Default::default() }]);
    t.run(arg("capture.text.recognize", "source", "last")).await.unwrap();
    assert_eq!(t.fake.with(|w| w.capture.ocr_images.last().unwrap().get(30, 30)), BLACK);
    t.intent("history", json!({"id": id, "action": "ocr"})).await;
    t.hud("글 · 1자").await;
    assert!(t.fake.with(|w| w.capture.ocr_images.iter().all(|i| i.get(30, 30) == BLACK)));
}

#[tokio::test]
async fn fr_cap_036_retry_uploads_what_is_redacted_now() {
    let (port, h) = server("HTTP/1.1 500 Oops\r\nContent-Length: 4\r\n\r\nbusy");
    let t = start_pro("retry-redact", &upload_cfg(port), true).await;
    let approve = |port: u16| {
        let c = x_mod_capture::config::CaptureConfig::from_toml(&toml::from_str(&upload_cfg(port)).unwrap());
        t.te.store.set("capture", "upload_approved", json!([x_mod_capture::upload::fingerprint(&c.targets[0])]));
    };
    approve(port);
    t.fake.set_displays(second_display());
    t.fake.with(|w| w.secrets.insert("cap-token".into(), b"x".to_vec()));
    t.cmd("capture.screenshot.screen").await.unwrap();
    assert_eq!(failure(t.cmd("capture.last.upload").await), "capture.error.upload");
    let first = h.join().unwrap();
    t.cmd("capture.last.annotate").await.unwrap();
    redact(&t).await;
    t.intent("editor", json!({"intent":"close"})).await;
    let (port, h) = server("HTTP/1.1 200 OK\r\nContent-Length: 21\r\n\r\nhttps://img.example/2");
    t.m.on_config_changed(&toml::from_str(&upload_cfg(port)).unwrap()).await.unwrap();
    approve(port);
    t.cmd("capture.upload.retry").await.unwrap();
    let size = |s: &str| {
        let s = s.to_ascii_lowercase();
        s.split("content-length: ").nth(1).unwrap().split("\r\n").next().unwrap().to_string()
    };
    assert_ne!(size(&first), size(&h.join().unwrap()), "가리기 전에 만든 바이트를 다시 보내지 않는다");
}

#[tokio::test]
async fn fr_cap_036_unreadable_annotations_block_the_export() {
    let t = start("bad-doc", "after_capture = [\"thumbnail\"]\n[redact]\nsuggest = false\n").await;
    t.fake.set_displays(second_display());
    t.cmd("capture.screenshot.screen").await.unwrap();
    t.thumb().await;
    t.cmd("capture.last.annotate").await.unwrap();
    redact(&t).await;
    t.intent("editor", json!({"intent":"close"})).await;
    let id = t.thumb().await["id"].as_i64().unwrap();
    let db = x_store::captures::CaptureStore::open(&t.dir.join("data/state.db")).unwrap();
    db.set_column(id, x_store::captures::CaptureColumn::Doc, Some(b"garbage")).unwrap();
    assert!(t.cmd("capture.last.copy").await.is_err(), "가림을 읽지 못하면 원본을 내보내지 않는다");
    assert!(t.fake.with(|w| w.clipboard.image_png.is_none()));
}

#[tokio::test]
async fn fr_cap_085_discard_original_covers_drag_and_pins() {
    let cfg = "after_capture = [\"thumbnail\", \"pin\"]\n[redact]\nsuggest = false\ndiscard_original = true\n";
    for way in ["dragged", "pin"] {
        let t = start_pro(&format!("discard-{way}"), cfg, true).await;
        t.fake.set_displays(second_display());
        t.cmd("capture.screenshot.screen").await.unwrap();
        let id = t.thumb().await["id"].clone();
        t.cmd("capture.last.annotate").await.unwrap();
        redact(&t).await;
        t.intent("editor", json!({"intent":"close"})).await;
        if way == "dragged" {
            t.drag_file(&id).await;
            t.intent("thumb", json!({ "id": id, "action": "dragging" })).await;
        }
        t.intent("thumb", json!({ "id": id, "action": way })).await;
        // 먼저 고정해 둔 원본도 가린 것으로 바뀐다.
        t.view("capture.pins", |v| {
            v["items"].as_array().unwrap().iter().all(|p| {
                frames::get(p["image"]["id"].as_u64().unwrap()).is_some_and(|f| f.pixel(30, 30) == Some(BLACK))
            })
        })
        .await;
        t.cmd("capture.last.annotate").await.unwrap();
        let v = t.last("capture.editor").unwrap();
        assert_eq!(v["prims"], json!([]), "{way}: 가림이 이미지에 합쳐졌다");
        assert_eq!(frames::get(v["image"]["id"].as_u64().unwrap()).unwrap().pixel(30, 30), Some(BLACK), "{way}");
        assert_eq!(t.blobs(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn fr_cap_079_drag_copies_do_not_outlive_the_capture() {
    let cfg = "after_capture = [\"thumbnail\"]\n[thumbnail]\ntimeout = \"0s\"\n";
    let t = start("drag-clean", cfg).await;
    t.fake.set_displays(second_display());
    // 기록에서 지우면 바로 지운다.
    t.cmd("capture.screenshot.screen").await.unwrap();
    let id = t.thumb().await["id"].clone();
    t.drag_file(&id).await;
    t.intent("history", json!({"id": id, "action": "delete"})).await;
    t.no_drags().await;
    // 모두 지우기도 같다. 사라진 기록의 썸네일도 닫힌다.
    t.cmd("capture.screenshot.screen").await.unwrap();
    let id = t.thumb().await["id"].clone();
    t.drag_file(&id).await;
    t.cmd("capture.history.clear").await.unwrap();
    assert_eq!(t.last("capture.thumbs").unwrap()["items"], json!([]));
    t.no_drags().await;
    // 끌고 있는 파일은 남겼다가, 받은 앱이 읽을 시간을 준 뒤에 지운다.
    t.cmd("capture.screenshot.screen").await.unwrap();
    let id = t.thumb().await["id"].clone();
    let f = t.drag_file(&id).await;
    let act = |a: &str| json!({ "id": id, "action": a });
    t.intent("thumb", act("dragging")).await;
    t.cmd("capture.history.clear").await.unwrap();
    assert!(f.exists(), "끌기 중에는 지우지 않는다");
    t.intent("thumb", act("dragged")).await;
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert!(f.exists());
    tokio::time::sleep(Duration::from_secs(60)).await;
    t.no_drags().await;
    // 썸네일이 닫혀도 유예 뒤에 지운다.
    t.cmd("capture.screenshot.screen").await.unwrap();
    let id = t.thumb().await["id"].clone();
    t.drag_file(&id).await;
    t.intent("thumb", json!({ "id": id, "action": "close" })).await;
    tokio::time::sleep(Duration::from_secs(90)).await;
    t.no_drags().await;
    // 모듈이 멈추면 남기지 않는다.
    t.cmd("capture.screenshot.screen").await.unwrap();
    let id = t.thumb().await["id"].clone();
    t.drag_file(&id).await;
    t.m.stop().await;
    assert_eq!(t.drags(), Vec::<PathBuf>::new());
}

#[tokio::test(start_paused = true)]
async fn fr_cap_022_thumbnail_stays_while_dragging() {
    let t = start("drag-stay", "after_capture = [\"thumbnail\"]\n").await;
    t.fake.set_displays(second_display());
    t.cmd("capture.screenshot.screen").await.unwrap();
    let id = t.thumb().await["id"].clone();
    t.drag_file(&id).await;
    let act = |a: &str| json!({ "id": id, "action": a });
    t.intent("thumb", act("dragging")).await;
    t.intent("thumb", act("leave")).await;
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(t.last("capture.thumbs").unwrap()["items"].as_array().unwrap().len(), 1);
    // 놓지 않고 그만두면 다시 시간을 센다.
    t.intent("thumb", act("drag-end")).await;
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(t.last("capture.thumbs").unwrap()["items"], json!([]));
}

#[tokio::test]
async fn fr_cap_022_actions_work_with_history_off() {
    let t = start("thumb-mem", "after_capture = [\"thumbnail\"]\n[history]\nenabled = false\n").await;
    t.fake.set_displays(second_display());
    for a in ["pin", "open"] {
        t.cmd("capture.screenshot.screen").await.unwrap();
        let id = t.thumb().await["id"].clone();
        // 더 새 캡처가 있어 마지막 캡처가 아니다.
        t.cmd("capture.screenshot.screen").await.unwrap();
        t.intent("thumb", json!({ "id": id, "action": a })).await;
        match a {
            "pin" => t.view("capture.pins", |v| v["items"].as_array().unwrap().len() == 1).await,
            _ => t.view("capture.editor", |v| v["visible"] == json!(true)).await,
        };
    }
}

// ───────────────────────────── 글자·코드·색 ─────────────────────────────

#[tokio::test]
async fn fr_cap_065_068_text_to_clipboard() {
    let t = start("ocr", FAST).await;
    let l = |s: &str, y: f64| OcrLine { text: s.into(), rect: RectF::new(0.0, y, 50.0, 10.0), words: vec![] };
    t.fake.with(|w| w.capture.ocr = vec![l("오류 메시지", 0.0), l("Error 42", 12.0)]);
    t.cmd("capture.text.recognize").await.unwrap();
    t.area(0.0, 0.0, 100.0, 20.0).await;
    t.hud("오류 메시지 · 15자").await;
    assert_eq!(t.fake.with(|w| w.clipboard.text.clone()).as_deref(), Some("오류 메시지\nError 42"));
    assert_eq!(t.blobs(), 0, "글자 인식은 캡처를 남기지 않는다");
    t.m.on_config_changed(&toml::from_str("[ocr]\nmerge_lines = true").unwrap()).await.unwrap();
    t.cmd("capture.screenshot.screen").await.unwrap();
    let r = t.run(arg("capture.text.recognize", "source", "last")).await.unwrap();
    assert_eq!(r.result, Some(json!({"characters": 15})), "결과에 글자를 싣지 않는다");
    assert_eq!(t.fake.with(|w| w.clipboard.text.clone()).as_deref(), Some("오류 메시지 Error 42"));
    t.fake.with(|w| w.capture.ocr.clear());
    assert_eq!(failure(t.run(arg("capture.text.recognize", "source", "last")).await), "capture.error.no_text");
}

#[tokio::test]
async fn fr_cap_067_code_url_is_never_opened_by_itself() {
    let t = start("qr", FAST).await;
    let code = CodeHit { text: "https://example.com/x".into(), kind: "qr".into(), rect: RectF::default() };
    t.fake.with(|w| w.capture.codes = vec![code]);
    t.cmd("capture.text.recognize").await.unwrap();
    t.area(0.0, 0.0, 100.0, 20.0).await;
    let v = t.view("capture.code", |v| v["visible"] == json!(true)).await;
    assert_eq!(
        v["buttons"].as_array().unwrap().iter().map(|b| b["id"].as_str().unwrap()).collect::<Vec<_>>(),
        ["copy", "open", "close"]
    );
    assert!(t.te.sink.requests.lock().is_empty() && t.fake.with(|w| w.clipboard.text.is_none()));
    t.intent("code", json!({"id":"open"})).await;
    assert_eq!(*t.te.sink.requests.lock(), [ShellRequest::OpenUrl { url: "https://example.com/x".into() }]);
    // 웹 주소가 아니면 열기 버튼이 없다.
    t.fake.with(|w| w.capture.codes[0].text = "file:///etc/passwd".into());
    t.cmd("capture.text.recognize").await.unwrap();
    t.area(0.0, 0.0, 100.0, 20.0).await;
    let v = t.view("capture.code", |v| v["visible"] == json!(true)).await;
    assert_eq!(v["buttons"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn fr_cap_069_colors_are_copied_and_ten_remembered() {
    let t = start("color", "").await;
    for i in 0..12 {
        t.cmd("capture.color.pick").await.unwrap();
        let v = t.last("capture.overlay").unwrap();
        assert!(v["displays"][0]["image"].is_object(), "돋보기에 쓸 이미지가 있다");
        t.select(json!({"outcome":"color","value": format!("#0000{i:02X}")})).await;
        t.hud(&format!("#0000{i:02X}")).await;
    }
    assert_eq!(t.fake.with(|w| w.clipboard.text.clone()).as_deref(), Some("#00000B"));
    let recent = t.te.store.get("capture", "colors").unwrap();
    assert_eq!((recent.as_array().unwrap().len(), recent[0].clone()), (10, json!("#00000B")));
}

// ───────────────────────────── 기록 ─────────────────────────────

#[tokio::test]
async fn fr_cap_076_077_history_grid_filters_and_actions() {
    let t = start("history", "after_capture = [\"copy\"]\n[area]\nmagnifier = false\n").await;
    t.cmd("capture.screenshot.screen").await.unwrap();
    t.cmd("capture.screenshot.window").await.unwrap();
    t.select(json!({"outcome":"window","id":11,"action":null})).await;
    for _ in 0..500 {
        if t.blobs() == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    t.cmd("capture.history.show").await.unwrap();
    let v = t.view("capture.history", |v| v["items"].as_array().unwrap().len() == 2).await;
    assert_eq!(v["items"][0]["title"], json!("Editor"));
    assert!(v["items"][0]["image"].is_object());
    assert_eq!(v["apps"][1], json!(["com.example.editor", "Editor"]));
    let set = |a: &'static str, x: &'static str| json!({"action": a, "value": x});
    t.intent("history", set("mode", "screen")).await;
    assert_eq!(t.last("capture.history").unwrap()["items"].as_array().unwrap().len(), 1);
    t.intent("history", set("mode", "")).await;
    t.intent("history", set("app", "com.example.editor")).await;
    let v = t.last("capture.history").unwrap();
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    let id = v["items"][0]["id"].clone();
    t.intent("history", set("app", "")).await;
    t.intent("history", set("date", "today")).await;
    assert_eq!(t.last("capture.history").unwrap()["items"].as_array().unwrap().len(), 2);
    t.intent("history", set("query", "SECRET")).await;
    assert_eq!(t.last("capture.history").unwrap()["items"].as_array().unwrap().len(), 1, "창 제목으로 찾는다");
    t.intent("history", json!({"id": id, "action": "delete"})).await;
    t.view("capture.history", |v| v["items"] == json!([])).await;
    assert_eq!(t.blobs(), 2, "FR-CAP-079: 파일도 바로 지운다");
    let r = t.cmd("capture.history.clear").await.unwrap();
    assert_eq!((r.result, t.blobs()), (Some(json!({"deleted": 1})), 0));
}

#[tokio::test(start_paused = true)]
async fn fr_cap_077_text_is_indexed_later() {
    let t = start("index", "after_capture = [\"copy\"]").await;
    t.fake.with(|w| w.capture.ocr = vec![OcrLine { text: "찾을 낱말".into(), ..Default::default() }]);
    t.cmd("capture.screenshot.screen").await.unwrap();
    t.cmd("capture.screenshot.screen").await.unwrap();
    let find = || t.run(arg("capture.history.show", "query", "낱말"));
    find().await.unwrap();
    assert_eq!(t.last("capture.history").unwrap()["items"], json!([]));
    tokio::time::sleep(Duration::from_secs(20)).await;
    find().await.unwrap();
    assert_eq!(t.last("capture.history").unwrap()["items"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn fr_cap_078_history_off_writes_nothing() {
    let t = start("nohist", "[history]\nenabled = false").await;
    let r = t.cmd("capture.screenshot.screen").await.unwrap().result.unwrap();
    assert!(r["id"].as_i64().unwrap() < 0);
    assert_eq!(t.blobs(), 0);
    // 썸네일에서 이어지는 일은 그대로 된다.
    t.cmd("capture.last.annotate").await.unwrap();
    assert_eq!(t.last("capture.editor").unwrap()["visible"], json!(true));
}

#[tokio::test(start_paused = true)]
async fn fr_cap_078_retention_runs_every_day() {
    let t = start("daily", "[history]\nretention_days = 1\n").await;
    t.cmd("capture.screenshot.screen").await.unwrap();
    let db = x_store::captures::CaptureStore::open(&t.dir.join("data/state.db")).unwrap();
    let row = x_store::captures::CaptureRow {
        created_at: x_core::unix_now() - 3 * 86_400,
        kind: "image".into(),
        mode: "area".into(),
        ..Default::default()
    };
    let old = db.insert(&row).unwrap();
    tokio::time::sleep(Duration::from_secs(23 * 3600)).await;
    assert!(db.get(old).unwrap().is_some());
    tokio::time::sleep(Duration::from_secs(2 * 3600)).await;
    for _ in 0..500 {
        if db.get(old).unwrap().is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(db.get(old).unwrap().is_none(), "켜 둔 동안에도 기간이 지난 기록을 지운다");
    assert_eq!(t.blobs(), 2, "새 기록은 남는다");
}

// ───────────────────────────── 녹화 ─────────────────────────────

async fn record(t: &T) {
    t.cmd("capture.record.toggle").await.unwrap();
    t.area(10.0, 10.0, 100.0, 80.0).await;
    t.view("capture.record", |v| v["phase"] == json!("setup")).await;
    t.intent("record", json!({"id":"start"})).await;
    t.view("capture.record", |v| v["phase"] == json!("recording")).await;
}

fn log(t: &T) -> Vec<String> {
    t.fake.with(|w| w.capture.record_log.lock().clone())
}

#[tokio::test]
async fn fr_cap_050_053_054_record_with_options() {
    let t = start(
        "record",
        "[area]\nmagnifier = false\n[record]\ncountdown = \"0s\"\nfps = 30\ncodec = \"hevc\"\nscale = \"1x\"\n",
    )
    .await;
    t.cmd("capture.record.toggle").await.unwrap();
    t.area(10.0, 10.0, 100.0, 80.0).await;
    let v = t.view("capture.record", |v| v["phase"] == json!("setup")).await;
    let off: Vec<&str> = v["toggles"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["disabled"].is_string())
        .map(|b| b["id"].as_str().unwrap())
        .collect();
    assert_eq!(off, ["webcam", "clicks", "keys"], "Pro 옵션은 이유와 함께 꺼져 있다");
    for id in ["system-audio", "microphone", "webcam"] {
        t.intent("record", json!({ "id": id })).await;
    }
    t.intent("record", json!({"id":"start"})).await;
    t.view("capture.record", |v| v["phase"] == json!("recording")).await;
    assert_eq!(t.signal("capture.record.active"), json!(true));
    let s = t.fake.with(|w| w.capture.recordings[0].clone());
    assert_eq!(
        (s.system_audio, s.microphone, s.webcam, s.fps, s.codec, s.native_scale),
        (true, true, None, 30, VideoCodec::Hevc, false)
    );
    assert!(s.options.cursor, "FR-CAP-092: 녹화에는 포인터가 들어간다");
    assert!(
        matches!(s.target, CaptureTarget::Display { rect: Some(r), .. } if r == RectF::new(10.0, 10.0, 100.0, 80.0))
    );

    // 같은 단축키가 정지다.
    t.cmd("capture.record.toggle").await.unwrap();
    let v = t.view("capture.record", |v| v["phase"] == json!("trim")).await;
    assert_eq!((v["duration_ms"].clone(), t.signal("capture.record.active")), (json!(4000), json!(false)));
    t.intent("record", json!({"id":"save","start_ms":1000,"end_ms":3000})).await;
    let th = t.thumb().await;
    assert_eq!(t.fake.with(|w| w.capture.trims.clone()), [(1000, 3000)], "FR-CAP-057");
    assert!(th["file"].as_str().unwrap().ends_with(".mp4"), "FR-CAP-051");
    assert_eq!(t.saved().len(), 1);
    assert!(t.te.store.get("capture", RECORDING_KEY).is_none());
    assert_eq!(std::fs::read_dir(t.dir.join("cache/capture")).unwrap().count(), 0, "중간 파일이 남지 않는다");
    t.cmd("capture.history.show").await.unwrap();
    assert_eq!(t.last("capture.history").unwrap()["items"][0]["title"], json!("녹화"));
}

#[tokio::test]
async fn fr_cap_052_record_to_gif() {
    let t = start("gif", FAST).await;
    t.fake.with(|w| {
        w.capture.video_frames = (0..4).map(|i| PixelImage::filled(64, 48, 1.0, [i * 50, 0, 0, 255])).collect();
    });
    t.run(arg("capture.record.toggle", "format", "gif")).await.unwrap();
    t.area(0.0, 0.0, 50.0, 50.0).await;
    t.view("capture.record", |v| v["phase"] == json!("setup") && v["toggles"][2]["on"] == json!(true)).await;
    t.intent("record", json!({"id":"start"})).await;
    t.view("capture.record", |v| v["phase"] == json!("recording")).await;
    t.cmd("capture.record.toggle").await.unwrap();
    t.intent("record", json!({"id":"save"})).await;
    let f = t.thumb().await["file"].as_str().unwrap().to_string();
    assert!(f.ends_with(".gif"));
    assert_eq!(&std::fs::read(f).unwrap()[..6], b"GIF89a");
    assert_eq!(t.saved().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn fr_cap_055_stops_when_disk_is_low() {
    let t = start("space", FAST).await;
    t.fake.with(|w| w.capture.free_bytes = 100 << 20);
    t.cmd("capture.record.toggle").await.unwrap();
    t.area(0.0, 0.0, 50.0, 50.0).await;
    t.view("capture.record", |v| v["phase"] == json!("setup")).await;
    t.intent("record", json!({"id":"start"})).await;
    t.hud("500 MB보다 적어").await;
    t.fake.with(|w| w.capture.free_bytes = 10 << 30);
    record(&t).await;
    tokio::time::sleep(Duration::from_secs(3 * 3600)).await;
    assert_eq!(t.signal("capture.record.active"), json!(true), "길이 제한이 없다");
    t.fake.with(|w| w.capture.free_bytes = 100 << 20);
    tokio::time::sleep(Duration::from_secs(6)).await;
    t.view("capture.record", |v| v["phase"] == json!("trim")).await;
    t.hud("500 MB 아래로").await;
}

#[tokio::test(start_paused = true)]
async fn fr_cap_055_watches_the_save_volume_too() {
    let t = start("space-save", FAST).await;
    // 저장 폴더는 아직 없다. 가장 가까운 상위 폴더가 있는 볼륨을 본다.
    t.fake.with(|w| w.capture.free_in = vec![(t.dir.join("cache"), 100 << 30), (t.dir.clone(), 100 << 20)]);
    t.cmd("capture.record.toggle").await.unwrap();
    t.area(0.0, 0.0, 50.0, 50.0).await;
    t.view("capture.record", |v| v["phase"] == json!("setup")).await;
    t.intent("record", json!({"id":"start"})).await;
    t.hud("500 MB보다 적어").await;
    t.fake.with(|w| w.capture.free_in.clear());
    record(&t).await;
    t.fake.with(|w| w.capture.free_in = vec![(t.dir.join("cache"), 100 << 30), (t.dir.clone(), 100 << 20)]);
    tokio::time::sleep(Duration::from_secs(6)).await;
    t.view("capture.record", |v| v["phase"] == json!("trim")).await;
}

/// 스트림을 여는 동안 끊으면 녹화가 시작되지 않는다.
#[tokio::test]
async fn fr_cap_056_stop_and_discard_while_starting() {
    for way in ["toggle", "discard", "module-stop"] {
        let t = start(&format!("starting-{way}"), FAST).await;
        t.fake.with(|w| w.capture.record_delay = Duration::from_millis(300));
        t.cmd("capture.record.toggle").await.unwrap();
        t.area(10.0, 10.0, 100.0, 80.0).await;
        t.view("capture.record", |v| v["phase"] == json!("setup")).await;
        t.intent("record", json!({"id":"start"})).await;
        for _ in 0..500 {
            if t.te.store.get("capture", RECORDING_KEY).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(log(&t).is_empty(), "아직 여는 중이다");
        match way {
            "toggle" => drop(t.cmd("capture.record.toggle").await.unwrap()),
            "discard" => drop(t.cmd("capture.record.discard").await.unwrap()),
            _ => t.m.stop().await,
        }
        for _ in 0..1000 {
            if t.te.store.get("capture", RECORDING_KEY).is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert_eq!(log(&t), ["stop"], "{way}");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(t.signal("capture.record.active"), json!(false), "{way}");
        assert_eq!(std::fs::read_dir(t.dir.join("cache/capture")).unwrap().count(), 0, "{way}: 파일이 남지 않는다");
        assert_eq!(t.m.status()["recording"], json!(false));
        assert!(t.huds().is_empty(), "스스로 멈춘 것은 오류가 아니다: {:?}", t.huds());
    }
}

#[tokio::test(start_paused = true)]
async fn fr_cap_056_asks_to_resume_after_unlock_not_while_locked() {
    let t = start("locked", FAST).await;
    record(&t).await;
    let asked = |t: &T| t.huds().iter().filter(|h| h.contains("잠자기나 화면 잠금")).count();
    t.fake.emit_system(SystemEvent::ScreenLocked(true));
    t.fake.emit_system(SystemEvent::WillSleep);
    t.view("capture.record", |v| v["paused"] == json!(true)).await;
    t.fake.emit_system(SystemEvent::DidWake);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(asked(&t), 0, "잠금 화면 뒤에서 물으면 아무도 보지 못한다");
    t.fake.emit_system(SystemEvent::ScreenLocked(false));
    t.hud("잠자기나 화면 잠금").await;
    assert_eq!(asked(&t), 1);
    t.cmd("capture.record.pause").await.unwrap();
    t.fake.emit_system(SystemEvent::DidWake);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(asked(&t), 1, "이어 간 뒤에는 다시 묻지 않는다");
}

#[tokio::test(start_paused = true)]
async fn recording_target_is_checked_without_new_frames() {
    let t = start("target-check", FAST).await;
    record(&t).await;
    tokio::time::sleep(Duration::from_millis(5500)).await;
    let n = t.fake.with(|w| w.capture.record_checks.load(std::sync::atomic::Ordering::Relaxed));
    assert!((4..=6).contains(&n), "{n}");
}

#[tokio::test]
async fn fr_cap_060_keys_are_not_drawn_under_secure_input() {
    let cfg = "[area]\nmagnifier = false\n[record]\ncountdown = \"0s\"\nshow_clicks = true\n";
    let t = start_pro("secure", cfg, true).await;
    t.cmd("capture.record.toggle").await.unwrap();
    t.area(10.0, 10.0, 100.0, 80.0).await;
    let v = t.view("capture.record", |v| v["phase"] == json!("setup")).await;
    assert_eq!(v["toggles"][5]["on"], json!(false), "기본은 꺼짐이다");
    t.intent("record", json!({"id":"keys"})).await;
    t.hud("비밀번호를 입력하지").await;
    t.intent("record", json!({"id":"start"})).await;
    t.view("capture.record", |v| v["phase"] == json!("recording")).await;
    let key = |key, at| {
        t.fake.inject(RawEvent::KeyDown { key, mods: Mods::NONE, repeat: false }, at);
    };
    t.fake.with(|w| w.host.secure_input = true);
    key(Key::C, 1);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(log(&t), Vec::<String>::new());
    t.fake.with(|w| w.host.secure_input = false);
    key(Key::V, 2);
    for _ in 0..500 {
        if !log(&t).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(log(&t), ["Key(\"V\")"]);
}

#[tokio::test(start_paused = true)]
async fn fr_cap_056_countdown_pause_and_elapsed_time() {
    let t = start("pause", "[area]\nmagnifier = false\n").await;
    t.cmd("capture.record.toggle").await.unwrap();
    t.area(0.0, 0.0, 50.0, 50.0).await;
    t.view("capture.record", |v| v["phase"] == json!("setup")).await;
    t.intent("record", json!({"id":"start"})).await;
    t.view("capture.countdown", |v| v["seconds"] == json!(3)).await;
    t.view("capture.record", |v| v["phase"] == json!("recording")).await;
    let time = |t: &T| t.signal("ui.status.capture")[0]["text"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(5500)).await;
    assert_eq!(time(&t), "00:05");
    t.cmd("capture.record.pause").await.unwrap();
    tokio::time::sleep(Duration::from_secs(100)).await;
    assert_eq!(time(&t), "00:05", "멈춘 시간은 세지 않는다");
    assert_eq!(t.signal("ui.tiles.capture").as_array().unwrap().len(), 2, "패널에서 정지할 수 있다");
    t.cmd("capture.record.pause").await.unwrap();
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(time(&t).starts_with("01:0"), "{}", time(&t));
    t.cmd("capture.record.discard").await.unwrap();
    assert_eq!(log(&t), ["pause", "resume", "stop"]);
    assert_eq!(t.signal("ui.status.capture"), json!([]));
    assert_eq!(t.saved().len(), 0);
    assert_eq!(failure(t.cmd("capture.record.pause").await), "capture.error.not_recording");
}

#[tokio::test]
async fn fr_cap_058_interrupted_recording_is_rescued() {
    let t = start("rescue", FAST).await;
    record(&t).await;
    // 프로세스가 죽은 것처럼 멈추지 않고 새로 시작한다.
    let te = env(t.fake.platform(), Some(t.te.store.clone()), &t.dir);
    let cfg = format!("save_dir = {:?}", t.dir.join("saved"));
    let _m = common::module(&t.fake).start(ctx("capture", &te.env, toml::from_str(&cfg).unwrap())).await.unwrap();
    assert_eq!(t.saved().len(), 1);
    assert!(te.sink.huds.lock().iter().any(|h| h.text.contains("살려 저장")));
    assert!(t.te.store.get("capture", RECORDING_KEY).is_none());
    // 장부가 가리키는 다른 폴더의 파일은 건드리지 않는다.
    let other = t.dir.join("other.mp4");
    std::fs::write(&other, b"x").unwrap();
    t.te.store.set("capture", RECORDING_KEY, json!({ "path": other }));
    let te = env(t.fake.platform(), Some(t.te.store.clone()), &t.dir);
    let _m = common::module(&t.fake).start(ctx("capture", &te.env, toml::from_str(&cfg).unwrap())).await.unwrap();
    assert!(other.exists() && t.saved().len() == 1);
}

#[tokio::test]
async fn recording_ends_when_target_goes_and_pauses_on_sleep() {
    let t = start("gone", FAST).await;
    record(&t).await;
    t.fake.emit_system(SystemEvent::WillSleep);
    t.view("capture.record", |v| v["paused"] == json!(true)).await;
    t.fake.emit_system(SystemEvent::DidWake);
    t.hud("잠자기나 화면 잠금").await;
    assert_eq!(t.last("capture.record").unwrap()["paused"], json!(true), "스스로 이어 가지 않고 묻는다");
    t.fake.emit_record(RecordEvent::TargetGone);
    t.view("capture.record", |v| v["phase"] == json!("trim")).await;
    t.hud("녹화하던 창이나 디스플레이").await;
}

#[tokio::test]
async fn fr_cap_059_webcam_position_from_config() {
    let cfg = "[area]\nmagnifier = false\n[record]\ncountdown = \"0s\"\nwebcam = true\nwebcam_shape = \"rounded\"\nwebcam_corner = \"top-left\"\nwebcam_size = 20\n";
    let t = start_pro("webcam", cfg, true).await;
    record(&t).await;
    let w = t.fake.with(|w| w.capture.recordings[0].webcam).unwrap();
    assert_eq!((w.shape, w.size, w.mirror), (WebcamShape::Rounded, 0.2, true));
    assert!(w.cx < 0.2 && w.cy < 0.2);
}

#[tokio::test]
async fn fr_cap_060_clicks_and_keys_only_while_recording() {
    let cfg = "[area]\nmagnifier = false\n[record]\ncountdown = \"0s\"\nshow_clicks = true\nshow_keys = true\n";
    let t = start_pro("effects", cfg, true).await;
    assert!(!t.te.env.input.installed(), "녹화 전에는 훅이 없다");
    record(&t).await;
    t.fake.inject(RawEvent::KeyDown { key: Key::C, mods: Mods::CMD, repeat: false }, 1);
    t.fake.inject(RawEvent::MouseButton { button: 0, down: true }, 2);
    for _ in 0..500 {
        if log(&t).len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(log(&t), ["Key(\"⌘C\")", "Click(Point { x: 300, y: 300 })"]);
    t.cmd("capture.record.toggle").await.unwrap();
    assert!(!t.te.env.input.installed(), "끝나면 관찰도 끝난다");
    t.intent("record", json!({"id":"discard"})).await;
    // 창 드래그가 이미 훅을 쓰고 있어도 관찰하고, 끝난 뒤 드래그용 훅은 남는다.
    // 두 번째 녹화에서 같은 입력이 두 번 그려지지 않는다.
    let drag = x_core::manager::DragSpec { candidate: true, ..Default::default() };
    t.te.env.input.set_drag(drag).unwrap();
    record(&t).await;
    let before = log(&t).len();
    t.fake.inject(RawEvent::KeyDown { key: Key::V, mods: Mods::CMD, repeat: false }, 3);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let seen = log(&t);
    assert_eq!(seen.iter().filter(|e| e.contains("⌘V")).count(), 1, "{before} {seen:?}");
    t.cmd("capture.record.toggle").await.unwrap();
    assert!(t.te.env.input.installed(), "창 드래그는 계속 훅을 쓴다");
}

// ───────────────────────────── 권한과 외부 호출 ─────────────────────────────

fn deny(t: &T) {
    t.fake.set_capability(
        "capture",
        Capability::blocked("pal.capture.unsupported", Remedy::GrantPermission(Permission::ScreenRecording)),
    );
}

#[tokio::test]
async fn fr_cap_094_no_permission_explains_then_uses_picker() {
    let t = Arc::new(start("denied", FAST).await);
    deny(&t);
    t.fake.with(|w| w.capture.picked = Some(CaptureTarget::Picked(5)));
    let t2 = t.clone();
    let h = tokio::spawn(async move { t2.cmd("capture.screenshot.area").await });
    let v = t.view("capture.permission", |v| v["visible"] == json!(true)).await;
    assert!(v["body"].as_str().unwrap().contains("화면 기록"));
    t.intent("permission", json!({"id":"use-picker"})).await;
    h.await.unwrap().unwrap();
    assert_eq!(t.clip().w, 200);
    let e = t.last("capture.editor").unwrap();
    assert_eq!(e["visible"], json!(true), "고른 것 안에서 영역을 자르게 한다");
    assert!(e["tools"].as_array().unwrap().iter().any(|x| x["id"] == json!("crop") && x["on"] == json!(true)));
    // 다음부터는 설명 없이 바로 선택기로 간다.
    t.cmd("capture.screenshot.screen").await.unwrap();
    assert_eq!(t.fake.with(|w| w.capture.picks), 2);
    t.fake.with(|w| w.capture.picked = None);
    assert!(matches!(t.cmd("capture.screenshot.screen").await, Err(CommandError::Cancelled)));
}

#[tokio::test]
async fn fr_cap_094_open_settings_path() {
    let t = Arc::new(start("settings", FAST).await);
    deny(&t);
    let t2 = t.clone();
    let h = tokio::spawn(async move { t2.cmd("capture.screenshot.screen").await });
    t.view("capture.permission", |v| v["visible"] == json!(true)).await;
    t.intent("permission", json!({"id":"open-settings"})).await;
    assert!(matches!(h.await.unwrap(), Err(CommandError::Unavailable { .. })));
    assert_eq!(t.te.sink.requests.lock().len(), 2);
}

#[tokio::test]
async fn fr_cap_095_external_calls_ask_once_and_always_show() {
    let t = Arc::new(start("cli", FAST).await);
    let call = |t: &Arc<T>| {
        let t = t.clone();
        tokio::spawn(async move { t.run(Invocation::new("capture.screenshot.screen", Origin::Cli)).await })
    };
    let h = call(&t);
    t.view("capture.permission", |v| v["visible"] == json!(true)).await;
    assert_eq!(t.fake.with(|w| w.capture.stills.len()), 0, "허용 전에는 찍지 않는다");
    t.intent("permission", json!({"id":"cancel"})).await;
    assert!(matches!(h.await.unwrap(), Err(CommandError::Denied { .. })));
    let h = call(&t);
    t.view("capture.permission", |v| v["visible"] == json!(true)).await;
    t.intent("permission", json!({"id":"allow"})).await;
    let r = h.await.unwrap().unwrap().result.unwrap();
    assert_eq!(
        r.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["height", "id", "width"],
        "이미지는 돌려주지 않는다"
    );
    t.hud("복사").await;
    t.te.sink.huds.lock().clear();
    call(&t).await.unwrap().unwrap();
    t.hud("복사").await;
}

#[tokio::test]
async fn fr_cap_095_cli_area_waits_for_the_result() {
    let t = Arc::new(start("cli-area", FAST).await);
    t.te.store.set("capture", "external_allowed", json!(["cli"]));
    let t2 = t.clone();
    let h = tokio::spawn(async move { t2.run(Invocation::new("capture.screenshot.area", Origin::Cli)).await });
    t.area(0.0, 0.0, 10.0, 10.0).await;
    assert_eq!(h.await.unwrap().unwrap().result.unwrap()["width"], json!(20));
}

// ───────────────────────────── 업로드 ─────────────────────────────

#[tokio::test(start_paused = true)]
async fn fr_cap_095_external_scroll_capture_is_always_shown() {
    let t = start("scroll-ext", "after_capture = [\"thumbnail\"]\n[area]\nmagnifier = false\n").await;
    let page = long_page();
    let at = |y: i64| image::crop(&page, 0, y, 200, 300);
    t.fake.with(|w| w.capture.sequence = [0, 150, 300, 450].map(at).into());
    t.te.store.set("capture", "external_allowed", json!(["url:web"]));
    t.run(Invocation::new("capture.screenshot.scroll", Origin::Url("web".into()))).await.unwrap();
    t.area(0.0, 0.0, 100.0, 150.0).await;
    t.thumb().await;
    t.hud("기록").await;
}

fn server(response: &'static str) -> (u16, std::thread::JoinHandle<String>) {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut buf = Vec::new();
        let mut b = [0; 65536];
        loop {
            let n = s.read(&mut b).unwrap();
            buf.extend_from_slice(&b[..n]);
            let text = String::from_utf8_lossy(&buf).to_ascii_lowercase();
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let len: usize =
                    text.split("content-length: ").nth(1).unwrap().split("\r\n").next().unwrap().parse().unwrap();
                if buf.len() >= i + 4 + len {
                    break;
                }
            }
        }
        s.write_all(response.as_bytes()).unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    });
    (port, h)
}

fn upload_cfg(port: u16) -> String {
    format!(
        "after_capture = [\"copy\"]\n[[upload.targets]]\nid = \"mine\"\nkind = \"http\"\nurl = \"http://127.0.0.1:{port}/u\"\n\
         headers = {{ Authorization = \"Bearer {{secret}}\" }}\nresponse_url = \"body\"\nsecret = \"cap-token\"\n"
    )
}

#[tokio::test]
async fn fr_cap_082_083_upload_approves_then_copies_link() {
    let (port, h) = server("HTTP/1.1 200 OK\r\nContent-Length: 21\r\n\r\nhttps://img.example/1");
    let t = Arc::new(start_pro("upload", &upload_cfg(port), true).await);
    t.fake.with(|w| w.secrets.insert("cap-token".into(), b"s3cret".to_vec()));
    t.cmd("capture.screenshot.screen").await.unwrap();
    let t2 = t.clone();
    let j = tokio::spawn(async move { t2.cmd("capture.last.upload").await });
    let v = t.view("capture.permission", |v| v["visible"] == json!(true)).await;
    assert!(v["body"].as_str().unwrap().contains(&format!("127.0.0.1:{port}")), "어디로 가는지 보인다");
    t.intent("permission", json!({"id":"approve"})).await;
    assert_eq!(j.await.unwrap().unwrap().result, Some(json!({"link":"https://img.example/1"})));
    assert!(h.join().unwrap().contains("Bearer s3cret"));
    assert_eq!(t.fake.with(|w| w.clipboard.text.clone()).as_deref(), Some("https://img.example/1"));
    t.hud("링크를 복사").await;
    assert!(t.te.sink.huds.lock().iter().any(|h| h.progress.is_some() && h.action.is_some()), "진행률과 취소");
}

#[tokio::test]
async fn fr_cap_082_failure_offers_retry() {
    let (port, h) = server("HTTP/1.1 500 Oops\r\nContent-Length: 4\r\n\r\nbusy");
    let t = start_pro("retry", &upload_cfg(port), true).await;
    let c = x_mod_capture::config::CaptureConfig::from_toml(&toml::from_str(&upload_cfg(port)).unwrap());
    t.te.store.set("capture", "upload_approved", json!([x_mod_capture::upload::fingerprint(&c.targets[0])]));
    t.fake.with(|w| w.secrets.insert("cap-token".into(), b"x".to_vec()));
    t.cmd("capture.screenshot.screen").await.unwrap();
    assert_eq!(failure(t.cmd("capture.last.upload").await), "capture.error.upload");
    h.join().unwrap();
    {
        let huds = t.te.sink.huds.lock();
        let last = huds.last().unwrap();
        assert!(last.text.contains("busy"));
        assert_eq!(last.action.as_ref().unwrap().command, "capture.upload.retry");
    }
    let (port, h) = server("HTTP/1.1 200 OK\r\nContent-Length: 21\r\n\r\nhttps://img.example/2");
    t.m.on_config_changed(&toml::from_str(&upload_cfg(port)).unwrap()).await.unwrap();
    let c = x_mod_capture::config::CaptureConfig::from_toml(&toml::from_str(&upload_cfg(port)).unwrap());
    t.te.store.set("capture", "upload_approved", json!([x_mod_capture::upload::fingerprint(&c.targets[0])]));
    assert!(t.cmd("capture.upload.retry").await.is_ok());
    h.join().unwrap();
}

#[tokio::test]
async fn upload_needs_pro_and_a_target() {
    let t = start("noupload", "").await;
    t.cmd("capture.screenshot.screen").await.unwrap();
    assert!(matches!(t.cmd("capture.last.upload").await, Err(CommandError::ProRequired)));
    let t = start_pro("notarget", "", true).await;
    t.cmd("capture.screenshot.screen").await.unwrap();
    assert_eq!(failure(t.cmd("capture.last.upload").await), "capture.error.no_target");
}
