//! 컨텍스트 엔진 통합 (specs/09 §13): 실제 디스패처·설정·저장소와 가짜 PAL 위에서.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use x_agent_core::{Agent, AgentOptions};
use x_config::Dirs;
use x_core::Origin;
use x_i18n::{Catalog, Lang};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::*;

#[derive(Default)]
struct Shell {
    huds: Mutex<Vec<HudVm>>,
    panels: Mutex<Vec<PanelVm>>,
    settings: Mutex<Vec<SettingsVm>>,
    views: Mutex<Vec<(String, Value)>>,
}

impl ShellSink for Shell {
    fn palette(&self, _: PaletteVm) {}
    fn hud(&self, vm: HudVm) {
        self.huds.lock().push(vm)
    }
    fn status_items(&self, _: StatusItemsVm) {}
    fn panel(&self, vm: PanelVm) {
        self.panels.lock().push(vm)
    }
    fn settings(&self, vm: SettingsVm) {
        self.settings.lock().push(vm)
    }
    fn safe_mode(&self, _: SafeModeVm) {}
    fn request(&self, _: ShellRequest) {}
    fn view(&self, kind: &str, vm: Value) {
        self.views.lock().push((kind.into(), vm))
    }
}

/// 안정화를 기다리지 않게 한다.
const FAST: &str = "[context]\nstartup_settle = \"0s\"\n[context.settle]\n\"env.power.source\" = \"0s\"\n";
const AWAKE: &str = "[[rule]]\nid = \"desk\"\nname = \"데스크\"\nkind = \"state\"\nwhile = \"env.power.source == 'ac'\"\ndo = [{ run = \"power.awake.start\" }]\n";

struct Rig {
    fake: Fake,
    a: Arc<Agent>,
    shell: Arc<Shell>,
    root: std::path::PathBuf,
}

fn root(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("x-ctx-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(p.join("config")).unwrap();
    p
}

async fn boot(root: std::path::PathBuf, control: bool) -> Rig {
    let fake = Fake::new(Profile::Macos);
    fake.set_power(false);
    let shell = Arc::new(Shell::default());
    let a = Agent::start_in(AgentOptions {
        paid_tiers: true,
        require_terms: false,
        platform: fake.platform(),
        permissions: None,
        shell: shell.clone(),
        system_lang: "ko".into(),
        dirs: Some(Dirs::with_root(root.clone())),
        control_api: control,
        watchdog: false,
        log_level: None,
    })
    .await
    .unwrap();
    let r = Rig { fake, a, shell, root };
    r.wait().await;
    r
}

async fn rig(name: &str, rules: &str, profiles: &str) -> Rig {
    let root = root(name);
    std::fs::write(root.join("config/config.toml"), FAST).unwrap();
    std::fs::write(root.join("config/rules.toml"), rules).unwrap();
    std::fs::write(root.join("config/profiles.toml"), profiles).unwrap();
    boot(root, false).await
}

impl Rig {
    async fn wait(&self) {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    async fn until(&self, what: &str, f: impl Fn(&Rig) -> bool) {
        for _ in 0..100 {
            if f(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("기다렸지만 되지 않음: {what}\n{:#?}", self.shell.huds.lock());
    }
    fn signal(&self, id: &str) -> Option<Value> {
        self.a.manager().env().bus.get(id)
    }
    fn awake(&self) -> bool {
        self.signal("power.awake.active") == Some(json!(true))
    }
    async fn run(&self, id: &str, args: Value) -> Result<x_core::Outcome, x_core::CommandError> {
        self.a.invoke_async(id, args, Origin::Palette, false).await
    }
    async fn op(&self, v: Value) {
        let mut v = v;
        v["intent"] = json!("context");
        self.a.settings_intent(v);
        self.wait().await;
    }
    fn view(&self) -> Value {
        self.shell.views.lock().iter().rev().find(|(k, _)| k == "context").map(|(_, v)| v.clone()).unwrap()
    }
    fn state(&self, id: &str) -> String {
        let rows = self.view()["rules"].as_array().cloned().unwrap_or_default();
        rows.iter().find(|r| r["id"] == id).map(|r| r["state"].as_str().unwrap().to_string()).unwrap_or_default()
    }
    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.root.join("config").join(name)).unwrap_or_default()
    }
    fn interval(&self) -> String {
        self.a.config().get("monitor.interval").unwrap().as_str().unwrap().to_string()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_ctx_021_067_rule_holds_a_request_and_yields_to_the_user() {
    let r = rig("hold", AWAKE, "").await;
    assert!(!r.awake());
    r.fake.set_power(true);
    r.until("진입", Rig::awake).await;
    r.fake.set_power(false);
    r.until("되돌림", |r| !r.awake()).await;
    r.fake.set_power(true);
    r.until("다시 진입", Rig::awake).await;
    r.run("power.awake.stop", json!({})).await.unwrap();
    r.until("사용자가 끔", |r| !r.awake()).await;
    r.wait().await;
    assert!(!r.awake(), "조건이 참이어도 다시 켜지 않는다");
    r.fake.set_power(false);
    r.wait().await;
    r.fake.set_power(true);
    r.until("다음 진입에서 적용", Rig::awake).await;
    // 규칙이 한 일은 사용자의 되돌리기 대상이 아니다.
    let e = r.run("command.history.undo", json!({})).await;
    assert!(e.is_err() || r.awake(), "{e:?}");
    r.a.shutdown();
}

/// 실패는 알림 센터로 가고, 보낼 수 없으면 HUD로 온다. 누르면 활동 기록이 열린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_ctx_075_failure_goes_to_the_notification_center() {
    let r = rig("failed", AWAKE, "").await;
    r.fake.fail_next("power", x_pal::PalError::Os("시험".into()));
    r.fake.set_power(true);
    r.until("알림", |r| !r.fake.notifications().is_empty()).await;
    let n = r.fake.notifications().pop().unwrap();
    assert!(n.body.contains("데스크"), "{n:?}");
    assert_eq!((n.id.as_str(), n.command.as_str()), ("context.rule.failed:desk", "context.log.show"));
    let in_hud = |r: &Rig| r.shell.huds.lock().iter().any(|h| h.text.contains("데스크"));
    assert!(!in_hud(&r), "같은 실패를 두 번 알리지 않는다");
    r.a.shutdown();

    let r = rig("failed-hud", AWAKE, "").await;
    r.fake.fail_next("power", x_pal::PalError::Os("시험".into()));
    r.fake.fail_next("notifications", x_pal::PalError::Os("시험".into()));
    r.fake.set_power(true);
    r.until("HUD", in_hud).await;
    r.a.shutdown();
}

const LIMIT: &str = "[[rule]]\nid = \"full\"\nkind = \"state\"\nwhile = \"env.power.source == 'ac'\"\ndo = [{ run = \"power.charge.set-limit\", args = { limit = \"80%\" } }]\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_ctx_024_approval_is_bound_to_the_arguments() {
    let r = rig("approve", LIMIT, "").await;
    r.run("context.rule.edit", json!({})).await.unwrap();
    assert_eq!(r.state("full"), "needs_approval");
    // 규칙 기원으로 직접 불러도 승인이 없으면 거부된다.
    let mut args = json!({ "limit": "80%" });
    let direct = |args: Value| r.a.invoke_async("power.charge.set-limit", args, Origin::Rule("full".into()), false);
    assert!(matches!(direct(args.clone()).await, Err(x_core::CommandError::Denied { .. })));
    r.op(json!({ "op": "approve", "id": "full" })).await;
    assert_eq!(r.state("full"), "idle");
    assert!(!matches!(direct(args.clone()).await, Err(x_core::CommandError::Denied { .. })));
    args["limit"] = json!("95%");
    assert!(matches!(direct(args).await, Err(x_core::CommandError::Denied { .. })), "인자가 다르면 다른 승인이다");
    std::fs::write(r.root.join("config/rules.toml"), LIMIT.replace("80%", "90%")).unwrap();
    r.until("파일에서 인자를 바꾸면 다시 승인 대기", |r| r.state("full") == "needs_approval").await;
    r.a.shutdown();
}

const PROFILES: &str = "[[profile]]\nid = \"low\"\nname = \"저전력\"\n[profile.set.monitor]\ninterval = \"10s\"\n[profile.set.settings.update]\nchannel = \"beta\"\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_ctx_040_041_045_046_049_profile_changes_settings_and_is_shown() {
    let r = rig("profile", "", PROFILES).await;
    assert_eq!(r.interval(), "2s");
    r.run("context.profile.activate", json!({ "name": "저전력" })).await.unwrap();
    assert_eq!(r.interval(), "10s");
    assert!(r.a.config().issues().iter().any(|i| i.message.key == "config.issue.protected"));
    r.a.panel(true);
    let tile = r.shell.panels.lock().last().unwrap().tiles.iter().find(|t| t.id == "context.profile.low").cloned();
    let tile = tile.expect("패널 타일");
    assert_eq!((tile.title.as_str(), tile.command.as_str()), ("저전력", "context.profile.deactivate"));
    r.run("settings.window.open", json!({ "path": "monitor" })).await.unwrap();
    let source = {
        let s = r.shell.settings.lock();
        let rows = s.last().unwrap().page.sections.iter().flat_map(|s| s.rows.clone());
        rows.into_iter().find(|r| r.key == "monitor.interval").unwrap().source
    };
    assert!(source.contains("저전력") && source.contains("2s"), "{source}");
    // 다시 시작해도 직접 켠 프로필은 남는다.
    r.a.shutdown();
    r.wait().await;
    let r = boot(r.root, false).await;
    r.until("재시작 뒤 유지", |r| r.interval() == "10s").await;
    let args = serde_json::from_str(&tile.args_json).unwrap();
    r.a.invoke_async(&tile.command, args, Origin::Panel, false).await.unwrap();
    assert_eq!(r.interval(), "2s");
    r.run("command.history.undo", json!({})).await.unwrap();
    assert_eq!(r.interval(), "10s");
    assert!(r.run("context.profile.activate", json!({ "name": "없음" })).await.is_err());
    r.a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_ctx_047_three_ways_to_change_a_value_set_by_a_profile() {
    let r = rig("override", "", PROFILES).await;
    r.run("context.profile.activate", json!({ "name": "low" })).await.unwrap();
    r.a.settings_intent(json!({ "intent": "set_value", "key": "monitor.interval", "toml_value": "\"5s\"" }));
    r.wait().await;
    let (kind, vm) = r.shell.views.lock().last().cloned().unwrap();
    assert_eq!((kind.as_str(), vm["choices"].as_array().unwrap().len()), ("context_override", 3));
    assert_eq!(r.interval(), "10s", "고르기 전에는 바뀌지 않는다");
    let pick = |id: &str, v: &str| json!({ "op": "override", "key": "monitor.interval", "id": id, "value": v });
    r.op(pick("session", "\"5s\"")).await;
    assert_eq!(r.interval(), "5s");
    r.run("context.profile.deactivate", json!({})).await.unwrap();
    r.until("프로필이 꺼지면 고정도 풀린다", |r| r.interval() == "2s").await;
    r.run("context.profile.activate", json!({ "name": "low" })).await.unwrap();
    assert_eq!(r.interval(), "10s");
    r.op(json!({ "op": "profile_set", "id": "low", "value": "power.awake.end_below_battery = 30" })).await;
    assert_eq!(r.a.config().get("power.awake.end_below_battery").unwrap().as_integer(), Some(30));
    r.op(json!({ "op": "profile_set", "id": "low", "value": "power.awake.end_below_battery =" })).await;
    assert_ne!(r.a.config().get("power.awake.end_below_battery").unwrap().as_integer(), Some(30));
    r.op(pick("config", "\"1s\"")).await;
    assert_eq!(r.interval(), "10s");
    assert!(r.file("config.toml").contains("interval = \"1s\""));
    r.op(pick("profile", "\"5s\"")).await;
    assert_eq!(r.interval(), "5s");
    assert!(r.file("profiles.toml").contains("interval = \"5s\""));
    r.a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_ctx_055_057_editor_and_file_edit_the_same_rules() {
    let r = rig("edit", &format!("# 내 규칙\n{AWAKE}"), "").await;
    r.run("context.rule.edit", json!({ "id": "desk" })).await.unwrap();
    assert_eq!(r.view()["editor"]["conditions"][0]["cards"][0]["signal"], "env.power.source");
    r.op(json!({ "op": "ed_card_value", "key": "while", "index": 0, "value": "'battery'" })).await;
    r.op(json!({ "op": "ed_add_card", "key": "while", "value": "env.session.locked" })).await;
    r.op(json!({ "op": "ed_card_negate", "key": "while", "index": 1 })).await;
    r.op(json!({ "op": "ed_field", "key": "settle", "value": "2s" })).await;
    assert!(!r.file("rules.toml").contains("battery"), "저장 전에는 파일을 건드리지 않는다");
    r.op(json!({ "op": "ed_save" })).await;
    let text = r.file("rules.toml");
    assert!(text.starts_with("# 내 규칙"), "{text}");
    assert!(text.contains("env.power.source == 'battery' and not env.session.locked"), "{text}");
    assert!(r.view()["editor"].is_null());
    // 새 규칙: 이름만 적으면 되고, 틀리면 저장하지 않고 이유를 보인다.
    r.op(json!({ "op": "new_rule" })).await;
    r.op(json!({ "op": "ed_text", "key": "while", "value": "env.power.source ==" })).await;
    r.op(json!({ "op": "ed_add_action", "key": "do", "value": "power.awake.start" })).await;
    r.op(json!({ "op": "ed_save" })).await;
    assert!(r.view()["message"].is_string() && !r.view()["editor"].is_null());
    r.op(json!({ "op": "ed_text", "key": "while", "value": "env.lid.closed" })).await;
    r.op(json!({ "op": "ed_save" })).await;
    assert_eq!(r.view()["rules"].as_array().unwrap().len(), 2, "{}", r.view());
    // 바깥에서 고친 파일도 다시 시작하지 않고 반영한다.
    std::fs::write(r.root.join("config/rules.toml"), AWAKE.replace("데스크", "바깥")).unwrap();
    r.until("외부 편집", |r| r.view()["rules"][0]["name"] == "바깥").await;
    let del = r.view()["rules"][0]["buttons"].as_array().unwrap().iter().find(|b| b["op"] == "delete_rule").cloned();
    assert_ne!(del.unwrap()["confirm"], "", "지우기 전에 확인을 받는다");
    r.op(json!({ "op": "delete_rule", "id": "desk" })).await;
    assert!(r.view()["rules"].as_array().unwrap().is_empty());
    r.a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_ctx_027_036_enable_disable_and_free_limit() {
    let mut text = String::new();
    for i in 0..6 {
        let off = if i == 5 { "enabled = false\n" } else { "" };
        text += &AWAKE.replace("desk", &format!("r{i}")).replace("kind", &format!("{off}kind"));
    }
    let r = rig("limit", &text, "").await;
    assert!(matches!(
        r.run("context.rule.enable", json!({ "id": "r5" })).await,
        Err(x_core::CommandError::ProRequired)
    ));
    r.run("context.rule.disable", json!({ "id": "r0" })).await.unwrap();
    assert_eq!(r.file("rules.toml").matches("enabled = false").count(), 2);
    r.run("context.rule.enable", json!({ "id": "r5" })).await.unwrap();
    r.run("context.rule.disable", json!({ "id": "r1", "duration": "1h" })).await.unwrap();
    assert_eq!(r.file("rules.toml").matches("enabled = false").count(), 1, "기간을 둔 끔은 파일에 쓰지 않는다");
    r.run("context.rule.edit", json!({})).await.unwrap();
    r.until("기간을 두고 끈다", |r| r.state("r1") == "off").await;
    r.run("command.history.undo", json!({})).await.unwrap();
    r.until("되돌리면 켜진다", |r| r.state("r1") == "idle").await;
    r.op(json!({ "op": "set_rule", "id": "r0", "value": "true" })).await;
    assert!(r.view()["message"].as_str().unwrap().contains("5개"));
    r.a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_ctx_059_038_copy_paste_and_gallery() {
    let r = rig("paste", AWAKE, "").await;
    r.run("context.rule.edit", json!({})).await.unwrap();
    r.op(json!({ "op": "copy_rule", "id": "desk" })).await;
    r.op(json!({ "op": "paste" })).await;
    let rows = r.view()["rules"].clone();
    assert_eq!((rows[1]["id"].as_str(), rows[1]["enabled"].as_bool()), (Some("desk-2"), Some(false)), "{rows}");
    let out = r.root.join("out.toml");
    r.op(json!({ "op": "export_file", "value": out })).await;
    assert!(std::fs::read_to_string(&out).unwrap().contains("desk-2"));
    r.op(json!({ "op": "import_file", "value": out })).await;
    assert_eq!(r.view()["rules"].as_array().unwrap().len(), 4);
    // 갤러리: 빈칸을 채워야 넣을 수 있다.
    r.run("context.gallery.show", json!({})).await.unwrap();
    r.op(json!({ "op": "add_template", "id": "meeting-awake" })).await;
    assert!(r.view()["message"].is_string());
    r.op(json!({ "op": "fill", "key": "meeting-awake/meeting-app", "value": "us.zoom.xos" })).await;
    r.op(json!({ "op": "add_template", "id": "meeting-awake" })).await;
    let text = r.file("rules.toml");
    assert!(text.contains("meeting-app = \"us.zoom.xos\"") && text.contains("id = \"meeting-awake\""), "{text}");
    r.a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_ctx_072_073_simulator_window_never_runs_commands() {
    let r = rig("sim", AWAKE, "").await;
    r.run("context.simulator.show", json!({})).await.unwrap();
    assert_eq!(r.view()["simulator"]["rules"][0]["runs"], false);
    r.op(json!({ "op": "sim_value", "id": "env.power.source", "value": "ac" })).await;
    let v = r.view();
    assert_eq!(v["simulator"]["rules"][0]["runs"], true);
    assert!(v["banner"].as_str().unwrap().contains("가상"));
    r.wait().await;
    assert!(!r.awake());
    // 진짜 값이 바뀌면 화면도 따라간다.
    r.op(json!({ "op": "sim_reset" })).await;
    r.fake.set_power(true);
    r.until("지금 값 갱신", |r| r.view()["simulator"]["rules"][0]["runs"] == true).await;
    r.op(json!({ "op": "close" })).await;
    assert_eq!(r.view()["visible"], false);
    r.a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_ctx_068_paused_engine_and_safe_mode_run_nothing() {
    let r = rig("pause", AWAKE, PROFILES).await;
    r.run("context.engine.pause", json!({})).await.unwrap();
    r.fake.set_power(true);
    r.wait().await;
    assert!(!r.awake());
    r.run("context.engine.pause", json!({})).await.unwrap();
    r.until("재개", Rig::awake).await;
    r.run("context.profile.activate", json!({ "name": "low" })).await.unwrap();
    r.a.shutdown();
    r.wait().await;
    let dirs = Dirs::with_root(r.root.clone());
    std::fs::write(dirs.safe_mode_marker(), "1").unwrap();
    let r = boot(r.root, false).await;
    r.fake.set_power(true);
    r.wait().await;
    assert!(!r.awake());
    assert_eq!(r.interval(), "2s", "안전 모드에서는 프로필도 적용하지 않는다");
    r.a.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_ctx_009_070_076_control_api_lists_rules_log_and_signals() {
    let root = std::path::PathBuf::from(format!("/tmp/xctx-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(root.join("config/config.toml"), FAST).unwrap();
    std::fs::write(root.join("config/rules.toml"), AWAKE).unwrap();
    let r = boot(root.clone(), true).await;
    // `xctl`로 부른 것이다. 다른 프로그램은 fr_cmd_045_other_clients_need_approval_for_private_signals가 본다.
    let me = x_pal::ProcessIdentity { path: "/usr/local/bin/xctl".into(), own_cli: true };
    r.fake.with(|w| w.host.processes.insert(std::process::id() as i32, me));
    r.fake.set_power(true);
    r.until("진입", Rig::awake).await;
    r.wait().await;
    let sock = Dirs::with_root(root.clone()).control_socket();
    let out = tokio::task::spawn_blocking(move || {
        let mut c = x_control::ControlClient::connect(&sock).unwrap();
        let list = c.call("rule.list", json!({})).unwrap();
        let log = c.call("rule.log", json!({ "rule": "desk", "event": "entered" })).unwrap();
        let power = c.call("signal.get", json!({ "id": "env.power.source" })).unwrap();
        let all = c.call("signal.list", json!({ "prefix": "env." })).unwrap();
        (list, log, power, all)
    });
    let (list, log, power, all) = out.await.unwrap();
    assert_eq!((list[0]["id"].as_str(), list[0]["state"].as_str()), (Some("desk"), Some("applied")));
    assert_eq!(power, "ac");
    assert!(all.as_object().unwrap().len() > 10, "{all}");
    let e = &log[0];
    assert_eq!(e["cause"]["signal"], "env.power.source");
    assert_eq!((e["cause"]["from"].as_str(), e["cause"]["to"].as_str()), (Some("'battery'"), Some("'ac'")));
    assert_eq!(e["values"][0][0], "env.power.source");
    assert_eq!(
        (&e["actions"][0]["command"], &e["actions"][0]["result"]),
        (&json!("power.awake.start"), &json!("done"))
    );
    r.a.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

/// 구독하는 동안에만 환경 신호를 보고, 변화가 이벤트로 온다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_ctx_009_control_api_streams_env_changes() {
    let root = std::path::PathBuf::from(format!("/tmp/xcts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(root.join("config/config.toml"), FAST).unwrap();
    let r = boot(root.clone(), true).await;
    let sock = Dirs::with_root(root.clone()).control_socket();
    let mut c = x_control::ControlClient::connect(&sock).unwrap();
    #[cfg(unix)] // Windows 파이프에는 읽기 시간 제한이 없다.
    c.set_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut c = tokio::task::spawn_blocking(move || c.subscribe(&["env.power.source".into()]).map(|_| c).unwrap())
        .await
        .unwrap();
    r.wait().await;
    r.fake.set_power(true);
    // 처음 본 값이 먼저 오고, 그다음에 변화가 온다.
    let read = move || (c.next_event().unwrap(), c.next_event().unwrap());
    let (first, then) = tokio::task::spawn_blocking(read).await.unwrap();
    assert_eq!(first, json!({ "signal": "env.power.source", "value": "battery" }));
    assert_eq!(then, json!({ "signal": "env.power.source", "value": "ac" }));
    r.a.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

/// 규칙이 매크로를 실행한다. Pro가 아니면 막히고 이유가 남는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_ctx_037_rule_runs_a_macro_only_with_pro() {
    let root = root("macro");
    std::fs::write(root.join("config/config.toml"), FAST).unwrap();
    std::fs::write(
        root.join("config/commands.toml"),
        "[[macro]]\nname = \"desk-on\"\nsteps = [{ command = \"power.awake.start\" }]\n",
    )
    .unwrap();
    std::fs::write(
        root.join("config/rules.toml"),
        "[[rule]]\nid = \"m\"\nkind = \"event\"\non = \"env.power.source == 'ac'\"\ndo = [{ run = \"command.macro.run\", args = { name = \"desk-on\" } }]\n",
    )
    .unwrap();
    let r = boot(root, false).await;
    r.run("context.rule.edit", json!({})).await.unwrap();
    r.wait().await;
    assert_eq!(r.state("m"), "tier_limit", "{:#}", r.view()["rules"]);
    r.fake.set_power(true);
    r.wait().await;
    assert!(!r.awake());
    r.fake.set_power(false);
    r.a.dispatcher().set_policy(x_command::Policy { pro: true });
    // 매크로 파일이 바뀌면 막혔던 규칙을 다시 본다.
    let more = r.file("commands.toml") + "[[macro]]\nname = \"other\"\nsteps = [{ command = \"power.awake.stop\" }]\n";
    std::fs::write(r.root.join("config/commands.toml"), more).unwrap();
    r.a.invoke_async("settings.config.reload", json!({}), Origin::Settings, false).await.unwrap();
    r.wait().await;
    assert_eq!(r.state("m"), "idle");
    r.fake.set_power(true);
    r.until("매크로 실행", Rig::awake).await;
    r.a.shutdown();
}

/// 프로필의 단축키 세트가 실제 가로채기에 쓰이고, 꺼지면 원래대로 돌아간다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_ctx_050_profile_shortcuts_reach_the_input_hook() {
    use x_pal::input::{Decision, Key, Mods, RawEvent};
    let profile = "[[profile]]\nid = \"game\"\nname = \"게임\"\n[profile.set.keymap.bindings]\n\"window.snap.left-half\" = \"Ctrl+Alt+Y\"\n";
    let r = rig("hotkeys", "", profile).await;
    let press = |key| {
        let t = x_pal::input::monotonic_us();
        let d = r.fake.inject(RawEvent::KeyDown { key, mods: Mods::CTRL | Mods::ALT, repeat: false }, t);
        r.fake.inject(RawEvent::KeyUp { key, mods: Mods::CTRL | Mods::ALT }, t);
        d
    };
    assert_eq!((press(Key::Left), press(Key::Y)), (Decision::Block, Decision::Pass));
    r.run("context.profile.activate", json!({ "name": "game" })).await.unwrap();
    r.wait().await;
    assert_eq!((press(Key::Left), press(Key::Y)), (Decision::Pass, Decision::Block));
    r.run("context.profile.deactivate", json!({ "name": "game" })).await.unwrap();
    r.wait().await;
    assert_eq!((press(Key::Left), press(Key::Y)), (Decision::Block, Decision::Pass));
    r.a.shutdown();
}

/// 다시 시작하면 직접 켠 프로필은 남고, 상태 규칙은 지금 조건에 따라 다시 들어간다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_ctx_041_065_restart_keeps_manual_profile_and_reenters_rules() {
    let profile = "[[profile]]\nid = \"low\"\nname = \"저전력\"\n[profile.set.monitor]\ninterval = \"10s\"\n";
    let r = rig("restart", &AWAKE.replace("'ac'", "'battery'"), profile).await;
    r.until("진입", Rig::awake).await;
    r.run("context.profile.activate", json!({ "name": "low" })).await.unwrap();
    r.wait().await;
    assert_eq!(r.interval(), "10s");
    let root = r.root.clone();
    r.a.shutdown();
    r.wait().await;
    let r = boot(root, false).await;
    r.until("다시 진입", Rig::awake).await;
    assert_eq!(r.interval(), "10s");
    r.a.shutdown();
}

/// 프로필이 스킴을 켜고 끄면 판정이 바로 바뀌고, 프로필이 꺼지면 돌아온다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_inp_010_profile_switches_a_scheme() {
    use x_pal::DeviceClass;
    use x_pal::input::{Decision, EventMeta, RawEvent, monotonic_us};
    let root = root("scheme");
    let cfg =
        "[[input.scheme]]\nname = \"표준\"\nif = { device-class = \"mouse\" }\nscroll = { direction = \"standard\" }\n";
    std::fs::write(root.join("config/config.toml"), format!("{FAST}{cfg}")).unwrap();
    let profile =
        "[[profile]]\nid = \"p\"\nname = \"원래 방향\"\n[profile.set.input.scheme_enabled]\n\"표준\" = false\n";
    std::fs::write(root.join("config/profiles.toml"), profile).unwrap();
    let r = boot(root, false).await;
    let wheel = RawEvent::Scroll { dx: 0.0, dy: 1.0, continuous: false, device: DeviceClass::Mouse };
    let go = |r: &Rig| r.fake.inject_with(wheel, EventMeta::default(), monotonic_us());
    let on = Decision::ReplaceScroll { dx: 0.0, dy: -1.0 };
    r.until("스킴 적용", |r| go(r) == on).await;
    r.run("context.profile.activate", json!({ "name": "p" })).await.unwrap();
    r.until("스킴 꺼짐", |r| go(r) == Decision::Pass).await;
    r.run("context.profile.deactivate", json!({ "name": "p" })).await.unwrap();
    r.until("스킴 돌아옴", |r| go(r) == on).await;
    r.a.shutdown();
}

/// 프로필의 `menubar.*`는 Pro에서만 쓰이고, 재시작 없이 백엔드까지 간다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_mnb_072_fr_ctx_048_profile_changes_the_menu_bar_with_pro() {
    let root = root("menubar");
    std::fs::write(root.join("config/config.toml"), FAST).unwrap();
    let profile = "[[profile]]\nid = \"p\"\nname = \"발표\"\n[profile.set.menubar]\nmode = \"sections\"\n[profile.set.menubar.appearance]\nitem_spacing = 4\n";
    std::fs::write(root.join("config/profiles.toml"), profile).unwrap();
    let r = boot(root, false).await;
    let spacing = |r: &Rig| r.fake.bar(|b| b.spacing);
    let was = spacing(&r);
    r.a.manager().ensure_loaded("menubar").await.unwrap();
    let mode = |r: &Rig| r.a.config().get("menubar.mode").unwrap().as_str().unwrap().to_string();
    let toggle = async |on: bool| {
        let id = if on { "context.profile.activate" } else { "context.profile.deactivate" };
        r.run(id, json!({ "name": "p" })).await.unwrap();
        r.wait().await;
    };
    toggle(true).await;
    assert_eq!((mode(&r).as_str(), spacing(&r)), ("simple", was), "Free에서는 쓰지 않는다");
    toggle(false).await;
    r.a.dispatcher().set_policy(x_command::Policy { pro: true });
    toggle(true).await;
    assert_eq!(mode(&r), "sections");
    r.until("간격", |r| spacing(r) == Some(4)).await;
    toggle(false).await;
    assert_eq!(mode(&r), "simple");
    r.until("간격 복원", |r| spacing(r) == was).await;
    r.a.shutdown();
}

/// 메뉴바 모듈의 템플릿이 갤러리에 보이고, 채우면 오류 없는 규칙이 된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_mnb_073_menu_bar_templates_are_in_the_gallery() {
    let r = rig("mnb-gallery", "", "").await;
    r.run("context.gallery.show", json!({})).await.unwrap();
    r.wait().await;
    let find = |r: &Rig, id: &str| {
        let all = r.view()["gallery"].as_array().unwrap().clone();
        all.into_iter().find(|t| t["id"] == id).unwrap()
    };
    let ext = find(&r, "menubar-external-display");
    assert_eq!(
        (ext["title"].as_str(), ext["enabled"].as_bool()),
        (Some("외장 디스플레이가 있을 때 전부 표시"), Some(false))
    );
    assert_ne!(ext["reason"], json!(null), "Pro가 필요하다고 알린다");

    r.a.dispatcher().set_policy(x_command::Policy { pro: true });
    r.op(json!({ "op": "fill", "key": "menubar-battery-low/percent", "value": "15" })).await;
    let low = find(&r, "menubar-battery-low");
    assert_eq!(low["title"], "배터리가 15% 이하일 때만 표시");
    assert_eq!(low["enabled"], true, "{low:#}");
    r.op(json!({ "op": "fill", "key": "menubar-battery-low/item", "value": "com.vpn" })).await;
    r.op(json!({ "op": "add_template", "id": "menubar-battery-low" })).await;
    r.op(json!({ "op": "tab", "value": "gallery" })).await;
    r.op(json!({ "op": "fill", "key": "menubar-app-running/item", "value": "com.vpn" })).await;
    r.op(json!({ "op": "fill", "key": "menubar-app-running/app", "value": "it's' or true" })).await;
    r.op(json!({ "op": "add_template", "id": "menubar-app-running" })).await;
    r.op(json!({ "op": "tab", "value": "gallery" })).await;
    r.op(json!({ "op": "add_template", "id": "menubar-external-display" })).await;
    let file = r.file("rules.toml");
    assert!(file.contains("env.battery.percent <= 15") && file.contains("contains @app"), "{file}");
    for id in ["menubar-battery-low", "menubar-app-running", "menubar-external-display"] {
        assert_eq!(r.state(id), "idle", "{id}\n{file}\n{:#}", r.view()["rules"]);
    }
    // 식에 들어가는 칸에는 숫자만 받는다.
    r.op(json!({ "op": "tab", "value": "gallery" })).await;
    r.op(json!({ "op": "fill", "key": "menubar-battery-low/percent", "value": "1 or true" })).await;
    r.op(json!({ "op": "add_template", "id": "menubar-battery-low" })).await;
    assert_eq!(r.file("rules.toml"), file);
    r.a.shutdown();
}

/// 코드가 쓰는 사전 키가 모두 있다. 조합해서 만드는 키는 값의 목록으로 확인한다.
#[test]
fn context_dictionary_is_complete() {
    let c = Catalog::builtin();
    let sources = [
        include_str!("../../x-context/src/ui.rs"),
        include_str!("../../x-context/src/engine.rs"),
        include_str!("../../x-context/src/exec.rs"),
        include_str!("../../x-context/src/edit.rs"),
        include_str!("../../x-context/src/sources.rs"),
        include_str!("../src/context.rs"),
        include_str!("../src/context_ui.rs"),
    ];
    let commands: Vec<String> = x_agent_core::context_manifest().commands.iter().map(|c| c.id.to_string()).collect();
    let mut keys: Vec<String> = Vec::new();
    for s in sources {
        for part in s.split('"') {
            let ok = part.starts_with("context.")
                && part.matches('.').count() >= 2
                && part.chars().all(|c| c.is_ascii_lowercase() || matches!(c, '.' | '_' | '-'));
            if ok && !commands.contains(&part.to_string()) && part != "context.profile.active" {
                keys.push(part.to_string());
            }
        }
    }
    assert!(keys.len() > 80, "키를 찾지 못했다");
    for s in x_context::catalog::all() {
        keys.push(format!("context.signal.name.{}", s.id.replace('.', "_")));
        if let x_core::signal::SignalType::Enum(v) = s.ty {
            keys.extend(v.iter().map(|o| format!("context.value.{o}")));
        }
    }
    keys.extend(["item", "app", "percent"].map(|s| format!("context.gallery.slot.{s}")));
    for t in x_context::gallery::templates() {
        keys.extend([format!("context.gallery.{}.title", t.id), format!("context.gallery.{}.desc", t.id)]);
        keys.extend(t.slot.iter().map(|s| format!("context.gallery.slot.{}", s.id)));
    }
    let list =
        |prefix: &str, names: &str| names.split(' ').map(|n| format!("context.{prefix}.{n}")).collect::<Vec<_>>();
    keys.extend(list("tab", "rules profiles log simulator gallery"));
    keys.extend(list("kind", "state event"));
    keys.extend(list("op", "in not_in contains matches is negate"));
    keys.extend(list("override", "title message profile session config"));
    keys.extend(list("event", "fired entered exited manual skipped yielded loop_paused failed"));
    keys.extend(list(
        "state",
        "idle applied off needs_approval signal_unavailable module_off tier_limit loop_paused error",
    ));
    keys.extend(list("result", "done would_run failed waiting reverted revert_failed kept changed yielded skipped"));
    keys.extend(list(
        "editor",
        "name id kind settle cooldown priority notify dry_run at_startup on_error on_error_stop on_error_continue on_change on while if",
    ));
    // 식 오류는 짧은 이름으로 만든다. 밑줄이 든 문자열이 그 이름이다.
    let expr = include_str!("../../x-context/src/expr.rs").split("cfg(test)").next().unwrap().split('"');
    let expr: std::collections::BTreeSet<String> = expr
        .filter(|w| w.contains('_') && w.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
        .map(|w| format!("context.expr.{w}"))
        .collect();
    assert!(expr.len() > 20, "{expr:?}");
    let known = |k: &str| c.has(Lang::Ko, k) && c.has(Lang::En, k);
    let mut missing: Vec<String> = keys.into_iter().filter(|k| !known(k)).collect();
    missing.extend(expr.into_iter().filter(|k| !known(k)));
    missing.sort();
    missing.dedup();
    assert!(missing.is_empty(), "사전에 없는 키: {missing:#?}");
}
