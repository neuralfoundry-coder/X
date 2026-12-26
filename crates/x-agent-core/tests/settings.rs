//! 설정과 온보딩 통합 테스트 (specs/11): 가짜 PAL 위에서 화면의 의도를 보내고 결과를 본다.

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use support::*;
use x_core::store::{Ledger, StateStore};
use x_core::{CommandError, Origin};
use x_pal::{Permission, PermissionState};
use x_pal_fake::{Call, Fake, Profile};
use x_viewmodel::*;

const RECT_ID: &str = "com.knollsoft.Rectangle";

/// Rectangle 설정: 간격 8, 왼쪽 절반 Cmd+Alt+Left, 최대화 Cmd+Alt+Up.
fn rectangle_home(d: &x_config::Dirs) -> PathBuf {
    let home = d.data.join("home");
    let dir = home.join("Library/Preferences");
    std::fs::create_dir_all(&dir).unwrap();
    let key = |n: &str, code: u32| {
        format!(
            "<key>{n}</key><dict><key>keyCode</key><integer>{code}</integer><key>modifierFlags</key><integer>1572864</integer></dict>"
        )
    };
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>gapSize</key><real>8</real>{}{}</dict></plist>",
        key("leftHalf", 123),
        key("maximize", 126)
    );
    std::fs::write(dir.join(format!("{RECT_ID}.plist")), body).unwrap();
    home
}

fn with_apps(apps: &[(&str, &str, bool)]) -> Fake {
    let f = Fake::new(Profile::Macos);
    f.with(|w| w.apps = apps.iter().map(|(i, n, r)| app(i, n, *r)).collect());
    f
}

async fn rig_with(name: &str, fake: Fake, config: Option<&str>) -> Rig {
    let d = dirs(name);
    if let Some(c) = config {
        std::fs::write(d.config.join("config.toml"), c).unwrap();
    }
    let home = rectangle_home(&d);
    let r = start(fake, d).await;
    r.a.set_import_for_test(&home, Arc::new(x_import::handle));
    r
}

fn labels(s: &SheetVm) -> Vec<&str> {
    rows(&s.sections).into_iter().map(|r| r.label.as_str()).collect()
}

fn button_ids(s: &SheetVm) -> Vec<&str> {
    s.buttons.iter().map(|b| b.id.as_str()).collect()
}

/// FR-SET-001, 002, 003, 004, 006, 007, 008: 처음 켜면 열리고, 고른 모듈만 켜지고, 완료 화면에서 끝난다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_001_onboarding_walks_through() {
    let r = start(Fake::new(Profile::Macos), dirs("onb")).await;
    settle().await;
    let s = r.rec.sheet();
    assert_eq!((s.id.as_str(), s.title.as_str()), ("onboarding", "X를 시작합니다"));
    assert_eq!(s.step, Some((1, 3)), "가져올 앱, 빠진 권한, 충돌이 없으면 세 단계");
    assert!(!r.fake.with(|w| w.host.autostart), "끝내기 전에는 등록하지 않는다");
    r.button("onboarding", "next").await;
    let s = r.rec.sheet();
    let ControlVm::Choice { value, options } = &row(&s.sections, "preset").control else { panic!() };
    assert_eq!(value, "essential", "감지한 앱이 없으면 필수만");
    assert!(!options.iter().any(|(k, _)| k == "replace"));
    let window = row(&s.sections, "module.window");
    assert!(window.description.contains("손쉬운 사용"), "필요한 권한: {}", window.description);
    assert_eq!(row(&s.sections, "module.monitor").control, ControlVm::Toggle { on: false });
    r.sheet_set("onboarding", "preset", "\"all\"").await;
    r.sheet_set("onboarding", "module.power", "false").await;
    r.button("onboarding", "next").await;
    assert!(r.a.manager().is_enabled("monitor") && !r.a.manager().is_enabled("power"));
    let s = r.rec.sheet();
    assert_eq!((s.title.as_str(), s.step), ("준비됐습니다", Some((3, 3))));
    // 유효한 단축키와 비상 해제 조합이 보인다 (FR-INP-065).
    assert!(labels(&s).iter().any(|l| l.contains("왼쪽 절반")), "{:?}", labels(&s));
    assert!(
        rows(&s.sections).iter().any(|r| r.control == ControlVm::Info { value: "양쪽 Shift를 누른 채 Esc".into() })
    );
    // 통계는 기본으로 꺼져 있다.
    assert_eq!(row(&s.sections, "telemetry.usage").control, ControlVm::Toggle { on: false });
    assert_eq!(row(&s.sections, "autostart").control, ControlVm::Toggle { on: true });
    r.button("onboarding", "finish").await;
    assert!(!r.rec.sheet().visible && r.fake.with(|w| w.host.autostart));
    // 시스템 설정에서 직접 끈 것을 다시 켜지 않는다.
    r.fake.with(|w| w.host.autostart = false);
    r.set("settings.theme", "\"dark\"").await;
    assert!(!r.fake.with(|w| w.host.autostart));
    r.set("settings.autostart", "false").await;
    r.set("settings.autostart", "true").await;
    assert!(r.fake.with(|w| w.host.autostart));
    // 다시 켜면 열리지 않고, 다시 볼 때는 지금 설정을 지키고 통계를 다시 묻지 않는다.
    let (fake, d) = (r.fake.clone(), r.dirs.clone());
    r.a.shutdown();
    let r = start(fake, d).await;
    settle().await;
    assert!(r.rec.view_of::<SheetVm>(VIEW_SHEET).is_none());
    r.run("settings.onboarding.start", json!({"step": "done"}), Origin::Palette).await.unwrap();
    let s = r.rec.sheet();
    assert!(!rows(&s.sections).iter().any(|r| r.key.starts_with("telemetry.")));
    assert!(r.a.manager().is_enabled("monitor") && r.config_text("config.toml").contains("dark"));
    assert!(r.run("settings.onboarding.start", json!({"step": "nope"}), Origin::Cli).await.is_err());
    r.a.shutdown();
}

/// FR-SET-004, 005: 중간에 끝나면 그 단계에서 잇고, 설정이 이미 있으면 필요한 단계만 연다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_004_onboarding_resumes() {
    let r = start(Fake::new(Profile::Macos), dirs("resume")).await;
    settle().await;
    r.button("onboarding", "next").await;
    r.sheet_set("onboarding", "module.monitor", "true").await;
    let (fake, d) = (r.fake.clone(), r.dirs.clone());
    r.a.shutdown();
    drop(r);
    let r = start(fake, d).await;
    settle().await;
    let s = r.rec.sheet();
    assert_eq!(s.title, "쓸 기능 고르기");
    assert_eq!(row(&s.sections, "module.monitor").control, ControlVm::Toggle { on: true });
    r.button("onboarding", "skip").await;
    assert!(r.rec.sheet().title == "준비됐습니다", "건너뛸 수 있다");
    r.a.shutdown();

    let d = dirs("had");
    std::fs::write(d.config.join("config.toml"), "[window]\ngap = 4\n").unwrap();
    let perms = Arc::new(Perms::default());
    let r = start_with(Fake::new(Profile::Macos), d, |o| o.permissions = Some(perms.clone())).await;
    settle().await;
    let s = r.rec.sheet();
    assert_eq!(s.title, "권한 허용하기");
    assert!(button_ids(&s).contains(&"later"));
    r.button("onboarding", "later").await;
    assert!(labels(&r.rec.sheet()).contains(&"미룬 권한"));
    assert!(r.config_text("config.toml").contains("gap = 4"));
    r.a.shutdown();
}

/// FR-SET-015, 016, 017, 018, 019, 020, 021: 감지 → 미리보기 → 고르기 → 적용 → 되돌리기. 원본은 그대로다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_016_import_preview_apply_undo() {
    let r = rig_with("import", with_apps(&[(RECT_ID, "Rectangle", false)]), Some("[window]\ngap = 3\n")).await;
    r.fake.with(|w| w.host.versions.insert("/Applications/Rectangle.app".into(), "0.80".into()));
    let original = r.dirs.data.join(format!("home/Library/Preferences/{RECT_ID}.plist"));
    let before = std::fs::read(&original).unwrap();
    r.run("settings.import.start", json!({}), Origin::Palette).await.unwrap();
    let s = r.rec.sheet();
    let one = row(&s.sections, "app.rectangle");
    assert!(one.description.contains("0.80") && one.error.is_some(), "확인하지 못한 버전은 경고한다: {one:?}");
    r.button("import", "read").await;
    let s = r.rec.sheet();
    let warned = |s: &SheetVm| serde_json::to_string(&s.sections).unwrap().contains("형식은 확인하지 못했습니다");
    assert!(warned(&s), "앱 고르기를 거치지 않는 경우를 위해 미리보기에도 보인다 (FR-SET-022)");
    assert!(s.text.contains("아직 아무것도"));
    let find = |s: &SheetVm, l: &str| {
        rows(&s.sections).into_iter().find(|r| r.label.contains(l)).cloned().unwrap_or_else(|| panic!("{l}"))
    };
    let gap = find(&s, "window.gap");
    assert_eq!(gap.label, "창 사이 간격 (window.gap)");
    assert!(gap.description.contains('8') && gap.description.contains("덮어씀"), "{}", gap.description);
    assert!(find(&s, "왼쪽 절반").description.contains("⌥⌘←"), "{:?}", find(&s, "왼쪽 절반"));
    assert!(s.sections.iter().any(|x| x.rows.iter().any(|r| r.label == "Todo mode")), "못 가져오는 것도 보인다");
    let text = r.config_text("config.toml");
    assert!(!text.contains('8'), "미리보기는 파일을 바꾸지 않는다");
    // 하나를 빼고 적용한다.
    let max = find(&s, "최대화").key;
    r.sheet_set("import", &max, "false").await;
    r.button("import", "apply").await;
    // 값이 먼저 바뀌고 되돌리기 기록은 적용이 다 끝난 뒤에 남는다. 부하가 있으면 고정 대기로는 모자란다.
    for _ in 0..500 {
        if r.a.dispatcher().undo_len() > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(r.a.config().get("window.gap").unwrap().as_integer(), Some(8));
    let km = r.config_text("keymap.toml");
    assert!(km.contains("window.snap.left-half") && !km.contains("window.snap.maximize"), "{km}");
    assert_eq!(std::fs::read(&original).unwrap(), before);
    let origins = r.a.db().get("settings", "import_origins").unwrap();
    assert_eq!(origins["config.toml:window.gap"], "Rectangle");
    r.run("command.history.undo", json!({}), Origin::Hotkey).await.unwrap();
    assert_eq!(r.a.config().get("window.gap").unwrap().as_integer(), Some(3));
    assert!(!r.config_text("keymap.toml").contains("left-half"));
    // 미리보기 밖에서는 적용할 수 없다.
    let e = r.run("settings.import.apply", json!({}), Origin::Cli).await.unwrap_err();
    assert!(matches!(e, CommandError::Denied { .. }), "{e:?}");
    r.a.shutdown();
}

/// FR-SET-019: 겹치는 조합은 하나만 켜지고, 사용자가 켠 쪽이 이긴다. FR-SET-023: 세트를 고른다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_019_shortcut_clashes_and_sets() {
    let r = rig_with("clash", with_apps(&[(RECT_ID, "Rectangle", false)]), None).await;
    std::fs::write(r.dirs.config.join("keymap.toml"), "[bindings]\n\"power.awake.toggle\" = \"Cmd+Alt+Left\"\n")
        .unwrap();
    r.run("settings.config.reload", json!({}), Origin::Cli).await.unwrap();
    r.run("settings.import.start", json!({"app": "rectangle"}), Origin::Palette).await.unwrap();
    let find = |s: &SheetVm| rows(&s.sections).into_iter().find(|r| r.label.contains("왼쪽 절반")).cloned().unwrap();
    let x = find(&r.rec.sheet());
    assert_eq!(x.control, ControlVm::Toggle { on: false }, "이미 정한 조합은 지키고 끈 채로 보인다");
    assert!(x.error.is_some());
    r.sheet_set("import", &x.key, "true").await;
    assert_eq!(find(&r.rec.sheet()).control, ControlVm::Toggle { on: true });
    r.button("import", "apply").await;
    let km = r.a.config().keymap();
    assert_eq!(km["bindings"]["window.snap.left-half"].as_str(), Some("Cmd+Alt+Left"));
    assert_eq!(km["bindings"]["power.awake.toggle"].as_str(), Some(""), "밀려난 배정은 비운다");

    r.page("keymap").await;
    r.set("shortcut-set", "\"magnet\"").await;
    let set = x_import::shortcut_set("magnet").unwrap();
    let km = r.a.config().keymap();
    for (c, k) in set {
        assert_eq!(km["bindings"][c].as_str(), Some(k.as_str()), "{c}");
    }
    r.a.shutdown();
}

/// FR-SET-018, 069, 070, 072: 내보낸 번들과 공유 파일을 끌어다 놓아 가져온다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_069_070_bundle_round_trip() {
    let r = rig_with("bundle", with_apps(&[]), Some("[window]\ngap = 7\n")).await;
    std::fs::write(r.dirs.config.join("local.toml"), "[window]\ngap_outer = 5\n").unwrap();
    std::fs::create_dir_all(r.dirs.config.join("scripts")).unwrap();
    std::fs::write(r.dirs.config.join("scripts/hi.sh"), "#!/bin/sh\necho hi\n").unwrap();
    // 화면: local.toml은 기본으로 빠진다.
    r.run("settings.bundle.export", json!({}), Origin::Palette).await.unwrap();
    let s = r.rec.sheet();
    assert_eq!(row(&s.sections, "local.toml").control, ControlVm::Toggle { on: false });
    assert_eq!(row(&s.sections, "config.toml").control, ControlVm::Toggle { on: true });
    r.button("bundle-export", "cancel").await;
    let out = r.dirs.data.join("mine.xbundle");
    let o = r.run("settings.bundle.export", json!({"path": out.display().to_string()}), Origin::Cli).await.unwrap();
    let files = o.result.unwrap()["files"].clone();
    assert!(files.as_array().unwrap().iter().all(|f| f != "local.toml"), "{files}");
    let bad = json!({"path": out.display().to_string(), "files": ["none.toml"]});
    assert!(r.run("settings.bundle.export", bad, Origin::Cli).await.is_err());

    // 다른 기기.
    let b = rig_with("bundle2", with_apps(&[]), Some("[window]\ngap = 1\n")).await;
    b.run("settings.bundle.import", json!({}), Origin::Palette).await.unwrap();
    assert!(b.rec.sheet().accepts_drop);
    b.sheet_set("import", "drop", &json!(out).to_string()).await;
    let s = b.rec.sheet();
    assert!(row(&s.sections, "script.0").description.contains("허락"), "{s:?}");
    assert_eq!(b.a.config().get("window.gap").unwrap().as_integer(), Some(1));
    b.button("import", "apply").await;
    assert_eq!(b.a.config().get("window.gap").unwrap().as_integer(), Some(7));
    // 가져온 스크립트는 신뢰하지 않은 상태다.
    assert!(b.dirs.config.join("scripts/hi.sh").exists());
    b.run("command.script.reload", json!({}), Origin::Cli).await.unwrap();
    assert!(b.run("user.script.hi", json!({}), Origin::Palette).await.is_err());
    // 손상된 파일은 사유를 보이고 아무것도 바꾸지 않는다.
    let broken = b.dirs.data.join("broken.xbundle");
    std::fs::write(&broken, b"PK\x03\x04junk").unwrap();
    let e = b
        .run("settings.bundle.import", json!({"path": broken.display().to_string()}), Origin::Url("test".into()))
        .await;
    assert!(e.is_err());
    b.a.shutdown();
    r.a.shutdown();
}

/// FR-SET-067, 068: 바뀔 때마다 백업하고, 차이를 보고, 되돌린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_068_backup_compare_and_restore() {
    let r = rig_with("backup", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    r.set("window.gap", "9").await;
    r.set("window.gap", "12").await;
    r.run("settings.backup.restore", json!({}), Origin::Palette).await.unwrap();
    let s = r.rec.sheet();
    let points: Vec<_> = rows(&s.sections).iter().map(|r| r.key.clone()).collect();
    assert!(points.len() >= 2, "{points:?}");
    r.sheet_set("backup", points.last().unwrap().as_str(), "true").await;
    let s = r.rec.sheet();
    let code = s.code.clone().unwrap();
    assert!(code.contains("gap = 12") && code.contains("gap = 2"), "{code}");
    r.button("backup", "restore").await;
    assert_eq!(r.a.config().get("window.gap").unwrap().as_integer(), Some(2));
    r.run("command.history.undo", json!({}), Origin::Hotkey).await.unwrap();
    assert_eq!(r.a.config().get("window.gap").unwrap().as_integer(), Some(12));
    assert!(r.run("settings.backup.restore", json!({"id": "nope"}), Origin::Cli).await.is_err());
    r.a.shutdown();
}

/// FR-SET-078: 충돌 사본은 한 번 알리고, 고른 쪽을 쓴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_078_conflict_copies() {
    let r = rig_with("copies", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    let name = "config (Mac의 충돌하는 사본 2026-01-02).toml";
    let names = [name, "config 2.toml", "config (conflicted copy).toml"];
    for n in names {
        std::fs::write(r.dirs.config.join(n), "[window]\ngap = 6\n").unwrap();
    }
    let n = r.a.config().conflict_copies().len();
    assert!(n >= 1, "사본 이름을 알아본다");
    r.run("settings.config.reload", json!({}), Origin::Cli).await.unwrap();
    let told = || r.rec.huds.lock().iter().filter(|h| h.text.contains("충돌 사본")).count();
    assert_eq!(told(), 1);
    r.run("settings.config.reload", json!({}), Origin::Cli).await.unwrap();
    assert_eq!(told(), 1, "같은 사본을 다시 알리지 않는다");
    r.run("settings.backup.conflicts", json!({}), Origin::Hud).await.unwrap();
    assert!(r.rec.sheet().code.unwrap().contains("gap = 6"));
    for _ in 0..n {
        r.button("conflict-copy", "use_copy").await;
    }
    assert_eq!(r.a.config().get("window.gap").unwrap().as_integer(), Some(6));
    assert!(r.a.config().conflict_copies().is_empty());
    r.a.shutdown();
}

/// FR-SET-030, 031, 032, 033: 켠 모듈이 쓰는 권한만 묻고, 회수는 한 번만 알린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_032_permission_revoked_once() {
    use PermissionState::*;
    let d = dirs("perms");
    std::fs::write(d.config.join("config.toml"), "[launcher]\nenabled = false\n[input]\nenabled = false\n").unwrap();
    let perms = Arc::new(Perms::default());
    perms.0.lock().insert(Permission::Accessibility, Granted);
    let r = start_with(Fake::new(Profile::Macos), d, |o| o.permissions = Some(perms.clone())).await;
    settle().await;
    let page = r.page("permissions").await;
    assert!(rows(&page.sections).iter().any(|x| x.description.contains("창을 옮기고")), "용도를 적는다: {page:?}");
    let check = || r.run("settings.permissions.check", json!({}), Origin::Settings);
    perms.0.lock().insert(Permission::Accessibility, Denied);
    check().await.unwrap();
    let told = || r.rec.huds.lock().iter().filter(|h| h.text.contains("권한이 풀렸습니다")).count();
    assert_eq!(told(), 1);
    assert!(r.rec.hud().text.contains("손쉬운 사용"));
    check().await.unwrap();
    assert_eq!(told(), 1);
    r.run("command.panel.toggle", json!({}), Origin::Hotkey).await.unwrap();
    assert!(r.rec.panel_vm().tiles.iter().any(|t| t.id == "notice.permissions"), "패널에도 보인다");
    perms.0.lock().insert(Permission::Accessibility, Granted);
    check().await.unwrap();
    assert_eq!(told(), 1, "다시 허용하면 알리지 않는다");
    r.a.shutdown();
}

/// FR-SET-045, 046, 047, 048: 겹치는 앱을 찾고, 고른 대로만 한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_045_conflicts_with_running_apps() {
    let fake = with_apps(&[("com.raycast.macos", "Raycast", true), ("com.caldis.Mos", "Mos", true)]);
    fake.with(|w| {
        w.processes = vec![x_pal::ProcessSample {
            pid: 77,
            name: "Raycast".into(),
            app_id: Some("com.raycast.macos".into()),
            cpu_time_ns: Some(0),
            resident_bytes: Some(0),
            started_us: 0,
            owner: Default::default(),
            essential: false,
        }]
    });
    let r = rig_with("conflicts", fake, Some("[input]\nenabled = false\n")).await;
    r.run("settings.onboarding.start", json!({"step": "conflicts"}), Origin::Palette).await.unwrap();
    let s = r.rec.sheet();
    let c = rows(&s.sections).into_iter().find(|x| x.label == "Raycast").cloned().expect("Raycast");
    assert!(c.description.contains("⌥Space") || c.description.contains("⌥"), "{}", c.description);
    r.sheet_set("onboarding", &c.key, "\"quit\"").await;
    assert!(!r.fake.calls().iter().any(|c| matches!(c, Call::Terminate(..))), "고르기만 해서는 종료하지 않는다");
    r.button("onboarding", "next").await;
    assert!(r.fake.calls().contains(&Call::Terminate(77, false)), "강제 종료가 아니다");
    r.button("onboarding", "close").await;

    // 같은 것을 제어하는 앱이 있으면 모듈을 켜기 전에 묻는다.
    r.intent(json!({"intent": "set_module_enabled", "module": "input", "enabled": true})).await;
    let s = r.rec.sheet();
    assert_eq!((s.id.as_str(), rows(&s.sections)[0].label.as_str()), ("module-enable", "Mos"));
    assert!(!r.a.manager().is_enabled("input"));
    r.button("module-enable", "cancel").await;
    assert!(!r.a.manager().is_enabled("input"));
    r.intent(json!({"intent": "set_module_enabled", "module": "input", "enabled": true})).await;
    r.button("module-enable", "enable").await;
    assert!(r.a.manager().is_enabled("input"));
    r.a.shutdown();
}

/// FR-SET-058: 끄기 전에 영향을 보이고, 되돌릴 수 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_058_disable_shows_impact() {
    let r = rig_with("impact", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    std::fs::write(
        r.dirs.config.join("rules.toml"),
        "[[rule]]\nname = \"회의 배치\"\ndo = [{ command = \"window.snap.left-half\" }]\n",
    )
    .unwrap();
    r.intent(json!({"intent": "set_module_enabled", "module": "window", "enabled": false})).await;
    let s = r.rec.sheet();
    assert_eq!(s.id, "module-disable");
    let values: Vec<_> = rows(&s.sections).iter().map(|r| format!("{} {:?}", r.label, r.control)).collect();
    assert!(
        values.iter().any(|v| v.contains("단축키")) && values.iter().any(|v| v.contains("회의 배치")),
        "{values:?}"
    );
    assert!(r.a.manager().is_enabled("window"));
    r.button("module-disable", "disable").await;
    assert!(!r.a.manager().is_enabled("window"));
    r.a.shutdown();
}

/// FR-SET-095: 종류별 크기를 보이고, 확인한 뒤에만 지운다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_095_storage_is_cleared_after_confirm() {
    let r = rig_with("storage", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    let blobs = r.dirs.data.join("blobs/capture");
    std::fs::create_dir_all(&blobs).unwrap();
    let db = x_store::captures::CaptureStore::open(&r.dirs.data.join("state.db")).unwrap();
    let shot = |name: &str| x_store::captures::CaptureRow {
        kind: "image".into(),
        blob: Some(name.into()),
        bytes: 2_000_000,
        ..Default::default()
    };
    db.insert(&shot("a")).unwrap();
    let kept = db.insert(&shot("b")).unwrap();
    db.set_kept(kept, true).unwrap();
    for n in ["a", "b"] {
        std::fs::write(blobs.join(n), vec![0; 2_000_000]).unwrap();
    }
    let f = blobs.join("a");
    let page = r.page("storage").await;
    let cap = row(&page.sections, "storage.capture");
    assert!(cap.source.contains("MB"), "{}", cap.source);
    // 설정 창이 아닌 곳에서는 확인 없이 지우지 못한다.
    let e = r.run("settings.data.clear", json!({"kind": "capture"}), Origin::Url("test".into())).await;
    assert!(e.is_err() && f.exists());
    let _ = r.run("settings.data.clear", json!({"kind": "capture"}), Origin::Settings).await;
    assert!(f.exists(), "먼저 묻는다");
    r.a.invoke_async("settings.data.clear", json!({"kind": "capture"}), Origin::Settings, true).await.unwrap();
    assert!(!f.exists() && blobs.join("b").exists(), "보관한 항목은 남는다");
    // 지표는 파일이 아니라 행이다. 모듈을 꺼도 지워진다.
    r.intent(json!({"intent": "set_module_enabled", "module": "monitor", "enabled": false})).await;
    r.intent(json!({"intent": "set_module_enabled", "module": "capture", "enabled": false})).await;
    let state = x_store::StateDb::open(r.dirs.data.join("state.db")).unwrap();
    let keep = x_core::metrics::Retention { raw_s: 60, minute_s: 60, quarter_s: 60, aggregate: false };
    let sample = x_core::metrics::Sample { series: "cpu.total".into(), ts: 100, value: 1.0 };
    x_core::metrics::MetricStore::write(&state, &[sample], 100, keep).unwrap();
    assert!(row(&r.page("storage").await.sections, "storage.metrics").source.starts_with('1'));
    db.insert(&shot("c")).unwrap();
    std::fs::write(blobs.join("c"), b"x").unwrap();
    for kind in ["metrics", "capture"] {
        r.a.invoke_async("settings.data.clear", json!({"kind": kind}), Origin::Settings, true).await.unwrap();
    }
    assert_eq!(state.metric_rows(), 0);
    assert!(!blobs.join("c").exists() && blobs.join("b").exists());
    assert_eq!(r.a.config().get("window.gap").unwrap().as_integer(), Some(2));
    r.a.shutdown();
}

/// FR-SET-100, 101, 102: 내용을 보고 뺀 뒤 저장한다. 사용자 내용은 없다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_101_diagnostics_preview_and_redaction() {
    let r = rig_with("diag", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    std::fs::write(r.dirs.config.join("commands.toml"), "[[snippet]]\nname = \"sig\"\ntext = \"아주 비밀\"\n").unwrap();
    std::fs::write(r.dirs.logs.join("x.log"), "INFO started\n").unwrap();
    r.fake.with(|w| w.clipboard.text = Some("클립보드 비밀".into()));
    r.run("settings.diagnostics.export", json!({}), Origin::Palette).await.unwrap();
    let s = r.rec.sheet();
    assert!(s.code.is_some() && row(&s.sections, "logs/x.log").control == ControlVm::Toggle { on: true });
    r.sheet_set("diagnostics", "view", "\"config/commands.toml\"").await;
    let code = r.rec.sheet().code.unwrap();
    assert!(code.contains("sig") && !code.contains("비밀"), "{code}");
    r.sheet_set("diagnostics", "logs/x.log", "false").await;
    r.button("diagnostics", "save").await;
    let path = r.rec.requests.lock().iter().rev().find_map(|q| match q {
        ShellRequest::RevealFile { path } => Some(path.clone()),
        _ => None,
    });
    let mut z = zip::ZipArchive::new(std::fs::File::open(path.unwrap()).unwrap()).unwrap();
    let names: Vec<String> = (0..z.len()).map(|n| z.by_index(n).unwrap().name().unwrap().into_owned()).collect();
    assert!(names.contains(&"config/config.toml".to_string()) && !names.contains(&"logs/x.log".to_string()));
    for (n, name) in names.iter().enumerate() {
        let mut b = String::new();
        std::io::Read::read_to_string(&mut z.by_index(n).unwrap(), &mut b).unwrap();
        assert!(!b.contains("비밀"), "{name}");
    }
    r.a.shutdown();
}

/// 제거 결과 화면이 뜰 때까지 기다린다. 모듈을 모두 내리는 일이라 부하가 있으면 고정 대기로는 모자란다.
async fn uninstalled(r: &Rig) {
    for _ in 0..500 {
        if r.rec.sheet().title != "X 제거" {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("제거가 끝나지 않음: {:?}", r.rec.sheet());
}

/// FR-SET-110, 111, 112: 되돌릴 것을 보이고, 항목별 결과를 알리고, 고른 때만 데이터를 지운다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_111_uninstall_reports_each_item() {
    let r = rig_with("uninstall", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    r.a.db().record("input", "pointer", json!({"speed": 1.0, "acceleration": true})).unwrap();
    std::fs::write(r.dirs.config.join("notes.md"), "내 메모").unwrap();
    r.run("settings.app.uninstall", json!({}), Origin::Palette).await.unwrap();
    let s = r.rec.sheet();
    assert!(labels(&s).contains(&"포인터 속도와 가속"), "{:?}", labels(&s));
    r.sheet_set("uninstall", "erase", "true").await;
    r.button("uninstall", "uninstall").await;
    uninstalled(&r).await;
    let s = r.rec.sheet();
    assert_eq!(s.title, "정리했습니다");
    assert!(rows(&s.sections).iter().all(|x| x.error.is_none()), "{s:?}");
    assert!(r.fake.with(|w| w.host.unregistered && w.pointer != Default::default() || w.host.unregistered));
    assert!(!r.dirs.config.join("config.toml").exists() && !r.dirs.data.join("state.db").exists());
    assert!(r.dirs.config.join("notes.md").exists(), "X가 만들지 않은 파일은 둔다");
}

/// FR-SET-112: 되돌리지 못하면 실패로 알리고 기록을 남긴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_112_uninstall_failure_is_reported() {
    let r = rig_with("uninstall2", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    r.a.db().record("input", "pointer", json!({"speed": 1.0, "acceleration": true})).unwrap();
    r.fake.set_capability("pointer", x_pal::Capability::unsupported("command.not_in_this_version"));
    r.run("settings.app.uninstall", json!({}), Origin::Palette).await.unwrap();
    r.sheet_set("uninstall", "erase", "true").await;
    r.button("uninstall", "uninstall").await;
    uninstalled(&r).await;
    let s = r.rec.sheet();
    let failed = rows(&s.sections).iter().filter(|x| x.error.is_some()).count();
    assert!(failed >= 1, "{s:?}");
    assert!(r.dirs.data.join("state.db").exists());
}

/// FR-SET-075: 폴더를 옮기면 새 자리에 파일이 있고 다시 시작한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_075_move_config_folder() {
    let r = rig_with("move", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    r.page("general").await;
    r.set("config-dir", "\"relative/path\"").await;
    assert!(r.rec.hud().text.contains("전체 경로"));
    let to = r.dirs.data.join("moved");
    r.set("config-dir", &json!(to).to_string()).await;
    assert_eq!(std::fs::read_to_string(to.join("config.toml")).unwrap(), "[window]\ngap = 2\n");
    assert!(!r.dirs.config.join("config.toml").exists());
    assert!(r.rec.requests.lock().contains(&ShellRequest::Restart));
    r.a.shutdown();
}

/// FR-SET-050, 051, 052, 053, 121: 링크로 열고, 어느 언어로든 찾고, 강조한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_051_search_and_links() {
    let r = rig_with("search", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    r.run("settings.window.open", json!({"path": "window/gap"}), Origin::Palette).await.unwrap();
    assert_eq!(r.settings_vm().page.id, "window");
    // 강조는 한 번만 보낸다. 뒤이은 배경 갱신에는 없다.
    let lit: Vec<_> = r.rec.settings.lock().iter().filter_map(|v| v.page.highlight.clone()).collect();
    assert_eq!(lit, ["window.gap"]);
    for (q, want) in [
        ("자연스러운 스크롤", "input.default.scroll.direction"),
        ("dark mode", "settings.theme"),
        ("로그인", "settings.autostart"),
        ("gap between", "window.gap"),
        ("window.gap", "window.gap"),
    ] {
        r.intent(json!({"intent": "search", "text": q})).await;
        let hits = r.settings_vm().search_results;
        assert!(
            hits.iter().take(5).any(|h| h.id.contains(want)),
            "{q}: {:?}",
            hits.iter().map(|h| &h.id).collect::<Vec<_>>()
        );
    }
    r.intent(json!({"intent": "search", "text": "qqqzzz"})).await;
    assert!(r.settings_vm().search_results.is_empty());
    r.a.shutdown();
}

/// FR-SET-060, 066, 077: 값의 출처, 이 기기에만 적용, 항목별 오류.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_077_local_layer_and_errors() {
    let r = rig_with("local", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    let p = r.page("window").await;
    let gap = row(&p.sections, "window.gap");
    assert_eq!((gap.local, gap.modified), (Some(false), true));
    r.intent(json!({"intent": "set_local", "key": "window.gap", "local": true})).await;
    assert!(r.config_text("local.toml").contains("gap = 2"));
    r.set("window.gap", "5").await;
    assert!(r.config_text("local.toml").contains("gap = 5"), "이 기기의 값을 고친다");
    let gap = row(&r.settings_vm().page.sections, "window.gap").clone();
    assert!(gap.local == Some(true) && gap.source.contains("local.toml"), "{gap:?}");
    r.intent(json!({"intent": "set_local", "key": "window.gap", "local": false})).await;
    assert!(!r.config_text("local.toml").contains("gap"));
    assert!(r.config_text("config.toml").contains("gap = 5"));
    std::fs::write(r.dirs.config.join("config.toml"), "[window]\ngap = \"넓게\"\n").unwrap();
    r.run("settings.config.reload", json!({}), Origin::Cli).await.unwrap();
    let p = r.page("window").await;
    assert!(row(&p.sections, "window.gap").error.is_some(), "{:?}", row(&p.sections, "window.gap"));
    r.a.shutdown();
}

fn strings(v: &serde_json::Value, out: &mut Vec<(String, String)>, at: &str) {
    match v {
        serde_json::Value::String(s) => out.push((at.into(), s.clone())),
        serde_json::Value::Array(a) => a.iter().for_each(|v| strings(v, out, at)),
        serde_json::Value::Object(o) => o.iter().for_each(|(k, v)| strings(v, out, k)),
        _ => {}
    }
}

/// FR-SET-034, 035: 세 상태를 구분하고, 앱별 현황은 OS의 답이나 관찰한 결과로 채운다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_034_app_control_states() {
    use x_pal::app_control::AppControl;
    let fake = with_apps(&[("com.example.web", "Web", true)]);
    let r = rig_with("appctl", fake, None).await;
    let text = |p: &SettingsPageVm| serde_json::to_string(&p.sections).unwrap();
    r.a.signal_set("window.control.observed", json!({"app": "com.example.web", "ok": true}));
    settle().await;
    assert!(!text(&r.page("permissions").await).contains("다른 앱 제어"), "27.2에는 없는 권한이다");
    r.fake.with(|w| w.host.os_version = Some("27.3".into()));
    let p = r.page("permissions").await;
    assert!(text(&p).contains("사용 기록으로 확인 중"));
    assert!(row(&p.sections, "app-control:com.example.web").description.contains("아직 묻지"));
    r.a.signal_set("window.control.observed", json!({"app": "com.example.web", "ok": false}));
    settle().await;
    let p = r.page("permissions").await;
    assert!(row(&p.sections, "app-control:com.example.web").description.contains("거부"));
    for (mode, want) in [
        ((true, None), "모든 앱에 허용"),
        ((false, Some("com.example.web")), "일부 앱에 허용"),
        ((false, None), "규칙이 창을 옮길 때도"),
    ] {
        let (all, allowed) = (mode.0, mode.1.into_iter().map(String::from).collect());
        r.fake.with(|w| w.host.app_control = Some(AppControl { all, allowed }));
        let p = r.page("permissions").await;
        assert!(text(&p).contains(want) && p.errors.is_empty(), "{want}");
    }
    r.set("app-control:com.example.web", "true").await;
    assert_eq!(r.fake.with(|w| w.host.control_requests.clone()), ["com.example.web"]);
    r.a.shutdown();
}

/// FR-SET-066: 오류 옆 버튼이 그 파일의 그 줄을 연다. 모르는 편집기면 셸이 파일을 연다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_066_error_opens_its_line() {
    let r = rig_with("errline", with_apps(&[]), Some("[window]\n\ngap = 2\n")).await;
    std::fs::write(r.dirs.config.join("config.toml"), "[window]\n\ngap = \"넓게\"\n").unwrap();
    r.run("settings.config.reload", json!({}), Origin::Cli).await.unwrap();
    let p = r.page("window").await;
    assert_eq!((p.errors.len(), p.error_args.len()), (1, 1), "{:?}", p.errors);
    let args: serde_json::Value = serde_json::from_str(&p.error_args[0]).unwrap();
    r.run("settings.config.edit", args.clone(), Origin::Settings).await.unwrap();
    let asked = r.rec.requests.lock().last().cloned();
    assert!(matches!(asked, Some(ShellRequest::EditFile { line: Some(3), .. })), "{asked:?}");
    r.fake.with(|w| w.knows_editor = true);
    let n = r.rec.requests.lock().len();
    r.run("settings.config.edit", args, Origin::Settings).await.unwrap();
    let hit = |c: &x_pal_fake::Call| matches!(c, x_pal_fake::Call::EditAt(p, 3) if p.ends_with("config.toml"));
    assert!(r.fake.calls().iter().any(hit) && r.rec.requests.lock().len() == n);
    assert!(r.page("power").await.errors.is_empty(), "다른 화면에는 보이지 않는다");
    r.a.shutdown();
}

/// FR-SET-066: 문법 오류는 마지막 정상본으로, 값 오류는 그 키만 기본값으로 돈다. 알림은 오류마다 한 번이고
/// 사용자의 파일은 고쳐 쓰지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_066_errors_are_shown_and_announced_once() {
    let r = rig_with("erronce", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    let file = r.dirs.config.join("config.toml");
    let gap = || r.a.config().get("window.gap").and_then(|v| v.as_integer());
    let huds = || r.rec.huds.lock().iter().filter(|h| h.icon == "icon.warning").count();
    let start = huds();
    for (text, line, want) in [("[window]\ngap = 2\nbroken = = \n", "3", 2), ("[window]\ngap = \"넓게\"\n", "2", 0)] {
        let before = huds();
        std::fs::write(&file, text).unwrap();
        for _ in 0..3 {
            r.run("settings.config.reload", json!({}), Origin::Cli).await.unwrap();
        }
        assert_eq!(gap(), Some(want), "{text}");
        assert_eq!(huds(), before + 1, "세 번 읽어도 한 번만 알린다");
        let p = r.page("window").await;
        assert!(p.errors.iter().any(|e| e.contains(&format!("config.toml:{line}"))), "{:?}", p.errors);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    }
    assert_eq!(huds(), start + 2);
    r.a.shutdown();
}

/// FR-SET-053: 항목마다 키를 보이고, "설정 파일에서 보기"는 그 값이 있는 줄을 열고, 항목 하나만 되돌린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_053_reveal_and_reset_one_setting() {
    let cfg = "[window]\n\ngap = 2\n[command]\nactivity_retention_days = 7\n[settings]\nshow_config_keys = true\n";
    let r = rig_with("reveal", with_apps(&[]), Some(cfg)).await;
    let gap = row(&r.page("window").await.sections, "window.gap").clone();
    assert!(gap.show_key && gap.modified, "{gap:?}");
    r.intent(json!({"intent": "reveal_key", "key": "window.gap"})).await;
    let asked = r.rec.requests.lock().last().cloned();
    let Some(ShellRequest::EditFile { path, line: Some(3) }) = asked else { panic!("{asked:?}") };
    assert!(path.ends_with("config.toml"));
    r.intent(json!({"intent": "reset_key", "key": "window.gap"})).await;
    assert!(!row(&r.settings_vm().page.sections, "window.gap").modified);
    let text = r.config_text("config.toml");
    assert!(!text.contains("gap") && text.contains("activity_retention_days = 7"), "{text}");
    r.a.shutdown();
}

/// FR-SET-050: 사이드바는 일반과 권한, 모듈 8개, 자동화·단축키·확장, 나머지 관리 화면을 모두 가진다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_050_sidebar_has_every_section() {
    let r = rig_with("nav", with_apps(&[]), None).await;
    r.page("general").await;
    let nav = r.settings_vm().nav;
    let groups: Vec<Vec<&str>> = nav.iter().fold(vec![vec![]], |mut g, n| {
        if n.group_start {
            g.push(vec![]);
        }
        g.last_mut().unwrap().push(n.id.as_str());
        g
    });
    let modules = ["launcher", "window", "menubar", "archive", "monitor", "power", "input", "capture"];
    assert_eq!(groups[0], ["general", "permissions"]);
    assert_eq!(groups[1], modules);
    assert_eq!(groups[2], ["automation", "keymap", "extensions"]);
    // FR-MNB-007: 첫 화면의 맨 위에서 아이콘이 바뀌는 간격을 고른다.
    let first = r.settings_vm().page;
    let cycle = first.sections[0].rows.iter().find(|r| r.key == "menubar.own.cycle_seconds").unwrap();
    assert!(matches!(cycle.control, ControlVm::Number { min: 0.5, max: 30.0, step: 0.5, .. }), "{cycle:?}");
    assert!(nav.iter().all(|n| !n.icon.is_empty()) && !first.about.is_empty());
    for id in ["general", "permissions", "sync", "updates", "license", "storage", "diagnostics", "about"] {
        assert!(groups[0].contains(&id) || groups[3].contains(&id), "{id}");
        assert!(!r.page(id).await.sections.is_empty(), "{id} 화면이 비었다");
    }
    r.a.shutdown();
}

/// 어느 화면에도 번역되지 않은 키가 보이지 않는다 (FR-SET-120, 122).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_120_every_page_is_translated() {
    for lang in ["ko", "en", "ja"] {
        let cfg = format!("[settings]\nlanguage = \"{lang}\"\n[window]\ngap = 2\n");
        let r = rig_with(&format!("tr-{lang}"), with_apps(&[(RECT_ID, "Rectangle", true)]), Some(&cfg)).await;
        r.page("general").await;
        let nav = r.settings_vm().nav;
        assert!(nav.len() > 10);
        let cat = x_i18n::Catalog::builtin();
        let mut seen = Vec::new();
        for n in &nav {
            r.page(&n.id).await;
            for x in rows(&r.settings_vm().page.sections) {
                assert!(x.key.is_empty() || x.label != x.key, "이름이 없는 설정: {}", x.key);
                if let ControlVm::Choice { options, .. } = &x.control {
                    for (v, l) in options {
                        assert!(!l.starts_with("settings.option"), "{} {v}", x.key);
                    }
                }
            }
            let vm = serde_json::to_value(r.settings_vm()).unwrap();
            strings(&vm, &mut seen, &n.id);
        }
        strings(&serde_json::to_value(r.rec.sheet()).unwrap(), &mut seen, "sheet");
        let shown =
            ["title", "label", "description", "text", "summary", "usage", "disabled_reason", "reason", "options"];
        let raw: std::collections::BTreeSet<_> = seen
            .iter()
            .filter(|(at, _)| shown.contains(&at.as_str()))
            .map(|(_, s)| s.as_str())
            .filter(|s| {
                let dotted = s.contains('.')
                    && !s.contains(' ')
                    && s.chars().all(|c| c.is_ascii_lowercase() || "._-0123456789".contains(c));
                dotted
                    && [
                        "settings.",
                        "setup.",
                        "cmd.",
                        "module.",
                        "keymap.",
                        "license.",
                        "sync.",
                        "update.",
                        "storage.",
                        "arg.",
                        "error.",
                    ]
                    .iter()
                    .any(|p| s.starts_with(p))
                    && !cat.has(x_i18n::Lang::Ko, s)
            })
            .collect();
        assert!(raw.is_empty(), "{lang}: {raw:?}");
        r.a.shutdown();
    }
}

/// 모든 모듈의 설정과 선택지에 두 언어의 이름이 있다.
#[test]
fn fr_set_120_every_setting_has_a_name() {
    let cat = x_i18n::Catalog::builtin();
    let keys = x_agent_core::setting_label_keys();
    assert!(keys.len() > 200, "{}", keys.len());
    for lang in x_i18n::Lang::ALL {
        let missing: Vec<_> = keys.iter().filter(|k| !cat.has(lang, k)).collect();
        assert!(missing.is_empty(), "{lang:?}: {missing:?}");
    }
}

/// 다른 앱이 쓰는 파일은 읽기만 한다. 없는 파일과 모르는 앱은 사유를 준다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_020_import_errors() {
    let r = rig_with("imperr", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    assert!(r.run("settings.import.start", json!({"app": "nope"}), Origin::Cli).await.is_err());
    let f = Path::new("/nonexistent/x.json").display().to_string();
    r.run("settings.import.start", json!({"app": "rectangle", "file": f}), Origin::Cli).await.unwrap();
    let s = r.rec.sheet();
    let all = serde_json::to_string(&s).unwrap();
    assert!(all.contains("파일이 없습니다"), "{all}");
    r.a.shutdown();
}

/// 오류로 내려간 모듈은 이유와 다시 시도를 설정 창과 패널에 보인다 (FR-SET-105).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_105_faulted_module_offers_retry() {
    let r = rig_with("fault", with_apps(&[]), Some("[window]\ngap = 2\n")).await;
    r.a.manager().ensure_loaded("monitor").await.unwrap();
    r.a.manager().fault("monitor", "센서를 읽지 못함".into()).await;
    let page = r.page("monitor").await;
    let a = page.availability.iter().find(|a| a.reason.contains("센서를 읽지 못함")).expect("이유");
    assert_eq!(a.remedy_command.as_deref(), Some("settings.module.enable"));
    let args: serde_json::Value = serde_json::from_str(&a.remedy_args).unwrap();
    r.run("command.panel.toggle", json!({}), Origin::Hotkey).await.unwrap();
    assert!(r.rec.panel_vm().tiles.iter().any(|t| t.id == "notice.fault.monitor"));
    r.run("settings.module.enable", args, Origin::Settings).await.unwrap();
    settle().await;
    assert!(r.page("monitor").await.availability.iter().all(|a| !a.reason.contains("센서를 읽지 못함")));
    r.a.shutdown();
}

/// FR-SET-120: 켜 둔 채 언어를 바꾸면 모듈이 미리 만들어 둔 문구(정렬 카드, 잠자기 방지 시간)도 바뀐다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_120_module_labels_follow_the_language() {
    let r = rig_with("relabel", with_apps(&[]), Some("[window]\nenabled = true\n[power]\nenabled = true\n")).await;
    let labels = || {
        let views = r.rec.views.lock();
        let last = |target: &str| {
            let v = views.iter().rev().find(|(k, v)| k == "actions" && v["target"] == target);
            v.map(|(_, v)| v.to_string()).unwrap_or_default()
        };
        (last("window.align"), last("power.awake"))
    };
    let (align, awake) = labels();
    assert!(align.contains("앞의 앱") && awake.contains("더 보기"), "{align} {awake}");
    r.set("settings.language", "\"en\"").await;
    settle().await;
    let (align, awake) = labels();
    assert!(align.contains("Front app") && awake.contains("More"), "{align} {awake}");
    r.a.shutdown();
}
