//! `rules.toml` 읽기 (specs/09 §6.2). 규칙 하나의 오류는 그 규칙에만 남긴다 (FR-CTX-056).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::Serialize;
use toml::{Table, Value as Toml};
use x_core::bus::Bounds;
use x_core::command::{ArgValue, ArgValues};
use x_i18n::LocalizedText;
use x_pal::OsKind;

use crate::catalog;
use crate::expr::{Aliases, Expr, parse};
use crate::value::Value;

pub const MAX_ACTIONS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleKind {
    Event,
    State,
}

/// 규칙 안의 문제 하나.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Issue {
    /// 문제가 난 키 (`while`, `do.1.run`).
    pub field: String,
    /// 식 안의 글자 위치.
    pub pos: Option<usize>,
    pub text: LocalizedText,
}

/// 적힌 글과 컴파일한 식.
#[derive(Clone, Debug, PartialEq)]
pub struct Cond {
    pub text: String,
    pub expr: Expr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OnExit {
    Revert,
    Keep,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub run: String,
    pub args: ArgValues,
    pub on_exit: Option<OnExit>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    /// 파일 안의 순서.
    pub index: usize,
    pub id: String,
    pub name: String,
    pub kind: RuleKind,
    pub enabled: bool,
    pub on: Option<Cond>,
    pub on_change: Option<String>,
    pub guard: Option<Cond>,
    pub hold: Option<Cond>,
    /// 초.
    pub settle: u64,
    pub cooldown: u64,
    pub priority: i32,
    pub at_startup: bool,
    pub notify: bool,
    pub dry_run: bool,
    pub stop_on_error: bool,
    pub hysteresis: BTreeMap<String, f64>,
    pub actions: Vec<Action>,
    pub exits: Vec<Action>,
    pub issues: Vec<Issue>,
}

impl Rule {
    /// 이 규칙이 쓰는 여유 폭 (FR-CTX-061).
    pub fn margin(&self, id: &str) -> f64 {
        self.hysteresis.get(id).copied().or_else(|| catalog::find(id).map(|s| s.hysteresis)).unwrap_or(0.0)
    }

    pub fn conditions(&self) -> impl Iterator<Item = &Cond> {
        self.on.iter().chain(&self.guard).chain(&self.hold)
    }

    /// 켜고 끄는 식. 이벤트 규칙은 `on`, 상태 규칙은 `while`.
    pub fn trigger(&self) -> Option<&Cond> {
        self.on.as_ref().or(self.hold.as_ref())
    }

    pub fn signals(&self) -> BTreeSet<String> {
        self.conditions().flat_map(|c| c.expr.signals()).chain(self.on_change.clone()).collect()
    }

    pub fn required_signals(&self) -> BTreeSet<String> {
        self.conditions().flat_map(|c| c.expr.required_signals()).chain(self.on_change.clone()).collect()
    }

    pub fn boundaries(&self) -> BTreeMap<String, Bounds> {
        let mut out: BTreeMap<String, Bounds> = BTreeMap::new();
        let parts = self.conditions().flat_map(|c| c.expr.boundaries(&|id| self.margin(id)));
        for (id, b) in parts.chain(self.on_change.clone().map(|id| (id, Bounds::All))) {
            match out.get_mut(&id) {
                Some(x) => x.merge(b),
                None => {
                    out.insert(id, b);
                }
            }
        }
        out
    }

    /// 파일 안의 순서만 다르면 같은 규칙이다.
    pub fn same_as(&self, other: &Rule) -> bool {
        let mut o = other.clone();
        o.index = self.index;
        *self == o
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuleSet {
    pub rules: Vec<Rule>,
    pub aliases: Aliases,
    pub issues: Vec<Issue>,
}

impl RuleSet {
    pub fn get(&self, id: &str) -> Option<&Rule> {
        self.rules.iter().find(|r| r.id == id)
    }
}

pub fn valid_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn issue(field: impl Into<String>, key: &str) -> Issue {
    Issue { field: field.into(), pos: None, text: LocalizedText::new(format!("context.rule.issue.{key}")) }
}

fn literal(v: &Toml) -> Option<Value> {
    Some(match v {
        Toml::String(s) => Value::str(s),
        Toml::Integer(i) => Value::Int(*i),
        Toml::Float(f) => Value::Float(*f),
        Toml::Boolean(b) => Value::Bool(*b),
        Toml::Array(a) => Value::Set(a.iter().map(|x| x.as_str().map(String::from)).collect::<Option<_>>()?),
        _ => return None,
    })
}

/// `[alias]` (FR-CTX-008). OS별 표에 이 OS가 없으면 값 없는 별칭이 된다.
pub fn parse_aliases(file: &Table, os: OsKind, issues: &mut Vec<Issue>) -> Aliases {
    let mut out = Aliases::new();
    let Some(t) = file.get("alias") else { return out };
    let Some(t) = t.as_table() else {
        issues.push(issue("alias", "type"));
        return out;
    };
    for (name, v) in t {
        let v = match v {
            Toml::Table(per_os) => per_os.get(os.config_key()).map(literal),
            v => Some(literal(v)),
        };
        match v {
            Some(None) => issues.push(issue(format!("alias.{name}"), "type")),
            Some(Some(v)) => {
                out.insert(name.clone(), Some(v));
            }
            None => {
                out.insert(name.clone(), None);
            }
        }
    }
    out
}

fn arg_value(v: &Toml) -> Option<ArgValue> {
    Some(match v {
        Toml::String(s) => ArgValue::Str(s.clone()),
        Toml::Integer(i) => ArgValue::Int(*i),
        Toml::Float(f) => ArgValue::Float(*f),
        Toml::Boolean(b) => ArgValue::Bool(*b),
        Toml::Array(a) => ArgValue::List(a.iter().map(arg_value).collect::<Option<_>>()?),
        _ => return None,
    })
}

struct Reader<'a> {
    t: &'a Table,
    aliases: &'a Aliases,
    issues: Vec<Issue>,
}

impl Reader<'_> {
    fn get<T>(&mut self, key: &str, default: T, f: impl Fn(&Toml) -> Option<T>) -> T {
        match self.t.get(key) {
            None => default,
            Some(v) => f(v).unwrap_or_else(|| {
                self.issues.push(issue(key, "type"));
                default
            }),
        }
    }

    fn flag(&mut self, key: &str, default: bool) -> bool {
        self.get(key, default, Toml::as_bool)
    }

    fn seconds(&mut self, key: &str) -> u64 {
        self.get(key, 0, |v| seconds(v.as_str()?))
    }

    fn cond(&mut self, key: &str) -> Option<Cond> {
        let text = self.t.get(key)?;
        let Some(text) = text.as_str() else {
            self.issues.push(issue(key, "type"));
            return None;
        };
        let compiled = parse(text).and_then(|mut e| e.check(self.aliases).map(|()| e));
        match compiled {
            Ok(expr) => Some(Cond { text: text.to_string(), expr }),
            Err(e) => {
                self.issues.push(Issue { field: key.into(), pos: Some(e.pos), text: e.text });
                None
            }
        }
    }

    fn actions(&mut self, key: &str, state_entry: bool) -> Vec<Action> {
        let Some(v) = self.t.get(key) else { return vec![] };
        let Some(list) = v.as_array() else {
            self.issues.push(issue(key, "type"));
            return vec![];
        };
        if list.len() > MAX_ACTIONS {
            self.issues.push(issue(key, "too_many_actions"));
        }
        let mut out = Vec::new();
        for (i, v) in list.iter().enumerate() {
            let at = |k: &str| format!("{key}.{}.{k}", i + 1);
            let Some(run) = v.get("run").and_then(Toml::as_str) else {
                self.issues.push(issue(at("run"), "missing"));
                continue;
            };
            let mut args = ArgValues::new();
            match v.get("args") {
                None => {}
                Some(Toml::Table(t)) => {
                    for (k, v) in t {
                        match arg_value(v) {
                            Some(v) => {
                                args.insert(k.clone(), v);
                            }
                            None => self.issues.push(issue(at(&format!("args.{k}")), "type")),
                        }
                    }
                }
                Some(_) => self.issues.push(issue(at("args"), "type")),
            }
            let on_exit = match v.get("on_exit").map(Toml::as_str) {
                None => None,
                Some(Some("revert")) if state_entry => Some(OnExit::Revert),
                Some(Some("keep")) if state_entry => Some(OnExit::Keep),
                Some(_) => {
                    self.issues.push(issue(at("on_exit"), "on_exit"));
                    None
                }
            };
            out.push(Action { run: run.to_string(), args, on_exit });
        }
        out
    }
}

/// 단위가 있는 기간만 받는다 (`5s`, `2m`).
pub fn seconds(s: &str) -> Option<u64> {
    if !s.ends_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    x_core::args::parse_duration(s).and_then(|n| u64::try_from(n).ok())
}

fn parse_rule(index: usize, t: &Table, aliases: &Aliases, seen: &mut HashSet<String>) -> Rule {
    let mut r = Reader { t, aliases, issues: Vec::new() };
    let id = match t.get("id").and_then(Toml::as_str) {
        Some(s) if !valid_id(s) => {
            r.issues.push(issue("id", "bad_id"));
            format!("#{}", index + 1)
        }
        Some(s) if !seen.insert(s.to_string()) => {
            r.issues.push(issue("id", "duplicate_id"));
            format!("{s}#{}", index + 1)
        }
        Some(s) => s.to_string(),
        None => {
            r.issues.push(issue("id", "missing"));
            format!("#{}", index + 1)
        }
    };
    let kind = match t.get("kind").and_then(Toml::as_str) {
        Some("event") => RuleKind::Event,
        Some("state") => RuleKind::State,
        other => {
            r.issues.push(issue("kind", if other.is_none() { "missing" } else { "bad_kind" }));
            if t.contains_key("while") { RuleKind::State } else { RuleKind::Event }
        }
    };
    let state = kind == RuleKind::State;
    let allowed: &[&str] = if state { &["while"] } else { &["on", "on_change", "if"] };
    for k in ["on", "on_change", "if", "while"] {
        if t.contains_key(k) && !allowed.contains(&k) {
            r.issues.push(issue(k, "wrong_kind"));
        }
    }
    let (mut on, mut on_change, mut guard, mut hold) = (None, None, None, None);
    if state {
        hold = r.cond("while");
        if !t.contains_key("while") {
            r.issues.push(issue("while", "missing"));
        }
    } else {
        on = r.cond("on");
        guard = r.cond("if");
        on_change = r.get("on_change", None, |v| v.as_str().map(|s| Some(s.to_string())));
        if t.contains_key("on") == t.contains_key("on_change") {
            r.issues.push(issue("on", "one_trigger"));
        }
        if let Some(id) = &on_change {
            if catalog::find(id).is_none() {
                let text = LocalizedText::new("context.expr.unknown_signal").arg("id", id);
                r.issues.push(Issue { field: "on_change".into(), pos: None, text });
                on_change = None;
            } else if catalog::is_continuous(id) {
                r.issues.push(issue("on_change", "continuous"));
                on_change = None;
            }
        }
    }
    let mut hysteresis = BTreeMap::new();
    if let Some(v) = t.get("hysteresis") {
        for (id, v) in v.as_table().into_iter().flatten() {
            let n = v.as_float().or_else(|| v.as_integer().map(|i| i as f64)).filter(|n| *n >= 0.0 && n.is_finite());
            let numeric = catalog::find(id).is_some_and(|s| s.ty.is_numeric());
            match n {
                Some(n) if numeric => {
                    hysteresis.insert(id.clone(), n);
                }
                _ => r.issues.push(issue(format!("hysteresis.{id}"), "hysteresis")),
            }
        }
        if !v.is_table() {
            r.issues.push(issue("hysteresis", "type"));
        }
    }
    let actions = r.actions("do", state);
    let exits = r.actions("exit", false);
    if actions.is_empty() && exits.is_empty() && !t.contains_key("do") {
        r.issues.push(issue("do", "missing"));
    }
    if !state && !exits.is_empty() {
        r.issues.push(issue("exit", "wrong_kind"));
    }
    let name = r.get("name", id.clone(), |v| v.as_str().map(String::from));
    let priority = r.get("priority", 0, |v| v.as_integer().and_then(|n| i32::try_from(n).ok()));
    let stop_on_error = r.get("on_error", true, |v| match v.as_str() {
        Some("stop") => Some(true),
        Some("continue") => Some(false),
        _ => None,
    });
    Rule {
        index,
        name,
        kind,
        enabled: r.flag("enabled", true),
        on,
        on_change,
        guard,
        hold,
        settle: r.seconds("settle"),
        cooldown: r.seconds("cooldown"),
        priority,
        at_startup: r.flag("at_startup", false),
        notify: r.flag("notify", false),
        dry_run: r.flag("dry_run", false),
        stop_on_error,
        hysteresis,
        actions,
        exits,
        issues: r.issues,
        id,
    }
}

/// 파일 전체를 읽는다. 언제나 읽을 수 있는 규칙을 모두 돌려준다.
pub fn parse_rules(file: &Table, os: OsKind) -> RuleSet {
    let mut issues = Vec::new();
    let aliases = parse_aliases(file, os, &mut issues);
    let mut rules = Vec::new();
    let mut seen = HashSet::new();
    match file.get("rule") {
        None => {}
        Some(Toml::Array(list)) => {
            for (i, v) in list.iter().enumerate() {
                match v.as_table() {
                    Some(t) => rules.push(parse_rule(i, t, &aliases, &mut seen)),
                    None => issues.push(issue(format!("rule.{}", i + 1), "type")),
                }
            }
        }
        Some(_) => issues.push(issue("rule", "type")),
    }
    RuleSet { rules, aliases, issues }
}

/// 규칙 사이의 순환 가능성 (FR-CTX-064). 규칙의 커맨드가 바꾸는 신호를 다른 규칙이 읽는 관계에서
/// 고리에 든 규칙 ID의 묶음을 돌려준다. `affects`는 커맨드가 바꿀 수 있는 신호.
pub fn find_cycles(rules: &[Rule], affects: &dyn Fn(&str) -> Vec<String>) -> Vec<Vec<String>> {
    let n = rules.len();
    let writes: Vec<BTreeSet<String>> =
        rules.iter().map(|r| r.actions.iter().chain(&r.exits).flat_map(|a| affects(&a.run)).collect()).collect();
    let reads: Vec<BTreeSet<String>> = rules.iter().map(Rule::signals).collect();
    // 닿을 수 있음 (규칙 수가 많아야 수백이다).
    let mut reach = vec![vec![false; n]; n];
    for (a, w) in writes.iter().enumerate() {
        for (b, r) in reads.iter().enumerate() {
            reach[a][b] = w.intersection(r).next().is_some();
        }
    }
    for k in 0..n {
        let via = reach[k].clone();
        for row in &mut reach {
            if row[k] {
                row.iter_mut().zip(&via).for_each(|(x, y)| *x |= *y);
            }
        }
    }
    let mut out = Vec::new();
    let mut used = vec![false; n];
    for i in 0..n {
        if used[i] || !reach[i][i] {
            continue;
        }
        let group: Vec<usize> = (i..n).filter(|j| *j == i || (reach[i][*j] && reach[*j][i])).collect();
        group.iter().for_each(|j| used[*j] = true);
        out.push(group.into_iter().map(|j| rules[j].id.clone()).collect());
    }
    out
}
