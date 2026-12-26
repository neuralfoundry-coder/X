//! 라이선스, 업데이트, 동기화 (specs/11 §4.10–4.12): 로컬 모의 서버로 확인한다.

mod support;

use serde_json::json;
use support::*;
use x_agent_core::Agent;
use x_cloud::mock::{GOOD_KEY, MockServer};
use x_core::store::StateStore;
use x_core::{CommandError, Origin};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::*;

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

fn trust(a: &Agent, m: &MockServer) {
    let c = a.cloud();
    m.trust(&c.license, &c.update, &c.service);
}

async fn rig(name: &str, m: &MockServer, config: &str) -> Rig {
    let d = dirs(name);
    std::fs::write(d.config.join("config.toml"), config).unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    trust(&r.a, m);
    r
}

async fn activate(r: &Rig) {
    r.run("settings.license.activate", json!({ "key": GOOD_KEY }), Origin::Settings).await.unwrap();
    assert!(r.a.is_pro());
}

/// 서버와 키가 없는 제품 빌드는 Pro를 켤 수 없고, 아무 데도 연결하지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_061_no_key_means_no_pro() {
    let d = dirs("nokey");
    std::fs::write(d.config.join("config.toml"), "[window]\ngap = 1\n").unwrap();
    let r = start(Fake::new(Profile::Macos), d).await;
    let e = r.run("settings.license.activate", json!({ "key": GOOD_KEY }), Origin::Settings).await.unwrap_err();
    assert_eq!(e.message().key, "license.error.no_key");
    let e = r.run("settings.update.check", json!({}), Origin::Settings).await.unwrap_err();
    assert_eq!(e.message().key, "cloud.error.not_configured");
    assert!(!r.a.is_pro());
    // 상태 DB를 고쳐도 켜지지 않는다.
    r.a.db().set("settings", "was_pro", json!(true));
    r.run("settings.config.reload", json!({}), Origin::Cli).await.unwrap();
    assert!(!r.a.is_pro());
    r.a.shutdown();
}

/// FR-SET-061: 활성화 → Pro 커맨드 허용 → 해제. 다른 기기의 토큰은 쓸 수 없다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_061_license_opens_pro_commands() {
    let m = MockServer::start(now());
    let r = rig("lic", &m, "[window]\ngap = 1\n").await;
    let sync = || r.run("settings.sync.now", json!({}), Origin::Hotkey);
    let e = r.run("settings.license.activate", json!({ "key": "WRONG" }), Origin::Settings).await.unwrap_err();
    assert!(matches!(e, CommandError::Failed { .. }));
    assert!(matches!(sync().await, Err(CommandError::ProRequired)));
    activate(&r).await;
    assert_eq!(sync().await.unwrap_err().message().key, "sync.error.off", "티어는 통과한다");
    // 설정 파일에는 키도 토큰도 없다.
    for f in std::fs::read_dir(&r.dirs.config).unwrap().flatten().filter(|f| f.path().is_file()) {
        assert!(!std::fs::read_to_string(f.path()).unwrap().contains(GOOD_KEY));
    }
    let text = std::fs::read(r.dirs.data.join("state.db")).unwrap();
    assert!(!String::from_utf8_lossy(&text).contains(GOOD_KEY), "활동 기록에도 남지 않는다");
    let signal = || r.a.manager().env().bus.get("core.license.pro");
    assert_eq!(signal(), Some(json!(true)), "모듈은 이 신호로 Pro 여부를 안다");
    let page = r.page("license").await;
    assert!(rows(&page.sections).iter().any(|x| x.control == ControlVm::Info { value: "이 기기".into() }));

    // 토큰을 다른 기기에 옮겨도 소용없다.
    let secrets = r.fake.with(|w| w.secrets.clone());
    let other = rig("lic2", &m, "[window]\ngap = 1\n").await;
    other.fake.with(|w| w.secrets = secrets);
    r.a.invoke_async("settings.license.deactivate", json!({}), Origin::Settings, true).await.unwrap();
    assert!(!r.a.is_pro());
    assert_eq!(signal(), Some(json!(false)));
    let token = other.fake.with(|w| w.secrets.values().next().cloned()).unwrap();
    let e = other
        .run("settings.license.activate", json!({ "key": String::from_utf8_lossy(&token) }), Origin::Settings)
        .await
        .unwrap_err();
    assert!(!other.a.is_pro() && matches!(e, CommandError::Failed { .. }));
    r.a.shutdown();
    other.a.shutdown();
}

/// FR-SET-090, 091, 092, 093: 확인하고, 바뀐 점을 보이고, 고른 때에만 설치한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_091_update_shows_notes_and_waits() {
    let m = MockServer::start(now());
    let r = rig("upd", &m, "[settings.update]\nauto_check = false\n").await;
    let o = r.run("settings.update.check", json!({}), Origin::Settings).await;
    assert!(o.is_err() || o.unwrap().result.unwrap()["available"].is_null());
    m.publish("stable", "99.0.0", b"new app", now());
    m.publish("beta", "99.1.0-beta.1", b"beta app", now());
    let o = r.run("settings.update.check", json!({}), Origin::Settings).await.unwrap();
    assert_eq!(o.result.unwrap()["available"], "99.0.0", "안정 채널은 베타를 받지 않는다");
    let s = r.rec.sheet();
    assert!(s.title.contains("99.0.0") && s.code.as_deref() == Some("99.0.0의 바뀐 점"));
    assert!(r.fake.with(|w| w.host.installed.is_empty()));
    assert!(!r.rec.requests.lock().contains(&ShellRequest::Restart));
    r.button("update", "next_launch").await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(r.fake.with(|w| w.host.installed.is_empty()), "종료할 때까지 바꾸지 않는다");
    r.a.shutdown();
    assert_eq!(r.fake.with(|w| w.host.installed.len()), 1);
}

/// 변조된 파일은 설치하지 않는다. 베타 채널. 되돌리기 (FR-SET-104).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_092_update_rejects_tampering_and_rolls_back() {
    let m = MockServer::start(now());
    let r = rig("upd2", &m, "[settings.update]\nauto_check = false\nauto_download = false\nchannel = \"beta\"\n").await;
    m.publish("beta", "99.1.0-beta.1", b"beta app", now());
    m.state.lock().files.insert("/files/99.1.0-beta.1.zip".into(), b"evil app".to_vec());
    let o = r.run("settings.update.check", json!({}), Origin::Settings).await.unwrap();
    assert_eq!(o.result.unwrap()["available"], "99.1.0-beta.1");
    let e = r.run("settings.update.install", json!({"later": false}), Origin::Settings).await;
    assert!(e.is_err() && r.fake.with(|w| w.host.installed.is_empty()));
    m.publish("beta", "99.1.0-beta.1", b"beta app", now());
    r.run("settings.update.install", json!({"later": false}), Origin::Settings).await.unwrap();
    assert_eq!(r.fake.with(|w| w.host.installed.len()), 1);
    assert!(r.rec.requests.lock().contains(&ShellRequest::Restart));
    let e = r.run("settings.update.rollback", json!({}), Origin::Settings).await;
    assert!(matches!(e, Err(CommandError::NeedsConfirmation)), "먼저 묻는다");
    r.a.invoke_async("settings.update.rollback", json!({}), Origin::Settings, true).await.unwrap();
    assert!(r.fake.with(|w| w.host.rolled_back));
    r.a.shutdown();
}

/// 새 버전으로 처음 켜면 한 번만 알린다 (FR-SET-091).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_091_whats_new_is_shown_once() {
    let m = MockServer::start(now());
    let r = rig("whats", &m, "[window]\ngap = 1\n").await;
    r.a.db().set("settings", "version", json!("0.0.1"));
    r.a.db().set("settings", "pending_notes", json!("바뀐 점 본문"));
    let (fake, d) = (r.fake.clone(), r.dirs.clone());
    r.a.shutdown();
    drop(r);
    let r = start(fake, d).await;
    r.run("command.panel.toggle", json!({}), Origin::Hotkey).await.unwrap();
    let tiles = r.rec.panel_vm().tiles;
    assert!(tiles.iter().any(|t| t.id == "notice.update"), "{:?}", tiles.iter().map(|t| &t.id).collect::<Vec<_>>());
    r.a.shutdown();
}

/// FR-SET-079, 080, 081, 082, 083: 만들기 → 복구 키 → 다른 기기 → 겹친 변경 → 끄기.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_set_081_sync_between_two_devices() {
    let m = MockServer::start(now());
    let a = rig("sync-a", &m, "[window]\ngap = 4\n").await;
    std::fs::write(a.dirs.config.join("local.toml"), "[window]\ngap_outer = 9\n").unwrap();
    a.page("sync").await;
    a.set("sync.create", "true").await;
    assert!(a.rec.hud().text.contains("Pro"), "Pro가 아니면 켤 수 없다: {}", a.rec.hud().text);
    activate(&a).await;
    a.set("sync.create", "true").await;
    let s = a.rec.sheet();
    let key = s.code.clone().expect("복구 키");
    assert!(!s.buttons[0].enabled, "보관했다고 답해야 닫힌다");
    a.button("sync-recovery", "close").await;
    assert!(a.rec.sheet().visible);
    a.sheet_set("sync-recovery", "saved", "true").await;
    a.button("sync-recovery", "done").await;
    settle().await;
    {
        let st = m.state.lock();
        let sent = st.log.iter().map(|(_, b)| b.as_str()).collect::<String>();
        assert!(!sent.contains("gap") && !sent.contains("local.toml"), "서버는 내용과 기기 전용 파일을 보지 못한다");
        assert!(!sent.contains(&key));
    }

    let b = rig("sync-b", &m, "[power.awake]\nend_on_battery = true\n").await;
    activate(&b).await;
    b.page("sync").await;
    b.set("sync.recovery", "\"WRONG-KEY\"").await;
    assert!(b.a.config().get("window.gap").unwrap().as_integer() != Some(4));
    b.set("sync.recovery", &json!(key).to_string()).await;
    settle().await;
    assert_eq!(b.a.config().get("window.gap").unwrap().as_integer(), Some(4));
    assert!(b.a.config().get("window.gap_outer").unwrap().as_integer() != Some(9));

    // 두 기기에서 같은 값을 다르게 고친다.
    a.set("window.gap", "10").await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    b.set("window.gap", "20").await;
    a.run("settings.sync.now", json!({}), Origin::Settings).await.unwrap();
    let o = b.run("settings.sync.now", json!({}), Origin::Settings).await.unwrap();
    assert_eq!(o.result.unwrap()["conflicts"], 1);
    a.run("settings.sync.now", json!({}), Origin::Settings).await.unwrap();
    assert_eq!(a.a.config().get("window.gap").unwrap().as_integer(), Some(20), "나중 것이 이긴다");
    let page = b.page("sync").await;
    let c = row(&page.sections, "sync.conflict:0");
    assert!(c.description.contains("20") && c.description.contains("10"), "{}", c.description);
    b.set("sync.conflict:0", "true").await;
    assert_eq!(b.a.config().get("window.gap").unwrap().as_integer(), Some(10));

    // 일시 정지와 끄기. 기기의 설정은 남는다.
    b.run("settings.sync.pause", json!({}), Origin::Settings).await.unwrap();
    let e = b.run("settings.sync.now", json!({}), Origin::Settings).await.unwrap_err();
    assert_eq!(e.message().key, "sync.error.paused");
    b.run("settings.sync.pause", json!({}), Origin::Settings).await.unwrap();
    b.set("sync.off", "true").await;
    let e = b.run("settings.sync.now", json!({}), Origin::Settings).await.unwrap_err();
    assert_eq!(e.message().key, "sync.error.off");
    assert_eq!(b.a.config().get("window.gap").unwrap().as_integer(), Some(10));
    a.set("sync.delete", "true").await;
    assert!(m.state.lock().sync.is_null());
    assert_eq!(a.a.config().get("window.gap").unwrap().as_integer(), Some(20));
    a.a.shutdown();
    b.a.shutdown();
}

/// FR-SET-080: 이미 쓰는 기기가 코드를 보고 승인한다. FR-SET-084: 다른 동기화와 겹치면 경고한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_set_080_084_approval_and_folder_warning() {
    let m = MockServer::start(now());
    let a = rig("appr-a", &m, "[window]\ngap = 4\n").await;
    std::fs::create_dir_all(a.dirs.config.join(".git")).unwrap();
    activate(&a).await;
    a.page("sync").await;
    a.set("sync.create", "true").await;
    assert_eq!(a.rec.sheet().id, "sync-folder");
    assert!(m.state.lock().sync.is_null());
    a.button("sync-folder", "continue").await;
    a.set("sync.create", "true").await;
    a.sheet_set("sync-recovery", "saved", "true").await;
    a.button("sync-recovery", "done").await;

    let b = rig("appr-b", &m, "[window]\ngap = 1\n").await;
    activate(&b).await;
    b.page("sync").await;
    b.set("sync.request", "true").await;
    b.set("sync.finish", "true").await;
    assert!(b.rec.hud().text.contains("승인"), "승인 전에는 연결되지 않는다");
    a.run("settings.sync.now", json!({}), Origin::Settings).await.unwrap();
    let ask = |vm: &x_viewmodel::SettingsVm| {
        rows(&vm.page.sections).into_iter().find(|x| x.key.starts_with("sync.approve:")).cloned().unwrap()
    };
    a.page("sync").await;
    let key = ask(&a.settings_vm()).key;
    // 새 기기의 약속을 받아 두고, 새 기기가 난수를 밝힌 뒤에 코드가 나온다.
    a.set(&key, "true").await;
    b.set("sync.finish", "true").await;
    let desc = row(&b.settings_vm().page.sections, "sync.finish").description.clone();
    let code: String = desc.chars().filter(char::is_ascii_digit).collect();
    assert_eq!(code.len(), 6, "{desc}");
    a.set(&key, "true").await;
    let shown = ask(&a.settings_vm()).description;
    assert!(shown.contains(&code), "{shown} / {code}");
    a.set(&key, "true").await;
    b.set("sync.finish", "true").await;
    settle().await;
    b.run("settings.sync.now", json!({}), Origin::Settings).await.unwrap();

    // 기기를 빼면 키가 바뀌고 새 복구 키를 보여 준다. 빠진 기기는 더 맞출 수 없다.
    a.page("sync").await;
    let gone = rows(&a.settings_vm().page.sections)
        .into_iter()
        .find(|x| x.key.starts_with("sync.remove:"))
        .unwrap()
        .key
        .clone();
    a.set(&gone, "true").await;
    let s = a.rec.sheet();
    assert!(s.visible && s.id == "sync-recovery" && s.code.is_some());
    a.sheet_set("sync-recovery", "saved", "true").await;
    a.button("sync-recovery", "done").await;
    a.run("settings.sync.now", json!({}), Origin::Settings).await.unwrap();
    let e = b.run("settings.sync.now", json!({}), Origin::Settings).await.unwrap_err();
    assert_eq!(e.message().key, "sync.error.removed");
    a.a.shutdown();
    b.a.shutdown();
}

fn gated(build: &str) -> x_pal::compat::GatedBackend {
    x_pal::compat::GatedBackend {
        id: "macos-thermal",
        module: "monitor",
        os_version: [27, 3, 0],
        os_build: build.into(),
    }
}

fn table(version: u32, issued_at: i64, max: [u32; 3]) -> x_pal::compat::CompatTable {
    let mut t = x_pal::compat::CompatTable::builtin();
    t.version = version;
    t.issued_at = issued_at;
    t.entries.iter_mut().filter(|e| e.backend == "macos-thermal").for_each(|e| e.max = max);
    t.quirks.insert("com.example.slow".into(), vec!["position-last".into()]);
    t
}

/// 업데이트 화면의 호환 표 구획: 마지막 확인, 꺼진 기능.
async fn compat_rows(r: &Rig) -> [String; 2] {
    let p = r.page("updates").await;
    let s = p.sections.iter().find(|s| s.title == "호환 표").expect("호환 표 구획");
    [0, 1].map(|i| match &s.rows[i].control {
        ControlVm::Info { value } => value.clone(),
        c => panic!("{c:?}"),
    })
}

/// FR-WIN-080, FR-MNB-084, FR-SET-056: 서명된 호환 표만 받아 적용하고, 오래되거나 위조된 표는 버린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_win_080_fr_set_090_signed_compat_table_client() {
    let m = MockServer::start(now());
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.host.gated = vec![gated("26C1")]);
    let r = start(fake, dirs("compat")).await;
    settle().await;
    let allowed = |r: &Rig| r.fake.with(|w| w.host.allowed["macos-thermal"]);
    let quirks = |r: &Rig| r.a.signal("compat.window.quirks").unwrap();
    assert!(!allowed(&r), "내장 표에 없는 OS다");
    let [checked, off] = compat_rows(&r).await;
    assert!(checked == "앱에 들어 있는 표를 쓰는 중" && off.starts_with("센서 읽기"), "{checked} {off}");

    trust(&r.a, &m);
    r.a.cloud().compat.trust_test_key(m.state.lock().update_key.verifying_key());
    m.publish_compat(&table(2, 100, [27, 3, 99]));
    r.a.refresh_compat().await;
    assert!(allowed(&r), "새 표가 범위를 넓혔다");
    assert!(quirks(&r)["com.example.slow"].is_array());
    // FR-SET-090: 업데이트 화면에 마지막 확인과 꺼진 기능이 보인다.
    let [checked, off] = compat_rows(&r).await;
    assert!(checked != "앱에 들어 있는 표를 쓰는 중" && off == "없음", "{checked} {off}");
    assert_eq!(r.a.signal("compat.menubar.table").unwrap()["version"], json!(2));
    assert!(m.state.lock().log.iter().all(|(p, b)| p == "/v1/compat" && b.is_empty()), "보내는 것이 없다");

    // 되돌리기 공격: 더 오래된 표.
    m.publish_compat(&table(9, 50, [27, 2, 0]));
    r.a.refresh_compat().await;
    assert!(allowed(&r));
    // 본문을 바꾼 표.
    let forged = m.state.lock().files["/v1/compat"].clone();
    m.publish_compat(&table(3, 200, [27, 2, 0]));
    let sig = String::from_utf8(m.state.lock().files["/v1/compat"].clone()).unwrap();
    let body = String::from_utf8(forged).unwrap();
    let mixed = format!("{}.{}", body.split_once('.').unwrap().0, sig.split_once('.').unwrap().1);
    m.state.lock().files.insert("/v1/compat".into(), mixed.into_bytes());
    r.a.refresh_compat().await;
    assert!(allowed(&r));
    // 새 표가 범위를 좁히면 꺼진다.
    m.publish_compat(&table(3, 200, [27, 2, 0]));
    r.a.refresh_compat().await;
    assert!(!allowed(&r));
    // 받기를 끄면 내장 표만 쓴다.
    m.publish_compat(&table(4, 300, [27, 3, 99]));
    r.a.refresh_compat().await;
    assert!(allowed(&r));
    r.set("settings.update.compat_table", "false").await;
    settle().await;
    assert!(!allowed(&r) && quirks(&r) == json!({}));
    r.a.shutdown();
}

/// FR-SET-056: 표 밖의 백엔드는 위험 설명을 확인해야 켜지고, OS 빌드가 바뀌면 다시 꺼진다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_056_force_unverified_backend() {
    let fake = Fake::new(Profile::Macos);
    fake.with(|w| w.host.gated = vec![gated("26C1")]);
    let d = dirs("force");
    let r = start(fake, d.clone()).await;
    let allowed = |r: &Rig| r.fake.with(|w| w.host.allowed["macos-thermal"]);
    let on = |p: &SettingsPageVm| {
        let row = p.sections.iter().flat_map(|s| &s.rows).find(|x| x.key == "compat:macos-thermal");
        row.map(|x| x.control == ControlVm::Toggle { on: true })
    };
    assert_eq!(on(&r.page("monitor").await), Some(false));
    r.set("compat:macos-thermal", "true").await;
    let s = r.rec.sheet();
    assert!(s.visible && s.text.contains("시험하지 않아") && !allowed(&r), "확인하기 전에는 켜지 않는다");
    r.button("compat-force", "cancel").await;
    assert!(!allowed(&r));
    r.set("compat:macos-thermal", "true").await;
    r.button("compat-force", "force").await;
    assert!(allowed(&r));
    assert_eq!(on(&r.page("monitor").await), Some(true));
    r.a.shutdown();

    for (build, want) in [("26C1", true), ("26C2", false)] {
        let fake = Fake::new(Profile::Macos);
        fake.with(|w| w.host.gated = vec![gated(build)]);
        let r = start(fake, d.clone()).await;
        assert_eq!(allowed(&r), want, "{build}");
        r.a.shutdown();
    }
}

/// ADR-014: 제품은 라이선스 없이 모든 기능이 열려 있고, 라이선스 화면과 커맨드가 보이지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_061_product_has_no_paid_tier() {
    let r = start_with(Fake::new(Profile::Macos), dirs("open"), |o| o.paid_tiers = false).await;
    assert!(r.a.is_pro() && r.a.dispatcher().is_pro());
    let mine = |id: &str| id.starts_with("settings.license");
    let shown = r.a.dispatcher().registry().visible(x_pal::OsKind::Macos).any(|e| mine(e.spec.id.as_str()));
    assert!(!shown);
    r.run("settings.window.open", json!({ "path": "power" }), Origin::Palette).await.unwrap();
    let vm = r.rec.settings.lock().last().cloned().unwrap();
    assert!(vm.nav.iter().all(|n| n.id != "license"));
    let rows: Vec<_> = vm.page.sections.iter().flat_map(|s| &s.rows).collect();
    assert!(rows.iter().any(|r| r.key == "power.charge.heat.enabled"));
    assert!(rows.iter().all(|r| !r.pro && r.disabled_reason.is_none()));
}
