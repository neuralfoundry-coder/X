//! 다른 앱과의 충돌 (FR-SET-045–047, FR-CMD-022, 023).
//!
//! OS는 다른 앱이 등록한 전역 단축키를 알려 주지 않는다. 실행 중인 앱 가운데 형식 정의가 있는 것만,
//! 그 앱의 기본 단축키로 본다. 다른 앱을 지우거나 고치지 않는다.

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::Mutex;
use x_command::Keymap;
use x_core::{CommandId, Feedback};
use x_i18n::LocalizedText;
use x_viewmodel::*;

use crate::Agent;
use crate::core_views::button;
use crate::rows::{info, literal, row, section};

pub const SHEET: &str = "conflicts";
/// 모듈을 켜기 전에 다툴 앱을 알리는 시트.
pub const ENABLE_SHEET: &str = "module-enable";
/// 모듈을 끄기 전에 영향을 알리는 시트.
pub const DISABLE_SHEET: &str = "module-disable";
#[cfg(target_os = "macos")]
const LOGIN_ITEMS: &str = "x-apple.systempreferences:com.apple.LoginItems-Settings.extension";
#[cfg(not(target_os = "macos"))]
const LOGIN_ITEMS: &str = "ms-settings:startupapps";

#[derive(Default)]
pub struct Conflicts {
    choice: Mutex<BTreeMap<String, String>>,
    /// 켜거나 끄기 전에 묻고 있는 모듈들.
    modules: Mutex<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Conflict {
    pub app: String,
    pub app_name: String,
    pub bundle_ids: Vec<String>,
    pub what: What,
}

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// 같은 조합을 쓰는 X 커맨드.
    Hotkey { command: String, chord: String },
    /// 같은 시스템 자원을 제어하는 X 모듈.
    Resource { module: String },
}

impl Conflict {
    pub fn key(&self) -> String {
        match &self.what {
            What::Hotkey { command, .. } => format!("conflict.{}.{command}", self.app),
            What::Resource { module } => format!("conflict.{}.{module}", self.app),
        }
    }
}

pub fn find(a: &Agent) -> Vec<Conflict> {
    find_in(a, &a.keymap.read())
}

fn find_in(a: &Agent, km: &Keymap) -> Vec<Conflict> {
    let os = a.manager.env().platform.os;
    let mut out = Vec::new();
    for f in crate::import::detect(a).into_iter().filter(|f| f.running) {
        let make = |what| Conflict {
            app: f.def.id.clone(),
            app_name: f.def.name.clone(),
            bundle_ids: f.def.bundle_ids.clone(),
            what,
        };
        // 직접 정하지 않은 앱은 기본 배정으로 본다. 창 관리 앱은 단축키 세트가 곧 기본 배정이다.
        let set = x_import::shortcut_set(&f.def.id);
        let keys = f.def.hotkeys.iter().chain(set.into_iter().flat_map(|s| s.values()));
        for k in keys {
            let Some(c) = x_command::parse_chord(k, os) else { continue };
            for h in km.find_by_chord(&c) {
                if h.then.is_none() && a.dispatcher.availability(&h.command).is_ok() {
                    let chord = x_command::format_chord_display(&c, os);
                    out.push(make(What::Hotkey { command: h.command.to_string(), chord }));
                }
            }
        }
        if !f.def.conflicts.is_empty() && a.manager.is_enabled(&f.def.conflicts) {
            out.push(make(What::Resource { module: f.def.conflicts.clone() }));
        }
    }
    out
}

/// OS가 쓰는 조합과 겹치는 배정: (커맨드, 조합, 시스템 단축키 이름).
pub fn system_of(a: &Agent, km: &Keymap) -> Vec<(CommandId, x_pal::input::Chord, String)> {
    let sys = a.manager.env().platform.host.system_shortcuts().unwrap_or_default();
    km.system_conflicts(&sys).into_iter().map(|(id, c, name)| (id, c, a.localizer.render(&name))).collect()
}

/// 실행 중인 다른 앱의 기본 단축키와 겹치는 배정: (커맨드, 앱 이름).
pub fn apps_of(a: &Agent, km: &Keymap) -> Vec<(CommandId, String)> {
    find_in(a, km)
        .into_iter()
        .filter_map(|c| match c.what {
            What::Hotkey { command, .. } => Some((CommandId::new(command), c.app_name)),
            What::Resource { .. } => None,
        })
        .collect()
}

fn describe(a: &Agent, c: &Conflict) -> String {
    let t = match &c.what {
        What::Hotkey { command, chord } => {
            let title = a.dispatcher.registry().get(&CommandId::new(command)).map(|e| e.spec.title.clone());
            let title = title.map_or(command.clone(), |t| a.localizer.render(&t));
            LocalizedText::new("conflicts.hotkey").arg("chord", chord).arg("command", title)
        }
        What::Resource { module } => {
            LocalizedText::new("conflicts.resource").arg("module", a.localizer.text(&format!("module.{module}.title")))
        }
    };
    a.localizer.render(&t)
}

fn choice_row(a: &Agent, c: &Conflict) -> SettingRowVm {
    let mut ids = vec!["keep", "quit", "login"];
    if matches!(c.what, What::Hotkey { .. }) {
        ids.push("change");
    }
    let options = ids.iter().map(|o| (o.to_string(), a.localizer.text(&format!("conflicts.option.{o}")))).collect();
    let value = a.conflicts.choice.lock().get(&c.key()).cloned().unwrap_or_else(|| "keep".into());
    row(c.key(), &c.app_name, describe(a, c), ControlVm::Choice { value, options })
}

pub fn sections(a: &Agent) -> Vec<SettingSectionVm> {
    let mut out = Vec::new();
    let found = find(a);
    if !found.is_empty() {
        out.push(section(a.localizer.text("conflicts.apps"), found.iter().map(|c| choice_row(a, c)).collect()));
    }
    let os = a.manager.env().platform.os;
    let sys = system_of(a, &a.keymap.read());
    if !sys.is_empty() {
        let title = |id: &CommandId| {
            a.dispatcher.registry().get(id).map_or(id.to_string(), |e| a.localizer.render(&e.spec.title))
        };
        let rows = sys
            .iter()
            .map(|(id, c, name)| info(format!("{} · {}", x_command::format_chord_display(c, os), title(id)), name))
            .collect();
        out.push(section(a.localizer.text("conflicts.system"), rows));
    }
    out
}

pub fn set_value(a: &Agent, key: &str, v: &str) -> bool {
    if !key.starts_with("conflict.") {
        return false;
    }
    if let Some(toml::Value::String(s)) = literal(v) {
        a.conflicts.choice.lock().insert(key.into(), s);
    }
    true
}

/// 고른 대로 한다. 종료는 보통 종료 요청이라 그 앱이 저장을 물을 수 있다.
pub fn resolve(a: &Arc<Agent>) {
    let chosen = std::mem::take(&mut *a.conflicts.choice.lock());
    let mut quit = Vec::new();
    for c in find(a) {
        match (chosen.get(&c.key()).map(String::as_str), &c.what) {
            (Some("quit"), _) => quit.extend(c.bundle_ids),
            (Some("login"), _) => a.shell.request(ShellRequest::OpenUrl { url: LOGIN_ITEMS.into() }),
            (Some("change"), What::Hotkey { command, .. }) => a.settings.open(a, Some(&format!("keymap/{command}"))),
            _ => {}
        }
    }
    quit_apps(a, &quit);
}

/// 이 모듈과 같은 자원을 쓰는, 실행 중인 앱.
pub fn rivals(a: &Agent, module: &str) -> Vec<Conflict> {
    crate::import::detect(a)
        .into_iter()
        .filter(|f| f.running && f.def.conflicts == module)
        .map(|f| Conflict {
            app: f.def.id.clone(),
            app_name: f.def.name.clone(),
            bundle_ids: f.def.bundle_ids.clone(),
            what: What::Resource { module: module.into() },
        })
        .collect()
}

/// 끄면 생기는 일 (FR-SET-058).
pub fn impact(a: &Agent, module: &str) -> Vec<SettingRowVm> {
    let t = |k: &str| a.localizer.text(&format!("settings.impact.{k}"));
    let mut rows = Vec::new();
    let prefix = format!("{module}.");
    let km = a.keymap.read();
    let hotkeys = km.bindings.iter().filter(|(c, k)| c.as_str().starts_with(&prefix) && !k.is_empty()).count();
    if hotkeys > 0 {
        rows.push(info(t("hotkeys"), hotkeys.to_string()));
    }
    // 규칙과 프리셋·매크로가 이 모듈의 커맨드를 부르는 곳. 이름만 보여 준다.
    for (file, list) in [("rules.toml", "rule"), ("commands.toml", "preset"), ("commands.toml", "macro")] {
        let table = a.config.file_table(file);
        for item in table.get(list).and_then(|v| v.as_array()).into_iter().flatten() {
            if mentions(item, &prefix) {
                let name = ["name", "id"].iter().find_map(|k| item.get(k)?.as_str()).unwrap_or(list);
                rows.push(info(t(list), name));
            }
        }
    }
    use x_core::store::Ledger;
    for e in a.db.entries(module) {
        rows.push(info(t("restore"), ledger_name(a, &e.module, &e.kind)));
    }
    rows
}

/// 복구 장부 항목의 이름. 사전에 없으면 모듈 이름을 쓴다.
pub fn ledger_name(a: &Agent, module: &str, kind: &str) -> String {
    let key = format!("ledger.{module}.{}", kind.split([':', '/', '.']).next().unwrap_or(kind));
    let t = a.localizer.text(&key);
    if t != key { t } else { format!("{} · {kind}", a.localizer.text(&format!("module.{module}.title"))) }
}

fn mentions(v: &toml::Value, prefix: &str) -> bool {
    match v {
        toml::Value::String(s) => s.starts_with(prefix),
        toml::Value::Array(a) => a.iter().any(|v| mentions(v, prefix)),
        toml::Value::Table(t) => t.values().any(|v| mentions(v, prefix)),
        _ => false,
    }
}

/// 다툴 앱마다 고르는 줄.
pub fn rival_rows(a: &Agent, module: &str) -> Vec<SettingRowVm> {
    rivals(a, module).iter().map(|c| choice_row(a, c)).collect()
}

/// 고른 것(종료, 로그인 항목)을 한다. 모듈을 켜기 직전에 부른다.
pub fn settle_rivals(a: &Agent, module: &str) {
    for c in rivals(a, module) {
        match a.conflicts.choice.lock().remove(&c.key()).as_deref() {
            Some("quit") => quit_apps(a, &c.bundle_ids),
            Some("login") => a.shell.request(ShellRequest::OpenUrl { url: LOGIN_ITEMS.into() }),
            _ => {}
        }
    }
}

/// 모듈 스위치. 알릴 것이 있으면 먼저 시트로 묻는다.
pub async fn switch_module(a: &Arc<Agent>, module: &str, on: bool) {
    if !ask_switch(a, &[module], on) {
        crate::settings_ui::set_module_enabled(a, module, on).await;
    }
}

/// 켜면 다투는 앱이 있거나 끄면 멈추는 것이 있으면 시트를 열고 참. 답을 받아 시트가 바꾼다.
pub fn ask_switch(a: &Agent, modules: &[&str], on: bool) -> bool {
    let rows: Vec<_> = modules.iter().flat_map(|m| if on { rival_rows(a, m) } else { impact(a, m) }).collect();
    if rows.is_empty() {
        return false;
    }
    *a.conflicts.modules.lock() = modules.iter().map(|m| m.to_string()).collect();
    let names: Vec<_> = modules.iter().map(|m| a.localizer.text(&format!("module.{m}.title"))).collect();
    let name = names.join(", ");
    let (id, title, text, go) = if on {
        (ENABLE_SHEET, "conflicts.enable_title", "conflicts.enable_text", "enable")
    } else {
        (DISABLE_SHEET, "settings.impact.title", "settings.impact.text", "disable")
    };
    a.views.show_sheet(
        a,
        SheetVm {
            id: id.into(),
            visible: true,
            title: a.localizer.render(&LocalizedText::new(title).arg("module", name)),
            text: a.localizer.text(text),
            sections: vec![section("", rows)],
            buttons: vec![button(a, "cancel", ButtonStyle::Cancel), button(a, go, ButtonStyle::Primary)],
            ..Default::default()
        },
    );
    true
}

pub async fn sheet_button(a: &Arc<Agent>, id: &str, b: &str) {
    a.views.close_sheet(a, id);
    let modules = std::mem::take(&mut *a.conflicts.modules.lock());
    match (id, b) {
        (SHEET, "apply") => resolve(a),
        (ENABLE_SHEET, "enable") => {
            for m in &modules {
                settle_rivals(a, m);
                crate::settings_ui::set_module_enabled(a, m, true).await;
            }
            a.conflicts.choice.lock().clear();
            if a.manager.safe_mode() {
                crate::settings_ui::show_safe_mode(a);
            }
        }
        (DISABLE_SHEET, "disable") => {
            for m in &modules {
                crate::settings_ui::set_module_enabled(a, m, false).await;
            }
        }
        _ => {
            a.conflicts.choice.lock().clear();
            // 스위치를 원래 자리로 그린다.
            a.settings.refresh(a);
        }
    }
}

fn quit_apps(a: &Agent, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let p = &a.manager.env().platform.processes;
    for s in p.list().unwrap_or_default() {
        if s.app_id.as_ref().is_some_and(|i| ids.contains(i))
            && let Err(e) = p.terminate(s.pid, false)
        {
            a.hud.show(&Feedback::warning("icon.warning", x_core::CommandError::from(e).message()));
        }
    }
}
