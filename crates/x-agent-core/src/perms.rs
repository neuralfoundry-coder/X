//! 권한: 켠 모듈이 쓰는 권한, 바뀜과 회수 감지 (FR-SET-030–036).
//!
//! OS는 권한이 바뀐 것을 알려 주지 않는다. 앱을 오갈 때와 한 시간마다 공식 조회 API로 다시 본다.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::json;
use x_core::Feedback;
use x_core::store::StateStore;
use x_i18n::LocalizedText;
use x_pal::{Permission, PermissionState};
use x_viewmodel::{ControlVm, SettingRowVm};

use crate::Agent;
use crate::rows::row;

#[derive(Default)]
pub struct PermWatch {
    last: Mutex<BTreeMap<&'static str, PermissionState>>,
}

/// 켜진 모듈이 쓰는 권한과 그 모듈들. 끈 모듈의 권한은 묻지 않는다.
pub fn needed(a: &Agent) -> Vec<(Permission, Vec<&'static str>)> {
    let mut out: Vec<(Permission, Vec<&'static str>)> = Vec::new();
    for m in a.manager.manifests() {
        if m.system || !a.manager.is_enabled(m.id) {
            continue;
        }
        for p in m.permissions {
            match out.iter_mut().find(|(x, _)| *x == p) {
                Some((_, v)) => v.push(m.id),
                None => out.push((p, vec![m.id])),
            }
        }
    }
    out
}

pub fn status(a: &Agent, p: Permission) -> PermissionState {
    a.permissions.as_ref().map_or(PermissionState::Unknown, |s| s.status(p))
}

/// 켠 모듈에 필요하지만 허용되지 않은 것. 상태를 알 수 없는 것은 넣지 않는다.
pub fn missing(a: &Agent) -> Vec<Permission> {
    let blocked = |p: &Permission| matches!(status(a, *p), PermissionState::Denied | PermissionState::NotDetermined);
    needed(a).into_iter().map(|(p, _)| p).filter(blocked).collect()
}

/// 허용했는데도 아직 못 쓰면 다시 시작해야 반영되는 권한이다.
pub fn needs_restart(a: &Agent, p: Permission) -> bool {
    status(a, p) == PermissionState::Granted
        && p == Permission::InputMonitoring
        && matches!(a.input.capabilities(), x_pal::Capability::Blocked { .. })
}

pub fn state_text(a: &Agent, p: Permission) -> String {
    a.localizer.text(match status(a, p) {
        PermissionState::Granted => "settings.permission.granted",
        PermissionState::Denied => "settings.permission.denied",
        PermissionState::NotDetermined => "settings.permission.not_determined",
        PermissionState::Unknown => "settings.permission.unknown",
    })
}

/// 권한 카드 한 줄: 무엇에 쓰는지, 없으면 무엇이 안 되는지, 상태, 버튼.
pub fn card(a: &Agent, p: Permission, modules: &[&str]) -> SettingRowVm {
    let t = |k: &str| a.localizer.text(&format!("settings.permission.{k}"));
    let names: Vec<_> = modules.iter().map(|m| a.localizer.text(&format!("module.{m}.title"))).collect();
    let desc =
        format!("{} ({}) {}", t(&format!("why.{}", p.id())), names.join(", "), t(&format!("without.{}", p.id())));
    let control = if needs_restart(a, p) {
        ControlVm::Button {
            label: a.localizer.text("settings.permissions.restart"),
            command: Some("settings.app.restart".into()),
            args_json: "{}".into(),
            destructive: false,
        }
    } else if status(a, p) == PermissionState::Granted {
        ControlVm::Info { value: state_text(a, p) }
    } else {
        ControlVm::Button {
            label: a.localizer.text("settings.permissions.allow"),
            command: Some("settings.permissions.show".into()),
            args_json: json!({ "permission": p.id() }).to_string(),
            destructive: false,
        }
    };
    SettingRowVm { source: state_text(a, p), ..row(format!("permission:{}", p.id()), t(p.id()), desc, control) }
}

/// 설정 창의 한 줄. 허용했거나 쓰지 않는 권한에도 OS 설정으로 가는 버튼을 둔다 (FR-SET-033).
pub fn settings_card(a: &Agent, p: Permission, modules: &[&str]) -> SettingRowVm {
    let mut r = card(a, p, modules);
    if modules.is_empty() {
        r.description = a.localizer.text("settings.permissions.unused");
    }
    if modules.is_empty() || matches!(r.control, ControlVm::Info { .. }) {
        r.control = ControlVm::Button {
            label: a.localizer.text("settings.permissions.open"),
            command: Some("settings.permissions.show".into()),
            args_json: json!({ "permission": p.id() }).to_string(),
            destructive: false,
        };
    }
    r
}

impl Agent {
    /// 권한을 다시 본다. 바뀌었으면 화면과 훅에 반영하고, 풀렸으면 한 번만 알린다.
    pub(crate) fn check_permissions(self: &Arc<Self>) {
        if self.permissions.is_none() {
            return;
        }
        let now: BTreeMap<_, _> = needed(self).into_iter().map(|(p, _)| (p.id(), status(self, p))).collect();
        let changed = {
            let mut last = self.perms.last.lock();
            let c = *last != now;
            *last = now.clone();
            c
        };
        if !changed {
            return;
        }
        let blocked: Vec<_> = now
            .iter()
            .filter(|(_, s)| matches!(s, PermissionState::Denied | PermissionState::NotDetermined))
            .map(|(p, _)| *p)
            .collect();
        self.manager.env().bus.set("settings.permissions.blocked", json!(blocked.len()));
        // 허용된 적이 있는 것이 막혔을 때만 회수다. 알리고 나면 기록에서 빼므로 되풀이하지 않는다.
        let had: BTreeSet<String> = StateStore::get(self.db.as_ref(), "settings", "granted")
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let mut granted = had.clone();
        let mut revoked = None;
        for (p, s) in &now {
            match s {
                PermissionState::Granted => {
                    granted.insert(p.to_string());
                }
                PermissionState::Denied | PermissionState::NotDetermined if granted.remove(*p) => revoked = Some(*p),
                _ => {}
            }
        }
        if granted != had {
            StateStore::set(self.db.as_ref(), "settings", "granted", json!(granted));
        }
        let notify = self.config.get("settings.permissions.notify_on_revoke").and_then(|v| v.as_bool()).unwrap_or(true);
        if let Some(p) = revoked.filter(|_| notify) {
            let name = self.localizer.text(&format!("settings.permission.{p}"));
            self.hud.show(
                &Feedback::warning(
                    "icon.warning",
                    LocalizedText::new("settings.permissions.revoked").arg("name", name),
                )
                .with_action(LocalizedText::new("settings.permissions.open"), "settings.permissions.show"),
            );
        }
        self.apply_keymap();
        self.status.publish(self);
        self.settings.refresh(self);
        crate::setup::refresh(self);
    }
}
