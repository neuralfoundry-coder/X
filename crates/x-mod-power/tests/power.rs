#![allow(clippy::result_large_err)] // x-core CommandError 크기 (lib.rs 주석 참고)
mod common;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use x_core::store::{MemoryStore, StateStore};
use x_core::{ArgValue, CommandError, Done, Invocation, ModuleFactory, ModuleInstance, Origin};
use x_i18n::{Catalog, Lang};
use x_mod_power::{PowerModule, SESSION_KEY};
use x_pal::{AppEntry, SystemEvent};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::{StatusItemVm, TileState, TileVm};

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
    assert!(a[0].0.system && a[0].0.display);
    assert_eq!(a[0].1, "X 잠자기 방지 — 무기한");
    assert!(active(&te));
    assert_eq!(te.env.bus.get("power.awake.display"), Some(json!(true)));
    let tiles: Vec<TileVm> = serde_json::from_value(te.env.bus.get("ui.tiles.power").unwrap()).unwrap();
    assert_eq!(tiles[0].state, TileState::On);
    assert_eq!(tiles[0].subtitle, "무기한");
    assert_eq!(tiles[1].id, "power.battery");
    assert_eq!(tiles[1].subtitle, "배터리 76% · 배터리 사용 중");
    let items: Vec<StatusItemVm> = serde_json::from_value(te.env.bus.get("ui.status.power").unwrap()).unwrap();
    assert_eq!(items.len(), 1);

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
    let tiles: Vec<TileVm> = serde_json::from_value(te.env.bus.get("ui.tiles.power").unwrap()).unwrap();
    assert_eq!(tiles[0].subtitle, "2시간 남음");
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
    let tiles: Vec<TileVm> = serde_json::from_value(te.env.bus.get("ui.tiles.power").unwrap()).unwrap();
    assert_eq!(tiles[0].subtitle, "규칙 desk");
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
    let tiles: Vec<TileVm> = serde_json::from_value(te.env.bus.get("ui.tiles.power").unwrap()).unwrap();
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
    run(&inst, inv("power.awake.start")).await.unwrap();
    assert!(fake.active_assertions().is_empty());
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

/// §5: 충전 커맨드는 헬퍼가 준비될 때까지 Unavailable. 배터리 정보는 결과와 피드백을 돌려준다.
#[tokio::test(start_paused = true)]
async fn charge_pending_and_battery_show() {
    let fake = Fake::new(Profile::Macos);
    let (inst, _te) = start(&fake, "").await;
    for c in ["power.charge.set-limit", "power.charge.top-up", "power.charge.restore-default"] {
        match run(&inst, inv(c)).await {
            Err(CommandError::Unavailable { reason, .. }) => {
                assert_eq!(reason.key, "power.charge.pending")
            }
            other => panic!("{c}: {other:?}"),
        }
    }
    let d = run(&inst, inv("power.battery.show")).await.unwrap();
    let r = d.result.unwrap();
    assert_eq!(r["percent"], json!(76.0));
    assert_eq!(r["status"], json!("discharging"));
    assert_eq!(r["cycle_count"], json!(120));
    assert_eq!(d.feedback.unwrap().text.key, "power.battery.summary.discharging");

    fake.with(|w| w.battery.present = false);
    assert!(matches!(run(&inst, inv("power.battery.show")).await, Err(CommandError::Unavailable { .. })));
}

/// 매니페스트: §5 커맨드 전체, 문구 키(ko·en), 충전 커맨드 위험도.
#[test]
fn manifest_is_complete_and_localized() {
    let m = PowerModule.manifest();
    assert_eq!(m.commands.len(), 11);
    let cat = Catalog::builtin();
    for c in &m.commands {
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
        let t: Vec<TileVm> = serde_json::from_value(te.env.bus.get("ui.tiles.power").unwrap()).unwrap();
        t[0].subtitle.clone()
    };
    let before = subtitle();
    te.env.bus.set("ui.panel.visible", json!(true));
    advance(1).await;
    assert_eq!(te.env.scheduler.active(), 2);
    advance(3600).await;
    assert_ne!(subtitle(), before);
    te.env.bus.set("ui.panel.visible", json!(false));
    advance(1).await;
    assert_eq!(te.env.scheduler.active(), 1, "닫으면 만료 타이머만 남는다");
    inst.stop().await;
    assert_eq!(te.env.bus.get("power.awake.active"), Some(json!(false)));
    assert_eq!(te.env.bus.get("ui.tiles.power"), Some(json!([])));
}
