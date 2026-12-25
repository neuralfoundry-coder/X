//! 설정 창의 확장 화면과 동의 창 (FR-SET-050, docs/10 §4.2).

use std::sync::Arc;

use serde_json::json;
use tokio::sync::oneshot;
use x_core::store::StateStore;
use x_core::*;
use x_i18n::LocalizedText;
use x_viewmodel::*;

use super::{Ext, Record, call_perm, callable, dev_mode, plain, reload, signal_perm};
use crate::Agent;
use crate::core_views::button;
use crate::rows::{bytes, info, literal, row, run, section, toggle};

pub const CONSENT_SHEET: &str = "extension-consent";
pub const ASK_SHEET: &str = "extension-command";
const KEY: &str = "ext:";

fn command_title(a: &Agent, id: &str) -> String {
    let reg = a.dispatcher.registry();
    reg.get(&CommandId::new(id)).map_or_else(|| id.into(), |e| a.localizer.render(&e.spec.title))
}

/// 요청한 권한 한 줄씩: (권한, 이름, 설명). 부를 수 없는 것은 따로 돌려준다.
fn perms(a: &Agent, e: &Ext) -> (Vec<(String, String, String)>, Vec<String>) {
    let mut out = Vec::new();
    let mut closed = e.m.unsupported.clone();
    for c in &e.m.calls {
        if !callable(a, c) {
            closed.push(c.clone());
            continue;
        }
        let title = a.localizer.render(&LocalizedText::new("ext.perm.command").arg("command", command_title(a, c)));
        let desc = if plain(a, c) { c.clone() } else { format!("{c} · {}", a.localizer.text("ext.perm.ask_first")) };
        out.push((call_perm(c), title, desc));
    }
    for s in e.m.signals.iter() {
        if s.starts_with("ui.") {
            closed.push(s.clone());
            continue;
        }
        let title = a.localizer.render(&LocalizedText::new("ext.perm.signal").arg("signal", s));
        out.push((signal_perm(s), title, String::new()));
    }
    (out, closed)
}

pub fn page(a: &Arc<Agent>, mut sections: Vec<SettingSectionVm>) -> SettingsPageVm {
    let t = |k: &str| a.localizer.text(k);
    let mut tools = vec![
        run(
            "settings.extensions.reveal",
            json!({}),
            t("ext.page.folder"),
            t("ext.page.folder_desc"),
            t("ext.page.open"),
        ),
        run(
            "settings.extensions.reload",
            json!({}),
            t("ext.page.reload"),
            t("ext.page.reload_desc"),
            t("ext.page.reload"),
        ),
    ];
    let on = dev_mode(a);
    if !on {
        tools.insert(0, info(t("ext.page.unsigned"), t("ext.page.unsigned_desc")));
    }
    sections.push(section("", tools));
    let list = a.extensions.list.read().clone();
    if on && list.is_empty() {
        sections.push(section("", vec![info(t("ext.page.empty"), String::new())]));
    }
    for e in list.values().filter(|_| on) {
        let id = &e.m.id;
        let desc = if e.rec.enabled && e.grew() { t("ext.page.grew") } else { e.m.description.clone() };
        let mut rows = vec![
            toggle(format!("{KEY}{id}:on"), t("ext.page.enabled"), desc, e.on()),
            info(t("ext.page.version"), format!("{} · {id}", e.m.version)),
        ];
        let (perms, closed) = perms(a, e);
        if e.on() {
            rows.extend(perms.into_iter().map(|(p, title, desc)| {
                let on = e.allows(&p);
                toggle(format!("{KEY}{id}:{p}"), title, desc, on)
            }));
        }
        if !closed.is_empty() {
            rows.push(info(t("ext.page.unsupported"), closed.join(", ")));
        }
        sections.push(section(e.m.name.clone(), rows));
    }
    let issues = a.extensions.issues.read();
    if on && !issues.is_empty() {
        let rows = issues.iter().map(|(dir, why)| info(dir.clone(), a.localizer.render(why))).collect();
        sections.push(section(t("ext.page.issues"), rows));
    }
    SettingsPageVm { id: "extensions".into(), title: t("module.extensions.title"), sections, ..Default::default() }
}

fn save(a: &Arc<Agent>, id: &str, rec: &Record) {
    a.db.set(x_command::EXT_MODULE, id, json!(rec));
    reload(a);
}

/// `ext:<확장>:on` 또는 `ext:<확장>:<권한>`.
pub fn set_value(a: &Arc<Agent>, key: &str, v: &str) -> bool {
    let Some((id, what)) = key.strip_prefix(KEY).and_then(|k| k.split_once(':')) else { return false };
    let e = a.extensions.list.read().get(id).cloned();
    let (Some(e), true) = (e, dev_mode(a)) else { return true };
    let on = literal(v).and_then(|v| v.as_bool()) == Some(true);
    let mut rec = e.rec.clone();
    if what == "on" {
        if on {
            ask_consent(a, &e);
        } else {
            rec.enabled = false;
            forget(a, id, |_| true);
            save(a, id, &rec);
        }
    } else if e.wants().contains(what) {
        if on {
            rec.revoked.remove(what);
            if let Some(c) = what.strip_prefix("command:") {
                trust_plain(a, id, c);
            }
        } else {
            rec.revoked.insert(what.into());
            forget(a, id, |c| call_perm(c) == what);
        }
        save(a, id, &rec);
    }
    true
}

/// 이 확장이 받아 둔 커맨드 허용을 지운다.
fn forget(a: &Agent, ext: &str, which: impl Fn(&str) -> bool) {
    for (k, src, c) in a.db.trust_list() {
        if k == "ext" && src == ext && which(&c) {
            a.db.trust_remove(&k, &src, &c);
        }
    }
}

fn trust(a: &Agent, ext: &str, command: &str) {
    if let Err(e) = a.db.trust_add("ext", ext, command) {
        tracing::warn!(error = %e, "허용 기록 실패");
    }
}

fn trust_plain(a: &Agent, ext: &str, command: &str) {
    if callable(a, command) && plain(a, command) {
        trust(a, ext, command);
    }
}

/// 요청하는 권한을 모두 보이고 묻는다.
fn ask_consent(a: &Arc<Agent>, e: &Ext) {
    let t = |k: &str| a.localizer.text(k);
    let (perms, closed) = perms(a, e);
    let mut rows: Vec<SettingRowVm> =
        perms.into_iter().map(|(_, title, desc)| row("", title, desc, ControlVm::default())).collect();
    rows.push(info(t("ext.perm.storage"), bytes(e.m.storage)));
    if e.m.search {
        rows.push(row("", t("ext.perm.search"), t("ext.perm.search_desc"), ControlVm::default()));
    }
    if !closed.is_empty() {
        rows.push(info(t("ext.page.unsupported"), closed.join(", ")));
    }
    *a.extensions.consent.lock() = Some(e.m.id.clone());
    a.views.show_sheet(
        a,
        SheetVm {
            id: CONSENT_SHEET.into(),
            visible: true,
            title: a.localizer.render(&LocalizedText::new("ext.consent.title").arg("name", &e.m.name)),
            text: t(if e.rec.enabled && e.grew() { "ext.consent.grew" } else { "ext.consent.text" }),
            sections: vec![section(e.m.id.clone(), rows)],
            buttons: vec![button(a, "cancel", ButtonStyle::Cancel), button(a, "enable", ButtonStyle::Primary)],
            ..Default::default()
        },
    );
}

pub fn consent_button(a: &Arc<Agent>, b: &str) {
    a.views.close_sheet(a, CONSENT_SHEET);
    let id = a.extensions.consent.lock().take();
    let e = id.and_then(|id| a.extensions.list.read().get(&id).cloned());
    let Some(e) = e.filter(|_| b == "enable") else { return a.settings.refresh(a) };
    // 보여 준 목록만 기록한다. 그사이 매니페스트가 늘었으면 다시 읽을 때 걸린다.
    forget(a, &e.m.id, |_| true);
    for c in &e.m.calls {
        trust_plain(a, &e.m.id, c);
    }
    let rec = Record { enabled: true, seen: e.wants(), storage: e.m.storage, revoked: Default::default() };
    save(a, &e.m.id, &rec);
}

/// 확인이 필요한 커맨드를 처음 부를 때 묻는다. 허용하면 기억한다.
pub(super) async fn ask_command(a: &Arc<Agent>, e: &Ext, inv: &Invocation) -> bool {
    let (tx, rx) = oneshot::channel();
    // 먼저 묻던 것이 있으면 거절로 끝난다.
    *a.extensions.asking.lock() = Some(tx);
    let command = command_title(a, inv.command.as_str());
    let text = LocalizedText::new("ext.ask.text").arg("name", &e.m.name).arg("command", &command);
    a.views.show_sheet(
        a,
        SheetVm {
            id: ASK_SHEET.into(),
            visible: true,
            title: a.localizer.render(&LocalizedText::new("ext.ask.title").arg("name", &e.m.name)),
            text: a.localizer.render(&text),
            buttons: vec![button(a, "cancel", ButtonStyle::Cancel), button(a, "allow", ButtonStyle::Primary)],
            ..Default::default()
        },
    );
    let ok = rx.await.unwrap_or(false);
    if ok {
        trust(a, &e.m.id, inv.command.as_str());
    }
    ok
}

pub fn ask_button(a: &Arc<Agent>, b: &str) {
    a.views.close_sheet(a, ASK_SHEET);
    if let Some(tx) = a.extensions.asking.lock().take() {
        let _ = tx.send(b == "allow");
    }
}
