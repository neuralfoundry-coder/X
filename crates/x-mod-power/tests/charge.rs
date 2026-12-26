//! 충전 정책 (specs/06 §4.3–4.5). 가짜 백엔드에만 쓴다.
#![allow(clippy::result_large_err)]
mod common;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use x_core::metrics::HealthPoint;
use x_core::sampler::Group;
use x_core::store::{Ledger, MemoryStore, StateStore};
use x_core::{
    ArgValue, CmdResult, CommandError, Invocation, ModuleFactory, ModuleInstance, Origin, RecoveryContext,
    RecoveryReason,
};
use x_mod_power::{CHARGE_KEY, CONSENT_KEY, LEDGER_LIMIT, PowerModule};
use x_pal::{AppEntry, Capability, HelperState, PalError, SystemEvent};
use x_pal_fake::{Fake, Profile};

const ON: &str = "[charge]\nenabled = true\n";
type Module = Arc<dyn ModuleInstance>;

struct Rig {
    fake: Fake,
    m: Module,
    te: common::TestEnv,
}

/// 어댑터에 꽂힌 채 70%에서 충전 중인 기기.
fn plugged(percent: f32, limit: u8) -> Fake {
    let fake = Fake::new(Profile::Macos);
    fake.enable_charge(limit);
    fake.with(|w| {
        w.on_ac = Some(true);
        w.battery.on_ac = Some(true);
        w.battery.charging = Some(true);
        w.battery.percent = Some(percent);
        w.battery.temperature_c = Some(30.0);
    });
    fake
}

async fn boot(fake: Fake, cfg: &str, store: Option<Arc<MemoryStore>>, pro: bool) -> Rig {
    let te = common::env(fake.platform(), store);
    te.env.bus.set("core.license.pro", json!(pro));
    let m = PowerModule.start(common::ctx("power", &te.env, toml::from_str(cfg).unwrap())).await.unwrap();
    settle().await;
    Rig { fake, m, te }
}

async fn settle() {
    for _ in 0..5 {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

impl Rig {
    async fn run(&self, id: &str, origin: Origin) -> CmdResult {
        let r = self.m.handle(Invocation::new(id, origin)).await;
        settle().await;
        r
    }
    async fn limit(&self, v: i64, origin: Origin) -> CmdResult {
        let r =
            self.m.handle(Invocation::new("power.charge.set-limit", origin).with_arg("limit", ArgValue::Int(v))).await;
        settle().await;
        r
    }
    async fn wait(&self, s: u64) {
        tokio::time::sleep(Duration::from_secs(s)).await;
        settle().await;
    }
    async fn plug(&self, on: bool) {
        self.fake.with(|w| {
            w.on_ac = Some(on);
            w.battery.on_ac = Some(on);
            w.battery.charging = Some(on);
        });
        self.fake.emit_system(SystemEvent::PowerSourceChanged { on_ac: on });
        settle().await;
    }
    fn os(&self) -> u8 {
        self.fake.with(|w| w.charge.limit.unwrap())
    }
    fn writes(&self) -> Vec<u8> {
        self.fake.with(|w| w.charge.writes.clone())
    }
    fn percent(&self, p: f32) {
        self.fake.with(|w| w.battery.percent = Some(p));
    }
    fn signal(&self, id: &str) -> Value {
        self.te.env.bus.get(id).unwrap_or(Value::Null)
    }
    fn titles(&self) -> Vec<String> {
        self.fake.notifications().into_iter().map(|n| n.title).collect()
    }
    async fn row(&self, id: &str) -> Option<Value> {
        self.run("power.battery.show", Origin::Panel).await.unwrap();
        let vm = self.te.sink.last("sheet").unwrap();
        let rows = vm["sections"].as_array().unwrap().iter().flat_map(|s| s["rows"].as_array().unwrap());
        rows.clone().find(|r| r["id"] == id).cloned()
    }
}

fn key(r: CmdResult) -> String {
    match r {
        Err(CommandError::Failed { reason }) | Err(CommandError::Unavailable { reason, .. }) => reason.key,
        other => panic!("{other:?}"),
    }
}

/// FR-PWR-040: 꺼져 있으면 무엇을 해도 쓰지 않는다. 켜면 원래 값을 적고 쓰고, 끄면 되돌린다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_040_off_means_read_only() {
    let r = boot(plugged(70.0, 100), "", None, true).await;
    assert_eq!(key(r.limit(85, Origin::Palette).await), "power.charge.disabled");
    assert_eq!(key(r.run("power.charge.top-up", Origin::Panel).await), "power.charge.disabled");
    r.run("power.charge.restore-default", Origin::Panel).await.unwrap();
    assert_eq!(r.row("limit_now").await.unwrap()["value"], json!("100%"), "읽기는 한다");
    r.wait(600).await;
    assert!(r.writes().is_empty());
    assert_eq!(r.signal("power.charge.limit"), Value::Null);

    r.m.on_config_changed(&toml::from_str(ON).unwrap()).await.unwrap();
    settle().await;
    assert_eq!((r.os(), r.writes()), (80, vec![80]));
    let e = r.te.store.entries("power");
    assert_eq!((e[0].kind.as_str(), &e[0].original), (LEDGER_LIMIT, &json!(100)));
    r.m.on_config_changed(&toml::from_str("").unwrap()).await.unwrap();
    settle().await;
    assert_eq!(r.os(), 100);
    assert!(r.te.store.entries("power").is_empty());
}

/// FR-PWR-041: 지원하지 않는 값은 가장 가까운 값으로 맞추고 알린다. 되돌리기가 된다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_041_limit_snaps_to_supported_value() {
    let r = boot(plugged(70.0, 100), ON, None, false).await;
    let d = r.limit(88, Origin::Palette).await.unwrap();
    assert_eq!(d.feedback.as_ref().unwrap().text.key, "power.charge.snapped");
    assert_eq!(d.result.as_ref().unwrap()["limit"], json!(90));
    assert_eq!(r.os(), 90);
    (d.undo.unwrap().run)().await.unwrap();
    assert_eq!(r.os(), 80);
    let d = r.limit(85, Origin::Palette).await.unwrap();
    assert_eq!(d.feedback.unwrap().text.key, "power.charge.set");
    // 화면의 선택지는 백엔드가 보고한 값뿐이다.
    let c = r.row("limit").await.unwrap()["control"].clone();
    assert_eq!((c["options"].as_array().unwrap().len(), &c["value"]), (5, &json!("85")));
    assert!(matches!(r.limit(500, Origin::Cli).await, Err(CommandError::InvalidArg { .. })));
}

/// FR-PWR-042, 056: 80% 미만은 설정만으로 켜지지 않는다. 백엔드가 꺼지면 80% 이상으로 올라간다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_042_below_80_needs_consent_and_backend() {
    let fake = plugged(55.0, 100);
    fake.with(|w| w.charge.caps.as_mut().unwrap().extended = vec![60, 70]);
    let r = boot(fake, "[charge]\nenabled = true\nallow_below_80 = true\nlimit = 60\n", None, false).await;
    assert_eq!(r.os(), 80, "동의 전에는 공식 범위만 쓴다");
    r.run("power.battery.show", Origin::Panel).await.unwrap();
    let id = Invocation::new("power.view.intent", Origin::Panel).with_arg("id", ArgValue::Str("consent".into()));
    r.m.handle(id).await.unwrap();
    settle().await;
    assert_eq!(r.te.store.get("power", CONSENT_KEY), Some(json!(true)));
    assert_eq!(r.os(), 60);
    r.fake.with(|w| w.charge.caps.as_mut().unwrap().extended.clear());
    r.wait(150).await;
    assert_eq!(r.os(), 80);
}

/// FR-PWR-043: 지금 완충은 100% 도달, 전원 분리, 시간 초과에서 각각 원래 상한으로 돌아간다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_043_top_up_ends_three_ways() {
    for how in ["full", "unplug", "timeout", "undo", "resume"] {
        let r = boot(plugged(70.0, 100), ON, None, false).await;
        let d = r.run("power.charge.top-up", Origin::Panel).await.unwrap();
        assert_eq!(r.os(), 100, "{how}");
        assert_eq!(r.signal("power.charge.top-up"), json!(true));
        match how {
            "full" => {
                r.percent(100.0);
                r.wait(31).await;
            }
            "unplug" => r.plug(false).await,
            "timeout" => {
                r.wait(12 * 3600 - 60).await;
                assert_eq!(r.os(), 100);
                r.wait(120).await;
            }
            "undo" => (d.undo.unwrap().run)().await.unwrap(),
            _ => {
                r.run("power.charge.resume-limit", Origin::Panel).await.unwrap();
            }
        }
        assert_eq!(r.os(), 80, "{how}");
        assert_eq!(r.signal("power.charge.top-up"), json!(false));
    }
    let r = boot(plugged(70.0, 100), ON, None, false).await;
    r.plug(false).await;
    assert_eq!(key(r.run("power.charge.top-up", Origin::Panel).await), "power.charge.not_plugged");
}

/// §11: 지금 완충 중 재시작하면 이어 가고, 이미 끝날 때가 지났으면 바로 되돌린다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_043_top_up_survives_restart() {
    let store = Arc::new(MemoryStore::default());
    let r = boot(plugged(70.0, 100), ON, Some(store.clone()), false).await;
    r.run("power.charge.top-up", Origin::Panel).await.unwrap();
    r.m.stop().await;
    let r = boot(r.fake.clone(), ON, Some(store.clone()), false).await;
    assert_eq!(r.os(), 100);
    r.m.stop().await;
    let mut saved = store.get("power", CHARGE_KEY).unwrap();
    saved["top_up"] = json!(10);
    store.set("power", CHARGE_KEY, saved);
    let r = boot(r.fake.clone(), ON, Some(store), false).await;
    assert_eq!(r.os(), 80);
}

/// FR-PWR-044: 예약 완충은 예상 충전 시간만큼 앞서 시작하고 유지 시간 뒤 되돌린다. Free에서는 돌지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_044_schedule_raises_before_target() {
    use chrono::{Local, TimeZone, Timelike};
    // 5시간 뒤가 목표: 관측값이 없으면 3시간 + 15분 앞서 시작한다.
    let t = Local.timestamp_opt(x_core::unix_now() + 5 * 3600, 0).unwrap();
    let cfg = format!(
        "{ON}[[charge.schedule]]\ndays = [\"mon\",\"tue\",\"wed\",\"thu\",\"fri\",\"sat\",\"sun\"]\nready_by = \"{:02}:{:02}\"\nhold = \"1h\"\n",
        t.hour(),
        t.minute()
    );
    let r = boot(plugged(70.0, 100), &cfg, None, true).await;
    assert_eq!(r.os(), 80);
    r.wait(3600).await;
    assert_eq!(r.os(), 80);
    r.wait(3600).await;
    assert_eq!(r.os(), 100);
    assert_eq!(r.signal("power.charge.top-up"), json!(true));
    r.wait(4 * 3600 + 120).await;
    assert_eq!(r.os(), 80, "목표 + 유지 시간이 지났다");

    let free = boot(plugged(70.0, 100), &cfg, None, false).await;
    free.wait(3 * 3600).await;
    assert_eq!(free.os(), 80);

    // 잠들기 전에 시작 시각이 12시간 안이면 미리 건다. 전원을 뽑으면 풀린다.
    let r = boot(plugged(70.0, 100), &cfg, None, true).await;
    r.fake.emit_system(SystemEvent::WillSleep);
    settle().await;
    assert_eq!(r.os(), 100);
    r.plug(false).await;
    assert_eq!(r.os(), 80);
}

/// FR-PWR-045, 046: 규칙 소유 상한은 그 규칙이 끝나면 사라지고, 사용자가 바꾸면 물러난다. 정한 주체를 보인다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_045_rule_limit_is_owned() {
    let r = boot(plugged(70.0, 100), ON, None, false).await;
    let rule = r.limit(90, Origin::Rule("desk".into())).await.unwrap();
    assert_eq!(r.os(), 90);
    let now = r.row("limit_now").await.unwrap();
    assert_eq!((&now["value"], &now["subtitle"]), (&json!("90%"), &json!("규칙 desk")));
    assert_eq!(r.row("limit").await.unwrap()["control"]["value"], json!("80"), "기본 상한은 그대로다");
    let other = r.limit(95, Origin::Rule("trip".into())).await.unwrap();
    assert_eq!(r.os(), 95);
    (other.undo.unwrap().run)().await.unwrap();
    assert_eq!(r.os(), 90, "다른 규칙의 것은 남는다");
    r.limit(85, Origin::Settings).await.unwrap();
    assert_eq!(r.os(), 85);
    (rule.undo.unwrap().run)().await.unwrap();
    assert_eq!(r.os(), 85);
    assert_eq!(r.row("limit_now").await.unwrap()["subtitle"], json!("기본 설정"));
}

/// FR-PWR-047: 밖에서 바뀐 값은 기본 상한이 되고 알린다. X가 되돌리지 않는다. 재시작 사이의 변화도 같다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_047_external_change_is_adopted() {
    let store = Arc::new(MemoryStore::default());
    let r = boot(plugged(70.0, 100), ON, Some(store.clone()), false).await;
    r.fake.with(|w| w.charge.limit = Some(95));
    r.wait(150).await;
    assert_eq!((r.os(), r.writes()), (95, vec![80]));
    assert_eq!(r.titles(), ["충전 상한이 밖에서 바뀜"]);
    assert_eq!(r.row("limit").await.unwrap()["control"]["value"], json!("95"));
    r.m.stop().await;
    r.fake.with(|w| w.charge.limit = Some(90));
    let r = boot(r.fake.clone(), ON, Some(store), false).await;
    assert_eq!((r.os(), r.writes()), (90, vec![80]));
}

/// FR-PWR-055: 10분 안에 두 번 바뀌면 충돌로 보고 멈춘다. 사용자가 고르면 다시 시작한다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_055_conflict_stops_reapplying() {
    let r = boot(plugged(70.0, 100), ON, None, false).await;
    for v in [95, 85] {
        r.fake.with(|w| w.charge.limit = Some(v));
        r.wait(150).await;
    }
    assert_eq!(r.row("trouble").await.unwrap()["level"], json!("warning"));
    r.limit(90, Origin::Rule("x".into())).await.unwrap();
    assert_eq!(r.writes(), vec![80], "충돌 중에는 쓰지 않는다");
    r.limit(80, Origin::Panel).await.unwrap();
    assert_eq!(r.os(), 80);
    assert!(r.row("trouble").await.is_none());
}

/// FR-PWR-055: 알려진 도구가 돌고 있으면 한 번 경고한다. 끌 수 있다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_055_known_tool_is_reported() {
    for (cfg, want) in [(ON.to_string(), 1), (format!("{ON}warn_conflicts = false\n"), 0)] {
        let fake = plugged(70.0, 100);
        fake.with(|w| {
            w.apps = vec![AppEntry {
                id: "x".into(),
                name: "AlDente".into(),
                localized_names: vec![],
                path: String::new(),
                running: true,
            }]
        });
        let r = boot(fake, &cfg, None, false).await;
        assert_eq!(r.titles().len(), want);
        assert!(r.row("tools").await.is_some(), "알림을 꺼도 화면에는 보인다");
        assert!(r.writes().is_empty(), "알림을 꺼도 멈춤은 그대로다");
        r.run("power.battery.show", Origin::Panel).await.unwrap();
        assert_eq!(r.titles().len(), want, "같은 도구를 다시 알리지 않는다");
    }
}

/// FR-PWR-048: 상한에서 멈춘 상태를 충전 중·완충과 구분한다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_048_status_signal_and_tile() {
    let r = boot(plugged(70.0, 100), ON, None, false).await;
    assert_eq!(r.signal("power.charge.status"), json!("charging"));
    r.fake.with(|w| {
        w.battery.charging = Some(false);
        w.battery.percent = Some(79.0);
    });
    r.wait(31).await;
    assert_eq!(r.signal("power.charge.status"), json!("holding"));
    let tile = r.signal("ui.tiles.power")[1].clone();
    assert_eq!(tile["subtitle"], json!("배터리 79% · 상한 80%에서 보류 중"));
    r.plug(false).await;
    assert_eq!(r.signal("power.charge.status"), json!("discharging"));
    assert_eq!(r.signal("power.charge.limit"), json!(80));
    assert_eq!(r.signal("power.battery.temperature"), json!(30.0));
}

/// FR-PWR-050: 쓴 값이 먹지 않으면 한 번만 다시 쓰고 "적용되지 않음"과 실제 값을 보인다. 되풀이하지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_050_ignored_write_is_reported() {
    let fake = plugged(70.0, 100);
    fake.with(|w| w.charge.ignore_writes = true);
    let r = boot(fake, ON, None, false).await;
    assert_eq!(r.writes(), vec![80, 80]);
    assert_eq!(r.titles(), ["충전 상한 적용 실패"]);
    let t = r.row("trouble").await.unwrap();
    assert_eq!(t["title"], json!("충전 상한이 적용되지 않았습니다. 현재 OS 설정: 100%"));
    assert_eq!(r.signal("power.charge.limit"), json!(100), "실제 값을 낸다");
    r.wait(1200).await;
    assert_eq!(r.writes().len(), 2);
    // 사용자가 다시 시키면 다시 해 보고, 되면 경고가 사라진다.
    r.fake.with(|w| w.charge.ignore_writes = false);
    r.limit(80, Origin::Panel).await.unwrap();
    assert_eq!(r.os(), 80);
    assert!(r.row("trouble").await.is_none());
    r.fake.with(|w| w.fail_next.insert("charge", PalError::Timeout));
    assert_eq!(key(r.limit(90, Origin::Panel).await), "power.charge.not_applied");
}

/// FR-PWR-053: 원래 상한을 읽지 못했으면 100%로 짐작하지 않는다. 바꿀 때 알리고, 끄거나 지워도 쓰지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_053_unknown_original_is_never_guessed() {
    let blind = || {
        let f = plugged(70.0, 85);
        f.with(|w| drop(w.caps.insert("charge_read", Capability::unsupported("t"))));
        f
    };
    // 설정에서 끈다.
    let r = boot(blind(), ON, None, false).await;
    assert_eq!(r.writes(), vec![80]);
    assert_eq!(r.te.store.entries("power")[0].original, Value::Null, "모름으로 적는다");
    assert_eq!(r.titles(), ["원래 충전 상한을 알 수 없음"]);
    r.m.on_config_changed(&toml::from_str("[charge]\nenabled = false\n").unwrap()).await.unwrap();
    settle().await;
    assert_eq!(r.writes(), vec![80], "임의의 값을 쓰지 않는다");
    assert!(r.te.store.entries("power").is_empty());
    assert_eq!(r.titles().last().unwrap(), "충전 상한을 되돌리지 않음");
    // 커맨드로 되돌린다.
    let r = boot(blind(), ON, None, false).await;
    let d = r.run("power.charge.restore-default", Origin::Panel).await.unwrap();
    assert_eq!((d.feedback.unwrap().text.key.as_str(), r.writes()), ("power.charge.kept", vec![80]));
    // 모듈을 지운다.
    let store = Arc::new(MemoryStore::default());
    let r = boot(blind(), ON, Some(store.clone()), false).await;
    r.m.stop().await;
    let rc =
        RecoveryContext { module: "power", platform: r.fake.platform(), ledger: store.clone(), state: store.clone() };
    PowerModule.recover(rc, RecoveryReason::Uninstall).await.unwrap();
    assert_eq!(r.writes(), vec![80]);
    assert!(store.entries("power").is_empty());
}

/// FR-PWR-046: 규칙이 겹치면 나중에 적용된 것이 아니라 우선순위가 높은 규칙의 상한이 이긴다 (§8.4).
#[tokio::test(start_paused = true)]
async fn fr_pwr_046_higher_priority_rule_wins() {
    let r = boot(plugged(70.0, 100), ON, None, false).await;
    let rule = |id: &str, limit, priority| {
        let mut i =
            Invocation::new("power.charge.set-limit", Origin::Rule(id.into())).with_arg("limit", ArgValue::Int(limit));
        i.context.rule_priority = priority;
        r.m.handle(i)
    };
    let high = rule("desk", 90, 10).await.unwrap();
    rule("trip", 95, 1).await.unwrap();
    assert_eq!(r.os(), 90);
    (high.undo.unwrap().run)().await.unwrap();
    assert_eq!(r.os(), 95, "끝나면 남은 규칙의 것이 된다");
}

/// 되돌릴 값을 백엔드가 받지 못하면 처음부터 바꾸지 않는다.
#[tokio::test(start_paused = true)]
async fn no_write_without_a_way_back() {
    let fake = plugged(70.0, 100);
    fake.with(|w| w.charge.caps.as_mut().unwrap().limits = vec![80]);
    let r = boot(fake, ON, None, false).await;
    assert!(r.writes().is_empty() && r.te.store.entries("power").is_empty());
    assert_eq!(key(r.limit(80, Origin::Panel).await), "power.charge.no_way_back");
    assert_eq!(key(r.run("power.charge.top-up", Origin::Panel).await), "power.charge.no_full");
}

/// FR-PWR-051: +4%p면 경고하고 한 번 다시 적용한다. +3%p, 완충 중, 방금 낮춘 상한은 아니다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_051_overshoot() {
    let r = boot(plugged(70.0, 100), ON, None, false).await;
    r.percent(83.0);
    r.wait(31).await;
    assert_eq!(r.signal("power.charge.overshoot"), json!(false));
    r.percent(84.0);
    r.wait(31).await;
    assert_eq!(r.signal("power.charge.overshoot"), json!(true), "두 주기 안에 알아챈다");
    assert_eq!(r.writes(), vec![80, 80]);
    r.wait(300).await;
    assert_eq!((r.writes().len(), r.titles().len()), (2, 1), "한 번만");

    let r = boot(plugged(90.0, 100), ON, None, false).await;
    r.wait(120).await;
    assert_eq!(r.signal("power.charge.overshoot"), json!(false), "상한을 낮출 때 이미 위에 있었다");
    r.run("power.charge.top-up", Origin::Panel).await.unwrap();
    r.wait(120).await;
    assert_eq!(r.signal("power.charge.overshoot"), json!(false));
}

/// FR-PWR-062: 뜨거우면 잔량 수준으로 낮추고 3°C 식으면 되돌린다. 따로 켜지 않아도 돈다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_062_heat_protection() {
    let r = boot(plugged(87.0, 100), "[charge]\nenabled = true\nlimit = 95\n", None, true).await;
    assert_eq!(r.os(), 95);
    for (t, want) in [(39.9, 95), (40.0, 85), (37.1, 85), (37.0, 95)] {
        r.fake.with(|w| w.battery.temperature_c = Some(t));
        r.wait(31).await;
        assert_eq!(r.os(), want, "{t}°C");
    }
}

const LOW: &str = "[charge]\nenabled = true\nallow_below_80 = true\nlimit = 60\n";

async fn with_helper(percent: f32) -> Rig {
    let fake = plugged(percent, 80);
    fake.enable_helper();
    let store = Arc::new(MemoryStore::default());
    store.set("power", CONSENT_KEY, json!(true));
    let r = boot(fake, LOW, Some(store), true).await;
    assert_eq!(r.os(), 60);
    r
}

fn draining(r: &Rig, percent: f32) {
    r.fake.with(|w| {
        w.battery.charging = Some(false);
        w.battery.percent = Some(percent);
    });
}

/// FR-PWR-062: 80% 밑에서도 멈추고, 방전하던 중이면 방전도 멈추고, 뜨거운 동안 내려간 잔량을 채우지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_062_heat_rests_the_battery() {
    let r = with_helper(74.6).await;
    let heat = |t: f32| r.fake.with(|w| w.battery.temperature_c = Some(t));
    draining(&r, 74.6);
    heat(40.0);
    r.wait(31).await;
    assert_eq!(r.os(), 74, "방전을 멈춘다. 지금 잔량보다 높지 않다");
    draining(&r, 71.2);
    r.wait(31).await;
    assert_eq!(r.os(), 71);
    draining(&r, 73.0);
    r.wait(31).await;
    assert_eq!(r.os(), 71, "뜨거운 동안 다시 올리지 않는다");
    heat(34.0);
    r.wait(31).await;
    assert_eq!(r.os(), 60);
    // 충전 중에 뜨거워지면 그 자리에서 멈춘다.
    r.percent(55.4);
    heat(41.0);
    r.wait(31).await;
    assert_eq!(r.os(), 55);
}

/// FR-PWR-061: 목표까지 쓰고 머문다. 빼거나 취소하거나 시간이 지나면 원래 상한이다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_061_discharge_goes_to_target_and_back() {
    let r = with_helper(78.0).await;
    draining(&r, 78.0);
    let go = |to: i64| {
        let i = Invocation::new("power.charge.discharge", Origin::Palette).with_arg("to", ArgValue::Int(to));
        async { r.m.handle(i).await }
    };
    r.wait(31).await;
    assert_eq!(r.signal("power.charge.status"), json!("lowering"));
    go(50).await.unwrap();
    assert_eq!(r.os(), 50);
    draining(&r, 50.0);
    r.wait(31).await;
    assert_eq!(r.os(), 50, "닿은 뒤에도 머문다");
    r.plug(false).await;
    assert_eq!(r.os(), 60);
    assert_eq!(key(go(50).await), "power.charge.not_plugged");
    r.plug(true).await;
    assert_eq!(key(go(50).await), "power.charge.discharge_below");
    draining(&r, 70.0);
    r.wait(31).await;
    go(10).await.unwrap();
    assert_eq!(r.os(), 50, "50% 밑으로는 가지 않는다");
    r.run("power.charge.resume-limit", Origin::Panel).await.unwrap();
    assert_eq!(r.os(), 60);
    go(55).await.unwrap();
    r.wait(13 * 3600).await;
    assert_eq!(r.os(), 60);
    // 지금 완충은 방전을 끝낸다.
    go(55).await.unwrap();
    r.run("power.charge.top-up", Origin::Panel).await.unwrap();
    assert_eq!(r.os(), 100);
}

/// FR-PWR-057: 꽂았는데 충전되지 않은 채 상한보다 크게 내려가면 상한을 풀고 다시 걸지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_057_starving_releases_the_limit() {
    let r = with_helper(60.0).await;
    draining(&r, 49.0);
    r.wait(300).await;
    assert_eq!(r.os(), 60);
    r.wait(400).await;
    assert_eq!(r.os(), 80);
    assert_eq!(r.titles().iter().filter(|t| t.contains("풀었습니다")).count(), 1);
    r.wait(1200).await;
    assert_eq!(r.os(), 80);
    r.run("power.charge.resume-limit", Origin::Panel).await.unwrap();
    assert_eq!(r.os(), 60);
}

/// FR-PWR-042: 스위치 하나로 켠다. 헬퍼가 없으면 등록하고 승인을 기다리며, 허용되면 저절로 적용한다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_042_switch_asks_for_the_helper() {
    let fake = plugged(75.0, 80);
    fake.with(|w| w.charge.helper = HelperState::Missing);
    let r = boot(fake, "[charge]\nenabled = true\nlimit = 60\nallow_below_80 = true\n", None, true).await;
    assert_eq!(r.os(), 80);
    let i = |id: &str, v: &str| {
        Invocation::new("power.view.intent", Origin::Panel)
            .with_arg("id", ArgValue::Str(id.into()))
            .with_arg("value", ArgValue::Str(v.into()))
    };
    let done = r.m.handle(i("below-80", "true")).await.unwrap();
    assert_eq!(done.feedback.unwrap().text.key, "power.charge.helper_approve");
    assert_eq!(r.fake.with(|w| (w.charge.installs, w.charge.helper)), (1, HelperState::NeedsApproval));
    assert_eq!(r.row("below-80").await.unwrap()["level"], "warning");
    r.fake.enable_helper();
    r.wait(150).await;
    assert_eq!(r.os(), 60);
    // 허용을 거두면 공식 범위로 올라온다.
    r.fake.with(|w| w.charge.caps.as_mut().unwrap().extended.clear());
    r.wait(150).await;
    assert_eq!(r.os(), 80);
}

/// FR-PWR-053, 054의 앱 쪽: 끄거나 지우면 장부의 원래 값으로 돌린다. 크래시 재시작은 건드리지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_053_recover_restores_original_limit() {
    let store = Arc::new(MemoryStore::default());
    let r = boot(plugged(70.0, 90), ON, Some(store.clone()), false).await;
    r.m.stop().await;
    let rc = || RecoveryContext {
        module: "power",
        platform: r.fake.platform(),
        ledger: store.clone(),
        state: store.clone(),
    };
    PowerModule.recover(rc(), RecoveryReason::CrashRestart).await.unwrap();
    assert_eq!(r.os(), 80);
    r.fake.with(|w| w.fail_next.insert("charge", PalError::Timeout));
    assert!(PowerModule.recover(rc(), RecoveryReason::Uninstall).await.is_err());
    assert_eq!(store.entries("power").len(), 1, "못 되돌렸으면 기록을 남긴다");
    PowerModule.recover(rc(), RecoveryReason::Uninstall).await.unwrap();
    assert_eq!(r.os(), 90);
    assert!(store.entries("power").is_empty());
}

/// `restore-default`는 원래 값으로 돌리고, 다시 정할 때까지 쓰지 않는다.
#[tokio::test(start_paused = true)]
async fn restore_default_stays_released() {
    let r = boot(plugged(70.0, 100), ON, None, false).await;
    let d = r.run("power.charge.restore-default", Origin::Panel).await.unwrap();
    assert_eq!(d.feedback.unwrap().text.key, "power.charge.restored");
    r.wait(600).await;
    assert_eq!((r.os(), r.signal("power.charge.limit")), (100, Value::Null));
    r.run("power.charge.resume-limit", Origin::Panel).await.unwrap();
    assert_eq!(r.os(), 80);
}

/// FR-PWR-070: 경로가 없으면 이유와 방법을 돌려주고, 화면에서 OS 설정을 연다. 잠자기 방지는 그대로다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_070_blocked_backend_explains_itself() {
    let fake = plugged(70.0, 100);
    fake.with(|w| w.charge.caps = None);
    let r = boot(fake, ON, None, false).await;
    match r.limit(80, Origin::Palette).await {
        Err(CommandError::Unavailable { reason, capability: Capability::Blocked { .. } }) => {
            assert_eq!(reason.key, "pal.charge.shortcuts_missing")
        }
        other => panic!("{other:?}"),
    }
    let row = r.row("limit_now").await.unwrap();
    assert!(!row["subtitle"].as_str().unwrap().is_empty());
    assert!(!r.te.sink.last("sheet").unwrap()["note"].as_str().unwrap().is_empty());
    let open = Invocation::new("power.view.intent", Origin::Panel).with_arg("id", ArgValue::Str("os-settings".into()));
    r.m.handle(open).await.unwrap();
    assert_eq!(r.te.sink.requests.lock().len(), 1);
    r.run("power.awake.toggle", Origin::Hotkey).await.unwrap();
    assert_eq!(r.fake.active_assertions().len(), 1);
    for c in ["power.charge.calibrate"] {
        assert_eq!(key(r.run(c, Origin::Cli).await), "power.charge.no_discharge");
    }
}

/// FR-PWR-034: 충전 감시 중 30초, 배터리로 돌면 60초.
#[tokio::test(start_paused = true)]
async fn fr_pwr_034_charge_watch_period() {
    let r = boot(plugged(70.0, 100), ON, None, false).await;
    let rate = || r.te.env.sampler().effective()[&Group::Battery].as_secs();
    assert_eq!(rate(), 30);
    r.plug(false).await;
    assert_eq!(rate(), 60);
}

/// FR-PWR-035: 하루 한 번만 기록하고 그래프로 보인다. Free에서는 기록하지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_035_health_is_recorded_daily() {
    for pro in [true, false] {
        let fake = plugged(70.0, 100);
        let db = Arc::new(x_store::StateDb::open_in_memory().unwrap());
        let mut te = common::env(fake.platform(), None);
        te.env.state = db.clone();
        te.env.bus.set("core.license.pro", json!(pro));
        let m = db.metrics().unwrap();
        let today = x_core::unix_now() / 86_400;
        m.add_health(HealthPoint { day: today - 100, percent: 97.0, cycles: Some(40) }).unwrap();
        let cfg = toml::from_str("").unwrap();
        let inst = PowerModule.start(common::ctx("power", &te.env, cfg)).await.unwrap();
        settle().await;
        let h = m.health().unwrap();
        assert_eq!(h.len(), if pro { 2 } else { 1 });
        tokio::time::sleep(Duration::from_secs(2 * 86_400 + 60)).await;
        settle().await;
        assert_eq!(m.health().unwrap().len(), if pro { 4 } else { 1 });
        inst.handle(Invocation::new("power.battery.show", Origin::Panel)).await.unwrap();
        settle().await;
        let vm = te.sink.last("sheet").unwrap();
        assert_eq!(vm["chart"].is_object(), pro);
        inst.stop().await;
        assert_eq!(te.env.scheduler.active(), 0);
    }
}

/// FR-PWR-030, 044: 관측한 충전 속도를 남기고 상한까지 남은 시간에 쓴다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_030_time_to_limit_uses_observed_rate() {
    let r = boot(plugged(70.0, 100), ON, None, false).await;
    for p in [71.0, 72.0, 73.0] {
        r.percent(p);
        r.wait(60).await;
    }
    // 1%당 60초, 80%까지 7%.
    let row = r.row("time_to_limit").await.unwrap();
    assert_eq!(row["value"], json!("7분"));
}

fn tool(fake: &Fake, on: bool) {
    fake.with(|w| {
        w.apps = vec![AppEntry {
            id: "x".into(),
            name: "AlDente".into(),
            localized_names: vec![],
            path: String::new(),
            running: on,
        }];
    });
    let listeners = fake.with(|w| std::mem::take(&mut w.context.app_run_listeners));
    listeners.iter().for_each(|l| l(()));
    fake.with(|w| w.context.app_run_listeners = listeners);
}

/// FR-PWR-055: 다른 충전 도구가 도는 동안에는 어떤 길로도 쓰지 않는다. 그 도구가 바꾼 값도 받아들이지 않는다.
/// 도구가 끝나면 X의 상한으로 돌아온다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_055_never_writes_while_another_tool_runs() {
    let r = boot(plugged(70.0, 100), &format!("{ON}[charge.heat]\nenabled = true\n"), None, true).await;
    assert_eq!(r.writes(), [80]);
    tool(&r.fake, true);
    settle().await;
    // 그 도구가 값을 되풀이해 바꾼다.
    for v in [79, 65, 79] {
        r.fake.with(|w| w.charge.limit = Some(v));
        r.wait(150).await;
    }
    assert_eq!(key(r.limit(90, Origin::Panel).await), "power.charge.tool_running");
    assert_eq!(key(r.limit(90, Origin::Rule("r".into())).await), "power.charge.tool_running");
    assert_eq!(key(r.run("power.charge.top-up", Origin::Panel).await), "power.charge.tool_running");
    r.fake.with(|w| w.battery.temperature_c = Some(60.0));
    r.wait(150).await;
    r.fake.with(|w| w.battery.temperature_c = Some(30.0));
    r.plug(false).await;
    r.plug(true).await;
    // 이미 도는 중에 충전 관리를 끄거나 켜도 마찬가지다.
    r.m.on_config_changed(&toml::from_str("").unwrap()).await.unwrap();
    r.m.on_config_changed(&toml::from_str(ON).unwrap()).await.unwrap();
    settle().await;
    assert_eq!((r.writes(), r.os()), (vec![80], 79), "상대가 정한 값이 그대로다");
    assert!(r.row("limit").await.is_none(), "바꿀 수 없는 동안에는 고르는 자리를 보이지 않는다");

    tool(&r.fake, false);
    settle().await;
    assert_eq!((r.writes(), r.os()), (vec![80, 80], 80), "도구가 끝나면 X의 상한으로 돌아온다");
    assert_eq!(r.row("limit").await.unwrap()["control"]["value"], json!("80"));
}

/// FR-PWR-055: 끄거나 지울 때도 돌고 있는 다른 도구의 값을 덮어쓰지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_055_recovery_leaves_the_other_tool_alone() {
    let r = boot(plugged(70.0, 100), ON, None, false).await;
    tool(&r.fake, true);
    r.fake.with(|w| w.charge.limit = Some(79));
    r.m.stop().await;
    let ctx = RecoveryContext {
        module: "power",
        platform: r.te.env.platform.clone(),
        ledger: r.te.env.ledger.clone(),
        state: r.te.env.state.clone(),
    };
    PowerModule.recover(ctx, RecoveryReason::Disabled).await.unwrap();
    assert_eq!((r.os(), r.writes()), (79, vec![80]));
}

/// 다른 도구가 남긴 79% 같은 값에서도 시작할 수 있고, 되돌릴 때는 OS가 받는 가장 가까운 위쪽 값을 쓴다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_053_unsupported_original_is_rounded_up() {
    let r = boot(plugged(70.0, 79), &format!("{ON}limit = 90\n"), None, false).await;
    assert_eq!(r.os(), 90);
    r.m.on_config_changed(&toml::from_str("").unwrap()).await.unwrap();
    settle().await;
    assert_eq!(r.os(), 80);
}

/// FR-PWR-020: 상한에 닿으면 끝난다. 어댑터가 빠져도 끝난다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_020_awake_until_the_charge_limit() {
    let r = boot(plugged(70.0, 100), ON, None, false).await;
    let start = || Invocation::new("power.awake.start", Origin::Panel).with_arg("until-limit", ArgValue::Bool(true));
    let awake = || r.fake.active_assertions().len();
    r.m.handle(start()).await.unwrap();
    r.percent(79.0);
    r.wait(150).await;
    assert_eq!(awake(), 1);
    r.percent(80.0);
    r.wait(150).await;
    assert_eq!(awake(), 0);
    r.percent(70.0);
    r.wait(150).await;
    r.m.handle(start()).await.unwrap();
    r.plug(false).await;
    assert_eq!(awake(), 0);
}

/// FR-PWR-080: 화면에서 고르면 지금 쓰는 전원의 모드만 바뀌고 되돌릴 수 있다. 헬퍼가 없으면 허용부터 청한다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_080_sheet_switches_mode() {
    use x_pal::EnergyMode::*;
    let fake = plugged(70.0, 80);
    fake.with(|w| {
        w.charge.energy_modes = vec![Automatic, Low, High];
        w.charge.energy = [Some(High), Some(Automatic)];
        w.charge.helper = HelperState::Missing;
    });
    let r = boot(fake, "", None, true).await;
    assert_eq!(r.row("energy").await.unwrap()["control"]["value"], "high");
    let go = |m: &str| Invocation::new("power.energy.set", Origin::Panel).with_arg("mode", ArgValue::Str(m.into()));
    let asked = r.m.handle(go("low")).await.unwrap();
    assert_eq!(asked.feedback.unwrap().text.key, "power.energy.helper_approve");
    let now = || r.fake.with(|w| w.charge.energy);
    assert_eq!(now(), [Some(High), Some(Automatic)]);
    r.fake.with(|w| w.charge.helper = HelperState::Ready);
    let done = r.m.handle(go("low")).await.unwrap();
    assert_eq!(now(), [Some(Low), Some(Automatic)]);
    assert_eq!(r.row("energy").await.unwrap()["control"]["value"], "low");
    assert!(done.undo.is_some());
    r.plug(false).await;
    r.m.handle(go("high")).await.unwrap();
    assert_eq!(now(), [Some(Low), Some(High)], "배터리로 쓸 때의 값만 바뀐다");
    assert!(r.m.handle(go("turbo")).await.is_err());
}

/// FR-PWR-082: 켜면 메뉴바에 늘 보이고, 누르면 그 아래에 배터리 화면이 열린다.
#[tokio::test(start_paused = true)]
async fn fr_pwr_082_menubar_battery() {
    let off = boot(plugged(70.0, 80), "", None, true).await;
    assert!(off.signal("ui.status.power").as_array().is_none_or(|l| l.is_empty()));
    let r = boot(plugged(70.0, 80), "[battery]\nmenubar_item = true\n", None, true).await;
    let item = r.signal("ui.status.power")[0].clone();
    assert_eq!((&item["text"], &item["style"]), (&json!("70%"), &json!("label")));
    assert_eq!(item["icon"], "icon.power.battery.charging");
    let args: Value = serde_json::from_str(item["args_json"].as_str().unwrap()).unwrap();
    let mut inv = Invocation::new(item["command"].as_str().unwrap(), Origin::Panel);
    for (k, v) in args.as_object().unwrap() {
        inv = inv.with_arg(k, ArgValue::Str(v.as_str().unwrap().into()));
    }
    r.m.handle(inv).await.unwrap();
    settle().await;
    assert_eq!(r.te.sink.last("sheet").unwrap()["anchor"], "power.battery");
    r.run("power.battery.show", Origin::Panel).await.unwrap();
    assert_ne!(r.te.sink.last("sheet").unwrap()["anchor"], "power.battery");
    r.plug(false).await;
    r.percent(9.0);
    r.wait(61).await;
    let low = r.signal("ui.status.power")[0].clone();
    assert_eq!((&low["icon"], &low["level"]), (&json!("icon.power.battery.0"), &json!("critical")));
}
