//! 설정 창의 단축키 화면 (specs/10 §7.1): 배정, 키로 찾기, 충돌, 앱별 예외, 별칭, 프리셋·매크로, 방사형 메뉴.

use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::json;
use toml_edit::{Array, ArrayOfTables, InlineTable, Item, Table, value};
use x_command::DIRECTIONS;
use x_core::{CommandId, Feedback, Tier};
use x_i18n::LocalizedText;
use x_viewmodel::*;

use crate::Agent;
use crate::core_views::button;
use crate::rows::{info, literal, press, row, run, section, toggle};
use crate::settings_ui::keymap_doc;

pub const USER_SHEET: &str = "user-command";
pub const RADIAL_SHEET: &str = "radial-edit";

#[derive(Default)]
pub struct KeymapUi {
    find: Mutex<String>,
    edit: Mutex<Draft>,
}

/// 편집 중인 프리셋·매크로나 방사형 메뉴.
#[derive(Clone, Debug, Default)]
struct Draft {
    name: String,
    /// `커맨드 인자=값 …`. 방사형 메뉴에서는 방향 순서다.
    steps: Vec<String>,
    keep_going: bool,
    /// 창 모듈의 방사형 메뉴 (`window.radial.items`). 이름과 인자가 없다.
    window: bool,
    error: Option<String>,
}

fn t(a: &Agent, k: &str) -> String {
    a.localizer.text(k)
}

fn title(a: &Agent, id: &CommandId) -> String {
    a.dispatcher.registry().get(id).map_or(id.to_string(), |e| a.localizer.render(&e.spec.title))
}

pub fn page(a: &Arc<Agent>) -> SettingsPageVm {
    let os = a.manager.env().platform.os;
    let km = a.keymap.read();
    let system = crate::conflicts::system_of(a, &km);
    let others = crate::conflicts::apps_of(a, &km);
    let mut sections = Vec::new();

    // 키로 찾기 (FR-CMD-020)
    let find = a.keys.find.lock().clone();
    let mut rows = vec![row(
        "keymap-find",
        t(a, "keymap.find"),
        t(a, "keymap.find_desc"),
        ControlVm::Shortcut { value: find.clone(), conflict: None },
    )];
    if let Some(c) = x_command::parse_chord(&find, os) {
        let hits = km.find_by_chord(&c);
        if hits.is_empty() {
            rows.push(info(t(a, "keymap.free"), ""));
        }
        for h in hits {
            let keys = x_command::format_chord_display(&h.chord, os);
            let keys = h.then.map_or(keys.clone(), |k| format!("{keys} {}", k.name()));
            rows.push(info(title(a, &h.command), keys));
        }
        if let Some((_, _, name)) = system.iter().find(|s| s.1 == c) {
            rows.push(info(name, t(a, "keymap.used_by_system")));
        }
    }
    sections.push(section("", rows));

    let mut by_module: Vec<(String, Vec<SettingRowVm>)> = Vec::new();
    {
        let reg = a.dispatcher.registry();
        for e in reg.visible(os) {
            let id = &e.spec.id;
            let mouse = km.mouse.get(id).and_then(|m| m.first()).map(x_command::format_mouse_config);
            let chord = km.bindings.get(id).and_then(|c| c.first());
            let swipe = km.swipes.get(id).and_then(|m| m.first()).map(x_command::format_swipe_config);
            let swipe_error = swipe.as_ref().and(a.input.swipe_error());
            let swipe_error = swipe_error.map(|e| a.localizer.render(&x_core::CommandError::from(e).message()));
            let value = chord.map(x_command::format_chord_config).or(mouse).or(swipe).unwrap_or_default();
            let inside = chord.and_then(|c| km.conflict(c, id)).map(|o| {
                a.localizer.render(&LocalizedText::new("settings.keymap.conflict").arg("command", o.as_str()))
            });
            let sys = system
                .iter()
                .find(|s| s.0 == *id)
                .map(|s| a.localizer.render(&LocalizedText::new("keymap.system_conflict").arg("name", &s.2)));
            let app = others
                .iter()
                .find(|o| o.0 == *id)
                .map(|o| a.localizer.render(&LocalizedText::new("keymap.app_conflict").arg("app", &o.1)));
            let default = x_command::DEFAULT_BINDINGS.iter().find(|(c, _)| *c == id.as_str());
            let default = default.and_then(|(_, k)| x_command::parse_chord(k, os));
            let default = default.map(|c| x_command::format_chord_config(&c)).unwrap_or_default();
            let pro = e.spec.tier == Tier::Pro && !a.is_pro();
            let row = SettingRowVm {
                key: format!("keymap.{id}"),
                label: a.localizer.render(&e.spec.title),
                description: km.display_for(id, os).unwrap_or_default(),
                modified: default != value,
                control: ControlVm::Shortcut { value, conflict: inside.or(sys).or(app).or(swipe_error) },
                source: t(a, "settings.source.keymap"),
                show_key: true,
                disabled_reason: pro.then(|| t(a, "error.command.pro_required")),
                pro,
                ..Default::default()
            };
            let m = e.module.to_string();
            match by_module.iter_mut().find(|(k, _)| *k == m) {
                Some((_, v)) => v.push(row),
                None => by_module.push((m, vec![row])),
            }
        }
    }
    for (m, rows) in by_module {
        sections.push(section(t(a, &format!("module.{m}.title")), rows));
    }

    // 앱별 예외 (FR-CMD-024)
    let mut rows: Vec<_> = km
        .exceptions
        .iter()
        .enumerate()
        .map(|(n, e)| {
            let keys = e.passthrough.iter().map(|c| match c {
                Some(c) => x_command::format_chord_display(c, os),
                None => t(a, "keymap.all_keys"),
            });
            let keys = keys.collect::<Vec<_>>().join(", ");
            press(format!("exception:{n}"), e.apps.join(", "), keys, t(a, "keymap.delete"))
        })
        .collect();
    let empty = || ControlVm::Text { value: String::new() };
    rows.push(row("exception-add", t(a, "keymap.exception_add"), t(a, "keymap.exception_desc"), empty()));
    sections.push(section(t(a, "keymap.exceptions"), rows));

    // 별칭 (FR-CMD-005)
    let mut rows: Vec<_> =
        km.aliases.iter().map(|(n, c)| press(format!("alias:{n}"), n, title(a, c), t(a, "keymap.delete"))).collect();
    rows.push(row("alias-add", t(a, "keymap.alias_add"), t(a, "keymap.alias_desc"), empty()));
    sections.push(section(t(a, "keymap.aliases"), rows));

    // 프리셋·매크로, 방사형 메뉴
    let file = a.config.file_table("commands.toml");
    let mut rows = Vec::new();
    for list in ["preset", "macro"] {
        for i in file.get(list).and_then(|v| v.as_array()).into_iter().flatten() {
            let name = i.get("name").and_then(|v| v.as_str()).unwrap_or_default();
            let shown = i.get("title").and_then(|v| v.as_str()).unwrap_or(name);
            let kind = t(a, &format!("settings.impact.{list}"));
            rows.push(press(format!("user-delete:{list}:{name}"), shown, kind, t(a, "keymap.delete")));
        }
    }
    rows.push(press("user-new", t(a, "keymap.user_new"), t(a, "keymap.user_desc"), t(a, "keymap.create")));
    sections.push(section(t(a, "keymap.user"), rows));
    let (menus, issues) = x_command::parse_radial(a.config.get("command.radial").as_ref(), &a.dispatcher.registry());
    let mut rows: Vec<_> = menus
        .iter()
        .map(|m| press(format!("radial:{}", m.name), &m.name, m.items.len().to_string(), t(a, "keymap.edit")))
        .collect();
    rows.push(window_radial_row(a));
    rows.push(press("radial-new", t(a, "keymap.radial_new"), t(a, "keymap.radial_desc"), t(a, "keymap.create")));
    sections.push(section(t(a, "keymap.radial"), rows));
    let go = |id: &str| run(id, json!({}), t(a, &format!("cmd.{id}.title")), "", t(a, "settings.open"));
    sections.push(section("", vec![crate::setup::set_row_with(a, &km), go("settings.import.start")]));

    let mut errors: Vec<String> = km.issues.iter().map(|i| issue(a, i)).collect();
    errors.extend(issues.iter().map(|i| a.localizer.render(i)));
    SettingsPageVm {
        id: "keymap".into(),
        title: t(a, "module.keymap.title"),
        usage: t(a, "settings.keymap.emergency"),
        sections,
        errors,
        ..Default::default()
    }
}

fn issue(a: &Agent, i: &x_command::KeymapIssue) -> String {
    use x_command::KeymapIssue::*;
    let text = match i {
        Duplicate { chord, commands } => {
            LocalizedText::new("settings.keymap.duplicate").arg("chord", chord).arg("commands", commands.join(", "))
        }
        Unparsable { command, value } => {
            LocalizedText::new("settings.keymap.unparsable").arg("command", command).arg("value", value)
        }
        Reserved { command, value } => {
            LocalizedText::new("settings.keymap.reserved").arg("command", command).arg("value", value)
        }
    };
    a.localizer.render(&text)
}

/// 이 화면의 줄이면 처리하고 `true`.
pub async fn set_value(a: &Arc<Agent>, key: &str, v: &str) -> bool {
    let text = literal(v).and_then(|v| v.as_str().map(String::from)).unwrap_or_else(|| v.trim_matches('"').into());
    let r = match key.split_once(':').unwrap_or((key, "")) {
        ("keymap-find", _) => {
            *a.keys.find.lock() = text;
            return true;
        }
        ("exception", n) => edit_keymap(a, |d| {
            if let (Some(l), Ok(n)) = (d.get_mut("exceptions").and_then(Item::as_array_of_tables_mut), n.parse()) {
                l.remove(n);
            }
            Ok(())
        }),
        ("exception-add", _) => add_exception(a, &text),
        ("alias", n) => edit_keymap(a, |d| {
            if let Some(l) = d.get_mut("aliases").and_then(Item::as_table_like_mut) {
                l.remove(n);
            }
            Ok(())
        }),
        ("alias-add", _) => add_alias(a, &text),
        ("user-new", _) => {
            *a.keys.edit.lock() = Draft { steps: vec![String::new()], ..Default::default() };
            show_user(a);
            return true;
        }
        ("user-delete", rest) => {
            let (list, name) = rest.split_once(':').unwrap_or((rest, ""));
            edit_commands(a, |d| {
                if let Some(l) = d.get_mut(list).and_then(Item::as_array_of_tables_mut) {
                    l.retain(|t| t.get("name").and_then(Item::as_str) != Some(name));
                }
                Ok(())
            })
        }
        ("radial-window", _) => {
            open_window_radial(a);
            return true;
        }
        ("radial-new" | "radial", name) => {
            open_radial(a, name);
            return true;
        }
        _ => return false,
    };
    if let Err(e) = r {
        a.hud.show(&Feedback::warning("icon.warning", e));
    }
    a.apply_user_commands();
    a.apply_keymap();
    true
}

type Edit = Result<(), LocalizedText>;

fn edit_keymap(a: &Agent, f: impl FnOnce(&mut toml_edit::DocumentMut) -> Edit) -> Edit {
    let (path, mut doc) = keymap_doc(a).map_err(|_| LocalizedText::new("keymap.error.file"))?;
    f(&mut doc)?;
    write(a, &path, &doc)
}

fn edit_commands(a: &Agent, f: impl FnOnce(&mut toml_edit::DocumentMut) -> Edit) -> Edit {
    let path = a.config.file_path(x_config::ConfigFile::Commands);
    let src = std::fs::read_to_string(&path).unwrap_or_else(|_| "schema = 1\n".into());
    // 읽을 수 없는 파일을 덮어쓰면 사용자의 내용이 사라진다.
    let mut doc = src.parse().map_err(|_| LocalizedText::new("keymap.error.file"))?;
    f(&mut doc)?;
    write(a, &path, &doc)
}

fn write(a: &Agent, path: &std::path::Path, doc: &toml_edit::DocumentMut) -> Edit {
    x_config::atomic_write(path, doc.to_string().as_bytes()).map_err(|_| LocalizedText::new("cloud.error.io"))?;
    a.config.reload();
    Ok(())
}

/// `앱 ID` 또는 `앱 ID: 조합, 조합`.
fn add_exception(a: &Agent, text: &str) -> Edit {
    let os = a.manager.env().platform.os;
    let (app, keys) = text.split_once(':').unwrap_or((text, "*"));
    let app = app.trim();
    if app.is_empty() || app.contains(char::is_whitespace) {
        return Err(LocalizedText::new("keymap.error.app"));
    }
    let mut list = Array::new();
    for k in keys.split(',').map(str::trim).filter(|k| !k.is_empty()) {
        if k != "*" && x_command::parse_chord(k, os).is_none() {
            return Err(LocalizedText::new("keymap.error.chord").arg("value", k));
        }
        list.push(k);
    }
    edit_keymap(a, |d| {
        let mut e = Table::new();
        e["apps"] = value(Array::from_iter([app]));
        e["passthrough"] = value(list);
        let l = d.entry("exceptions").or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()));
        l.as_array_of_tables_mut().ok_or_else(|| LocalizedText::new("keymap.error.file"))?.push(e);
        Ok(())
    })
}

/// `별칭 = 커맨드 ID`.
fn add_alias(a: &Agent, text: &str) -> Edit {
    let bad = || LocalizedText::new("keymap.error.alias");
    let (name, cmd) = text.split_once('=').ok_or_else(bad)?;
    let (name, cmd) = (name.trim().to_lowercase(), cmd.trim());
    if name.is_empty() || a.dispatcher.registry().get(&CommandId::new(cmd)).is_none() {
        return Err(bad());
    }
    edit_keymap(a, |d| {
        if d.get("aliases").is_none() {
            d["aliases"] = toml_edit::table();
        }
        d["aliases"][&name] = value(cmd);
        Ok(())
    })
}

/// `커맨드 인자=값 …`을 표로. 값은 인자의 종류로 확인한다.
fn parse_step(a: &Agent, s: &str) -> Result<(String, InlineTable), LocalizedText> {
    let mut parts = s.split_whitespace();
    let id = parts.next().unwrap_or_default();
    let reg = a.dispatcher.registry();
    let unknown = || LocalizedText::new("command.user.unknown_target").arg("command", id);
    let spec = &reg.get(&CommandId::new(id)).ok_or_else(unknown)?.spec;
    let mut args = InlineTable::new();
    for p in parts {
        let bad = || LocalizedText::new("command.user.bad_arg").arg("command", id).arg("arg", p);
        let (k, v) = p.split_once('=').ok_or_else(bad)?;
        let kind = &spec.args.iter().find(|x| x.name == k).ok_or_else(bad)?.kind;
        let parsed = x_core::args::parse_value(kind, v).ok_or_else(bad)?;
        args.insert(k, to_edit(&parsed.to_json()).ok_or_else(bad)?);
    }
    Ok((id.to_string(), args))
}

fn to_edit(v: &serde_json::Value) -> Option<toml_edit::Value> {
    use serde_json::Value as J;
    Some(match v {
        J::Bool(b) => (*b).into(),
        J::Number(n) => n.as_i64().map(Into::into).or_else(|| n.as_f64().map(Into::into))?,
        J::String(s) => s.as_str().into(),
        J::Array(l) => toml_edit::Value::Array(l.iter().map(to_edit).collect::<Option<Array>>()?),
        _ => return None,
    })
}

fn show_user(a: &Agent) {
    let d = a.keys.edit.lock().clone();
    let mut rows = vec![row("name", t(a, "keymap.name"), "", ControlVm::Text { value: d.name })];
    for (n, s) in d.steps.iter().enumerate() {
        let label = a.localizer.render(&LocalizedText::new("keymap.step").arg("n", n + 1));
        rows.push(row(format!("step.{n}"), label, t(a, "keymap.step_desc"), ControlVm::Text { value: s.clone() }));
    }
    rows.push(press("add", t(a, "keymap.step_add"), "", t(a, "keymap.create")));
    if d.steps.len() > 1 {
        rows.push(toggle("keep_going", t(a, "keymap.keep_going"), "", d.keep_going));
    }
    show(a, USER_SHEET, "keymap.user_new", "keymap.user_desc", rows, d.error, false);
}

fn show(a: &Agent, id: &str, title: &str, text: &str, rows: Vec<SettingRowVm>, error: Option<String>, delete: bool) {
    let mut buttons = vec![button(a, "cancel", ButtonStyle::Cancel), button(a, "save", ButtonStyle::Primary)];
    if delete {
        buttons.insert(1, button(a, "delete", ButtonStyle::Destructive));
    }
    let sections = vec![section("", rows)];
    let (title, text) = (t(a, title), t(a, text));
    let vm = SheetVm { id: id.into(), visible: true, title, text, sections, buttons, error, ..Default::default() };
    a.views.show_sheet(a, vm);
}

fn open_radial(a: &Agent, name: &str) {
    let mut d = Draft { name: name.into(), steps: vec![String::new(); DIRECTIONS.len()], ..Default::default() };
    let (menus, _) = x_command::parse_radial(a.config.get("command.radial").as_ref(), &a.dispatcher.registry());
    for i in menus.into_iter().filter(|m| m.name == name && !name.is_empty()).flat_map(|m| m.items) {
        let args: Vec<_> = i
            .args
            .iter()
            .map(|(k, v)| format!(" {k}={}", v.to_json().as_str().map_or(v.to_json().to_string(), String::from)))
            .collect();
        d.steps[i.direction] = format!("{}{}", i.command, args.concat());
    }
    *a.keys.edit.lock() = d;
    show_radial(a);
}

/// 창 메뉴의 편집기를 여는 줄. 창 화면과 단축키 화면에 함께 둔다.
pub fn window_radial_row(a: &Agent) -> SettingRowVm {
    press("radial-window", t(a, "keymap.radial_window"), t(a, "keymap.radial_window_desc"), t(a, "keymap.edit"))
}

/// 창 메뉴의 방향별 커맨드 (FR-WIN-048).
fn open_window_radial(a: &Agent) {
    let items = a.config.get(WINDOW_ITEMS);
    let of = |dir: &str| {
        let set = items.as_ref().and_then(|t| t.get(dir)?.as_str().map(String::from));
        set.or_else(|| window_default(dir).map(String::from)).unwrap_or_default()
    };
    let steps = DIRECTIONS.iter().map(|d| of(d)).collect();
    *a.keys.edit.lock() = Draft { steps, window: true, ..Default::default() };
    show_radial(a);
}

const WINDOW_ITEMS: &str = "window.radial.items";

fn window_default(dir: &str) -> Option<&'static str> {
    x_mod_window::config::DIRECTIONS.iter().find(|(d, _)| *d == dir).map(|(_, c)| *c)
}

async fn save_window_radial(a: &Arc<Agent>, steps: &[String], reset: bool) -> Edit {
    let change = if reset {
        a.config.reset_key(WINDOW_ITEMS, x_config::Target::Config)
    } else {
        let mut items = toml::Table::new();
        for (dir, s) in DIRECTIONS.iter().zip(steps) {
            let s = s.trim();
            // 빈 방향은 빈 채로 둔다.
            if !s.is_empty() && !parse_step(a, s)?.1.is_empty() {
                return Err(LocalizedText::new("keymap.error.window_args"));
            }
            items.insert(dir.to_string(), s.into());
        }
        a.config.set_value(WINDOW_ITEMS, items.into(), x_config::Target::Config)
    };
    a.on_config_change(change.map_err(|e| e.message())?).await;
    Ok(())
}

fn show_radial(a: &Agent) {
    let d = a.keys.edit.lock().clone();
    let known = !d.window && menu_names(a).contains(&d.name);
    let mut rows = Vec::new();
    if d.window {
        rows.push(press("reset", t(a, "keymap.radial_reset"), "", t(a, "keymap.reset")));
    } else {
        rows.push(row("name", t(a, "keymap.name"), "", ControlVm::Text { value: d.name }));
    }
    for (n, dir) in DIRECTIONS.iter().enumerate() {
        let c = ControlVm::Text { value: d.steps[n].clone() };
        rows.push(row(format!("step.{n}"), t(a, &format!("keymap.direction.{dir}")), "", c));
    }
    show(
        a,
        RADIAL_SHEET,
        if d.window { "keymap.radial_window" } else { "keymap.radial" },
        "keymap.step_desc",
        rows,
        d.error,
        known,
    );
}

fn menu_names(a: &Agent) -> Vec<String> {
    let v = a.config.get("command.radial").and_then(|v| v.as_array().cloned()).unwrap_or_default();
    v.iter().filter_map(|m| m.get("name")?.as_str().map(String::from)).collect()
}

pub fn sheet_value(a: &Agent, id: &str, key: &str, v: &str) {
    let text = literal(v).and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
    {
        let mut d = a.keys.edit.lock();
        d.error = None;
        match key {
            "name" => d.name = text,
            "keep_going" => d.keep_going = v.trim() == "true",
            "add" => d.steps.push(String::new()),
            "reset" if d.window => {
                d.steps = DIRECTIONS.iter().map(|x| window_default(x).unwrap_or_default().into()).collect();
            }
            _ => {
                let n = key.strip_prefix("step.").and_then(|n| n.parse::<usize>().ok());
                if let Some(s) = n.and_then(|n| d.steps.get_mut(n)) {
                    *s = text;
                }
            }
        }
    }
    if id == USER_SHEET { show_user(a) } else { show_radial(a) }
}

pub async fn sheet_button(a: &Arc<Agent>, id: &str, b: &str) {
    let r = match (id, b) {
        (USER_SHEET, "save") => save_user(a),
        (RADIAL_SHEET, "save") => save_radial(a, false).await,
        (RADIAL_SHEET, "delete") => save_radial(a, true).await,
        _ => Ok(()),
    };
    match r {
        Ok(()) => {
            a.views.close_sheet(a, id);
            a.apply_user_commands();
            a.apply_keymap();
            a.settings.refresh(a);
        }
        Err(e) => {
            a.keys.edit.lock().error = Some(a.localizer.render(&e));
            if id == USER_SHEET { show_user(a) } else { show_radial(a) }
        }
    }
}

/// 한 단계면 프리셋, 여러 단계면 매크로로 저장한다.
fn save_user(a: &Agent) -> Edit {
    let d = a.keys.edit.lock().clone();
    let name = d.name.trim().to_string();
    if name.is_empty() {
        return Err(LocalizedText::new("keymap.error.name"));
    }
    let steps: Vec<_> =
        d.steps.iter().filter(|s| !s.trim().is_empty()).map(|s| parse_step(a, s)).collect::<Result<_, _>>()?;
    let list = match steps.len() {
        0 => return Err(LocalizedText::new("keymap.error.steps")),
        1 => "preset",
        _ => "macro",
    };
    // 커맨드 ID에 쓸 수 없는 글자가 있으면 이름은 제목으로 두고 ID는 따로 만든다.
    let id = if CommandId::is_valid(&format!("user.{list}.{name}")) { name.clone() } else { slug(&name) };
    let table = |(id, args): &(String, InlineTable)| {
        let mut t = InlineTable::new();
        t.insert("command", id.as_str().into());
        if !args.is_empty() {
            t.insert("args", args.clone().into());
        }
        t
    };
    edit_commands(a, |doc| {
        let mut e = Table::new();
        e["name"] = value(&id);
        if id != name {
            e["title"] = value(&name);
        }
        if list == "preset" {
            for (k, v) in table(&steps[0]).iter() {
                e[k] = value(v.clone());
            }
        } else {
            e["on_error"] = value(if d.keep_going { "continue" } else { "stop" });
            e["steps"] = value(steps.iter().map(table).map(toml_edit::Value::InlineTable).collect::<Array>());
        }
        let l = doc.entry(list).or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()));
        let l = l.as_array_of_tables_mut().ok_or_else(|| LocalizedText::new("keymap.error.file"))?;
        // 같은 이름은 새것으로 바꾼다.
        l.retain(|t| t.get("name").and_then(Item::as_str) != Some(id.as_str()));
        l.push(e);
        Ok(())
    })
}

/// 이름마다 늘 같은 ID.
fn slug(name: &str) -> String {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(name.as_bytes());
    format!("u{}", h.iter().take(5).map(|b| format!("{b:02x}")).collect::<String>())
}

async fn save_radial(a: &Arc<Agent>, delete: bool) -> Edit {
    let d = a.keys.edit.lock().clone();
    if d.window {
        let same = DIRECTIONS.iter().zip(&d.steps).all(|(x, s)| window_default(x).unwrap_or_default() == s.trim());
        return save_window_radial(a, &d.steps, same).await;
    }
    let name = d.name.trim().to_string();
    if name.is_empty() {
        return Err(LocalizedText::new("keymap.error.name"));
    }
    let mut items = toml::Table::new();
    for (n, s) in d.steps.iter().enumerate().filter(|(_, s)| !s.trim().is_empty()) {
        let (id, args) = parse_step(a, s)?;
        let args: toml::Table =
            toml::from_str(&args.iter().map(|(k, v)| format!("{k} = {v}\n")).collect::<String>()).unwrap_or_default();
        let mut e = toml::Table::new();
        e.insert("command".into(), id.into());
        if !args.is_empty() {
            e.insert("args".into(), args.into());
        }
        items.insert(DIRECTIONS[n].into(), e.into());
    }
    let mut all = a.config.get("command.radial").and_then(|v| v.as_array().cloned()).unwrap_or_default();
    let at = all.iter().position(|m| m.get("name").and_then(|n| n.as_str()) == Some(&name));
    let mut menu = toml::Table::new();
    menu.insert("name".into(), name.into());
    menu.insert("items".into(), items.into());
    match (at, delete) {
        (Some(i), true) => drop(all.remove(i)),
        (Some(i), false) => all[i] = menu.into(),
        (None, true) => {}
        (None, false) => all.push(menu.into()),
    }
    let r = a.config.set_value("command.radial", toml::Value::Array(all), x_config::Target::Config);
    a.on_config_change(r.map_err(|e| e.message())?).await;
    Ok(())
}
