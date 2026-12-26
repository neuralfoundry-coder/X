//! 이용약관 동의 (specs/11 §4.12): 동의하기 전에는 어떤 기능도 시작하지 않는다.
#![allow(clippy::result_large_err)]
mod support;

use std::time::Duration;

use serde_json::json;
use support::*;
use x_core::store::StateStore;
use x_core::{CommandError, Origin};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::ShellRequest;
use x_viewmodel::core_views::SheetVm;

const ON: &str = "[power]\nenabled = true\n[power.charge]\nenabled = true\nlimit = 90\n[input]\nenabled = true\n\
                  [input.reverse]\nmouse = true\n[window]\nenabled = true\n";

fn laptop() -> Fake {
    let f = Fake::new(Profile::Macos);
    f.enable_charge(80);
    f.with(|w| {
        w.battery.present = true;
        w.battery.percent = Some(60.0);
        w.battery.on_ac = Some(true);
        w.on_ac = Some(true);
    });
    f
}

async fn open(f: Fake, d: x_config::Dirs) -> Rig {
    std::fs::write(d.config.join("config.toml"), ON).unwrap();
    start_with(f, d, |o| o.require_terms = true).await
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(500)).await;
}

fn sheet(r: &Rig) -> SheetVm {
    r.rec.sheet()
}

async fn press(r: &Rig, b: &str) {
    r.a.on_shell_intent(json!({ "view": "sheet_button", "id": "terms", "button": b })).await;
}

async fn agree(r: &Rig, on: bool) {
    let v = json!({ "view": "sheet_value", "id": "terms", "key": "agree", "toml_value": on.to_string() });
    r.a.on_shell_intent(v).await;
}

/// FR-SET-130: 동의 전에는 모듈, 단축키, 충전 제어가 하나도 돌지 않고, 동의하면 곧바로 시작한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_130_nothing_runs_before_consent() {
    let r = open(laptop(), dirs("terms")).await;
    settle().await;
    let vm = sheet(&r);
    assert!(vm.visible && vm.id == "terms" && vm.prose);
    let body = vm.code.clone().unwrap();
    assert!(
        body.contains("모든 결과와 책임은 사용자에게") && body.contains("상업적 이용은 허용하지 않습니다"),
        "{body}"
    );
    assert!(!body.contains("**") && !body.contains("](") && !body.contains('#'), "표시 기호가 남지 않는다");
    let idle = |r: &Rig| {
        r.fake.with(|w| w.charge.writes.is_empty() && w.window_listeners.is_empty())
            && ["power", "input", "window", "launcher", "monitor"].iter().all(|m| r.a.manager().loaded(m).is_none())
    };
    assert!(idle(&r));

    // 어느 길로도 돌아갈 수 없다.
    for (cmd, args, from) in [
        ("power.awake.toggle", json!({}), Origin::Hotkey),
        ("window.snap.maximize", json!({}), Origin::Cli),
        ("settings.module.enable", json!({ "module": "power" }), Origin::Url("x".into())),
        ("command.panel.toggle", json!({}), Origin::Panel),
    ] {
        let e = r.run(cmd, args, from).await.unwrap_err();
        assert!(matches!(&e, CommandError::Denied { reason } if reason.key == "terms.required"), "{cmd}: {e:?}");
    }
    r.a.on_shell_intent(json!({ "intent": "set_module_enabled", "module": "power", "enabled": true })).await;
    r.a.module_intent("power", "settings", json!({}));
    r.a.panel(true);
    settle().await;
    assert!(idle(&r));
    assert!(sheet(&r).visible, "무언가 하려 하면 약관을 다시 띄운다");

    // 확인란을 켜야 단추가 살아난다.
    let ready = |r: &Rig| sheet(r).buttons.iter().find(|b| b.id == "accept").unwrap().enabled;
    assert!(!ready(&r));
    press(&r, "accept").await;
    settle().await;
    assert!(idle(&r));
    agree(&r, true).await;
    assert!(ready(&r));
    agree(&r, false).await;
    assert!(!ready(&r));
    agree(&r, true).await;
    press(&r, "accept").await;
    settle().await;
    settle().await;
    assert!(r.a.manager().loaded("power").is_some() && !r.fake.with(|w| w.window_listeners.is_empty()));
    r.run("power.awake.toggle", json!({}), Origin::Hotkey).await.unwrap();
    r.a.shutdown();
}

/// FR-SET-131: 동의하지 않거나 창을 닫으면 끝내고 기록하지 않는다. 한 번 동의하면 다시 묻지 않고, 판이 오르면 다시 묻는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_set_131_declining_quits_and_consent_is_remembered() {
    let quits = |r: &Rig| r.rec.requests.lock().iter().filter(|q| matches!(q, ShellRequest::Quit)).count();
    for b in ["decline", "close"] {
        let r = open(laptop(), dirs(&format!("terms-{b}"))).await;
        agree(&r, true).await;
        press(&r, b).await;
        assert_eq!(quits(&r), 1, "{b}");
        assert!(StateStore::get(r.a.db().as_ref(), "settings", "terms").is_none());
        r.a.shutdown();
    }
    let d = dirs("terms-again");
    let r = open(laptop(), d.clone()).await;
    agree(&r, true).await;
    press(&r, "accept").await;
    settle().await;
    let saved = StateStore::get(r.a.db().as_ref(), "settings", "terms").unwrap();
    assert!(saved["at"].as_i64().unwrap() > 0);
    r.a.shutdown();
    settle().await;

    let r = open(laptop(), d.clone()).await;
    r.run("power.awake.toggle", json!({}), Origin::Hotkey).await.unwrap();
    // 동의한 뒤에는 읽기만 하고, 닫아도 앱이 끝나지 않는다.
    r.run("settings.terms.show", json!({}), Origin::Settings).await.unwrap();
    let vm = sheet(&r);
    assert!(vm.sections.is_empty() && vm.buttons.len() == 1 && vm.text.contains("동의했습니다"));
    press(&r, "close").await;
    assert_eq!(quits(&r), 0);
    StateStore::set(r.a.db().as_ref(), "settings", "terms", json!({ "version": 0, "at": 1 }));
    r.a.shutdown();
    settle().await;

    let r = open(laptop(), d).await;
    assert!(r.run("power.awake.toggle", json!({}), Origin::Hotkey).await.is_err(), "새 판이면 다시 묻는다");
    r.a.shutdown();
}
