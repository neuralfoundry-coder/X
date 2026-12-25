//! 호환 표를 적용하는 곳 (08 §6, ADR-011 조건 3). 어느 백엔드를 켤지는 여기서만 정하고 PAL과 모듈에 알린다.
//!
//! 표 밖의 백엔드는 꺼지고, 사용자가 위험 설명을 읽고 확인해야 켜진다 (FR-SET-056). 확인은 그 OS 빌드에만
//! 유효하다. 메뉴바 백엔드는 다른 앱의 화면을 바꾸므로 자기 화면에서 따로 확인받는다 (FR-MNB-085).

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::json;
use x_core::store::StateStore;
use x_i18n::LocalizedText;
use x_pal::compat::{CompatTable, GatedBackend};
use x_viewmodel::{ButtonStyle, ControlVm, SettingRowVm, SettingSectionVm, SheetVm};

use crate::Agent;
use crate::core_views::button;
use crate::rows::{info, literal, section};

pub const SHEET: &str = "compat-force";
const KEY: &str = "compat:";
/// 서명된 원문. 꺼낼 때마다 서명을 다시 확인한다.
const RAW: &str = "compat_raw";
const ISSUED: &str = "compat_issued";
/// 마지막으로 서버의 표를 확인한 때.
const CHECKED: &str = "compat_checked";
/// 백엔드 → 확인한 OS 빌드.
const FORCED: &str = "compat_forced";
const AUTO: &str = "settings.update.compat_table";

#[derive(Default)]
pub struct Compat {
    /// 확인을 기다리는 백엔드.
    asking: Mutex<Option<String>>,
}

fn table(a: &Agent) -> CompatTable {
    let auto = a.config.get(AUTO).and_then(|v| v.as_bool()).unwrap_or(true);
    let stored = a.db.get("settings", RAW).and_then(|v| v.as_str().map(String::from)).filter(|_| auto);
    let stored = stored.and_then(|raw| match x_cloud::compat::open(&a.cloud.compat, &raw) {
        Ok(t) => Some(t),
        Err(_) => {
            tracing::warn!("받아 둔 호환 표의 서명이 맞지 않아 내장 표를 쓴다");
            None
        }
    });
    let builtin = CompatTable::builtin();
    stored.filter(|t| t.version >= builtin.version).unwrap_or(builtin)
}

fn forced(a: &Agent) -> BTreeMap<String, String> {
    a.db.get("settings", FORCED).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

fn gated(a: &Agent) -> Vec<GatedBackend> {
    a.manager.env().platform.host.gated_backends()
}

/// 표와 사용자의 확인을 PAL과 모듈에 반영한다. 모듈을 로드하기 전에 한 번, 바뀔 때마다 한 번 부른다.
/// 표가 달라졌는지 돌려준다.
pub fn apply(a: &Agent) -> bool {
    let t = table(a);
    let forced = forced(a);
    let host = &a.manager.env().platform.host;
    for b in gated(a) {
        let on = t.verified(b.id, b.os_version, &b.os_build) || forced.get(b.id) == Some(&b.os_build);
        host.allow_backend(b.id, on);
    }
    let bus = &a.manager.env().bus;
    let changed = bus.get(x_mod_menubar::compat::SIGNAL) != Some(json!(t));
    bus.set(x_mod_window::config::QUIRKS_SIGNAL, json!(t.quirks));
    bus.set(x_mod_menubar::compat::SIGNAL, json!(t));
    changed
}

/// 설정이 바뀌었을 때. 표가 그대로면 모듈을 건드리지 않는다.
pub async fn on_settings(a: &Arc<Agent>) {
    if apply(a) {
        notify(a).await;
    }
}

async fn reapply(a: &Arc<Agent>) {
    apply(a);
    notify(a).await;
}

async fn notify(a: &Arc<Agent>) {
    for m in ["monitor", "power", "window"] {
        a.manager.config_changed(m).await;
    }
    a.settings.refresh(a);
}

/// 하루 한 번, 업데이트 확인과 함께. 실패하면 가진 표를 그대로 쓴다.
pub async fn refresh(a: &Arc<Agent>) {
    if !a.cloud.service.configured() || !a.config.get(AUTO).and_then(|v| v.as_bool()).unwrap_or(true) {
        return;
    }
    let (s, v) = (a.cloud.service.clone(), a.cloud.compat.clone());
    let last = a.db.get("settings", ISSUED).and_then(|v| v.as_i64()).unwrap_or(0);
    let got = tokio::task::spawn_blocking(move || x_cloud::compat::fetch(&s, &v, last)).await;
    match got {
        Ok(Ok((t, raw))) => {
            a.db.set("settings", ISSUED, json!(t.issued_at));
            a.db.set("settings", CHECKED, json!(x_core::unix_now()));
            if a.db.get("settings", RAW) != Some(json!(raw)) {
                a.db.set("settings", RAW, json!(raw));
                reapply(a).await;
            }
        }
        Ok(Err(e)) => tracing::info!(error = %e.key(), "호환 표를 받지 못함"),
        Err(_) => {}
    }
}

/// 업데이트 화면의 구획: 표를 마지막으로 확인한 때와 지금 OS 빌드에서 꺼져 있는 백엔드 (FR-SET-090).
pub fn update_section(a: &Agent) -> SettingSectionVm {
    let t = |k: &str| a.localizer.text(k);
    let checked = a.db.get("settings", CHECKED).and_then(|v| v.as_i64());
    let when = checked.map_or_else(|| t("settings.compat.builtin"), |ts| crate::data::ago(a, ts));
    let (table, forced) = (table(a), forced(a));
    let off: Vec<_> = gated(a)
        .into_iter()
        .filter(|b| !table.verified(b.id, b.os_version, &b.os_build) && forced.get(b.id) != Some(&b.os_build))
        .map(|b| t(&format!("settings.compat.{}", b.id)))
        .collect();
    let off = if off.is_empty() { t("settings.compat.none_off") } else { off.join(", ") };
    section(
        t("settings.compat.table"),
        vec![info(t("settings.compat.checked"), when), info(t("settings.compat.off"), off)],
    )
}

/// 이 모듈의 백엔드 중 확인되지 않은 것 (FR-SET-056). 모두 확인됐으면 구획이 없다.
pub fn sections(a: &Agent, module: &str) -> Option<SettingSectionVm> {
    let t = table(a);
    let forced = forced(a);
    let rows: Vec<_> = gated(a)
        .into_iter()
        .filter(|b| b.module == module && !t.verified(b.id, b.os_version, &b.os_build))
        .map(|b| SettingRowVm {
            key: format!("{KEY}{}", b.id),
            label: a.localizer.text(&format!("settings.compat.{}", b.id)),
            description: a.localizer.text("settings.compat.unverified"),
            control: ControlVm::Toggle { on: forced.get(b.id) == Some(&b.os_build) },
            ..Default::default()
        })
        .collect();
    (!rows.is_empty()).then(|| section(a.localizer.text("settings.compat.section"), rows))
}

pub async fn set_value(a: &Arc<Agent>, key: &str, v: &str) -> bool {
    let Some(id) = key.strip_prefix(KEY) else { return false };
    let Some(b) = gated(a).into_iter().find(|b| b.id == id) else { return true };
    if literal(v).and_then(|v| v.as_bool()) != Some(true) {
        let mut f = forced(a);
        f.remove(b.id);
        a.db.set("settings", FORCED, json!(f));
        reapply(a).await;
        return true;
    }
    *a.compat.asking.lock() = Some(b.id.to_string());
    let name = a.localizer.text(&format!("settings.compat.{}", b.id));
    let v = b.os_version;
    let os = format!("{}.{}.{} ({})", v[0], v[1], v[2], b.os_build);
    a.views.show_sheet(
        a,
        SheetVm {
            id: SHEET.into(),
            visible: true,
            title: a.localizer.render(&LocalizedText::new("settings.compat.force.title").arg("name", &name)),
            text: a.localizer.text(&format!("settings.compat.{}.risk", b.id)),
            sections: vec![section("", vec![info(a.localizer.text("settings.compat.force.os"), os)])],
            buttons: vec![button(a, "cancel", ButtonStyle::Cancel), button(a, "force", ButtonStyle::Primary)],
            ..Default::default()
        },
    );
    true
}

pub async fn sheet_button(a: &Arc<Agent>, b: &str) {
    a.views.close_sheet(a, SHEET);
    let id = a.compat.asking.lock().take();
    if let Some(b) = gated(a).into_iter().find(|x| b == "force" && id.as_deref() == Some(x.id)) {
        let mut f = forced(a);
        f.insert(b.id.into(), b.os_build);
        a.db.set("settings", FORCED, json!(f));
        reapply(a).await;
    } else {
        a.settings.refresh(a);
    }
}
