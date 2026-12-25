//! 확장 통합 시험 (FR-CMD-044, FR-LAU-048, FR-SET-050). 호스트는 이 프로세스의 스레드로 돌린다.
//! 격리된 진짜 프로세스는 `bins/x-exthost`의 시험이 본다.

#[path = "../../x-exthost/tests/example/mod.rs"]
mod example;
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::json;
use support::*;
use x_config::Dirs;
use x_core::{CommandError, Origin};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::*;

const ID: &str = "dev.example.fruits";

const MANIFEST: &str = r#"
id = "dev.example.fruits"
name = "과일"
version = "1.0.0"
api = "1"
description = "과일을 찾습니다"
search = true
[[commands]]
id = "browse"
title = "과일 보기"
mode = "view"
[[commands]]
id = "spin"
title = "돌기"
[[commands]]
id = "open"
title = "잠자기 막기 부르기"
[[commands]]
id = "peek"
title = "상태 읽기"
[[commands]]
id = "keep"
title = "저장하기"
[permissions]
network = ["example.com"]
commands = ["power.awake.toggle", "settings.app.quit"]
signals = ["power.awake.active"]
"#;

fn install(d: &Dirs, folder: &str, manifest: &str, component: &[u8]) {
    let p = d.data.join("extensions").join(folder);
    std::fs::create_dir_all(&p).unwrap();
    std::fs::write(p.join("extension.toml"), manifest).unwrap();
    std::fs::write(p.join("component.wasm"), component).unwrap();
}

struct Ext {
    r: Rig,
    started: Arc<AtomicUsize>,
}

/// 확장 하나를 넣고 개발 모드를 켠 에이전트.
async fn rig(name: &str, manifest: &str, component: &[u8], idle: Duration) -> Ext {
    let d = dirs(name);
    install(&d, "fruits", manifest, component);
    let r = start(Fake::new(Profile::Macos), d).await;
    let started = Arc::new(AtomicUsize::new(0));
    let n = started.clone();
    r.a.set_extension_host_for_test(
        Arc::new(move || {
            n.fetch_add(1, Ordering::SeqCst);
            let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
            let (tx, rx) = x_ipc::channel(theirs)?;
            std::thread::spawn(move || x_exthost::serve(tx, rx, &|| Ok(None)));
            let (tx, rx) = x_ipc::channel(ours)?;
            Ok((None, tx, rx))
        }),
        idle,
    );
    r.set("settings.extensions.developer_mode", "true").await;
    Ext { r, started }
}

impl Ext {
    async fn enable(&self) {
        self.r.set(&format!("ext:{ID}:on"), "true").await;
        self.r.button("extension-consent", "enable").await;
    }
    async fn run(&self, c: &str) -> Result<x_core::Outcome, CommandError> {
        self.r.run(&format!("ext.{ID}.{c}"), json!({}), Origin::Hotkey).await
    }
    fn palette(&self) -> PaletteVm {
        self.r.rec.palettes.lock().last().cloned().expect("팔레트")
    }
    async fn key(&self, i: PaletteIntent) {
        self.r.a.palette_intent(serde_json::to_value(i).unwrap());
        settle().await;
    }
    async fn palette_until(&self, what: &str, ok: impl Fn(&PaletteVm) -> bool) -> PaletteVm {
        for _ in 0..100 {
            if let Some(p) = self.r.rec.palettes.lock().last().filter(|p| ok(p)) {
                return p.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{what}: {:?}", self.palette());
    }
    fn hud_text(&self) -> String {
        self.r.rec.huds.lock().last().map(|h| h.text.clone()).unwrap_or_default()
    }
}

fn titles(p: &PaletteVm) -> Vec<String> {
    p.sections.iter().flat_map(|s| &s.rows).map(|r| r.title.clone()).collect()
}

const LONG: Duration = Duration::from_secs(60);

/// 켜기 전에는 커맨드도 없다. 요청하는 권한을 모두 보이고, 동의하면 커맨드가 생긴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_set_050_extension_page_asks_before_turning_on() {
    let e = rig("ext-page", MANIFEST, &example::component(), LONG).await;
    let key = format!("ext:{ID}:on");
    let page = e.r.page("extensions").await;
    assert_eq!(row(&page.sections, &key).control, ControlVm::Toggle { on: false });
    assert!(matches!(e.run("browse").await, Err(CommandError::UnknownCommand(_))));

    e.r.set(&key, "true").await;
    let s = e.r.rec.sheet();
    let text = format!("{:?}", s.sections);
    assert!(s.visible && s.id == "extension-consent", "{s:?}");
    for part in ["power.awake.toggle", "power.awake.active", "network", "settings.app.quit"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    e.r.button("extension-consent", "cancel").await;
    assert!(e.run("browse").await.is_err(), "취소하면 꺼진 채다");
    e.enable().await;
    let page = e.r.page("extensions").await;
    assert_eq!(row(&page.sections, &key).control, ControlVm::Toggle { on: true });
    e.run("browse").await.unwrap();

    // 요청이 늘면 다시 동의할 때까지 멈춘다.
    install(
        &e.r.dirs,
        "fruits",
        &MANIFEST.replace("[\"power.awake.active\"]", "[\"power.awake.active\", \"power.battery.percent\"]"),
        &example::component(),
    );
    e.r.run("settings.extensions.reload", json!({}), Origin::Palette).await.unwrap();
    assert!(matches!(e.run("browse").await, Err(CommandError::UnknownCommand(_))));
    e.enable().await;
    e.run("browse").await.unwrap();

    // 개발 모드를 끄면 서명되지 않은 확장은 모두 꺼진다.
    e.r.set("settings.extensions.developer_mode", "false").await;
    assert!(matches!(e.run("browse").await, Err(CommandError::UnknownCommand(_))));
    e.r.a.shutdown();
}

/// 읽지 못한 폴더는 이유와 함께 보인다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_set_050_broken_extensions_are_listed_with_reasons() {
    let e = rig("ext-broken", MANIFEST, &example::component(), LONG).await;
    install(&e.r.dirs, "old", &MANIFEST.replace("api = \"1\"", "api = \"9\""), b"");
    install(&e.r.dirs, "same", MANIFEST, &example::component());
    e.r.run("settings.extensions.reload", json!({}), Origin::Palette).await.unwrap();
    let page = e.r.page("extensions").await;
    let shown: Vec<_> = rows(&page.sections).into_iter().filter(|r| r.label == "old" || r.label == "same").collect();
    assert_eq!(shown.len(), 2, "{shown:?}");
    assert!(format!("{:?}", shown[0].control).contains('9'));
    e.r.a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_lau_048_extension_list_view_in_the_palette() {
    let e = rig("ext-view", MANIFEST, &example::component(), LONG).await;
    e.enable().await;
    e.run("browse").await.unwrap();
    let p = e.palette_until("목록", |p| p.visible && titles(p) == ["Apple", "Pear"]).await;
    assert_eq!(p.mode, PaletteMode::Sub { title: "Fruits · 과일".into() }, "확장 이름을 늘 붙인다");
    assert_eq!(p.placeholder, "Search fruits");
    e.key(PaletteIntent::QueryChanged { text: "pea".into(), composing: false }).await;
    assert_eq!(titles(&e.palette()), ["Pear"]);
    e.key(PaletteIntent::Activate { secondary: false }).await;
    e.palette_until("확장이 닫음", |p| !p.visible).await;
    assert_eq!(e.hud_text(), "과일: pear", "고른 항목이 확장에 전해졌다");
    e.r.a.shutdown();
}

/// 통합 검색에 확장의 후보가 섞이고, 고르면 확장에 전해진다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_lau_048_extension_results_in_root_search() {
    let e = rig("ext-search", MANIFEST, &example::component(), LONG).await;
    e.enable().await;
    e.r.run("launcher.palette.toggle", json!({}), Origin::Hotkey).await.unwrap();
    e.palette_until("팔레트", |p| p.visible).await;
    e.key(PaletteIntent::QueryChanged { text: "zzqq".into(), composing: false }).await;
    let has = |p: &PaletteVm| {
        p.sections.iter().flat_map(|s| &s.rows).find(|r| r.title == "zzqq" && r.source == "과일").cloned()
    };
    let p = e.palette_until("확장 결과", |p| has(p).is_some()).await;
    e.key(PaletteIntent::ActivateRow { id: has(&p).unwrap().id }).await;
    settle().await;
    assert_eq!(e.hud_text(), "과일: apple");
    // 안쪽 커맨드라 밖에서는 부를 수 없다.
    let r = e.r.run("ext.item.open", json!({ "ext": ID, "item": "x" }), Origin::Cli).await;
    assert!(matches!(r, Err(CommandError::Denied { .. })), "{r:?}");
    e.r.a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_044_extension_calls_only_what_was_allowed() {
    let e = rig("ext-call", MANIFEST, &example::component(), LONG).await;
    e.enable().await;
    let awake = || e.r.a.signal("power.awake.active") == Some(json!(true));
    e.run("open").await.unwrap();
    assert!(awake(), "동의한 안전한 커맨드는 바로 부른다");
    e.run("peek").await.unwrap();
    assert_eq!(e.hud_text(), "과일: true");
    e.run("keep").await.unwrap();
    assert_eq!(e.hud_text(), "과일: empty");
    e.run("keep").await.unwrap();
    assert_eq!(e.hud_text(), "과일: saved");

    // 하나씩 거둘 수 있다.
    e.r.set(&format!("ext:{ID}:command:power.awake.toggle"), "false").await;
    e.r.set(&format!("ext:{ID}:signal:power.awake.active"), "false").await;
    e.run("open").await.unwrap();
    assert_eq!((awake(), e.hud_text().as_str()), (true, "과일: denied"));
    e.run("peek").await.unwrap();
    assert_eq!(e.hud_text(), "과일: denied");
    e.r.set(&format!("ext:{ID}:command:power.awake.toggle"), "true").await;
    e.run("open").await.unwrap();
    assert!(!awake(), "다시 허용하면 된다");
    e.r.a.shutdown();
}

/// 확인이 필요한 커맨드는 동의했어도 처음 부를 때 묻는다. 설정·클립보드 히스토리는 선언해도 부를 수 없다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_044_risky_commands_ask_and_core_commands_are_closed() {
    for (i, id) in ["settings.app.quit", "launcher.clipboard.clear"].into_iter().enumerate() {
        let m = MANIFEST.replace("power.awake.toggle", id);
        let e = rig(&format!("ext-closed-{i}"), &m, &example::calling(id), LONG).await;
        e.enable().await;
        e.run("open").await.unwrap();
        assert_eq!(e.hud_text(), "과일: denied", "{id}");
        e.r.a.shutdown();
    }

    let risky = "launcher.history.clear";
    let m = MANIFEST.replace("power.awake.toggle", risky);
    let e = rig("ext-ask", &m, &example::calling(risky), LONG).await;
    e.enable().await;
    for (button, want) in [("cancel", "과일: denied"), ("allow", "과일: ")] {
        let answer = async {
            for _ in 0..100 {
                let sheet = e.r.rec.view_of::<SheetVm>(VIEW_SHEET);
                if sheet.is_some_and(|s| s.visible && s.id == "extension-command") {
                    return e.r.button("extension-command", button).await;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("묻지 않았다");
        };
        let (r, ()) = tokio::join!(e.run("open"), answer);
        r.unwrap();
        assert_eq!(e.hud_text(), want);
    }
    let sheets = e.r.rec.views.lock().len();
    e.run("open").await.unwrap();
    assert_eq!((e.hud_text().as_str(), e.r.rec.views.lock().len()), ("과일: ", sheets), "허용은 기억한다");
    e.r.a.shutdown();
}

/// 멈춘 확장은 그 이유를 알리고, 다음 호출은 새 인스턴스로 된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_044_a_stuck_extension_is_stopped_and_can_run_again() {
    let e = rig("ext-stuck", MANIFEST, &example::component(), LONG).await;
    e.enable().await;
    let r = e.run("spin").await;
    assert!(matches!(&r, Err(CommandError::Failed { reason }) if reason.key == "ext.fault.timed_out"), "{r:?}");
    e.run("browse").await.unwrap();
    e.palette_until("다시 돈다", |p| p.visible && titles(p).len() == 2).await;
    e.r.a.shutdown();
}

/// 쓰지 않으면 호스트 프로세스가 없다. 화면이 떠 있는 동안에는 끝내지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_044_host_starts_on_demand_and_leaves_when_idle() {
    let e = rig("ext-idle", MANIFEST, &example::component(), Duration::from_millis(300)).await;
    e.enable().await;
    assert_eq!(e.started.load(Ordering::SeqCst), 0, "켜기만 해서는 띄우지 않는다");
    e.run("browse").await.unwrap();
    e.palette_until("목록", |p| p.visible).await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(e.r.a.extension_host_running(), "화면이 있다");
    e.key(PaletteIntent::Close).await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(!e.r.a.extension_host_running());
    e.run("keep").await.unwrap();
    assert_eq!(e.started.load(Ordering::SeqCst), 2);
    e.r.a.shutdown();
}
