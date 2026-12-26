//! 확장 통합 시험 (FR-CMD-044, FR-LAU-048, FR-SET-050). 호스트는 이 프로세스의 스레드로 돌린다.
//! 격리된 진짜 프로세스는 `bins/x-exthost`의 시험이 본다.
//! 스레드와 이을 소켓 쌍이 유닉스에만 있어 거기서만 돈다.
#![cfg(unix)]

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
[[commands]]
id = "double"
title = "시험 double"
[[commands]]
id = "huge"
title = "시험 huge"
[[commands]]
id = "write"
title = "시험 write"
[[commands]]
id = "flood"
title = "시험 flood"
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
        self.sheet("extension-consent:", "enable").await;
    }
    /// 떠 있는 창이 `kind`인지 보고 단추를 누른다.
    async fn sheet(&self, kind: &str, button: &str) {
        let s = self.r.rec.sheet();
        assert!(s.visible && s.id.starts_with(kind), "{s:?}");
        self.r.button(&s.id, button).await;
    }
    /// 다음 확인 창이 뜨기를 기다린다. `after`는 그 앞에 본 창.
    async fn asked(&self, after: &str) -> SheetVm {
        for _ in 0..100 {
            let s = self.r.rec.view_of::<SheetVm>(VIEW_SHEET);
            if let Some(s) = s.filter(|s| s.visible && s.id.starts_with(ASK) && s.id != after) {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("묻지 않았다");
    }
    fn asks(&self) -> usize {
        let views = self.r.rec.views.lock();
        views.iter().filter(|(k, v)| k == VIEW_SHEET && is_ask(v)).count()
    }
    fn huds(&self) -> Vec<String> {
        self.r.rec.huds.lock().iter().map(|h| h.text.clone()).collect()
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

const ASK: &str = "extension-command:";

fn is_ask(v: &serde_json::Value) -> bool {
    v["visible"] == json!(true) && v["id"].as_str().is_some_and(|i| i.starts_with(ASK))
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
    assert!(s.visible && s.id.starts_with("extension-consent:"), "{s:?}");
    for part in ["power.awake.toggle", "power.awake.active", "network", "settings.app.quit"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    e.sheet("extension-consent:", "cancel").await;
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
    assert_eq!(p.mode, PaletteMode::Sub { title: "과일 · Fruits".into() }, "확장 이름을 늘 붙인다");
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

/// 확인이 필요한 커맨드는 동의했어도 부를 때마다 묻는다. 설정·클립보드 히스토리는 선언해도 부를 수 없다.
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
    let mut last = String::new();
    for (button, want) in [("cancel", "과일: denied"), ("allow", "과일: "), ("close", "과일: denied")] {
        let answer = async {
            let s = e.asked(&last).await;
            assert!(format!("{:?}", s.sections).contains(risky) && s.text.contains("과일"), "{s:?}");
            assert!(s.buttons.iter().all(|b| b.style != ButtonStyle::Primary), "Return이 허락이 되지 않는다");
            e.r.button(&s.id, button).await;
            last = s.id;
        };
        let (r, ()) = tokio::join!(e.run("open"), answer);
        r.unwrap();
        assert_eq!(e.hud_text(), want, "{button}");
    }
    assert_eq!(e.asks(), 3, "허용은 한 번뿐이다");

    // 한 번 거절하면 그 일에서는 다시 묻지 않는다.
    let (r, ()) = tokio::join!(e.run("double"), async {
        let s = e.asked(&last).await;
        e.r.button(&s.id, "cancel").await;
    });
    r.unwrap();
    assert_eq!(e.asks(), 4);
    e.r.a.shutdown();
}

/// 묻는 창은 다른 창에 가려지면 거절이고, 지난 창의 단추는 답이 되지 않는다. 기다린 시간은 시한에 넣지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_044_covered_or_stale_prompts_never_allow() {
    let risky = "launcher.history.clear";
    let m = MANIFEST.replace("power.awake.toggle", risky);
    let e = rig("ext-cover", &m, &example::calling(risky), LONG).await;
    e.enable().await;
    e.r.a.set_extension_call_limit_for_test(Duration::from_millis(500));
    let (r, ()) = tokio::join!(e.run("open"), async {
        let s = e.asked("").await;
        e.r.button("extension-command:9999", "allow").await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(e.r.rec.sheet().visible, "다른 번호의 단추는 답이 아니다");
        e.r.button(&s.id, "allow").await;
    });
    r.unwrap();
    assert_eq!(e.hud_text(), "과일: ", "오래 생각해도 시한에 걸리지 않는다");

    let (r, ()) = tokio::join!(e.run("open"), async {
        let s = e.asked("extension-command:1").await;
        // 다른 창이 그 자리에 뜬다.
        e.r.set(&format!("ext:{ID}:on"), "true").await;
        assert!(e.r.rec.sheet().id.starts_with("extension-consent:"));
        e.r.button(&s.id, "allow").await;
    });
    r.unwrap();
    assert_eq!(e.hud_text(), "과일: denied");

    // 떠 있는 창을 밀어내지 않고, 닫힌 뒤에 묻는다.
    let before = e.asks();
    let (r, ()) = tokio::join!(e.run("open"), async {
        settle().await;
        assert_eq!(e.asks(), before);
        e.sheet("extension-consent:", "cancel").await;
        let s = e.asked("").await;
        e.r.button(&s.id, "allow").await;
    });
    r.unwrap();
    assert_eq!(e.hud_text(), "과일: ");
    e.r.a.shutdown();
}

/// 두 확장이 함께 물으면 차례로 보이고, 답은 물은 쪽에만 간다. 앞 확장이 답을 기다려도 다른 확장은 돈다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_044_extensions_wait_their_turn_without_blocking_others() {
    let risky = "launcher.history.clear";
    let m = MANIFEST.replace("power.awake.toggle", risky);
    let e = rig("ext-queue", &m, &example::calling(risky), LONG).await;
    let other = m.replace(ID, "dev.example.roots").replace("\"과일\"", "\"뿌리\"");
    install(&e.r.dirs, "roots", &other, &example::calling(risky));
    e.r.run("settings.extensions.reload", json!({}), Origin::Palette).await.unwrap();
    e.enable().await;
    e.r.set("ext:dev.example.roots:on", "true").await;
    e.sheet("extension-consent:", "enable").await;
    let roots = |c: &'static str| {
        let r = &e.r;
        async move { r.run(&format!("ext.dev.example.roots.{c}"), json!({}), Origin::Hotkey).await }
    };
    let (a, b, ()) = tokio::join!(
        e.run("open"),
        async {
            settle().await;
            roots("open").await
        },
        async {
            let first = e.asked("").await;
            assert!(first.title.contains("과일"));
            tokio::time::sleep(Duration::from_millis(800)).await;
            assert_eq!(e.r.rec.sheet().id, first.id, "뒤의 요청이 앞 창을 바꿔치기하지 않는다");
            e.r.button(&first.id, "cancel").await;
            let second = e.asked(&first.id).await;
            assert!(second.title.contains("뿌리"));
            e.r.button(&second.id, "allow").await;
        }
    );
    a.unwrap();
    b.unwrap();
    let huds = e.huds();
    assert!(huds.contains(&"과일: denied".into()) && huds.contains(&"뿌리: ".into()), "{huds:?}");

    let (r, ()) = tokio::join!(e.run("open"), async {
        let s = e.asked("extension-command:4").await;
        tokio::time::timeout(Duration::from_secs(5), roots("keep")).await.expect("다른 확장은 돈다").unwrap();
        e.r.button(&s.id, "cancel").await;
    });
    r.unwrap();
    e.r.a.shutdown();
}

/// 안전한 커맨드라도 파일을 다루면 넘긴 인자와 함께 묻는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_044_commands_that_touch_files_always_ask() {
    for (i, id) in ["archive.create.quick", "launcher.quicklink.create"].into_iter().enumerate() {
        let m = MANIFEST.replace("power.awake.toggle", id);
        let e = rig(&format!("ext-files-{i}"), &m, &example::calling(id), LONG).await;
        e.enable().await;
        let (r, ()) = tokio::join!(e.run("open"), async {
            let s = e.asked("").await;
            e.r.button(&s.id, "cancel").await;
        });
        r.unwrap();
        assert_eq!(e.hud_text(), "과일: denied", "{id}");
        e.r.a.shutdown();
    }
}

/// 동의는 본 내용에 묶인다. 코드가 바뀌거나 같은 ID의 다른 폴더가 와도 물려받지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_044_consent_is_bound_to_the_exact_files() {
    let e = rig("ext-bound", MANIFEST, &example::component(), LONG).await;
    e.enable().await;
    e.run("keep").await.unwrap();
    let gone = |r| matches!(r, Err(CommandError::UnknownCommand(_)));
    let swapped = example::calling("power.awake.stop");

    // 이미 검사해 띄운 인스턴스가 아니라 파일을 새로 열게 한다.
    e.run("spin").await.unwrap_err();
    // 다시 읽기 전에 파일만 바꿔치기해도 바뀐 코드는 돌지 않고 꺼진다.
    install(&e.r.dirs, "fruits", MANIFEST, &swapped);
    let r = e.run("browse").await;
    assert!(matches!(&r, Err(CommandError::Failed { reason }) if reason.key == "ext.fault.changed"), "{r:?}");
    settle().await;
    assert!(gone(e.run("browse").await));
    let page = e.r.page("extensions").await;
    let on = row(&page.sections, &format!("ext:{ID}:on"));
    assert_eq!(on.control, ControlVm::Toggle { on: false });
    e.enable().await;
    e.run("keep").await.unwrap();
    assert_eq!(e.hud_text(), "과일: saved", "같은 폴더의 저장소는 이어서 쓴다");

    // 이름이 앞서는 폴더가 같은 ID를 내세워도 동의한 폴더의 것이 남는다.
    install(&e.r.dirs, "aaa", MANIFEST, &example::component());
    e.r.run("settings.extensions.reload", json!({}), Origin::Palette).await.unwrap();
    e.run("keep").await.unwrap();
    // 원래 것이 사라지면 새 폴더는 꺼진 채고, 켜도 저장소를 물려받지 않는다. 내용이 같아도 그렇다.
    std::fs::remove_dir_all(e.r.dirs.data.join("extensions/fruits")).unwrap();
    install(&e.r.dirs, "aaa", MANIFEST, &swapped);
    e.r.run("settings.extensions.reload", json!({}), Origin::Palette).await.unwrap();
    assert!(gone(e.run("keep").await));
    e.enable().await;
    e.run("keep").await.unwrap();
    assert_eq!(e.hud_text(), "과일: empty");

    // 창을 띄운 뒤에 파일이 바뀌었으면 그 창의 단추는 새 내용에 대한 동의가 아니다.
    e.r.set(&format!("ext:{ID}:on"), "false").await;
    e.r.set(&format!("ext:{ID}:on"), "true").await;
    let first = e.r.rec.sheet().id;
    install(&e.r.dirs, "aaa", &MANIFEST.replace("1.0.0", "1.0.1"), &example::component());
    e.r.run("settings.extensions.reload", json!({}), Origin::Palette).await.unwrap();
    e.r.button(&first, "enable").await;
    assert!(gone(e.run("keep").await));
    assert_ne!(e.r.rec.sheet().id, first, "새 내용으로 다시 묻는다");
    e.sheet("extension-consent:", "enable").await;
    e.run("keep").await.unwrap();
    e.r.a.shutdown();
}

/// 17 MB를 저장하려 해도 확장이 오류를 받을 뿐, 그 확장도 다른 일도 멈추지 않는다. 잇단 저장은 한 번만 쓴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_044_huge_and_repeated_writes_do_not_hang() {
    let e = rig("ext-huge", MANIFEST, &example::component(), LONG).await;
    e.enable().await;
    let run = |c: &'static str| tokio::time::timeout(Duration::from_secs(10), e.run(c));
    run("huge").await.expect("멈추지 않는다").unwrap();
    assert_eq!(e.hud_text(), "과일: too-large");
    run("write").await.expect("멈추지 않는다").unwrap();
    assert_eq!(e.hud_text(), "과일: done");
    let files: Vec<_> = std::fs::read_dir(e.r.dirs.data.join("extension-data")).unwrap().flatten().collect();
    assert_eq!(files.len(), 1);
    // 부탁 횟수가 다할 때까지 돌아 느린 기기에서는 오래 걸린다. 끝나기만 하면 된다.
    let flood = tokio::time::timeout(Duration::from_secs(60), e.run("flood"));
    flood.await.expect("부탁을 되풀이해도 끝난다").unwrap_err();
    e.r.a.shutdown();
}

/// 쉬던 호스트를 끝내는 것과 새 호출이 겹쳐도, 온 호출은 끝나는 호스트에 걸려 실패하지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_044_idle_shutdown_never_drops_a_new_call() {
    let e = rig("ext-idle-race", MANIFEST, &example::component(), Duration::from_millis(3)).await;
    e.enable().await;
    for i in 0..60u64 {
        e.run("write").await.unwrap_or_else(|err| panic!("{i}: {err:?}"));
        tokio::time::sleep(Duration::from_micros(2500 + i * 30)).await;
    }
    assert!(e.started.load(Ordering::SeqCst) > 1, "쉬는 동안 끝난 적이 있어야 한다");
    e.r.a.shutdown();
}

/// 부른 쪽이 기다리다 그만둬도 여는 일은 끝까지 가고, 함께 온 호출은 인스턴스 하나를 나눠 쓴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_lau_048_abandoned_searches_leave_no_orphans() {
    let e = rig("ext-orphan", MANIFEST, &example::component(), LONG).await;
    e.enable().await;
    // 자리(64)보다 많이, 여는 도중에 버린다.
    for i in 0..80 {
        let q = format!("q{i}");
        let search = e.r.a.extension_search_for_test(ID, &q);
        let _ = tokio::time::timeout(Duration::from_millis(i % 4), search).await;
    }
    let found =
        tokio::time::timeout(Duration::from_secs(10), e.r.a.extension_search_for_test(ID, "last")).await.unwrap();
    assert_eq!(found, ["last"]);
    assert_eq!(e.started.load(Ordering::SeqCst), 1, "호스트를 다시 띄우지 않았다");
    assert_eq!(e.r.a.extension_opens_for_test(), 1, "함께 온 호출은 한 번 연 것을 나눠 쓴다");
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
