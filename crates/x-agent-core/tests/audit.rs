//! 독립 감사에서 나온 결함의 회귀 시험: 바깥 호출자, 가져온 설정, Pro 변화, 설정 화면.

mod support;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use support::*;
use x_cloud::mock::{GOOD_KEY, MockServer};
use x_control::ControlClient;
use x_core::signal::{MODULE_SIGNALS, SignalType};
use x_core::store::Ledger;
use x_core::{ArgKind, CommandError, Origin, Tier};
use x_pal::{Capability, ProcessIdentity, Remedy};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::*;

const OTHER: &str = "/Applications/Other.app/other";

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

async fn rig(name: &str, config: &str) -> Rig {
    let d = dirs(name);
    std::fs::write(d.config.join("config.toml"), config).unwrap();
    start(Fake::new(Profile::Macos), d).await
}

/// 제어 API가 켜진 에이전트. 이 시험 프로세스가 `xctl`인지 다른 프로그램인지 고른다.
async fn api_rig(name: &str, config: &str, own_cli: bool) -> Rig {
    let d = dirs(name);
    std::fs::write(d.config.join("config.toml"), config).unwrap();
    let r = start_with(Fake::new(Profile::Macos), d, |o| o.control_api = true).await;
    be(&r, own_cli);
    r
}

fn be(r: &Rig, own_cli: bool) {
    let id = ProcessIdentity { path: OTHER.into(), own_cli };
    r.fake.with(|w| w.host.processes.insert(std::process::id() as i32, id));
}

async fn call(r: &Rig, method: &'static str, p: Value) -> Result<Value, String> {
    let sock = r.dirs.control_socket();
    let run = move || ControlClient::connect(&sock).unwrap().call(method, p).map_err(|e| format!("{e:?}"));
    tokio::task::spawn_blocking(run).await.unwrap()
}

async fn press(r: &Rig, b: &ActionVm) -> Result<x_core::Outcome, CommandError> {
    r.run(&b.command, serde_json::from_str(&b.args_json).unwrap(), Origin::Hud).await
}

async fn pro(r: &Rig, m: &MockServer) {
    let c = r.a.cloud();
    m.trust(&c.license, &c.update, &c.service);
    r.run("settings.license.activate", json!({ "key": GOOD_KEY }), Origin::Settings).await.unwrap();
    assert!(r.a.is_pro());
}

/// 있던 파일은 어느 경로로 불러도 덮어쓰지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_069_export_never_overwrites() {
    let r = rig("a-exp", "[window]\ngap = 6\n").await;
    for id in ["settings.bundle.export", "settings.diagnostics.export"] {
        let to = r.dirs.data.join(format!("{id}.keep.zip"));
        std::fs::write(&to, "소중한 파일").unwrap();
        let o = r.run(id, json!({ "path": to }), Origin::Palette).await.unwrap();
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "소중한 파일", "{id}");
        let made = o.result.unwrap()["path"].as_str().unwrap().to_string();
        assert!(made != to.display().to_string() && std::path::Path::new(&made).exists(), "{made}");
    }
    r.a.shutdown();
}

/// 바깥에서 준 경로는 문구에 보이고, "항상 허용"이 없으며, 매번 묻는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_042_outside_path_is_shown_and_always_asked() {
    let r = api_rig("a-path", "[window]\ngap = 6\n", false).await;
    let to = r.dirs.data.join("out.xbundle");
    r.a.db().trust_add("url", "web", "settings.bundle.export").unwrap();
    r.a.db().trust_add("client", OTHER, "settings.bundle.export").unwrap();
    let args = json!({ "path": to });
    let e = r.run("settings.bundle.export", args.clone(), Origin::Url("web".into())).await;
    assert!(matches!(e, Err(CommandError::NeedsConfirmation)), "{e:?}");
    let h = r.rec.hud();
    assert!(h.text.contains(&to.display().to_string()) && h.text.contains("web"), "{}", h.text);
    assert!(h.secondary.is_none(), "경로에는 항상 허용이 없다");
    // 제어 API의 전용 메서드도 같은 문을 지난다.
    assert!(call(&r, "config.export", args.clone()).await.is_err());
    assert!(!to.exists());
    let h = r.rec.hud();
    assert!(h.text.contains(OTHER) && h.text.contains("out.xbundle"), "{}", h.text);
    press(&r, &h.action.unwrap()).await.unwrap();
    assert!(to.exists(), "확인하면 내보낸다");
    be(&r, true);
    let v = call(&r, "config.export", args).await.unwrap();
    assert!(v["path"].as_str().unwrap() != to.display().to_string(), "xctl도 덮어쓰지 않는다: {v}");
    r.a.shutdown();
}

/// 다른 프로그램은 설정을 바꿀 때마다 확인을 받는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_045_other_clients_ask_before_writing_settings() {
    let r = api_rig("a-set", "[window]\ngap = 6\n", false).await;
    let gap = || r.a.config().get("window.gap").unwrap().as_integer().unwrap();
    assert!(call(&r, "config.set", json!({ "key": "window.gap", "value": "9" })).await.is_err());
    assert_eq!(gap(), 6);
    let h = r.rec.hud();
    assert!(h.text.contains("window.gap") && h.text.contains('9') && h.text.contains(OTHER), "{}", h.text);
    assert!(h.secondary.is_none(), "설정 쓰기에는 항상 허용이 없다");
    press(&r, &h.action.unwrap()).await.unwrap();
    assert_eq!(gap(), 9);
    assert!(call(&r, "config.set", json!({ "key": "window.gap", "value": "10" })).await.is_err(), "다음에도 묻는다");
    // 커맨드로 돌아가는 길도 막혀 있다.
    let direct =
        json!({ "id": "settings.config.set", "args": { "key": "window.gap", "value": "3", "__confirmed": true } });
    assert!(call(&r, "command.run", direct).await.is_err());
    assert_eq!(gap(), 9);
    be(&r, true);
    call(&r, "config.set", json!({ "key": "window.gap", "value": "11", "target": "local" })).await.unwrap();
    assert_eq!(gap(), 11);
    assert!(r.config_text("local.toml").contains("11"));
    r.a.shutdown();
}

/// 앱 이름, 네트워크 이름, 규칙 기록은 프로그램마다 허용해야 읽는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_045_other_clients_need_approval_for_private_signals() {
    let r = api_rig("a-sig", "[window]\ngap = 6\n", false).await;
    r.a.manager().env().bus.set("command.last.id", json!("window.snap.left-half"));
    assert!(call(&r, "signal.get", json!({ "id": "env.power.source" })).await.is_ok(), "민감하지 않은 값은 읽는다");
    let private = json!({ "id": "command.last.id" });
    assert!(call(&r, "signal.get", private.clone()).await.is_err());
    let h = r.rec.hud();
    assert!(h.text.contains(OTHER), "{}", h.text);
    assert!(call(&r, "rule.log", json!({})).await.is_err());
    let all = call(&r, "signal.list", json!({})).await.unwrap();
    assert!(all.get("command.last.id").is_none() && all.get("env.app.frontmost").is_none(), "{all}");
    assert!(all.get("env.power.source").is_some());
    // 구독에서도 빠진다.
    let sock = r.dirs.control_socket();
    let mut c = ControlClient::connect(&sock).unwrap();
    // 이름 있는 파이프에는 제한 시간이 없다.
    #[cfg(unix)]
    c.set_timeout(Some(Duration::from_millis(1500))).unwrap();
    let mut c = tokio::task::spawn_blocking(move || c.subscribe(&[]).map(|_| c).unwrap()).await.unwrap();
    r.a.manager().env().bus.set("command.last.id", json!("window.snap.right-half"));
    r.a.manager().env().bus.set("window.drag.active", json!(true));
    let ev = tokio::task::spawn_blocking(move || c.next_event().unwrap()).await.unwrap();
    assert_eq!(ev["signal"], "window.drag.active", "{ev}");

    let _ = call(&r, "signal.get", private.clone()).await;
    press(&r, &r.rec.hud().action.expect("항상 허용")).await.unwrap();
    assert_eq!(call(&r, "signal.get", private.clone()).await.unwrap(), "window.snap.right-half");
    assert!(call(&r, "rule.log", json!({})).await.is_ok());
    // 누군지 모르는 상대에게는 허용할 길을 주지 않는다.
    r.fake.with(|w| w.host.processes.clear());
    assert!(call(&r, "signal.get", private).await.is_err());
    assert!(r.rec.hud().action.is_none());
    r.a.shutdown();
}

/// 선언한 타입과 실제 값이 같아야 규칙이 뜻대로 평가된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_ctx_003_signals_carry_the_declared_type() {
    fn check(r: &Rig, at: &str) {
        let bus = &r.a.manager().env().bus;
        for s in MODULE_SIGNALS {
            let Some(v) = bus.get(s.id) else { continue };
            let ok = match s.ty {
                SignalType::Bool => v.is_boolean(),
                SignalType::Int | SignalType::Duration => v.is_i64() || v.is_u64(),
                SignalType::Float => v.is_number(),
                SignalType::Str | SignalType::Time => v.is_string(),
                SignalType::Enum(list) => v.as_str().is_some_and(|v| list.is_empty() || list.contains(&v)),
                SignalType::Set => v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
            };
            // 표본이 없는 지표와 관리하지 않는 충전 상한은 "값 없음"이다 (specs/06 §신호).
            let none = ["monitor.", "power.charge.", "power.battery."].iter().any(|p| s.id.starts_with(p));
            assert!(ok || v.is_null() && none, "{at}: {} = {v} ({:?})", s.id, s.ty);
        }
    }
    let m = MockServer::start(now());
    let d = dirs("a-types");
    std::fs::write(d.config.join("config.toml"), "[settings.update]\nauto_check = false\nauto_download = false\n")
        .unwrap();
    let perms = Arc::new(Perms::default());
    let r = start_with(Fake::new(Profile::Macos), d, |o| o.permissions = Some(perms.clone())).await;
    let get = |id: &str| r.a.manager().env().bus.get(id).unwrap_or(Value::Null);
    check(&r, "시작");
    assert!(get("settings.permissions.blocked").as_i64().unwrap() > 0);
    assert_eq!((get("settings.update.available"), get("settings.sync.state")), (json!(false), json!("off")));
    pro(&r, &m).await;
    m.publish("stable", "99.0.0", b"new app", now());
    r.run("settings.update.check", json!({}), Origin::Settings).await.unwrap();
    assert_eq!(get("settings.update.available"), json!(true));
    check(&r, "업데이트");
    r.page("sync").await;
    r.set("sync.create", "true").await;
    r.sheet_set("sync-recovery", "saved", "true").await;
    r.button("sync-recovery", "done").await;
    settle().await;
    assert_eq!(get("settings.sync.state"), json!("idle"));
    r.set("window.gap", "3").await;
    assert_eq!(get("settings.sync.state"), json!("pending"));
    check(&r, "올릴 것이 있음");
    r.run("settings.sync.pause", json!({}), Origin::Settings).await.unwrap();
    assert_eq!(get("settings.sync.state"), json!("paused"));
    check(&r, "멈춤");
    r.a.shutdown();
}

const MACRO: &str = "[[macro]]\nname = \"desk-on\"\nsteps = [{ command = \"power.awake.start\" }]\n";
const MACRO_RULE: &str = "[[rule]]\nid = \"desk\"\nname = \"데스크\"\nkind = \"state\"\nwhile = \"env.power.source == 'ac'\"\ndo = [{ run = \"command.macro.run\", args = { name = \"desk-on\" } }]\n";
const FAST: &str = "[context]\nstartup_settle = \"0s\"\n[context.settle]\n\"env.power.source\" = \"0s\"\n";

async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..100 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("기다렸지만 되지 않음: {what}");
}

/// 라이선스를 켜거나 풀면 규칙이 곧바로 따라간다. 다시 시작해도 처음부터 Pro로 평가한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_ctx_037_license_change_rechecks_rules() {
    let m = MockServer::start(now());
    let d = dirs("a-pro");
    std::fs::write(d.config.join("config.toml"), FAST).unwrap();
    std::fs::write(d.config.join("commands.toml"), MACRO).unwrap();
    std::fs::write(d.config.join("rules.toml"), MACRO_RULE).unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    r.fake.set_power(true);
    let awake = |r: &Rig| r.a.manager().env().bus.get("power.awake.active") == Some(json!(true));
    settle().await;
    assert!(!awake(&r), "Pro가 아니면 매크로 규칙은 막힌다");
    pro(&r, &m).await;
    until("활성화 뒤 적용", || awake(&r)).await;
    r.a.invoke_async("settings.license.deactivate", json!({}), Origin::Settings, true).await.unwrap();
    until("해제 뒤 이탈", || !awake(&r)).await;
    pro(&r, &m).await;
    until("다시 적용", || awake(&r)).await;
    let (fake, d) = (r.fake.clone(), r.dirs.clone());
    r.a.shutdown();
    settle().await;
    drop(r);

    let r = start_trusting(fake, d, |a| {
        let c = a.cloud();
        m.trust(&c.license, &c.update, &c.service);
    })
    .await;
    until("다시 시작한 뒤 적용", || awake(&r)).await;
    let log = r.a.db().rule_activity(Some("desk"), Some("blocked"), 50);
    let since = log.iter().filter(|x| x.detail.to_string().contains("tier")).count();
    let before = r.a.db().rule_activity(Some("desk"), None, 50).len();
    assert!(since <= 2, "시작할 때 티어로 막힌 적이 없다: {since}/{before}");
    r.a.shutdown();
}

/// 라이선스 해제는 화면에서 사람만 한다 (specs/11 §5).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_set_061_license_is_released_only_by_hand() {
    let m = MockServer::start(now());
    let r = rig("a-lic", "[window]\ngap = 1\n").await;
    pro(&r, &m).await;
    r.a.db().trust_add("cli", "", "settings.license.deactivate").unwrap();
    for o in [Origin::Cli, Origin::Rule("r".into())] {
        let e = r.a.invoke_async("settings.license.deactivate", json!({}), o.clone(), true).await;
        assert!(matches!(e, Err(CommandError::Denied { .. })), "{o:?}: {e:?}");
    }
    assert!(r.a.is_pro());
    r.a.shutdown();
}

/// 이미 멈춘 단축키를 시간을 주어 또 멈추면 풀리지 않고 그 시간으로 바뀐다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hotkey_pause_with_a_duration_extends() {
    let r = rig("a-pause", "[window]\ngap = 1\n").await;
    let paused = || r.a.status_json()["input"]["hotkeys_paused"] == json!(true);
    let pause = |a: Value| r.run("command.hotkeys.pause", a, Origin::Cli);
    pause(json!({})).await.unwrap();
    pause(json!({ "duration": 3600 })).await.unwrap();
    assert!(paused(), "멈춘 채로 있어야 한다");
    pause(json!({ "duration": 1 })).await.unwrap();
    assert!(paused());
    until("새 시간이 지나면 풀린다", || !paused()).await;
    pause(json!({})).await.unwrap();
    pause(json!({})).await.unwrap();
    assert!(!paused(), "시간이 없으면 지금처럼 번갈아 바뀐다");
    r.a.shutdown();
}

/// "지금 실행"도 엔진 정지와 티어를 따른다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_ctx_071_run_now_respects_pause_and_tier() {
    let d = dirs("a-run");
    std::fs::write(d.config.join("config.toml"), FAST).unwrap();
    std::fs::write(d.config.join("commands.toml"), MACRO).unwrap();
    let plain = "[[rule]]\nid = \"plain\"\nname = \"보통\"\nkind = \"event\"\non = \"env.power.source == 'ac'\"\ndo = [{ run = \"power.awake.start\" }]\n";
    std::fs::write(d.config.join("rules.toml"), format!("{MACRO_RULE}{plain}")).unwrap();
    let r = start(Fake::new(Profile::Macos), d.clone()).await;
    let run = |id: &str| r.run("context.rule.run", json!({ "id": id }), Origin::Palette);
    assert!(run("desk").await.is_err(), "Pro 액션이 있는 규칙");
    r.run("context.engine.pause", json!({}), Origin::Palette).await.unwrap();
    assert!(run("plain").await.is_err(), "멈춘 동안");
    r.run("context.engine.pause", json!({}), Origin::Palette).await.unwrap();
    run("plain").await.unwrap();
    r.a.shutdown();
    drop(r);
    std::fs::write(d.safe_mode_marker(), "1").unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    let e = r.run("context.rule.run", json!({ "id": "plain" }), Origin::Palette).await;
    assert!(e.is_err(), "안전 모드");
    r.a.shutdown();
}

/// 진단 번들에 네트워크 이름, 별칭 값, 앱 목록 같은 것이 남지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_101_conditions_and_names_are_hidden() {
    let d = dirs("a-diag");
    let config = "[window]\ngap = 2\nignore = [\"com.secret.app\"]\n[monitor]\ninterval = \"5s\"\n[capture.upload]\nendpoint = \"https://secret.example\"\n";
    std::fs::write(d.config.join("config.toml"), config).unwrap();
    let rules = "[alias]\nhome = \"SecretWifi\"\n[[rule]]\nid = \"r\"\nname = \"secret name\"\nwhile = \"env.wifi.ssid == 'SecretNet' && env.battery.percent < 20\"\ndo = [{ run = \"power.awake.start\" }]\n";
    std::fs::write(d.config.join("rules.toml"), rules).unwrap();
    std::fs::write(d.config.join("profiles.toml"), "[[profile]]\nid = \"p\"\nname = \"secret profile\"\n").unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    r.run("settings.diagnostics.export", json!({}), Origin::Palette).await.unwrap();
    let mut all = String::new();
    let parts: Vec<String> = match &row(&r.rec.sheet().sections, "view").control {
        ControlVm::Choice { options, .. } => options.iter().map(|o| o.0.clone()).collect(),
        c => panic!("{c:?}"),
    };
    for p in parts {
        r.sheet_set("diagnostics", "view", &json!(p).to_string()).await;
        all += &r.rec.sheet().code.unwrap_or_default();
    }
    assert!(!all.to_lowercase().contains("secret"), "{all}");
    for keep in ["power.awake.start", "env.wifi.ssid", "env.battery.percent < 20", "5s", "gap = 2"] {
        assert!(all.contains(keep), "{keep}: {all}");
    }
    r.a.shutdown();
}

/// 받아 둔 파일이 그 사이 바뀌었으면 종료할 때 설치하지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_091_package_is_checked_again_at_quit() {
    for swap in [false, true] {
        let m = MockServer::start(now());
        let r = rig(&format!("a-quit{swap}"), "[settings.update]\nauto_check = false\n").await;
        let c = r.a.cloud();
        m.trust(&c.license, &c.update, &c.service);
        m.publish("stable", "99.0.0", b"new app", now());
        r.run("settings.update.check", json!({}), Origin::Settings).await.unwrap();
        r.button("update", "next_launch").await;
        settle().await;
        if swap {
            for f in std::fs::read_dir(r.dirs.cache.join("updates")).unwrap().flatten() {
                std::fs::write(f.path(), b"evil app").unwrap();
            }
        }
        r.a.shutdown();
        assert_eq!(r.fake.with(|w| w.host.installed.len()), usize::from(!swap));
    }
}

/// 번들과 링크로 온 규칙은 꺼진 채로 들어온다. 손으로 켜야 한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_070_imported_rules_arrive_switched_off() {
    let r = rig("a-imp", "[window]\ngap = 1\n").await;
    r.a.set_import_for_test(&r.dirs.data, Arc::new(x_import::handle));
    std::fs::write(
        r.dirs.config.join("rules.toml"),
        "[[rule]]\nid = \"mine\"\nname = \"mine\"\non = \"env.lid.closed\"\ndo = [{ run = \"power.awake.stop\" }]\n",
    )
    .unwrap();
    r.run("settings.config.reload", json!({}), Origin::Cli).await.unwrap();
    let shared = r.dirs.data.join("shared.toml");
    let body = "schema = 1\n[[rule]]\nid = \"new\"\nname = \"new\"\nenabled = true\non = \"env.lid.closed\"\ndo = [{ run = \"power.awake.start\" }]\n[[rule]]\nid = \"mine\"\nname = \"mine\"\non = \"env.lid.closed\"\ndo = [{ run = \"power.awake.start\" }]\n";
    std::fs::write(&shared, body).unwrap();
    r.run("settings.bundle.import", json!({ "path": shared }), Origin::Palette).await.unwrap();
    r.button("import", "apply").await;
    let t: toml::Table = toml::from_str(&r.config_text("rules.toml")).unwrap();
    let rules = t["rule"].as_array().unwrap();
    assert_eq!(rules.len(), 2, "{t}");
    assert!(rules.iter().all(|x| x.get("enabled").and_then(|v| v.as_bool()) == Some(false)), "{t}");
    r.a.shutdown();
}

/// 링크로는 이 컴퓨터 안의 서버에 요청하지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_070_links_do_not_reach_loopback() {
    let m = MockServer::start(now());
    let r = rig("a-link", "[window]\ngap = 1\n").await;
    let url = format!("{}/x.toml", m.url);
    let e = r.run("settings.bundle.import", json!({ "url": url }), Origin::Palette).await.unwrap_err();
    assert_eq!(e.message().key, "cloud.error.bad_url");
    assert!(m.state.lock().log.is_empty(), "요청이 나가지 않는다");
    r.a.shutdown();
}

// ───────────────────────────── 설정 화면 ─────────────────────────────

/// 필요 없거나 이미 허용한 권한에도 OS 설정으로 가는 버튼이 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_033_every_permission_links_to_os_settings() {
    let perms = Arc::new(Perms::default());
    perms.0.lock().insert(x_pal::Permission::Accessibility, x_pal::PermissionState::Granted);
    let r = start_with(Fake::new(Profile::Macos), dirs("a-perm"), |o| o.permissions = Some(perms.clone())).await;
    let page = r.page("permissions").await;
    for p in [
        "accessibility",
        "input-monitoring",
        "screen-recording",
        "full-disk-access",
        "automation",
        "notifications",
        "location",
    ] {
        let x = row(&page.sections, &format!("permission:{p}"));
        let ControlVm::Button { command, args_json, .. } = &x.control else { panic!("{p}: {:?}", x.control) };
        assert!(!x.source.is_empty(), "{p}: 상태를 보인다");
        perms.1.lock().clear();
        r.run(command.as_deref().unwrap(), serde_json::from_str(args_json).unwrap(), Origin::Settings).await.unwrap();
        assert!(perms.1.lock().contains(&format!("open:{p}")), "{p}: {:?}", perms.1.lock());
    }
    r.a.shutdown();
}

fn mos() -> Vec<x_pal::AppEntry> {
    vec![app("com.caldis.Mos", "Mos", true)]
}

/// 겹치는 앱이 있으면 커맨드로 켜도 먼저 알린다. 규칙과 CLI는 물을 화면이 없으므로 바로 켠다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_047_every_switch_warns_before_enabling() {
    let d = dirs("a-dup");
    std::fs::write(d.config.join("config.toml"), "[input]\nenabled = false\n").unwrap();
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.apps = mos());
    let r = start(fake, d).await;
    let on = || r.a.manager().is_enabled("input");
    let id = json!({ "module": "input" });
    r.run("settings.module.enable", id.clone(), Origin::Palette).await.unwrap();
    assert_eq!(r.rec.sheet().id, "module-enable");
    assert!(!on(), "답하기 전에는 켜지 않는다");
    r.button("module-enable", "enable").await;
    assert!(on());
    r.run("settings.module.disable", id.clone(), Origin::Cli).await.unwrap();
    assert!(!on());
    r.run("settings.module.enable", id, Origin::Cli).await.unwrap();
    assert!(on());
    r.a.shutdown();
}

/// 온보딩의 모듈 단계에서도 켜기 전에 알리고 같은 선택지를 준다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_047_onboarding_warns_before_enabling() {
    let d = dirs("a-dup2");
    std::fs::write(d.config.join("config.toml"), "[input]\nenabled = false\n").unwrap();
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.apps = mos());
    let r = start(fake, d).await;
    r.run("settings.onboarding.start", json!({ "step": "modules" }), Origin::Palette).await.unwrap();
    let id = r.rec.sheet().id;
    r.sheet_set(&id, "module.input", "true").await;
    let s = r.rec.sheet();
    let c = rows(&s.sections).into_iter().find(|x| x.key == "conflict.mos.input").expect("고르는 줄").clone();
    assert!(matches!(c.control, ControlVm::Choice { .. }));
    assert!(!r.a.manager().is_enabled("input"));
    r.a.shutdown();
}

/// 모든 설정 키가 `x://settings/` 링크로 열리고 그 줄이 강조된다. 검색 링크는 검색 결과를 연다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_052_every_key_opens_by_link() {
    let r = rig("a-link2", "[window]\ngap = 2\n").await;
    r.run("settings.window.open", json!({ "path": "search?q=gap" }), Origin::Url("web".into())).await.ok();
    r.run("settings.window.open", json!({ "path": "search?q=gap" }), Origin::Palette).await.unwrap();
    let vm = r.settings_vm();
    assert_eq!(vm.search, "gap");
    assert!(vm.search_results.iter().any(|h| h.id == "window.gap"));
    let mut bad = Vec::new();
    for label in x_agent_core::setting_label_keys() {
        let Some(key) = label.strip_prefix("settings.key.") else { continue };
        r.run("settings.window.open", json!({ "path": key.replace('.', "/") }), Origin::Palette).await.unwrap();
        if r.settings_vm().page.highlight.as_deref() != Some(key) {
            bad.push(key.to_string());
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
    r.a.shutdown();
}

/// 해결 버튼은 해결 방법에 맞는 곳으로 가고, 지원하지 않는 설정은 이유와 함께 비활성이다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_055_remedies_and_unsupported_rows() {
    let r = rig("a-cap", "[window]\ngap = 2\n").await;
    let blocked = Capability::blocked(
        "command.not_in_this_version",
        Remedy::ChangeSystemSetting("x-apple.systempreferences:test".into()),
    );
    r.fake.set_capability("windows", blocked);
    r.fake.set_capability("pointer", Capability::unsupported("command.not_in_this_version"));
    let page = r.page("window").await;
    let v = page.availability.iter().find(|v| v.remedy_label.is_some()).expect("버튼");
    let (id, args) = (v.remedy_command.clone().unwrap(), v.remedy_args.clone());
    r.run(&id, serde_json::from_str(&args).unwrap(), Origin::Settings).await.unwrap();
    let want = ShellRequest::OpenUrl { url: "x-apple.systempreferences:test".into() };
    assert!(r.rec.requests.lock().contains(&want), "{:?}", r.rec.requests.lock());
    let page = r.page("input").await;
    let p = row(&page.sections, "input.default.pointer.speed");
    assert!(p.disabled_reason.as_deref().is_some_and(|s| !s.is_empty()));
    assert!(row(&page.sections, "input.default.scroll.speed").disabled_reason.is_none());
    r.a.shutdown();
}

/// 모듈 화면의 요약에 메모리와 분당 깨어남이 있고 "자세히"가 영수증을 연다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_057_summary_links_to_the_receipt() {
    let r = rig("a-use", "[window]\ngap = 2\n").await;
    let page = r.page("window").await;
    assert!(page.usage.contains("메모리") && page.usage.contains("분당"), "{}", page.usage);
    let more = &page.sections.last().unwrap().rows[0];
    let ControlVm::Button { command, args_json, .. } = &more.control else { panic!("{more:?}") };
    r.run(command.as_deref().unwrap(), serde_json::from_str(args_json).unwrap(), Origin::Settings).await.unwrap();
    assert_eq!(r.settings_vm().page.id, "receipt");
    r.a.shutdown();
}

/// 커맨드로 꺼도 영향 범위를 먼저 보인다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_058_disable_command_shows_impact() {
    let r = rig("a-off", "[window]\ngap = 2\n").await;
    r.run("settings.module.disable", json!({ "module": "window" }), Origin::Palette).await.unwrap();
    let s = r.rec.sheet();
    assert_eq!(s.id, "module-disable");
    assert!(!rows(&s.sections).is_empty());
    assert!(r.a.manager().is_enabled("window"));
    r.button("module-disable", "disable").await;
    assert!(!r.a.manager().is_enabled("window"));
    r.a.shutdown();
}

/// Pro 전용 설정은 표시와 함께 비활성이고, Pro가 되면 풀린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_061_pro_settings_are_marked() {
    let m = MockServer::start(now());
    let r = rig("a-prokey", "[window]\ngap = 2\n").await;
    let key = "power.charge.heat.pause_above";
    let x = row(&r.page("power").await.sections, key).clone();
    assert!(x.pro && x.disabled_reason.is_some(), "{x:?}");
    assert!(!row(&r.page("window").await.sections, "window.gap").pro);
    pro(&r, &m).await;
    let x = row(&r.page("power").await.sections, key).clone();
    assert!(x.pro && x.disabled_reason.is_none(), "{x:?}");
    r.a.shutdown();
}

/// 멈춘 것의 목록에 규칙 수, 무제한 보존, Pro 프로필, 규칙에서만 Pro인 커맨드가 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_095_stopped_list_is_complete() {
    let d = dirs("a-stop");
    std::fs::write(d.config.join("config.toml"), "[launcher.clipboard]\nretention_days = 0\n").unwrap();
    let mut rules = String::new();
    for n in 0..7 {
        rules += &format!(
            "[[rule]]\nid = \"r{n}\"\nname = \"규칙{n}\"\non = \"env.lid.closed\"\ndo = [{{ run = \"power.awake.start\" }}]\n"
        );
    }
    std::fs::write(d.config.join("rules.toml"), rules).unwrap();
    std::fs::write(
        d.config.join("profiles.toml"),
        "[[profile]]\nid = \"meet\"\nname = \"회의\"\n[profile.set]\nmenubar.reveal.hover = false\n",
    )
    .unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    let page = r.page("license").await;
    let text: Vec<String> = rows(&page.sections).iter().map(|x| format!("{} {:?}", x.label, x.control)).collect();
    let text = text.join("\n");
    for want in ["규칙5", "규칙6", "회의", "보존"] {
        assert!(text.contains(want), "{want}: {text}");
    }
    assert!(!text.contains("규칙4"), "한도 안의 규칙은 돈다");
    r.a.shutdown();
}

/// 멈춘 모듈의 타일에 이유가 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_105_fault_tile_tells_why() {
    let r = rig("a-fault", "[window]\ngap = 2\n").await;
    r.run("command.panel.toggle", json!({}), Origin::Hotkey).await.unwrap();
    let tile = || r.rec.panel_vm().tiles.into_iter().find(|t| t.id == "notice.fault.monitor").expect("타일");
    for n in 0..4 {
        r.a.manager().ensure_loaded("monitor").await.unwrap();
        r.a.manager().fault("monitor", "센서를 읽지 못함".into()).await;
        settle().await;
        assert!(tile().subtitle.contains("센서를 읽지 못함"), "{n}: {}", tile().subtitle);
        if n < 3 {
            tokio::time::sleep(Duration::from_millis(1000 << n)).await;
        }
    }
    // 재시도 한도를 넘겨 꺼진 것도 그렇게 적는다.
    assert!(tile().subtitle.contains("껐"), "{}", tile().subtitle);
    let page = r.page("monitor").await;
    assert!(page.availability.iter().any(|v| v.reason.contains("센서를 읽지 못함")), "{:?}", page.availability);
    r.a.shutdown();
}

/// 제거하면 포인터가 전 값으로 돌아가고 등록이 풀린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_111_uninstall_restores_the_pointer() {
    let r = rig("a-un", "[window]\ngap = 2\n").await;
    r.a.db().record("input", "pointer", json!({ "speed": 0.7, "acceleration": true })).unwrap();
    let before = r.fake.with(|w| w.pointer);
    r.run("settings.app.uninstall", json!({}), Origin::Palette).await.unwrap();
    r.button("uninstall", "uninstall").await;
    settle().await;
    let after = r.fake.with(|w| w.pointer);
    assert_ne!(format!("{before:?}"), format!("{after:?}"));
    assert!(format!("{after:?}").contains("0.7"), "{after:?}");
    assert!(r.fake.with(|w| w.host.unregistered));
}

/// 되돌리지 못한 것이 있으면 손으로 되돌리는 방법을 보이고, 계속할지 묻는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_111_failed_restore_asks_before_going_on() {
    let r = rig("a-un2", "[window]\ngap = 2\n").await;
    r.a.db().record("input", "pointer", json!({ "speed": 0.7, "acceleration": true })).unwrap();
    r.fake.set_capability("pointer", Capability::unsupported("command.not_in_this_version"));
    r.run("settings.app.uninstall", json!({}), Origin::Palette).await.unwrap();
    r.sheet_set("uninstall", "erase", "true").await;
    r.button("uninstall", "uninstall").await;
    settle().await;
    let s = r.rec.sheet();
    let bad = rows(&s.sections).into_iter().find(|x| x.error.is_some()).cloned().expect("실패한 줄");
    assert!(bad.description.contains("시스템 설정"), "손으로 되돌리는 방법: {bad:?}");
    assert!(!r.fake.with(|w| w.host.unregistered), "답하기 전에는 등록을 지우지 않는다");
    assert!(r.dirs.config.join("config.toml").exists());
    let ids: Vec<_> = s.buttons.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(ids, ["cancel", "retry", "continue"]);
    r.button("uninstall", "continue").await;
    settle().await;
    assert!(r.fake.with(|w| w.host.unregistered));
    assert!(!r.dirs.config.join("config.toml").exists(), "계속하면 고른 대로 지운다");
}

// ───────────────────────────── 커맨드 표면 ─────────────────────────────

/// 팔레트에서 실패하면 닫지 않고 안에 이유를 보인다. 런처가 있을 때와 없을 때 모두.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_031_palette_shows_the_error_inside() {
    for launcher in [false, true] {
        let r = rig(&format!("a-pal{launcher}"), &format!("[launcher]\nenabled = {launcher}\n")).await;
        settle().await;
        let open = if launcher { "launcher.palette.toggle" } else { "command.palette.toggle" };
        r.run(open, json!({}), Origin::Hotkey).await.unwrap();
        settle().await;
        let last = || r.rec.palettes.lock().last().cloned().unwrap();
        assert!(last().visible);
        r.a.palette_intent(json!({ "intent": "query_changed", "text": "되돌리기", "composing": false }));
        settle().await;
        let id = "command.history.undo";
        assert!(
            last().sections.iter().flat_map(|s| &s.rows).any(|x| x.id.contains(id)),
            "launcher={launcher} q={:?} {:?}",
            last().query,
            last().sections
        );
        let row = last().sections.iter().flat_map(|s| s.rows.clone()).find(|x| x.id.contains(id)).unwrap();
        r.a.palette_intent(json!({ "intent": "activate_row", "id": row.id }));
        settle().await;
        settle().await;
        let vm = last();
        assert!(vm.visible, "launcher={launcher}: 닫지 않는다");
        assert_eq!(vm.message.as_deref(), Some("되돌릴 동작이 없습니다"), "launcher={launcher}");
        assert_eq!(vm.query, "되돌리기", "launcher={launcher}: 입력을 남긴다");
        r.a.shutdown();
    }
}

/// 타일을 눌러 실패하면 그 타일에 이유가 보이고, 성공하면 사라진다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_031_panel_tile_shows_the_error() {
    let r = rig("a-tile", "[window]\ngap = 2\n").await;
    r.a.manager().ensure_loaded("power").await.unwrap();
    r.run("command.panel.toggle", json!({}), Origin::Hotkey).await.unwrap();
    settle().await;
    let tile = |id: &str| r.rec.panel_vm().tiles.into_iter().find(|t| t.id == id);
    let t = r.rec.panel_vm().tiles.into_iter().find(|t| t.command == "power.awake.toggle").expect("깨어 있기 타일");
    r.fake.fail_next("power", x_pal::PalError::Os("시험".into()));
    let args = || serde_json::from_str(&t.args_json).unwrap_or(json!({}));
    let e = r.run(&t.command, args(), Origin::Panel).await;
    assert!(e.is_err());
    let bad = tile(&t.id).unwrap();
    assert_eq!(bad.state, TileState::Attention);
    assert!(!bad.subtitle.is_empty() && bad.subtitle != t.subtitle, "{bad:?}");
    r.run(&t.command, args(), Origin::Panel).await.unwrap();
    assert_ne!(tile(&t.id).unwrap().state, TileState::Attention);
    r.a.shutdown();
}

/// 되돌리기 안내에 단축키가 함께 나온다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_031_undo_hint_shows_the_shortcut() {
    let r = rig("a-undo", "[window]\ngap = 2\n").await;
    std::fs::write(r.dirs.config.join("keymap.toml"), "[bindings]\n\"command.history.undo\" = \"ctrl+alt+z\"\n")
        .unwrap();
    r.run("settings.config.reload", json!({}), Origin::Cli).await.unwrap();
    r.a.invoke_async("settings.config.reset", json!({ "section": "window" }), Origin::Palette, true).await.unwrap();
    let h = r.rec.hud();
    let label = h.action.expect("되돌리기").label;
    assert!(label.contains("되돌리기") && label.contains('Z'), "{label}");
    r.a.shutdown();
}

/// 활동 기록을 볼 수 있다: 언제, 어디서, 무엇이, 어떤 결과로.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_037_activity_can_be_seen() {
    let r = rig("a-hist", "[window]\ngap = 2\n").await;
    r.run("command.hotkeys.pause", json!({}), Origin::Cli).await.unwrap();
    let _ = r.run("command.history.undo", json!({}), Origin::Hotkey).await;
    r.run("command.history.show", json!({}), Origin::Palette).await.unwrap();
    let s = r.rec.sheet();
    assert_eq!(s.id, "activity");
    let list = rows(&s.sections);
    let undo = list.iter().find(|x| x.label.contains("되돌리기")).expect("되돌리기 줄");
    assert!(undo.description.contains("단축키") && undo.error.is_some(), "{undo:?}");
    assert!(list.iter().any(|x| x.description.contains("명령줄")), "{list:?}");
    // 명령줄에서는 창을 열지 않고 결과만 준다.
    let n = r.rec.views.lock().len();
    let o = r.run("command.history.show", json!({}), Origin::Cli).await.unwrap();
    assert!(o.result.unwrap().as_array().is_some_and(|a| a.len() >= 2));
    assert_eq!(r.rec.views.lock().len(), n);
    r.a.shutdown();
}

/// 단축키를 받는 동안에는 이미 쓰는 조합이 실행되지 않는다. 사용자가 멈춘 것은 그대로 둔다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_cmd_020_recording_holds_global_shortcuts() {
    let r = rig("a-record", "[window]\ngap = 1\n").await;
    let paused = || r.a.status_json()["input"]["hotkeys_paused"] == json!(true);
    let record = |on: bool| r.a.on_shell_intent(json!({ "intent": "record_shortcut", "on": on }));
    record(true).await;
    assert!(paused());
    record(false).await;
    assert!(!paused());
    record(true).await;
    r.a.on_shell_intent(json!({ "intent": "close" })).await;
    assert!(!paused(), "창을 닫으면 풀린다");
    r.run("command.hotkeys.pause", json!({}), Origin::Cli).await.unwrap();
    record(true).await;
    record(false).await;
    assert!(paused(), "사용자가 멈춘 것은 풀지 않는다");
    r.a.shutdown();
}

/// 경로를 받는 커맨드는 모듈이 무엇이든 밖에서 부르면 매번 묻는다. 허용해 둔 적이 있어도 같다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_cmd_042_every_path_command_asks_outside_callers() {
    let r = api_rig("a-paths", "[archive]\nenabled = true\n", false).await;
    settle().await;
    let is_path =
        |k: &ArgKind| matches!(k, ArgKind::Path) || matches!(k, ArgKind::List { item } if **item == ArgKind::Path);
    let specs: Vec<_> = {
        let reg = r.a.dispatcher().registry();
        let hidden = reg.get(&"archive.browse.list".into()).map(|e| e.spec.clone());
        reg.visible(x_pal::OsKind::Macos).map(|e| e.spec.clone()).chain(hidden).collect()
    };
    let mut seen = Vec::new();
    for s in specs.iter().filter(|s| s.tier == Tier::Free && r.a.dispatcher().availability(&s.id).is_ok()) {
        let paths: Vec<_> = s.args.iter().filter(|a| is_path(&a.kind)).collect();
        if paths.is_empty() {
            continue;
        }
        let id = s.id.as_str();
        r.a.db().trust_add("url", "web", id).unwrap();
        r.a.db().trust_add("client", OTHER, id).unwrap();
        let args: serde_json::Map<_, _> = paths
            .iter()
            .map(|a| (a.name.clone(), if a.kind == ArgKind::Path { json!("/tmp/x-a") } else { json!(["/tmp/x-a"]) }))
            .collect();
        let e = r.run(id, Value::Object(args.clone()), Origin::Url("web".into())).await;
        assert!(matches!(e, Err(CommandError::NeedsConfirmation)), "{id}: {e:?}");
        assert!(r.rec.hud().text.contains("/tmp/x-a") && r.rec.hud().secondary.is_none(), "{id}: {}", r.rec.hud().text);
        let e = call(&r, "command.run", json!({ "id": id, "args": args })).await.unwrap_err();
        assert!(e.contains("needs_confirmation"), "{id}: {e}");
        seen.push(id.to_string());
    }
    for want in ["archive.extract.to", "archive.create.custom", "archive.browse.list", "settings.bundle.export"] {
        assert!(seen.iter().any(|s| s == want), "{want}: {seen:?}");
    }
    // 긴 목록 뒤에 놓을 자리와 덮어쓰기를 숨길 수 없다.
    let many: Vec<_> = (0..40).map(|n| format!("/tmp/x-{n}.zip")).collect();
    let args = json!({ "path": many, "dest": "/tmp/target", "conflict": "overwrite", "delete_source": true, "password": "hunter2" });
    let _ = r.run("archive.extract.to", args, Origin::Url("web".into())).await;
    let t = r.rec.hud().text;
    for want in ["/tmp/x-0.zip", "37", "/tmp/target", "overwrite", "휴지통"] {
        assert!(t.contains(want), "{want}: {t}");
    }
    assert!(t.lines().count() < 9 && !t.contains("hunter2"), "{t}");
    r.a.shutdown();
}
