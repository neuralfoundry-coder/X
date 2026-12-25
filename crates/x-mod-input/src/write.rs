//! 커맨드로 바꾼 설정을 설정 파일에 적을 값으로 바꾼다 (specs/07 §5). 적는 일은 코어가 한다.

use std::collections::{BTreeMap, BTreeSet};

use toml::Value;

use crate::config::{BUILTIN_EXCEPTIONS, InputConfig, Overlay};

/// 값 하나를 바꾸는 일. 경로는 `[input]`(또는 스킴) 기준이다.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub scheme: Option<String>,
    pub path: Vec<String>,
    /// `None`은 지우기.
    pub value: Option<Value>,
}

impl Edit {
    /// `scheme`이 없으면 기본 스킴의 값이다.
    pub fn new(scheme: Option<&str>, path: &[&str], value: Value) -> Self {
        let head = if scheme.is_none() { &["default"][..] } else { &[] };
        Self {
            scheme: scheme.map(String::from),
            path: head.iter().chain(path).map(|s| s.to_string()).collect(),
            value: Some(value),
        }
    }

    fn top(path: &[&str], value: Value) -> Self {
        Self { scheme: None, path: path.iter().map(|s| s.to_string()).collect(), value: Some(value) }
    }
}

/// `raw`에 고칠 것을 넣고, 되돌리는 일과 설정 파일에 다시 적을 키를 낸다.
pub fn apply(raw: &mut Value, edits: &[Edit]) -> (Vec<Edit>, BTreeSet<Vec<String>>) {
    let (mut undo, mut keys) = (Vec::new(), BTreeSet::new());
    for e in edits {
        let root = match &e.scheme {
            None => Some(&mut *raw),
            Some(n) => raw
                .get_mut("scheme")
                .and_then(Value::as_array_mut)
                .and_then(|a| a.iter_mut().find(|s| s.get("name").and_then(Value::as_str) == Some(n))),
        };
        // 그사이 지워진 스킴은 고칠 것이 없다.
        let Some(root) = root else { continue };
        let old = put(root, &e.path, e.value.clone());
        undo.push(Edit { value: old, ..e.clone() });
        keys.insert(match &e.scheme {
            Some(_) => vec!["scheme".into()],
            // 설정 키는 점으로 나누므로 점이 든 이름은 표째로 적는다.
            None => {
                let n = e.path.iter().position(|s| s.contains('.')).unwrap_or(e.path.len());
                e.path[..n].to_vec()
            }
        });
    }
    undo.reverse();
    (undo, keys)
}

fn put(root: &mut Value, path: &[String], value: Option<Value>) -> Option<Value> {
    let (last, parents) = path.split_last()?;
    let mut t = root.as_table_mut()?;
    for p in parents {
        t = t.entry(p.clone()).or_insert_with(|| Value::Table(Default::default())).as_table_mut()?;
    }
    match value {
        Some(v) => t.insert(last.clone(), v),
        None => t.remove(last),
    }
}

/// 키의 값. 없으면 "정하지 않음"과 같은 뜻의 값이다. 코어의 쓰기 커맨드에는 지우기가 없다.
pub fn value_at(raw: &Value, key: &[String]) -> Value {
    if let Some(v) = key.iter().try_fold(raw, |v, k| v.get(k)) {
        return v.clone();
    }
    match key.last().map(String::as_str) {
        Some("smooth") => Value::Boolean(false),
        Some("builtin_exceptions") => Value::Boolean(true),
        Some("exceptions" | "scheme") => Value::Array(Vec::new()),
        Some("buttons" | "scheme_enabled") => Value::Table(Default::default()),
        _ if key.iter().any(|k| k == "buttons") => Value::String("default".into()),
        _ => Value::String("system".into()),
    }
}

/// 스킴 켜고 끄기. `scheme_enabled`에 이름이 있으면 그쪽이 이기므로 그것을 고친다 (FR-INP-010).
pub fn scheme_enabled(raw: &Value, name: &str, on: bool) -> Edit {
    match raw.get("scheme_enabled").and_then(|t| t.get(name)) {
        Some(_) => Edit::top(&["scheme_enabled", name], Value::Boolean(on)),
        None => Edit::new(Some(name), &["enabled"], Value::Boolean(on)),
    }
}

/// 예외 앱을 넣고 뺀다. 내장 목록의 앱을 빼면 나머지를 `exceptions`로 옮기고 내장 목록을 끈다.
pub fn exceptions(cfg: &InputConfig, changes: &BTreeMap<String, bool>) -> Vec<Edit> {
    let mut list = cfg.exceptions.clone();
    let mut out = Vec::new();
    if cfg.builtin_exceptions && changes.iter().any(|(app, on)| !on && BUILTIN_EXCEPTIONS.contains(&app.as_str())) {
        list.extend(BUILTIN_EXCEPTIONS.iter().map(|s| s.to_string()).filter(|s| !cfg.exceptions.contains(s)));
        out.push(Edit::top(&["builtin_exceptions"], Value::Boolean(false)));
    }
    list.retain(|a| changes.get(a) != Some(&false));
    for (app, _) in changes.iter().filter(|(_, on)| **on) {
        if !list.contains(app) {
            list.push(app.clone());
        }
    }
    // 목록을 먼저 적는다. 중간에 멈춰도 예외가 빠지지 않는다.
    out.insert(0, Edit::top(&["exceptions"], Value::Array(list.into_iter().map(Value::String).collect())));
    out
}

/// 예전에 상태 저장소에 두던 값을 설정 파일로 옮기는 일.
pub fn migrate(raw: &Value, cfg: &InputConfig, ov: &Overlay) -> Vec<Edit> {
    fn flat(out: &mut Vec<Edit>, scheme: Option<&str>, group: &str, v: &impl serde::Serialize) {
        let Ok(Value::Table(t)) = Value::try_from(v) else { return };
        out.extend(t.into_iter().map(|(k, v)| Edit::new(scheme, &[group, &k], v)));
    }
    let mut out = Vec::new();
    flat(&mut out, None, "scroll", &ov.default_scroll);
    flat(&mut out, None, "pointer", &ov.default_pointer);
    flat(&mut out, None, "buttons", &ov.default_buttons);
    for (n, p) in &ov.scheme_scroll {
        flat(&mut out, Some(n), "scroll", p);
    }
    for (n, p) in &ov.scheme_pointer {
        flat(&mut out, Some(n), "pointer", p);
    }
    for (n, b) in &ov.scheme_buttons {
        flat(&mut out, Some(n), "buttons", b);
    }
    out.extend(ov.scheme_enabled.iter().map(|(n, on)| scheme_enabled(raw, n, *on)));
    if !ov.exceptions.is_empty() {
        out.extend(exceptions(cfg, &ov.exceptions));
    }
    out
}
