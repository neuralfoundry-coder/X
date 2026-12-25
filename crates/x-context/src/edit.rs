//! `rules.toml`·`profiles.toml` 고쳐 쓰기 (FR-CTX-055, 059). 바뀐 키만 건드려 주석과 순서, 모르는 키를
//! 남긴다. 파일을 읽고 쓰는 일은 설정 저장소가 한다.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, TableLike, Value, value};

use crate::expr::{Operand, parse};
use crate::rules::valid_id;

/// 편집기가 보내는 규칙. 파일의 키와 이름이 같다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Draft {
    pub id: String,
    pub name: Option<String>,
    pub kind: String,
    pub enabled: bool,
    pub on: Option<String>,
    pub on_change: Option<String>,
    #[serde(rename = "if")]
    pub guard: Option<String>,
    #[serde(rename = "while")]
    pub hold: Option<String>,
    pub settle: Option<String>,
    pub cooldown: Option<String>,
    pub priority: i64,
    pub at_startup: bool,
    pub notify: bool,
    pub dry_run: bool,
    pub on_error: Option<String>,
    pub hysteresis: BTreeMap<String, f64>,
    #[serde(rename = "do")]
    pub actions: Vec<DraftAction>,
    pub exit: Vec<DraftAction>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DraftAction {
    pub run: String,
    pub args: BTreeMap<String, Json>,
    pub on_exit: Option<String>,
}

/// 고치지 못한 이유 (사전 키).
pub type EditError = &'static str;
type Res<T> = Result<T, EditError>;

fn json_value(v: &Json) -> Option<Value> {
    Some(match v {
        Json::Bool(b) => (*b).into(),
        Json::Number(n) => match n.as_i64() {
            Some(i) => i.into(),
            None => n.as_f64()?.into(),
        },
        Json::String(s) => s.as_str().into(),
        Json::Array(a) => Value::Array(a.iter().map(json_value).collect::<Option<Array>>()?),
        _ => return None,
    })
}

/// 값의 뜻만 견준다. 꾸밈(공백, 주석)은 보지 않는다.
fn plain(item: &Item) -> Option<toml::Value> {
    let mut t = Table::new();
    let mut item = item.clone();
    if let Some(v) = item.as_value_mut() {
        v.decor_mut().clear();
    }
    t.insert("v", item);
    toml::from_str::<toml::Table>(&DocumentMut::from(t).to_string()).ok()?.remove("v")
}

/// 값이 다를 때만 바꾼다. 뒤에 붙은 주석은 남긴다.
fn put(t: &mut dyn TableLike, key: &str, v: Value) {
    if let Some(old) = t.get_mut(key) {
        if plain(old).is_some() && plain(old) == plain(&Item::Value(v.clone())) {
            return;
        }
        if let Some(o) = old.as_value_mut() {
            let decor = o.decor().clone();
            *o = v;
            *o.decor_mut() = decor;
            return;
        }
    }
    t.insert(key, Item::Value(v));
}

/// 기본값이면 새로 적지 않되, 이미 적힌 키는 값을 맞춘다.
fn put_or_default(t: &mut dyn TableLike, key: &str, v: Value, is_default: bool) {
    if is_default && t.get(key).is_none() {
        return;
    }
    put(t, key, v);
}

fn put_opt(t: &mut dyn TableLike, key: &str, v: Option<&str>) {
    match v.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => put(t, key, s.into()),
        None => {
            t.remove(key);
        }
    }
}

fn write_action(t: &mut dyn TableLike, a: &DraftAction) -> Res<()> {
    put(t, "run", a.run.as_str().into());
    if a.args.is_empty() {
        t.remove("args");
    } else {
        if t.get("args").and_then(Item::as_table_like).is_none() {
            t.insert("args", Item::Value(Value::InlineTable(InlineTable::new())));
        }
        let args = t.get_mut("args").and_then(Item::as_table_like_mut).ok_or("context.edit.shape")?;
        let gone: Vec<String> = args.iter().map(|(k, _)| k.to_string()).filter(|k| !a.args.contains_key(k)).collect();
        for k in gone {
            args.remove(&k);
        }
        for (k, v) in &a.args {
            put(args, k, json_value(v).ok_or("context.edit.value")?);
        }
    }
    put_opt(t, "on_exit", a.on_exit.as_deref());
    Ok(())
}

fn write_actions(t: &mut Table, key: &str, list: &[DraftAction]) -> Res<()> {
    if list.is_empty() {
        t.remove(key);
        return Ok(());
    }
    if let Some(Item::Value(Value::Array(a))) = t.get_mut(key) {
        // `do = [{ … }]`로 적은 파일은 그 모양을 지킨다.
        for (i, x) in list.iter().enumerate() {
            if a.len() <= i {
                a.push(InlineTable::new());
            }
            let slot = a.get_mut(i).and_then(Value::as_inline_table_mut).ok_or("context.edit.shape")?;
            write_action(slot, x)?;
        }
        while a.len() > list.len() {
            a.remove(a.len() - 1);
        }
        return Ok(());
    }
    if !matches!(t.get(key), Some(Item::ArrayOfTables(_))) {
        t.insert(key, Item::ArrayOfTables(ArrayOfTables::new()));
    }
    let a = t.get_mut(key).and_then(Item::as_array_of_tables_mut).ok_or("context.edit.shape")?;
    for (i, x) in list.iter().enumerate() {
        if a.len() <= i {
            a.push(Table::new());
        }
        write_action(a.get_mut(i).ok_or("context.edit.shape")?, x)?;
    }
    while a.len() > list.len() {
        a.remove(a.len() - 1);
    }
    Ok(())
}

fn write_rule(t: &mut Table, d: &Draft) -> Res<()> {
    put(t, "id", d.id.as_str().into());
    put_opt(t, "name", d.name.as_deref());
    put(t, "kind", d.kind.as_str().into());
    put_or_default(t, "enabled", d.enabled.into(), d.enabled);
    for (k, v) in [("on", &d.on), ("on_change", &d.on_change), ("if", &d.guard), ("while", &d.hold)] {
        put_opt(t, k, v.as_deref());
    }
    put_opt(t, "settle", d.settle.as_deref());
    put_opt(t, "cooldown", d.cooldown.as_deref());
    put_or_default(t, "priority", d.priority.into(), d.priority == 0);
    put_or_default(t, "at_startup", d.at_startup.into(), !d.at_startup);
    put_or_default(t, "notify", d.notify.into(), !d.notify);
    put_or_default(t, "dry_run", d.dry_run.into(), !d.dry_run);
    let had = t.contains_key("on_error");
    put_opt(t, "on_error", d.on_error.as_deref().filter(|s| *s != "stop" || had));
    if d.hysteresis.is_empty() {
        t.remove("hysteresis");
    } else {
        if t.get("hysteresis").and_then(Item::as_table_like).is_none() {
            t.insert("hysteresis", Item::Table(Table::new()));
        }
        let h = t.get_mut("hysteresis").and_then(Item::as_table_like_mut).ok_or("context.edit.shape")?;
        let gone: Vec<String> =
            h.iter().map(|(k, _)| k.to_string()).filter(|k| !d.hysteresis.contains_key(k)).collect();
        for k in gone {
            h.remove(&k);
        }
        for (k, n) in &d.hysteresis {
            let v = if n.fract() == 0.0 { Value::from(*n as i64) } else { Value::from(*n) };
            put(h, k, v);
        }
    }
    write_actions(t, "do", &d.actions)?;
    write_actions(t, "exit", &d.exit)
}

fn list<'a>(doc: &'a mut DocumentMut, key: &str) -> Res<&'a mut ArrayOfTables> {
    let t = doc.as_table_mut();
    if t.get(key).is_none_or(Item::is_none) {
        t.insert(key, Item::ArrayOfTables(ArrayOfTables::new()));
    }
    t.get_mut(key).and_then(Item::as_array_of_tables_mut).ok_or("context.edit.shape")
}

fn has_id(t: &Table, id: &str) -> bool {
    t.get("id").and_then(Item::as_str) == Some(id)
}

/// 규칙을 새로 넣거나(`original`이 없음) 고친다.
pub fn save_rule(doc: &mut DocumentMut, original: Option<&str>, d: &Draft) -> Res<()> {
    if !valid_id(&d.id) {
        return Err("context.rule.issue.bad_id");
    }
    let rules = list(doc, "rule")?;
    if original != Some(d.id.as_str()) && rules.iter().any(|t| has_id(t, &d.id)) {
        return Err("context.rule.issue.duplicate_id");
    }
    match original {
        Some(o) => {
            let t = rules.iter_mut().find(|t| has_id(t, o)).ok_or("context.edit.not_found")?;
            write_rule(t, d)
        }
        None => {
            let mut t = Table::new();
            write_rule(&mut t, d)?;
            if !rules.is_empty() {
                t.decor_mut().set_prefix("\n");
            }
            rules.push(t);
            Ok(())
        }
    }
}

pub fn set_enabled(doc: &mut DocumentMut, id: &str, on: bool) -> Res<()> {
    let t = list(doc, "rule")?.iter_mut().find(|t| has_id(t, id)).ok_or("context.edit.not_found")?;
    put_or_default(t, "enabled", on.into(), on);
    Ok(())
}

/// 규칙(`rule`)이나 프로필(`profile`)을 지운다.
pub fn remove(doc: &mut DocumentMut, key: &str, id: &str) -> Res<()> {
    let l = list(doc, key)?;
    let i = l.iter().position(|t| has_id(t, id)).ok_or("context.edit.not_found")?;
    l.remove(i);
    Ok(())
}

/// 별칭을 정한다. OS별 표가 있으면 이 OS의 값만 바꾼다 (FR-CTX-008).
pub fn set_alias(doc: &mut DocumentMut, os: &str, name: &str, v: Option<&str>) -> Res<()> {
    if !valid_id(name) || !name.starts_with(|c: char| c.is_ascii_lowercase()) {
        return Err("context.expr.bad_alias");
    }
    let root = doc.as_table_mut();
    if root.get("alias").is_none() {
        root.insert("alias", Item::Table(Table::new()));
    }
    let t = root.get_mut("alias").and_then(Item::as_table_like_mut).ok_or("context.edit.shape")?;
    match v {
        None => {
            t.remove(name);
        }
        Some(v) => match t.get_mut(name).and_then(Item::as_table_like_mut) {
            Some(per_os) => put(per_os, os, v.into()),
            None => put(t, name, v.into()),
        },
    }
    Ok(())
}

/// 프로필을 새로 만들거나 이름·우선순위·그룹을 고친다.
pub fn save_profile(
    doc: &mut DocumentMut,
    original: Option<&str>,
    id: &str,
    name: &str,
    priority: i64,
    group: Option<&str>,
) -> Res<()> {
    if !valid_id(id) {
        return Err("context.profile.issue.bad_id");
    }
    let l = list(doc, "profile")?;
    if original != Some(id) && l.iter().any(|t| has_id(t, id)) {
        return Err("context.profile.issue.duplicate_id");
    }
    if original.is_none() {
        let mut t = Table::new();
        if !l.is_empty() {
            t.decor_mut().set_prefix("\n");
        }
        t.insert("id", value(id));
        l.push(t);
    }
    let from = original.unwrap_or(id);
    let t = l.iter_mut().find(|t| has_id(t, from)).ok_or("context.edit.not_found")?;
    put(t, "id", id.into());
    put_opt(t, "name", Some(name));
    put_or_default(t, "priority", priority.into(), priority == 0);
    put_opt(t, "group", group);
    Ok(())
}

/// 프로필이 정하는 설정 하나. `None`이면 지운다. `key`는 점 경로.
pub fn set_profile_value(doc: &mut DocumentMut, id: &str, key: &str, v: Option<&toml::Value>) -> Res<()> {
    let t = list(doc, "profile")?.iter_mut().find(|t| has_id(t, id)).ok_or("context.edit.not_found")?;
    let mut path: Vec<&str> = std::iter::once("set").chain(key.split('.')).collect();
    let last = path.pop().ok_or("context.edit.value")?;
    let mut cur: &mut dyn TableLike = t;
    for seg in path {
        if cur.get(seg).is_none() {
            if v.is_none() {
                return Ok(());
            }
            let mut n = Table::new();
            n.set_implicit(true);
            cur.insert(seg, Item::Table(n));
        }
        cur = cur.get_mut(seg).and_then(Item::as_table_like_mut).ok_or("context.edit.shape")?;
    }
    match v {
        None => {
            cur.remove(last);
        }
        Some(v) => {
            let text = toml::to_string(&toml::Table::from_iter([("v".to_string(), v.clone())]));
            let doc: DocumentMut = text.ok().and_then(|s| s.parse().ok()).ok_or("context.edit.value")?;
            let mut v = doc.get("v").and_then(Item::as_value).cloned().ok_or("context.edit.value")?;
            v.decor_mut().clear();
            put(cur, last, v);
        }
    }
    Ok(())
}

/// 고른 규칙과 프로필을 TOML 조각으로 (FR-CTX-059). 규칙이 쓰는 별칭도 함께 담는다.
pub fn export(rules: &DocumentMut, rule_ids: &[String], profiles: &DocumentMut, profile_ids: &[String]) -> String {
    let mut out = DocumentMut::new();
    let pick = |doc: &DocumentMut, key: &str, ids: &[String]| {
        let mut a = ArrayOfTables::new();
        for t in doc.get(key).and_then(Item::as_array_of_tables).into_iter().flatten() {
            if ids.iter().any(|id| has_id(t, id)) {
                a.push(t.clone());
            }
        }
        a
    };
    let picked = pick(rules, "rule", rule_ids);
    let mut names = std::collections::BTreeSet::new();
    for t in &picked {
        for k in ["on", "if", "while"] {
            if let Some(e) = t.get(k).and_then(Item::as_str).and_then(|s| parse(s).ok()) {
                for test in e.tests() {
                    let mut add = |o: &Operand| {
                        if let Operand::Alias { name, .. } = o {
                            names.insert(name.clone());
                        }
                    };
                    add(&test.left);
                    match &test.op {
                        crate::expr::Op::Cmp(_, o) | crate::expr::Op::Contains(o) => add(o),
                        crate::expr::Op::In { items, .. } => items.iter().for_each(add),
                        _ => {}
                    }
                }
            }
        }
    }
    let mut alias = Table::new();
    if let Some(all) = rules.get("alias").and_then(Item::as_table_like) {
        for (k, v) in all.iter().filter(|(k, _)| names.contains(*k)) {
            alias.insert(k, v.clone());
        }
    }
    if !alias.is_empty() {
        out.insert("alias", Item::Table(alias));
    }
    // 원래 파일에서의 자리 정보를 지워야 새 문서의 순서대로 나온다.
    let mut push = |key: &str, a: ArrayOfTables| {
        if !a.is_empty() {
            let mut clean = ArrayOfTables::new();
            for mut t in a {
                forget_position(&mut t);
                clean.push(t);
            }
            out.insert(key, Item::ArrayOfTables(clean));
        }
    };
    push("rule", picked);
    push("profile", pick(profiles, "profile", profile_ids));
    out.to_string().trim_start().to_string()
}

fn forget_position(t: &mut Table) {
    t.set_position(None);
    for (_, v) in t.iter_mut() {
        match v {
            Item::Table(t) => forget_position(t),
            Item::ArrayOfTables(a) => a.iter_mut().for_each(forget_position),
            _ => {}
        }
    }
}

/// 가져온 것의 요약.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Imported {
    pub rules: Vec<String>,
    pub profiles: Vec<String>,
    /// 이미 다른 값이 있어 넣지 않은 별칭.
    pub kept_aliases: Vec<String>,
}

fn unique(taken: impl Fn(&str) -> bool, id: &str) -> String {
    if !taken(id) {
        return id.to_string();
    }
    (2..).map(|n| format!("{id}-{n}")).find(|s| !taken(s)).unwrap_or_default()
}

/// TOML 조각을 붙인다. 규칙은 꺼진 채로 들어가고, 겹치는 ID에는 번호를 붙인다 (FR-CTX-059).
pub fn import(rules: &mut DocumentMut, profiles: &mut DocumentMut, text: &str) -> Res<Imported> {
    let src: DocumentMut = text.parse().map_err(|_| "context.edit.not_toml")?;
    let mut out = Imported::default();
    let read = |key: &str| src.get(key).and_then(Item::as_array_of_tables).cloned().unwrap_or_default();
    for (key, doc) in [("rule", &mut *rules), ("profile", &mut *profiles)] {
        let incoming = read(key);
        if incoming.is_empty() {
            continue;
        }
        let target = list(doc, key)?;
        for mut t in incoming {
            let id = t.get("id").and_then(Item::as_str).filter(|s| valid_id(s)).unwrap_or("imported").to_string();
            let id = unique(|s| target.iter().any(|t| has_id(t, s)), &id);
            forget_position(&mut t);
            t.insert("id", value(&id));
            if key == "rule" {
                t.insert("enabled", value(false));
                out.rules.push(id);
            } else {
                out.profiles.push(id);
            }
            if !target.is_empty() && t.decor().prefix().is_none() {
                t.decor_mut().set_prefix("\n");
            }
            target.push(t);
        }
    }
    if let Some(from) = src.get("alias").and_then(Item::as_table_like) {
        let root = rules.as_table_mut();
        if root.get("alias").is_none() {
            root.insert("alias", Item::Table(Table::new()));
        }
        let to = root.get_mut("alias").and_then(Item::as_table_like_mut).ok_or("context.edit.shape")?;
        for (k, v) in from.iter() {
            match to.get(k) {
                None => {
                    to.insert(k, v.clone());
                }
                Some(old) if plain(old) == plain(v) => {}
                Some(_) => out.kept_aliases.push(k.to_string()),
            }
        }
    }
    if out.rules.is_empty() && out.profiles.is_empty() {
        return Err("context.edit.nothing_to_import");
    }
    Ok(out)
}
