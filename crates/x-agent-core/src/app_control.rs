//! 대상 앱별 제어 허용의 화면 (FR-SET-034·035): 권한 → 앱별 상태의 2단 구조.
//!
//! OS가 앱별 상태를 주면 그것을, 주지 않으면 X의 호출에서 관찰한 결과를 보인다. "일부 앱에서만 동작"은
//! 정상 상태라 경고로 그리지 않는다.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use x_core::store::StateStore;
use x_i18n::LocalizedText;
use x_pal::app_control::{AppAccess, AppControl};
use x_viewmodel::{ControlVm, SettingRowVm, SettingSectionVm};

use crate::Agent;
use crate::rows::{info, row, section};

const KEY: &str = "app-control:";
const OBSERVED: &str = "app_control_observed";
/// 이 권한이 생긴 macOS 버전.
const SINCE: &str = "27.3";
const MAX_SEEN: usize = 200;

type Apps = BTreeMap<String, AppAccess>;

fn report(a: &Agent, apps: &[String]) -> Option<AppControl> {
    a.manager.env().platform.host.app_control(apps).ok()
}

fn applies(a: &Agent) -> bool {
    let p = &a.manager.env().platform;
    let newer = |v: String| x_cloud::update::compare(&v, SINCE) != std::cmp::Ordering::Less;
    report(a, &[]).is_some() || (p.os == x_pal::OsKind::Macos && p.host.os_version().is_some_and(newer))
}

fn observed(a: &Agent) -> Apps {
    a.db.get("settings", OBSERVED).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

/// 창 모듈이 알린 호출 결과 `{app, ok}`. 이 권한이 없는 OS에서는 기록하지 않는다.
pub fn on_observed(a: &std::sync::Arc<Agent>, v: &Value) {
    let (Some(app), Some(ok)) = (v["app"].as_str(), v["ok"].as_bool()) else { return };
    let now = if ok { AppAccess::Allowed } else { AppAccess::Denied };
    if !applies(a) {
        return;
    }
    let mut seen = observed(a);
    if seen.get(app) == Some(&now) || (seen.len() >= MAX_SEEN && !seen.contains_key(app)) {
        return;
    }
    seen.insert(app.into(), now);
    a.db.set("settings", OBSERVED, json!(seen));
    a.settings.refresh(a);
}

/// 실행 중이거나 상태를 아는 앱. 허용 여부는 OS의 답이 관찰보다 먼저다. OS는 거부와 아직 묻지 않음을
/// 구분하지 않으므로, 써 본 적이 있는데 지금 허용이 아니면 거부로 본다.
fn merged(os: Option<&AppControl>, seen: Apps, running: impl Iterator<Item = String>) -> Apps {
    let mut out: Apps = running.map(|id| (id, AppAccess::NotAsked)).collect();
    out.extend(seen);
    let Some(os) = os else { return out };
    for (id, v) in &mut out {
        *v = match *v {
            _ if os.all || os.allowed.contains(id) => AppAccess::Allowed,
            AppAccess::NotAsked => AppAccess::NotAsked,
            _ => AppAccess::Denied,
        };
    }
    out
}

pub fn sections(a: &Agent) -> Vec<SettingSectionVm> {
    if !applies(a) {
        return Vec::new();
    }
    let t = |k: &str| a.localizer.text(&format!("settings.app_control.{k}"));
    let installed = a.manager.env().platform.apps.list().unwrap_or_default();
    let running = installed.iter().filter(|e| e.running).map(|e| e.id.clone());
    let known = merged(None, observed(a), running);
    let ids: Vec<String> = known.keys().cloned().collect();
    let os = report(a, &ids);
    let apps = merged(os.as_ref(), known, std::iter::empty());
    let mode = match &os {
        Some(c) if c.all => "all",
        Some(c) if !c.allowed.is_empty() => "some",
        // "매번 묻기"와 아직 허용한 앱이 없는 상태를 OS가 구분해 주지 않는다.
        Some(_) => "ask",
        None => "observed",
    };
    let count = |s| apps.values().filter(|v| **v == s).count();
    let counts = LocalizedText::new("settings.app_control.counts")
        .arg("allowed", count(AppAccess::Allowed))
        .arg("denied", count(AppAccess::Denied))
        .arg("not_asked", count(AppAccess::NotAsked));
    let head = SettingRowVm { description: t(&format!("{mode}.desc")), ..info(t("title"), t(&format!("mode.{mode}"))) };
    let rows = apps.iter().map(|(id, s)| {
        let name = installed.iter().find(|e| e.id == *id).map_or(id.as_str(), |e| &e.name);
        let state = t(match s {
            AppAccess::Allowed => "allowed",
            AppAccess::Denied => "denied",
            AppAccess::NotAsked => "not_asked",
        });
        if *s == AppAccess::Allowed {
            return info(name, state);
        }
        let allow =
            ControlVm::Button { label: t("allow"), command: None, args_json: String::new(), destructive: false };
        row(format!("{KEY}{id}"), name, state, allow)
    });
    vec![section("", vec![head]), section(a.localizer.render(&counts), rows.collect())]
}

/// 고른 앱의 허용 흐름을 시작한다. 요청 API를 모르면 시스템 설정을 연다.
pub fn set_value(a: &Agent, key: &str) -> bool {
    let Some(app) = key.strip_prefix(KEY) else { return false };
    if a.manager.env().platform.host.request_app_control(app).is_err()
        && let Some(p) = &a.permissions
    {
        p.open_settings(x_pal::Permission::Accessibility);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_set_035_os_answer_wins_over_observation() {
        let m = |l: &[(&str, AppAccess)]| l.iter().map(|(k, v)| (k.to_string(), *v)).collect::<Apps>();
        let seen = m(&[("a", AppAccess::Denied), ("b", AppAccess::Allowed)]);
        let running = || ["a", "c"].into_iter().map(String::from);
        let want = m(&[("a", AppAccess::Denied), ("b", AppAccess::Allowed), ("c", AppAccess::NotAsked)]);
        assert_eq!(merged(None, seen.clone(), running()), want);
        let mut os = AppControl { all: false, allowed: ["a".to_string()].into() };
        let got = merged(Some(&os), seen.clone(), running());
        assert_eq!(got, m(&[("a", AppAccess::Allowed), ("b", AppAccess::Denied), ("c", AppAccess::NotAsked)]));
        os.all = true;
        assert!(merged(Some(&os), seen, running()).values().all(|v| *v == AppAccess::Allowed));
    }
}
