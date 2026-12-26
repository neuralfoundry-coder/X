#![allow(clippy::result_large_err)] // x-core CommandError 크기 (lib.rs 주석 참고)
mod common;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use x_core::sampler::Group;
use x_core::store::{Ledger, MemoryStore, StateStore};
use x_core::{
    ArgValue, CommandError, Done, Invocation, ModuleFactory, ModuleInstance, Origin, RecoveryContext, RecoveryReason,
};
use x_i18n::{Catalog, Lang};
use x_mod_power::{PowerModule, SESSION_KEY};
use x_pal::{AppEntry, SystemEvent};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::{StatusItemVm, TileState, TileUpdate};

async fn start_with(
    fake: &Fake,
    config: &str,
    store: Option<Arc<MemoryStore>>,
) -> (Arc<dyn ModuleInstance>, common::TestEnv) {
    let te = common::env(fake.platform(), store);
    let cfg: toml::Value = toml::from_str(config).unwrap();
    let inst = PowerModule.start(common::ctx("power", &te.env, cfg)).await.unwrap();
    (inst, te)
}

async fn start(fake: &Fake, config: &str) -> (Arc<dyn ModuleInstance>, common::TestEnv) {
    start_with(fake, config, None).await
}

async fn run(inst: &Arc<dyn ModuleInstance>, inv: Invocation) -> Result<Done, CommandError> {
    inst.handle(inv).await
}

fn inv(cmd: &str) -> Invocation {
    Invocation::new(cmd, Origin::Hotkey)
}

/// 타이머 콜백이 띄운 작업이 끝날 때까지 양보한다.
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(5)).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

async fn advance(secs: u64) {
    tokio::time::sleep(Duration::from_secs(secs)).await;
    settle().await;
}

fn active(te: &common::TestEnv) -> bool {
    te.env.bus.get("power.awake.active") == Some(json!(true))
}

fn huds(te: &common::TestEnv) -> Vec<String> {
    te.sink.huds.lock().iter().map(|h| h.text.clone()).collect()
}

/// FR-PWR-001, 012, 016: 토글 한 번에 어서션 하나(시스템+디스플레이, 사람이 읽는 사유), 다시 토글하면 사라진다.
#[tokio::test(start_paused = true)]
async fn toggle_acquires_and_releases() {
    let fake = Fake::new(Profile::Macos);
    let (inst, te) = start(&fake, "").await;
    assert_eq!(te.env.scheduler.active(), 0, "요청이 없으면 타이머도 없다");
    let d = run(&inst, inv("power.awake.toggle")).await.unwrap();
    assert_eq!(d.feedback.unwrap().text.key, "power.awake.on");
    let a = fake.active_assertions();
    assert_eq!(a.len(), 1);
    assert!(a[0].0.system && a[0].0.display && a[0].0.screensaver);
    assert_eq!(a[0].1, "X 잠자기 방지 — 무기한");
    assert!(active(&te));
    assert_eq!(te.env.bus.get("power.awake.display"), Some(json!(true)));
    let tiles: Vec<TileUpdate> = serde_json::from_value(te.env.bus.get("ui.tiles.power").unwrap()).unwrap();
    assert_eq!(tiles[0].state, TileState::On);
    assert_eq!(tiles[0].subtitle, "무기한 · 배터리 20% 미만이면 종료");
    assert_eq!(tiles[1].id, "power.battery");
    assert_eq!(tiles[1].subtitle, "배터리 76% · 배터리 사용 중");
    let items: Vec<StatusItemVm> = serde_json::from_value(te.env.bus.get("ui.status.power").unwrap()).unwrap();
    assert!(items.is_empty(), "켜짐은 X 아이콘이 보인다. 아이콘을 하나 더 띄우지 않는다 (FR-PWR-016)");

    run(&inst, inv("power.awake.toggle")).await.unwrap();
    assert!(fake.active_assertions().is_empty());
    assert!(!active(&te));
    let items: Vec<StatusItemVm> = serde_json::from_value(te.env.bus.get("ui.status.power").unwrap()).unwrap();
    assert!(items.is_empty());
    assert!(huds(&te).is_empty(), "사용자가 끈 경우에는 알리지 않는다 (FR-PWR-017)");
    assert!(te.store.get("power", SESSION_KEY).is_none());
}

/// FR-PWR-009: 디스플레이 잠자기 허용이면 시스템만 깨워 둔다. default_duration으로 토글이 기간 세션이 된다.
#[tokio::test(start_paused = true)]
async fn allow_display_sleep_and_default_duration() {
    let fake = Fake::new(Profile::Macos);
    let (inst, te) = start(&fake, "[awake]\nallow_display_sleep = true\ndefault_duration = \"30m\"").await;
    run(&inst, inv("power.awake.toggle")).await.unwrap();
    let a = fake.active_assertions();
    assert!(a[0].0.system && !a[0].0.display);
    assert_eq!(te.env.bus.get("power.awake.display"), Some(json!(false)));
    advance(30 * 60 + 1).await;
    assert!(fake.active_assertions().is_empty());
}

/// FR-PWR-002, 017: 기간 세션은 시간이 지나면 끝나고 사유를 알린다. 저장된 세션도 지운다.
#[tokio::test(start_paused = true)]
async fn duration_session_expires() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.on_ac = Some(true));
    let (inst, te) = start(&fake, "").await;
    let d = run(&inst, inv("power.awake.start").with_arg("duration", ArgValue::Int(7200))).await.unwrap();
    assert_eq!(d.feedback.as_ref().unwrap().text.key, "power.awake.on");
    assert!(te.store.get("power", SESSION_KEY).is_some());
    let tiles: Vec<TileUpdate> = serde_json::from_value(te.env.bus.get("ui.tiles.power").unwrap()).unwrap();
    assert_eq!(tiles[0].subtitle, "2시간 남음 · 배터리 20% 미만이면 종료");
    assert_eq!(te.env.scheduler.active(), 1, "만료용 일회성 타이머 하나 (§10)");
    advance(7190).await;
    assert_eq!(fake.active_assertions().len(), 1);
    advance(15).await;
    assert!(fake.active_assertions().is_empty());
    assert!(!active(&te));
    assert_eq!(huds(&te), vec!["잠자기 방지가 정한 시간이 되어 끝났습니다".to_string()]);
    assert!(te.store.get("power", SESSION_KEY).is_none());
    assert_eq!(te.env.scheduler.active(), 0);
}

/// FR-PWR-003: 시각 세션은 다음에 오는 그 시각에 끝난다.
#[tokio::test(start_paused = true)]
async fn until_session_deadline_within_a_day() {
    let fake = Fake::new(Profile::Macos);
    let (inst, _te) = start(&fake, "").await;
    let d = run(&inst, inv("power.awake.start").with_arg("until", ArgValue::Str("07:00".into()))).await.unwrap();
    let deadline = d.result.unwrap()["deadline"].as_i64().unwrap();
    let now = x_core::unix_now();
    assert!(deadline > now && deadline <= now + 25 * 3600);
    let a = fake.active_assertions();
    assert_eq!(a[0].1, "X 잠자기 방지 — 07:00까지");
}

/// FR-PWR-014: 연장·단축과 그 되돌리기. 끝 시각이 지나도록 줄이면 끝난다.
#[tokio::test(start_paused = true)]
async fn extend_and_shorten() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.on_ac = Some(true));
    let (inst, te) = start(&fake, "").await;
    assert!(matches!(
        run(&inst, inv("power.awake.extend").with_arg("duration", ArgValue::Int(60))).await,
        Err(CommandError::Failed { .. })
    ));
    let d = run(&inst, inv("power.awake.start").with_arg("duration", ArgValue::Int(3600))).await.unwrap();
    let first = d.result.unwrap()["deadline"].as_i64().unwrap();
    let e = run(&inst, inv("power.awake.extend").with_arg("duration", ArgValue::Int(1800))).await.unwrap();
    assert_eq!(e.result.as_ref().unwrap()["deadline"].as_i64().unwrap(), first + 1800);
    assert_eq!(fake.active_assertions().len(), 1, "사유를 바꿔도 어서션은 하나");
    (e.undo.unwrap().run)().await.unwrap();
    let saved = te.store.get("power", SESSION_KEY).unwrap();
    assert_eq!(saved["deadline"].as_i64().unwrap(), first);
    // 1시간 지나면 원래대로 끝난다(되돌리기가 타이머도 되돌렸다).
    advance(3605).await;
    assert!(fake.active_assertions().is_empty());

    run(&inst, inv("power.awake.start").with_arg("duration", ArgValue::Int(3600))).await.unwrap();
    run(&inst, inv("power.awake.extend").with_arg("duration", ArgValue::Int(-7200))).await.unwrap();
    assert!(fake.active_assertions().is_empty());
    assert!(!active(&te));
}

/// FR-PWR-013, §9: 사용자 세션과 규칙 소유 요청의 합집합. 한쪽을 끝내도 다른 쪽은 남는다.
#[tokio::test(start_paused = true)]
async fn rule_and_user_union() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.on_ac = Some(true));
    let (inst, te) = start(&fake, "").await;
    let rule = run(
        &inst,
        Invocation::new("power.awake.start", Origin::Rule("desk".into())).with_arg("display", ArgValue::Bool(false)),
    )
    .await
    .unwrap();
    let a = fake.active_assertions();
    assert_eq!(a.len(), 1);
    assert!(!a[0].0.display);
    assert!(te.store.get("power", SESSION_KEY).is_none(), "규칙 소유 요청은 저장하지 않는다");

    let user = run(&inst, Invocation::new("power.awake.start", Origin::Palette)).await.unwrap();
    let a = fake.active_assertions();
    assert_eq!(a.len(), 1, "합집합을 어서션 하나로 반영한다");
    assert!(a[0].0.display);

    // 규칙이 끝나도(소유자 단위 되돌리기) 사용자 세션은 남는다.
    (rule.undo.unwrap().run)().await.unwrap();
    assert_eq!(fake.active_assertions().len(), 1);
    assert!(active(&te));

    // 반대로: 규칙 요청만 남기고 사용자 세션을 되돌린다.
    let rule2 = run(&inst, Invocation::new("power.awake.start", Origin::Rule("desk".into()))).await.unwrap();
    (user.undo.unwrap().run)().await.unwrap();
    assert_eq!(fake.active_assertions().len(), 1);
    let tiles: Vec<TileUpdate> = serde_json::from_value(te.env.bus.get("ui.tiles.power").unwrap()).unwrap();
    assert_eq!(tiles[0].subtitle, "규칙 desk · 배터리 20% 미만이면 종료");
    (rule2.undo.unwrap().run)().await.unwrap();
    assert!(fake.active_assertions().is_empty());
}

/// FR-PWR-006, 017: 배터리 전원에서 하한 미만이면 사용자 세션을 끝내고 사유를 알린다.
/// 규칙 소유 요청은 끝내지 않고 하한 미만인 동안 보류한다.
#[tokio::test(start_paused = true)]
async fn battery_threshold_ends_user_and_holds_rule() {
    let fake = Fake::new(Profile::Macos);
    let (inst, te) = start(&fake, "").await;
    run(&inst, inv("power.awake.toggle")).await.unwrap();
    run(&inst, Invocation::new("power.awake.start", Origin::Rule("r".into()))).await.unwrap();
    assert_eq!(fake.active_assertions().len(), 1);
    fake.with(|w| w.battery.percent = Some(15.0));
    advance(61).await;
    assert_eq!(huds(&te), vec!["배터리가 15%로 내려가 잠자기 방지를 끝냈습니다".to_string()]);
    assert!(fake.active_assertions().is_empty(), "규칙 요청은 보류 중");
    assert!(te.store.get("power", SESSION_KEY).is_none());
    let tiles: Vec<TileUpdate> = serde_json::from_value(te.env.bus.get("ui.tiles.power").unwrap()).unwrap();
    assert_eq!(tiles[0].subtitle, "배터리 부족으로 보류 중");
    // 전원을 연결하면 보류가 풀린다.
    fake.with(|w| w.on_ac = Some(true));
    fake.emit_system(SystemEvent::PowerSourceChanged { on_ac: true });
    settle().await;
    assert_eq!(fake.active_assertions().len(), 1);
}

/// FR-PWR-006: 시작할 때 이미 하한 미만이면 바로 끝낸다. min-battery=0이면 하한을 끈다.
#[tokio::test(start_paused = true)]
async fn min_battery_argument() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.battery.percent = Some(10.0));
    let (inst, _te) = start(&fake, "").await;
    run(&inst, inv("power.awake.start").with_arg("min-battery", ArgValue::Int(0))).await.unwrap();
    advance(120).await;
    assert_eq!(fake.active_assertions().len(), 1);
    // 시작하자마자 끝날 세션은 켜졌다고 하지 않고 이유를 준다. 돌던 세션은 그대로다.
    let e = run(&inst, inv("power.awake.start")).await.unwrap_err();
    assert_eq!(e.message().key, "power.awake.battery_low");
    assert_eq!(fake.active_assertions().len(), 1);
    run(&inst, inv("power.awake.toggle")).await.unwrap();
    assert!(run(&inst, inv("power.awake.toggle")).await.is_err());
    assert!(fake.active_assertions().is_empty());
}

/// FR-PWR-006, 013: 하한은 요청마다 따로 본다. 규칙 하나가 하한 미만이어도 하한을 끈 규칙은 계속 돈다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_006_threshold_is_per_request() {
    let fake = Fake::new(Profile::Macos);
    let (inst, te) = start(&fake, "").await;
    let rule = |id: &str, min, display| {
        Invocation::new("power.awake.start", Origin::Rule(id.into()))
            .with_arg("min-battery", ArgValue::Int(min))
            .with_arg("display", ArgValue::Bool(display))
    };
    run(&inst, rule("low", 50, true)).await.unwrap();
    run(&inst, rule("always", 0, false)).await.unwrap();
    fake.with(|w| w.battery.percent = Some(30.0));
    advance(61).await;
    let a = fake.active_assertions();
    assert_eq!(a.len(), 1);
    assert!(!a[0].0.display, "보류된 요청의 옵션은 빠진다");
    let tiles: Vec<TileUpdate> = serde_json::from_value(te.env.bus.get("ui.tiles.power").unwrap()).unwrap();
    assert!(tiles[0].subtitle.starts_with("규칙 always"), "{}", tiles[0].subtitle);
    fake.with(|w| w.battery.percent = Some(60.0));
    advance(61).await;
    assert!(fake.active_assertions()[0].0.display);
}

/// FR-PWR-013: 규칙 소유 요청은 액션마다 하나다. 같은 액션을 다시 실행하면 쌓이지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_013_one_request_per_rule_action() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.on_ac = Some(true));
    let (inst, _te) = start(&fake, "").await;
    let act = |display| {
        Invocation::new("power.awake.start", Origin::Rule("r".into())).with_arg("display", ArgValue::Bool(display))
    };
    run(&inst, act(false)).await.unwrap();
    run(&inst, act(true)).await.unwrap();
    let last = run(&inst, act(true)).await.unwrap();
    assert!(fake.active_assertions()[0].0.display);
    (last.undo.unwrap().run)().await.unwrap();
    assert!(!fake.active_assertions()[0].0.display, "다른 액션의 요청은 남고, 같은 액션은 하나뿐이다");
}

/// FR-PWR-005, 007, 008: 충전 세션은 전원 분리 시, end_on_battery는 배터리 전환 시, 덮개가 닫히면 끝난다.
#[tokio::test(start_paused = true)]
async fn power_source_and_lid_end_sessions() {
    let fake = Fake::new(Profile::Macos);
    let (inst, te) = start(&fake, "").await;
    // 어댑터가 없으면 충전 세션을 시작하지 않는다.
    let r = run(&inst, inv("power.awake.start").with_arg("while-charging", ArgValue::Bool(true))).await;
    assert!(matches!(r, Err(CommandError::Failed { reason }) if reason.key == "power.awake.not_charging"));

    fake.with(|w| w.on_ac = Some(true));
    fake.emit_system(SystemEvent::PowerSourceChanged { on_ac: true });
    settle().await;
    run(&inst, inv("power.awake.start").with_arg("while-charging", ArgValue::Bool(true))).await.unwrap();
    fake.with(|w| w.on_ac = Some(false));
    fake.emit_system(SystemEvent::PowerSourceChanged { on_ac: false });
    settle().await;
    assert!(fake.active_assertions().is_empty());
    assert!(huds(&te).last().unwrap().contains("분리"));

    run(&inst, inv("power.awake.toggle")).await.unwrap();
    fake.emit_system(SystemEvent::LidChanged { closed: true });
    settle().await;
    assert!(fake.active_assertions().is_empty());
    assert!(huds(&te).last().unwrap().contains("덮개"));
}

/// FR-PWR-007: end_on_battery를 켜면 배터리 전환 즉시 끝낸다.
#[tokio::test(start_paused = true)]
async fn end_on_battery() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.on_ac = Some(true));
    let (inst, _te) = start(&fake, "[awake]\nend_on_battery = true").await;
    run(&inst, inv("power.awake.toggle")).await.unwrap();
    fake.emit_system(SystemEvent::PowerSourceChanged { on_ac: false });
    settle().await;
    assert!(fake.active_assertions().is_empty());
}

/// FR-PWR-004: 앱 세션은 앱이 모두 끝나면 끝나고, 시작 시 실행 중이 아니면 시작하지 않는다.
#[tokio::test(start_paused = true)]
async fn while_app_session() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| {
        w.on_ac = Some(true);
        w.apps = vec![AppEntry {
            id: "com.apple.dt.Xcode".into(),
            name: "Xcode".into(),
            localized_names: vec![],
            path: "/Applications/Xcode.app".into(),
            running: true,
        }];
    });
    let (inst, te) = start(&fake, "").await;
    let r = run(
        &inst,
        inv("power.awake.start").with_arg("while-app", ArgValue::List(vec![ArgValue::Str("Safari".into())])),
    )
    .await;
    assert!(matches!(r, Err(CommandError::Failed { reason }) if reason.key == "power.awake.app_not_running"));
    run(&inst, inv("power.awake.start").with_arg("while-app", ArgValue::List(vec![ArgValue::Str("xcode".into())])))
        .await
        .unwrap();
    assert_eq!(fake.active_assertions()[0].1, "X 잠자기 방지 — xcode 실행 중");
    advance(25).await;
    assert_eq!(fake.active_assertions().len(), 1);
    fake.with(|w| w.apps[0].running = false);
    advance(11).await;
    assert!(fake.active_assertions().is_empty());
    assert!(huds(&te).last().unwrap().contains("종료"));
    assert_eq!(te.env.scheduler.active(), 0);
}

/// FR-PWR-018: 재시작하면 사용자 세션을 남은 조건 그대로 복구한다.
#[tokio::test(start_paused = true)]
async fn session_restored_after_restart() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.on_ac = Some(true));
    let store = Arc::new(MemoryStore::default());
    let (a, _te) = start_with(&fake, "", Some(store.clone())).await;
    let d = run(&a, inv("power.awake.start").with_arg("duration", ArgValue::Int(7200))).await.unwrap();
    let deadline = d.result.unwrap()["deadline"].as_i64().unwrap();
    a.stop().await;
    assert!(fake.active_assertions().is_empty());
    assert!(store.get("power", SESSION_KEY).is_some(), "멈춰도 세션 기록은 남는다");

    let (b, te2) = start_with(&fake, "", Some(store.clone())).await;
    assert_eq!(fake.active_assertions().len(), 1);
    assert!(active(&te2));
    assert_eq!(store.get("power", SESSION_KEY).unwrap()["deadline"].as_i64().unwrap(), deadline);
    run(&b, inv("power.awake.stop")).await.unwrap();
    assert!(store.get("power", SESSION_KEY).is_none());

    // 이미 지난 세션은 복구하지 않는다.
    store.set(
        "power",
        SESSION_KEY,
        json!({
            "owner": {"kind": "user"}, "started": 0, "deadline": 10, "display": true, "min_battery": 20
        }),
    );
    let (_c, te3) = start_with(&fake, "", Some(store.clone())).await;
    assert!(!active(&te3));
    assert!(store.get("power", SESSION_KEY).is_none());
}

/// FR-PWR-010: 화면 보호기 방지는 디스플레이를 켜 두는 세션에만 걸리고 끌 수 있다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_010_screensaver_follows_display_and_setting() {
    for (cfg, want) in
        [("", true), ("[awake]\nprevent_screensaver = false", false), ("[awake]\nallow_display_sleep = true", false)]
    {
        let fake = Fake::new(Profile::Macos);
        let (inst, _te) = start(&fake, cfg).await;
        run(&inst, inv("power.awake.toggle")).await.unwrap();
        assert_eq!(fake.active_assertions()[0].0.screensaver, want, "{cfg}");
    }
}

/// FR-PWR-008: 덮개가 닫히면 끝나고 다시 열어도 돌아오지 않는다. 끄면 남는다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_008_lid_close_ends_for_good() {
    let fake = Fake::new(Profile::Macos);
    let (inst, te) = start(&fake, "").await;
    run(&inst, inv("power.awake.toggle")).await.unwrap();
    for closed in [true, false] {
        fake.emit_system(SystemEvent::LidChanged { closed });
        settle().await;
        assert!(fake.active_assertions().is_empty());
    }
    assert!(te.store.get("power", SESSION_KEY).is_none());
    let (inst, _te) = start(&fake, "[awake]\nend_on_lid_close = false").await;
    run(&inst, inv("power.awake.toggle")).await.unwrap();
    fake.emit_system(SystemEvent::LidChanged { closed: true });
    settle().await;
    assert_eq!(fake.active_assertions().len(), 1);
}

/// FR-PWR-011: 허용하고 백엔드가 있을 때만 적용한다. 배터리로 바뀌면 풀고, 끝나면 되돌린다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_011_closed_lid_mode() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.on_ac = Some(true));
    let lid = || inv("power.awake.start").with_arg("closed-lid", ArgValue::Bool(true));
    let (inst, _te) = start(&fake, "").await;
    let d = run(&inst, lid()).await.unwrap();
    assert_eq!(d.result.unwrap()["notes"], json!(["power.awake.closed_lid_not_allowed"]));
    let (inst, _te) = start(&fake, "[awake]\nclosed_lid_allowed = true").await;
    let d = run(&inst, lid()).await.unwrap();
    assert_eq!(d.result.unwrap()["notes"], json!(["power.awake.closed_lid_unavailable"]), "헬퍼가 없다");

    fake.with(|w| w.charge.lid = true);
    let (inst, te) = start(&fake, "[awake]\nclosed_lid_allowed = true").await;
    let d = run(&inst, lid()).await.unwrap();
    assert_eq!(d.result.unwrap()["closed_lid"], json!(true));
    assert!(fake.with(|w| w.charge.lid_awake));
    assert_eq!(te.env.bus.get("power.awake.closed-lid"), Some(json!(true)));
    assert_eq!(te.store.entries("power").len(), 1, "바꾸기 전에 장부에 적는다");
    fake.emit_system(SystemEvent::LidChanged { closed: true });
    settle().await;
    assert!(active(&te), "덮개 닫힘 모드 세션은 끝나지 않는다");
    fake.emit_system(SystemEvent::PowerSourceChanged { on_ac: false });
    settle().await;
    assert!(!fake.with(|w| w.charge.lid_awake), "배터리로 바뀌면 모드를 푼다");
    assert!(te.store.entries("power").is_empty());
}

/// FR-PWR-011: 비정상 종료 뒤 장부를 보고 덮개 설정을 되돌린다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_011_recover_turns_lid_mode_off() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| {
        w.charge.lid = true;
        w.charge.lid_awake = true;
    });
    let store = Arc::new(MemoryStore::default());
    store.record("power", x_mod_power::LEDGER_LID, json!(false)).unwrap();
    let rc =
        RecoveryContext { module: "power", platform: fake.platform(), ledger: store.clone(), state: store.clone() };
    PowerModule.recover(rc, RecoveryReason::CrashRestart).await.unwrap();
    assert!(!fake.with(|w| w.charge.lid_awake));
    assert!(store.entries("power").is_empty());
}

/// FR-PWR-015: 빠른 선택은 설정을 따르고 타일 아래와 "더 보기" 화면에 같은 목록으로 나온다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_015_presets_on_tile_and_sheet() {
    let fake = Fake::new(Profile::Macos);
    let (inst, te) = start(&fake, "[awake]\npresets = [\"10m\", \"3h\"]").await;
    let items = te.sink.last("actions").unwrap()["items"].as_array().unwrap().clone();
    let labels: Vec<&str> = items.iter().map(|i| i["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["10분", "3시간", "더 보기"]);
    assert_eq!(items[0]["args_json"], json!("{\"duration\":600}"));
    assert_eq!(te.env.bus.get("power.awake.presets"), Some(json!([600, 10800])));

    let view = |id: &str, value: &str| {
        inv("power.view.intent")
            .with_arg("sheet", ArgValue::Str("power.awake".into()))
            .with_arg("id", ArgValue::Str(id.into()))
            .with_arg("value", ArgValue::Str(value.into()))
    };
    run(&inst, view("open", "")).await.unwrap();
    settle().await;
    run(&inst, view("opt:display", "false")).await.unwrap();
    run(&inst, view("opt:battery", "0")).await.unwrap();
    run(&inst, view("preset:600", "")).await.unwrap();
    settle().await;
    let a = fake.active_assertions();
    assert!(!a[0].0.display, "고른 옵션이 이번 세션에 적용된다");
    let vm = te.sink.last("sheet").unwrap();
    let tab = vm["tabs"].as_array().unwrap().iter().find(|t| t["id"] == "preset:600").unwrap();
    assert_eq!(tab["selected"], json!(true));
    assert_eq!(vm["value"], json!("10분 남음"));
    run(&inst, view("close", "")).await.unwrap();
    assert_eq!(te.sink.last("sheet").unwrap()["visible"], json!(false));
    assert!(run(&inst, view("nope", "")).await.is_err());
    let cli = Invocation::new("power.view.intent", Origin::Cli).with_arg("id", ArgValue::Str("consent".into()));
    assert!(run(&inst, cli).await.is_err(), "화면 밖에서 동의를 대신할 수 없다");
}

/// FR-PWR-017: 화면이 꺼져 있었으면 HUD 대신 알림 센터로 알린다. 보낼 수 없으면 HUD다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_017_notification_when_display_was_off() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.on_ac = Some(true));
    let (inst, te) = start(&fake, "").await;
    fake.emit_system(SystemEvent::DisplaysAsleep(true));
    settle().await;
    run(&inst, inv("power.awake.start").with_arg("duration", ArgValue::Int(60))).await.unwrap();
    advance(61).await;
    assert!(huds(&te).is_empty());
    assert_eq!(fake.notifications().last().unwrap().body, "잠자기 방지가 정한 시간이 되어 끝났습니다");
    run(&inst, inv("power.awake.start").with_arg("duration", ArgValue::Int(60))).await.unwrap();
    fake.with(|w| w.fail_next.insert("notifications", x_pal::PalError::Timeout));
    advance(61).await;
    assert_eq!(huds(&te).len(), 1);
}

/// FR-PWR-019: 켜 두면 세션 동안만, 사용자가 쉬고 있을 때만 포인터를 움직인다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_019_keep_active_nudges_only_when_idle() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.on_ac = Some(true));
    let nudges = || fake.with(|w| w.nudges);
    let (inst, te) = start(&fake, "[awake]\nkeep_active = true\nkeep_active_interval = \"60s\"").await;
    fake.with(|w| w.idle_seconds = 500.0);
    advance(200).await;
    assert_eq!(nudges(), 0, "세션이 없으면 아무것도 하지 않는다");
    run(&inst, inv("power.awake.toggle")).await.unwrap();
    advance(61).await;
    assert_eq!(nudges(), 1);
    fake.with(|w| w.idle_seconds = 2.0);
    advance(120).await;
    assert_eq!(nudges(), 1, "입력 중이면 건너뛴다");
    run(&inst, inv("power.awake.toggle")).await.unwrap();
    assert_eq!(te.env.scheduler.active(), 0);
}

/// FR-PWR-019: 권한이 없어 움직이지 못하면 세션마다 한 번 알리고 권한 화면으로 안내한다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_019_missing_permission_is_told_once() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| {
        w.on_ac = Some(true);
        w.idle_seconds = 500.0;
        let need = x_pal::Remedy::GrantPermission(x_pal::Permission::Accessibility);
        w.caps.insert("nudge", x_pal::Capability::blocked("pal.power.nudge_accessibility", need));
    });
    let (inst, te) = start(&fake, "[awake]\nkeep_active = true\nkeep_active_interval = \"60s\"").await;
    run(&inst, inv("power.awake.toggle")).await.unwrap();
    advance(300).await;
    let huds = te.sink.huds.lock().clone();
    assert_eq!(huds.len(), 1);
    assert_eq!(huds[0].action.as_ref().unwrap().command, "settings.permissions.show");
}

/// FR-PWR-033, 034: 배터리는 공유 샘플러로만 읽는다. 볼 이유가 없으면 읽지 않고, 화면이 열리면 5초다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_034_battery_demand_follows_need() {
    let fake = Fake::new(Profile::Macos);
    let (inst, te) = start(&fake, "").await;
    let rate = || te.env.sampler().effective().get(&Group::Battery).map(|d| d.as_secs());
    assert_eq!(rate(), None);
    run(&inst, inv("power.awake.toggle")).await.unwrap();
    assert_eq!(rate(), Some(60));
    run(&inst, inv("power.battery.show")).await.unwrap();
    assert_eq!(rate(), Some(5));
    let before = te.env.sampler().reads()[&Group::Battery];
    advance(50).await;
    assert_eq!(te.env.sampler().reads()[&Group::Battery] - before, 10, "전원 모듈이 따로 읽지 않는다");
    let close = inv("power.view.intent").with_arg("id", ArgValue::Str("close".into()));
    run(&inst, close).await.unwrap();
    assert_eq!(rate(), Some(60));
    // 전원 연결은 주기를 기다리지 않는다.
    fake.with(|w| {
        w.on_ac = Some(true);
        w.battery.charging = Some(true);
    });
    fake.emit_system(SystemEvent::PowerSourceChanged { on_ac: true });
    settle().await;
    assert_eq!(rate(), None, "어댑터에 꽂혀 있으면 하한을 볼 이유가 없다");
}

/// FR-PWR-030, 031, 032: 배터리 화면. 기기가 주지 않는 값은 "—"다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_032_battery_sheet_shows_missing_values_as_dash() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| {
        w.battery.time_to_empty_min = Some(150);
        w.battery.temperature_c = None;
        w.battery.adapter_watts = None;
        w.battery.power_watts = Some(12.34);
        w.battery.condition = Some(x_pal::BatteryCondition::ServiceRecommended);
    });
    let (inst, te) = start(&fake, "").await;
    let d = run(&inst, inv("power.battery.show")).await.unwrap();
    assert!(d.feedback.is_none(), "화면이 답이다");
    let r = d.result.unwrap();
    assert_eq!((&r["percent"], &r["status"], &r["cycle_count"]), (&json!(76.0), &json!("discharging"), &json!(120)));
    let vm = te.sink.last("sheet").unwrap();
    let row = |id: &str| {
        let rows = vm["sections"].as_array().unwrap().iter().flat_map(|s| s["rows"].as_array().unwrap());
        rows.clone().find(|r| r["id"] == id).unwrap_or_else(|| panic!("{id}")).clone()
    };
    assert_eq!(vm["value"], json!("76%"));
    assert_eq!(row("time_left")["value"], json!("2시간 30분"));
    assert_eq!(row("power")["value"], json!("12.3 W"));
    assert_eq!(row("temperature")["value"], json!("—"));
    assert_eq!(row("adapter")["value"], json!("—"));
    assert_eq!(row("cycles")["value"], json!("120"));
    assert_eq!(row("condition")["value"], json!("서비스 권장"));
    // 명령줄에는 글로 답한다.
    let d = run(&inst, Invocation::new("power.battery.show", Origin::Cli)).await.unwrap();
    assert_eq!(d.feedback.unwrap().text.key, "power.battery.summary.discharging");
}

/// FR-PWR-036: 배터리가 없으면 커맨드를 숨기고 잠자기 방지는 그대로 동작한다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_036_no_battery_hides_battery_parts() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.battery.present = false);
    let (inst, te) = start(&fake, "[charge]\nenabled = true").await;
    settle().await;
    let hidden: Vec<String> = serde_json::from_value(te.env.bus.get("command.absent.power").unwrap()).unwrap();
    assert!(hidden.contains(&"power.battery.show".to_string()) && hidden.contains(&"power.charge.top-up".to_string()));
    assert!(!hidden.iter().any(|c| c.starts_with("power.awake")));
    for c in ["power.battery.show", "power.charge.top-up"] {
        assert!(matches!(run(&inst, inv(c)).await, Err(CommandError::Unavailable { reason, .. })
            if reason.key == "power.battery.none"));
    }
    run(&inst, inv("power.awake.toggle")).await.unwrap();
    assert_eq!(fake.active_assertions().len(), 1);
    let tiles: Vec<TileUpdate> = serde_json::from_value(te.env.bus.get("ui.tiles.power").unwrap()).unwrap();
    assert_eq!(tiles.len(), 1);
}

/// 매니페스트: §5 커맨드 전체, 문구 키(ko·en), 충전 커맨드 위험도.
#[test]
fn manifest_is_complete_and_localized() {
    let m = PowerModule.manifest();
    assert_eq!(m.commands.len(), 13, "§5의 12개와 화면 의도");
    let cat = Catalog::builtin();
    for c in m.commands.iter().filter(|c| !c.hidden) {
        for lang in Lang::ALL {
            assert!(cat.has(lang, &c.title.key), "{lang:?} {}", c.title.key);
            assert!(cat.has(lang, &c.description.key), "{lang:?} {}", c.description.key);
            for a in &c.args {
                assert!(cat.has(lang, &a.label.key), "{lang:?} {}", a.label.key);
            }
        }
        if c.id.as_str().starts_with("power.charge.") {
            assert_eq!(c.risk, x_core::Risk::Privileged);
        } else {
            assert_eq!(c.risk, x_core::Risk::Safe);
        }
    }
    assert!(cat.has(Lang::Ko, "module.power.title") && cat.has(Lang::En, "module.power.title"));
}

/// FR-PWR-016: 패널이 열려 있는 동안만 남은 시간이 갱신되고, 모듈이 내려가면 상태가 비워진다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_016_remaining_refreshes_while_panel_open() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.on_ac = Some(true));
    let (inst, te) = start(&fake, "").await;
    run(&inst, inv("power.awake.start").with_arg("duration", ArgValue::Int(7200))).await.unwrap();
    let subtitle = || {
        let t: Vec<TileUpdate> = serde_json::from_value(te.env.bus.get("ui.tiles.power").unwrap()).unwrap();
        t[0].subtitle.clone()
    };
    let before = subtitle();
    te.env.bus.set("ui.panel.visible", json!(true));
    advance(1).await;
    assert_eq!(te.env.scheduler.active(), 3, "만료, 남은 시간 갱신, 공유 샘플러");
    advance(3600).await;
    assert_ne!(subtitle(), before);
    te.env.bus.set("ui.panel.visible", json!(false));
    advance(1).await;
    assert_eq!(te.env.scheduler.active(), 1, "닫으면 만료 타이머만 남는다");
    inst.stop().await;
    assert_eq!(te.env.bus.get("power.awake.active"), Some(json!(false)));
    assert_eq!(te.env.bus.get("ui.tiles.power"), Some(json!([])));
}

/// 남은 시간을 글자로 보이기로 했을 때만 메뉴바에 글자 항목을 더한다 (FR-PWR-016).
#[tokio::test(start_paused = true)]
async fn fr_pwr_016_status_item_only_for_remaining_text() {
    for (config, want) in [("", 0), ("show_remaining = true", 1)] {
        let fake = Fake::new(Profile::Macos);
        let (inst, te) = start(&fake, &format!("[awake]\n{config}\n")).await;
        run(&inst, inv("power.awake.start").with_arg("duration", ArgValue::Int(7200))).await.unwrap();
        let items: Vec<StatusItemVm> = serde_json::from_value(te.env.bus.get("ui.status.power").unwrap()).unwrap();
        assert_eq!(items.len(), want, "{config}");
        assert!(items.iter().all(|i| !i.text.is_empty()));
        inst.stop().await;
    }
}

/// OS가 거절하면 켜졌다고 하지 않는다. 다음 시도는 정상 동작한다 (FR-PWR-012).
#[tokio::test(start_paused = true)]
async fn fr_pwr_012_refused_assertion_is_an_error() {
    let fake = Fake::new(Profile::Macos);
    let (inst, te) = start(&fake, "").await;
    for cmd in ["power.awake.start", "power.awake.toggle"] {
        fake.fail_next("power", x_pal::PalError::Os("시험".into()));
        let r = run(&inst, inv(cmd)).await;
        assert!(matches!(r, Err(CommandError::Failed { .. })), "{cmd}");
        settle().await;
        assert!(!active(&te), "{cmd}");
        run(&inst, inv(cmd)).await.unwrap();
        settle().await;
        assert!(active(&te), "{cmd}");
        run(&inst, inv("power.awake.stop")).await.unwrap();
        settle().await;
    }
}

/// 팔레트의 기간 인자 후보는 설정의 빠른 선택 목록이고, 설정을 바꾸면 따라간다 (FR-PWR-015).
#[tokio::test(start_paused = true)]
async fn fr_pwr_015_palette_duration_candidates() {
    let fake = Fake::new(Profile::Macos);
    let (inst, te) = start(&fake, "[awake]\npresets = [\"10m\", \"90m\"]").await;
    let list = || te.env.bus.get(x_mod_power::ARGS_SIGNAL).unwrap();
    assert_eq!(list()[0]["value"], json!("600s"));
    assert_eq!(list()[1]["value"], json!("5400s"));
    assert_eq!(list()[1]["label"], json!("1시간 30분"));
    let kind = x_core::ArgKind::Duration;
    assert_eq!(x_core::args::parse_value(&kind, "5400s"), Some(ArgValue::Int(5400)), "그대로 인자가 된다");
    let cfg: toml::Value = toml::from_str("[awake]\npresets = [\"2h\"]").unwrap();
    inst.on_config_changed(&cfg).await.unwrap();
    assert_eq!(list().as_array().unwrap().len(), 1);
    inst.stop().await;
    assert_eq!(list(), json!([]));
}
