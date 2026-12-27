//! 볼륨에서 파일 찾기와 골라 지우기 (specs/05 §4.10). 임시 폴더에 진짜 파일을 만들고 휴지통만 가짜다.
mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::{Harness, advance_ms, settle};
use serde_json::{Value, json};
use x_core::{ArgValue, CmdResult, CommandError, Invocation, ModuleFactory, ModuleInstance, Origin, Risk};
use x_mod_monitor::MonitorModule;

const QUIET: &str =
    "[widgets.cpu]\nenabled = false\n[widgets.memory]\nenabled = false\n[widgets.network]\nenabled = false\n";

struct Disk {
    h: Harness,
    m: Arc<dyn ModuleInstance>,
    dir: PathBuf,
}

impl Drop for Disk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn put(dir: &Path, name: &str, len: usize) {
    let p = dir.join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, vec![7u8; len]).unwrap();
}

fn text(p: &Path) -> String {
    let s = p.to_str().unwrap();
    s.strip_prefix(r"\\?\").unwrap_or(s).to_string()
}

/// 볼륨 둘. 첫째가 시험용 폴더다.
async fn disk(name: &str) -> Disk {
    let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("x-files-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let dir = {
        std::fs::create_dir_all(&dir).unwrap();
        PathBuf::from(text(&dir))
    };
    put(&dir, "movies/trip.mp4", 3_000_000);
    put(&dir, "movies/old trip.mov", 2_000_000);
    put(&dir, "docs/report.pdf", 40_000);
    put(&dir, "docs/보고서.pdf", 90_000);
    put(&dir, "keep/secret.db", 500_000);
    put(&dir, ".hidden/cache.bin", 1_500_000);
    put(&dir, "Tool.app/Contents/big", 700_000);
    let mut h = Harness::new();
    h.env.data_dir = dir.join("x-data");
    let rules = x_pal::DiskRules { locked: vec![text(&dir.join("keep"))], ..Default::default() };
    h.fake.with(|w| {
        let v = |id: &str, removable| x_pal::VolumeSample {
            id: id.into(),
            name: id.into(),
            mount: text(&dir),
            total_bytes: 1 << 30,
            free_bytes: 1 << 29,
            removable,
        };
        w.volumes = vec![v("main", false), v("usb", true)];
        w.file_ops.rules = rules;
    });
    let m = MonitorModule.start(h.ctx("monitor", &common::with_widgets(QUIET))).await.expect("start");
    Disk { h, m, dir }
}

impl Disk {
    async fn act(&self, id: &str, value: &str) -> CmdResult {
        let inv = Invocation::new("monitor.files.intent", Origin::Panel)
            .with_arg("id", ArgValue::Str(id.into()))
            .with_arg("value", ArgValue::Str(value.into()));
        let r = self.m.handle(inv).await;
        settle().await;
        r
    }

    async fn open(&self) {
        // 디스크 상세 화면의 볼륨 줄에 있는 단추가 여는 길.
        let inv =
            Invocation::new("monitor.view.intent", Origin::Panel).with_arg("id", ArgValue::Str("volume:main".into()));
        self.m.handle(inv).await.unwrap();
        for _ in 0..50 {
            advance_ms(100).await;
            if self.buttons().iter().any(|b| b == "rescan") {
                return;
            }
        }
        panic!("훑기가 끝나지 않는다");
    }

    fn vm(&self) -> Value {
        self.h.view("sheet").unwrap()
    }

    fn rows(&self) -> Vec<Value> {
        self.vm()["sections"][0]["rows"].as_array().cloned().unwrap_or_default()
    }

    fn titles(&self) -> Vec<String> {
        self.rows().iter().map(|r| r["title"].as_str().unwrap().to_string()).collect()
    }

    fn buttons(&self) -> Vec<String> {
        self.vm()["buttons"].as_array().unwrap().iter().map(|b| b["id"].as_str().unwrap().to_string()).collect()
    }

    fn row(&self, title: &str) -> Value {
        self.rows().into_iter().find(|r| r["title"] == title).unwrap_or_else(|| panic!("{title}"))
    }

    async fn pick(&self, title: &str) {
        self.act(self.row(title)["id"].as_str().unwrap(), "true").await.unwrap();
    }

    fn trashed(&self) -> Vec<String> {
        self.h.fake.with(|w| w.file_ops.trashed.clone())
    }
}

/// FR-MON-100, 101, 102: 볼륨 줄에서 열고, 이름과 조건으로 거르고, 크기순으로 본다.
#[tokio::test(start_paused = true)]
async fn fr_mon_100_finds_files_by_name_and_condition_sorted_by_size() {
    let d = disk("find").await;
    d.open().await;
    let vm = d.vm();
    assert_eq!((&vm["id"], &vm["anchor"], &vm["wide"]), (&json!("monitor.files"), &json!(""), &json!(true)));
    // 앱은 한 덩어리로 나오고 숨긴 것은 빠진다.
    assert_eq!(d.titles(), ["trip.mp4", "old trip.mov", "Tool.app", "secret.db", "보고서.pdf", "report.pdf"]);

    d.act("search", "trip").await.unwrap();
    assert_eq!(d.titles(), ["trip.mp4", "old trip.mov"]);
    d.act("sort:smallest", "").await.unwrap();
    assert_eq!(d.titles(), ["old trip.mov", "trip.mp4"]);
    d.act("search", "").await.unwrap();
    d.act("sort:size", "").await.unwrap();
    d.act("kind:document", "").await.unwrap();
    assert_eq!(d.titles(), ["보고서.pdf", "report.pdf"]);
    d.act("kind:folder", "").await.unwrap();
    assert_eq!(d.titles()[0], "movies");
    d.act("kind:files", "").await.unwrap();
    d.act("min:1", "").await.unwrap();
    assert_eq!(d.titles(), ["trip.mp4", "old trip.mov"]);
    d.act("hidden", "").await.unwrap();
    assert_eq!(d.titles(), ["trip.mp4", "old trip.mov", "cache.bin"]);
    d.act("age:over-365", "").await.unwrap();
    assert!(d.titles().is_empty() && !d.vm()["note"].as_str().unwrap().is_empty());
    assert!(d.act("min:7", "").await.is_err() && d.act("sort:x", "").await.is_err());

    // 다른 볼륨으로 바꿔도 조건은 남는다.
    d.act("volume:usb", "").await.unwrap();
    advance_ms(1_000).await;
    let tabs = d.vm()["tabs"].as_array().unwrap().clone();
    let on: Vec<_> = tabs.iter().filter(|t| t["selected"] == json!(true)).map(|t| t["id"].clone()).collect();
    assert_eq!(on, ["volume:usb", "kind:files", "min:1", "age:over-365", "sort:size"]);

    d.act("close", "").await.unwrap();
    assert_eq!(d.vm()["visible"], json!(false));
    assert!(matches!(d.act("search", "x").await, Err(CommandError::Ignored)));
}

/// FR-MON-103: 고른 것만, 확인한 뒤에, 휴지통으로 옮긴다.
#[tokio::test(start_paused = true)]
async fn fr_mon_103_moves_only_picked_items_after_confirmation() {
    let d = disk("trash").await;
    d.open().await;
    assert!(!d.buttons().contains(&"trash".to_string()));
    d.pick("trip.mp4").await;
    d.pick("보고서.pdf").await;
    assert_eq!(d.row("trip.mp4")["check"], json!(true));
    // 조건을 바꿔 보이지 않게 돼도 고른 것은 남고, 확인 화면이 모두 보여 준다.
    d.act("search", "report").await.unwrap();
    d.act("trash", "").await.unwrap();
    assert_eq!(d.titles(), ["trip.mp4", "보고서.pdf"]);
    assert!(d.trashed().is_empty(), "확인 전에는 지우지 않는다");
    d.act("confirm.cancel", "").await.unwrap();
    assert!(d.act("confirm.ok", "").await.is_err());
    assert!(d.trashed().is_empty());
    // 명령줄이 화면의 확인을 대신 누를 수 없다.
    d.act("trash", "").await.unwrap();
    for origin in [Origin::Cli, Origin::Internal] {
        let inv = Invocation::new("monitor.files.intent", origin).with_arg("id", ArgValue::Str("confirm.ok".into()));
        assert!(matches!(d.m.handle(inv).await, Err(CommandError::NeedsConfirmation)));
    }
    assert!(d.trashed().is_empty());
    d.act("confirm.cancel", "").await.unwrap();

    d.act("search", "").await.unwrap();
    d.act("trash", "").await.unwrap();
    let r = d.act("confirm.ok", "").await.unwrap();
    assert_eq!(
        d.trashed(),
        [text(&d.dir.join("movies").join("trip.mp4")), text(&d.dir.join("docs").join("보고서.pdf"))]
    );
    assert_eq!(r.result.unwrap()["moved"], json!(2));
    assert_eq!(d.titles(), ["old trip.mov", "Tool.app", "secret.db", "report.pdf"]);
    assert!(d.dir.join("movies/old trip.mov").exists());

    // 폴더와 그 안의 파일을 함께 골라도 한 번만 옮긴다.
    d.pick("old trip.mov").await;
    d.act("kind:folder", "").await.unwrap();
    d.pick("movies").await;
    d.act("trash", "").await.unwrap();
    assert_eq!(d.titles(), ["movies"]);
    d.act("confirm.ok", "").await.unwrap();
    assert!(!d.dir.join("movies").exists());
}

/// FR-MON-104: 지킬 것은 고를 수 없고, 훑은 뒤 달라진 것은 옮기지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_mon_104_protected_and_changed_items_stay() {
    let d = disk("guard").await;
    d.open().await;
    let secret = d.row("secret.db");
    assert_eq!(secret["check"], Value::Null);
    assert!(d.act(secret["id"].as_str().unwrap(), "true").await.is_err());
    d.act("all", "").await.unwrap();
    d.act("trash", "").await.unwrap();
    assert!(!d.titles().contains(&"secret.db".to_string()));
    d.act("confirm.cancel", "").await.unwrap();
    d.act("none", "").await.unwrap();

    d.pick("trip.mp4").await;
    d.pick("report.pdf").await;
    d.act("trash", "").await.unwrap();
    put(&d.dir, "movies/trip.mp4", 10);
    let r = d.act("confirm.ok", "").await.unwrap().result.unwrap();
    assert_eq!((&r["moved"], r["failed"].as_array().unwrap().len()), (&json!(1), 1));
    assert!(d.dir.join("movies/trip.mp4").exists() && !d.dir.join("docs/report.pdf").exists());

    // 다시 훑으면 옛 화면의 줄 번호는 듣지 않는다.
    let stale = d.row("old trip.mov")["id"].as_str().unwrap().to_string();
    d.act("rescan", "").await.unwrap();
    assert!(matches!(d.act(&stale, "true").await, Err(CommandError::Ignored)));
}

/// FR-MON-105: 명령줄은 창 없이 결과를 받고, 지우기는 늘 확인을 거친다.
#[tokio::test(start_paused = true)]
async fn fr_mon_105_commands_find_and_trash() {
    let d = disk("cli").await;
    let find = Invocation::new("monitor.files.find", Origin::Cli)
        .with_arg("query", ArgValue::Str("*.pdf".into()))
        .with_arg("limit", ArgValue::Int(1));
    let n = d.h.sink.views.lock().iter().filter(|v| v.0 == "sheet").count();
    let r = d.m.handle(find).await.unwrap().result.unwrap();
    assert_eq!(d.h.sink.views.lock().iter().filter(|v| v.0 == "sheet").count(), n);
    assert_eq!((&r["count"], &r["items"][0]["name"]), (&json!(2), &json!("보고서.pdf")));

    let spec = x_mod_monitor::commands().into_iter().find(|c| c.id.as_str() == "monitor.files.trash").unwrap();
    assert!(spec.risk == Risk::Confirm && spec.guarded);
    let trash = |p: String| {
        let l = ArgValue::List(vec![ArgValue::Str(p)]);
        d.m.handle(Invocation::new("monitor.files.trash", Origin::Cli).with_arg("paths", l))
    };
    assert!(trash(text(&d.dir.join("keep/secret.db"))).await.is_err());
    assert!(trash(text(&d.dir.join("docs/../keep/secret.db"))).await.is_err());
    assert!(trash("docs/report.pdf".into()).await.is_err());
    assert!(trash(text(&d.dir)).await.is_err(), "지킬 것을 품은 폴더");
    assert!(d.trashed().is_empty());
    trash(text(&d.dir.join("docs/report.pdf"))).await.unwrap();
    assert_eq!(d.trashed().len(), 1);
}

/// FR-MON-100: 패널이 닫혀도 창은 남는다. 모듈을 끄면 닫힌다.
#[tokio::test(start_paused = true)]
async fn fr_mon_100_window_outlives_the_panel() {
    let d = disk("panel").await;
    d.h.env.bus.set("ui.panel.visible", json!(true));
    settle().await;
    d.open().await;
    d.h.env.bus.set("ui.panel.visible", json!(false));
    settle().await;
    d.act("search", "trip").await.unwrap();
    assert_eq!((&d.vm()["visible"], d.titles().len()), (&json!(true), 2));
    d.m.stop().await;
    assert_eq!(d.vm()["visible"], json!(false));
}
