//! 규칙·편집기·활동 기록·시뮬레이터·갤러리의 뷰 모델 만들기 (specs/09 §7).
//!
//! 상태는 갖지 않는다. 편집 중인 초안과 고른 탭은 부르는 쪽이 갖고 있다.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Local, TimeZone};
use serde_json::Value as Json;
use x_core::args;
use x_core::command::{ArgKind, ArgSpec, ArgValue, Risk, UndoSupport};
use x_core::module::CommandEntry;
use x_core::signal::{SignalSpec, SignalType};
use x_i18n::LocalizedText;
use x_viewmodel::*;

use crate::cards::{Card, Cards, Join, operators, to_cards, to_text};
use crate::catalog;
use crate::edit::{Draft, DraftAction};
use crate::engine::{Engine, Fix, RuleState};
use crate::eval::Explain;
use crate::expr::{Aliases, parse};
use crate::gallery::Template;
use crate::host::{ActionResult, EventKind, Record};
use crate::rules::{Action, OnExit, Rule, RuleKind, find_cycles, parse_rules};
use crate::value::Value;

/// 문구를 만드는 쪽.
pub trait Text {
    fn render(&self, t: &LocalizedText) -> String;

    fn t(&self, key: &str) -> String {
        self.render(&LocalizedText::new(key))
    }
    /// 사전에 없으면 `None`.
    fn try_t(&self, key: &str) -> Option<String> {
        let s = self.t(key);
        (s != key).then_some(s)
    }
}

/// 직렬화 이름 (`NeedsApproval` → `needs_approval`).
fn tag(v: &impl serde::Serialize) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

pub fn choice(id: impl Into<String>, label: impl Into<String>) -> ChoiceVm {
    ChoiceVm { id: id.into(), label: label.into(), detail: String::new(), enabled: true }
}

/// 누르면 `op`을 보내는 버튼. 지우는 일은 확인을, 이름이 필요한 일은 글자를 먼저 받는다.
pub fn button(x: &dyn Text, key: &str, op: &str, id: &str) -> OpVm {
    let ask = |kind: &str| x.try_t(&format!("context.{kind}.{op}")).unwrap_or_default();
    OpVm {
        label: x.t(key),
        op: op.into(),
        id: id.into(),
        destructive: op.starts_with("delete_"),
        confirm: ask("confirm"),
        prompt: ask("prompt"),
    }
}

pub fn signal_label(x: &dyn Text, id: &str) -> String {
    x.try_t(&format!("context.signal.name.{}", id.replace('.', "_"))).unwrap_or_else(|| id.to_string())
}

/// 신호 값을 사람이 읽는 글로. 열거는 사전에서 찾는다.
fn value_label(x: &dyn Text, v: &Value) -> String {
    match v {
        Value::Bool(b) => x.t(if *b { "context.value.true" } else { "context.value.false" }),
        Value::Str(s) => x.try_t(&format!("context.value.{s}")).unwrap_or_else(|| s.clone()),
        Value::Set(s) => s.iter().cloned().collect::<Vec<_>>().join(", "),
        v => v.to_string(),
    }
}

/// 식의 표기로 적힌 값(`'battery'`)을 읽는 글로.
fn shown(x: &dyn Text, v: &Option<String>) -> String {
    match v {
        None => x.t("context.value.none"),
        Some(v) => match v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            Some(s) => value_label(x, &Value::str(s)),
            None => x.try_t(&format!("context.value.{v}")).unwrap_or_else(|| v.clone()),
        },
    }
}

fn time_text(ts: i64) -> String {
    Local.timestamp_opt(ts, 0).single().map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
}

/// 신호 선택지. 지금 값이나 쓸 수 없는 이유를 함께 보인다 (FR-CTX-058).
pub fn signal_choices(e: &Engine, x: &dyn Text) -> Vec<ChoiceVm> {
    catalog::all()
        .map(|s| {
            let (detail, enabled) = match e.read_signal(s.id) {
                Ok(Some(v)) => (value_label(x, &v), true),
                Ok(None) => (x.t("context.value.none"), true),
                Err(cap) => (cap_reason(x, &cap), false),
            };
            ChoiceVm { id: s.id.into(), label: signal_label(x, s.id), detail, enabled }
        })
        .collect()
}

fn cap_reason(x: &dyn Text, cap: &x_pal::Capability) -> String {
    match cap {
        x_pal::Capability::Available(()) => String::new(),
        x_pal::Capability::Blocked { reason, .. } | x_pal::Capability::Unsupported { reason } => x.render(reason),
    }
}

// ───────────────────────────── 규칙 목록 ─────────────────────────────

fn opt_seconds(n: u64) -> Option<String> {
    (n > 0).then(|| Value::Duration(n as i64).to_string())
}

fn draft_action(a: &Action) -> DraftAction {
    let on_exit = a.on_exit.map(|e| if e == OnExit::Keep { "keep" } else { "revert" }.to_string());
    DraftAction { run: a.run.clone(), args: a.args.iter().map(|(k, v)| (k.clone(), v.to_json())).collect(), on_exit }
}

/// 읽은 규칙을 편집기의 초안으로. 식은 적힌 글 그대로 둔다.
pub fn draft_of(r: &Rule) -> Draft {
    let text = |c: &Option<crate::rules::Cond>| c.as_ref().map(|c| c.text.clone());
    Draft {
        id: r.id.clone(),
        name: (r.name != r.id).then(|| r.name.clone()),
        kind: tag(&r.kind),
        enabled: r.enabled,
        on: text(&r.on),
        on_change: r.on_change.clone(),
        guard: text(&r.guard),
        hold: text(&r.hold),
        settle: opt_seconds(r.settle),
        cooldown: opt_seconds(r.cooldown),
        priority: i64::from(r.priority),
        at_startup: r.at_startup,
        notify: r.notify,
        dry_run: r.dry_run,
        on_error: Some(if r.stop_on_error { "stop" } else { "continue" }.into()),
        hysteresis: r.hysteresis.clone(),
        actions: r.actions.iter().map(draft_action).collect(),
        exit: r.exits.iter().map(draft_action).collect(),
    }
}

/// 식을 사람이 읽는 글로. "외장 디스플레이 ≥ 1 그리고 전원 = 어댑터".
fn condition_text(x: &dyn Text, text: &str) -> String {
    let Some(cards) = parse(text).ok().and_then(|e| to_cards(&e)) else { return text.to_string() };
    let word = x.t(if cards.join == Join::And { "context.join.and" } else { "context.join.or" });
    let parts: Vec<String> = cards
        .items
        .iter()
        .map(|c| {
            let not = if c.negated { format!("{} ", x.t("context.op.negate")) } else { String::new() };
            let value = c.value.trim_matches(['\'', '"']);
            let value = x.try_t(&format!("context.value.{value}")).unwrap_or_else(|| value.to_string());
            let op = if c.op == "is" { String::new() } else { format!(" {} {value}", op_label(x, &c.op)) };
            format!("{not}{}{op}", signal_label(x, &c.signal))
        })
        .collect();
    parts.join(&format!(" {word} "))
}

fn op_label(x: &dyn Text, op: &str) -> String {
    match op {
        "==" => "=".into(),
        "!=" => "≠".into(),
        "<=" => "≤".into(),
        ">=" => "≥".into(),
        "<" | ">" => op.into(),
        _ => x.t(&format!("context.op.{}", op.replace(' ', "_"))),
    }
}

fn command_title(x: &dyn Text, commands: &[CommandEntry], id: &str) -> String {
    commands.iter().find(|c| c.spec.id.as_str() == id).map_or_else(|| id.to_string(), |c| x.render(&c.spec.title))
}

fn fix_button(x: &dyn Text, r: &Rule, fix: &Fix) -> OpVm {
    match fix {
        Fix::Permission(p) => button(x, "context.fix.permission", "grant_permission", p.id()),
        Fix::EnableModule(m) => button(x, "context.fix.module", "enable_module", m),
        Fix::Approve => button(x, "context.fix.approve", "approve", &r.id),
        Fix::Resume => button(x, "context.fix.resume", "enable_rule", &r.id),
        Fix::Upgrade => button(x, "context.fix.upgrade", "upgrade", ""),
    }
}

pub fn rule_rows(e: &Engine, x: &dyn Text, commands: &[CommandEntry]) -> Vec<RuleRowVm> {
    e.rules()
        .iter()
        .map(|r| {
            let status = e.status(&r.id);
            let state_label = x.t(&format!("context.state.{}", tag(&status.state)));
            let mut buttons: Vec<OpVm> = status.fix.iter().map(|f| fix_button(x, r, f)).collect();
            buttons.push(button(x, "context.button.edit", "edit", &r.id));
            if status.state != RuleState::Error {
                buttons.push(button(x, "context.button.run", "run", &r.id));
            }
            buttons.push(button(x, "context.button.log", "show_log", &r.id));
            buttons.push(button(x, "context.button.copy", "copy_rule", &r.id));
            buttons.push(button(x, "context.button.delete", "delete_rule", &r.id));
            let condition = match (r.trigger(), &r.on_change) {
                (Some(c), _) => condition_text(x, &c.text),
                (None, Some(id)) => {
                    x.render(&LocalizedText::new("context.cond.changes").arg("signal", signal_label(x, id)))
                }
                _ => String::new(),
            };
            let reason = status.reason.as_ref().map(|t| x.render(t));
            let place = r.issues.first().map(|i| match i.pos {
                Some(p) => format!(" ({} : {})", i.field, p + 1),
                None => format!(" ({})", i.field),
            });
            RuleRowVm {
                id: r.id.clone(),
                name: r.name.clone(),
                kind: x.t(&format!("context.kind.{}", tag(&r.kind))),
                state: tag(&status.state),
                accessibility: format!("{}, {state_label}", r.name),
                state_label,
                reason: reason.map(|t| t + &place.unwrap_or_default()),
                enabled: r.enabled && status.state != RuleState::Off,
                condition,
                actions: r.actions.iter().map(|a| command_title(x, commands, &a.run)).collect(),
                last_run: e.last_run(&r.id).map(time_text).unwrap_or_default(),
                buttons,
            }
        })
        .collect()
}

pub fn profile_rows(e: &Engine, x: &dyn Text, protected: &dyn Fn(&str) -> bool, pro: bool) -> Vec<ProfileRowVm> {
    fn flatten(prefix: &str, t: &toml::Table, out: &mut Vec<(String, String)>) {
        for (k, v) in t {
            let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
            match v {
                toml::Value::Table(t) => flatten(&key, t, out),
                v => out.push((key, v.to_string())),
            }
        }
    }
    let active = e.active_profiles();
    e.profiles()
        .iter()
        .map(|p| {
            let a = active.iter().find(|a| a.id == p.id);
            let key = match a {
                None => "context.profile.state.off",
                Some(a) if a.hidden_by.is_some() => "context.profile.state.hidden",
                Some(a) if a.manual => "context.profile.state.manual",
                Some(_) => "context.profile.state.rule",
            };
            let who = a.map(|a| a.rules.join(", ")).unwrap_or_default();
            let mut settings = Vec::new();
            flatten("", &p.set, &mut settings);
            let settings = settings
                .into_iter()
                .map(|(k, v)| {
                    let note = if protected(&k) {
                        Some("context.profile.note.protected")
                    } else if k.starts_with("menubar.") && !pro {
                        Some("context.profile.note.pro")
                    } else {
                        None
                    };
                    let note = note.map(|n| format!(" — {}", x.t(n))).unwrap_or_default();
                    format!("{k} = {v}{note}")
                })
                .collect();
            let toggle = if a.is_some() { "context.button.profile_off" } else { "context.button.profile_on" };
            ProfileRowVm {
                id: p.id.clone(),
                name: p.name.clone(),
                active: a.is_some_and(|a| a.hidden_by.is_none()),
                state_label: x.render(&LocalizedText::new(key).arg("rules", who)),
                reason: p.issues.first().map(|i| x.render(&i.text)),
                settings,
                buttons: vec![
                    button(x, toggle, "toggle_profile", &p.id),
                    button(x, "context.button.profile_set", "profile_set", &p.id),
                    button(x, "context.button.copy", "copy_profile", &p.id),
                    button(x, "context.button.delete", "delete_profile", &p.id),
                ],
            }
        })
        .collect()
}

// ───────────────────────────── 편집기 ─────────────────────────────

/// 편집기가 기억하는 것.
#[derive(Clone, Debug, Default)]
pub struct EditorState {
    /// 고치는 규칙의 원래 ID. 새 규칙이면 없다.
    pub original: Option<String>,
    pub draft: Draft,
    /// 글로 편집하는 조건의 키.
    pub text_mode: BTreeSet<String>,
}

/// 초안을 파일에 쓴 것처럼 읽어 검사한다. 저장 뒤의 판단과 어긋나지 않는다.
pub fn check_draft(e: &Engine, d: &Draft, original: Option<&str>) -> (Option<Rule>, Vec<LocalizedText>) {
    let mut doc = toml_edit::DocumentMut::new();
    if let Err(k) = crate::edit::save_rule(&mut doc, None, d) {
        return (None, vec![LocalizedText::new(k)]);
    }
    let table = toml::from_str(&doc.to_string()).unwrap_or_default();
    let mut set = parse_rules(&table, x_pal::OsKind::current());
    // 별칭은 저장된 파일의 것을 쓴다.
    let aliases = e.rule_set().aliases;
    let mut errors = Vec::new();
    let Some(mut rule) = set.rules.pop() else { return (None, vec![]) };
    rule.issues.retain(|i| i.text.key != "context.expr.unknown_alias");
    for text in [&d.on, &d.guard, &d.hold].into_iter().flatten().filter(|t| !t.trim().is_empty()) {
        if let Err(err) = parse(text).and_then(|mut x| x.check(&aliases)) {
            rule.issues.retain(|i| i.text != err.text);
            errors.push(err.text);
        }
    }
    if original != Some(d.id.as_str()) && e.rule(&d.id).is_some() {
        errors.push(LocalizedText::new("context.rule.issue.duplicate_id"));
    }
    errors.extend(rule.issues.iter().map(|i| i.text.clone()));
    errors.extend(e.action_issue(&rule).map(|i| i.text));
    (Some(rule), errors)
}

/// 저장하면 순환할 수 있는 규칙들 (FR-CTX-064).
pub fn cycle_warnings(e: &Engine, commands: &[CommandEntry], rule: &Rule, original: Option<&str>) -> Vec<Vec<String>> {
    let mut rules: Vec<Rule> =
        e.rules().iter().filter(|r| Some(r.id.as_str()) != original && r.enabled).map(|r| (**r).clone()).collect();
    rules.push(rule.clone());
    let affects = |id: &str| {
        commands.iter().find(|c| c.spec.id.as_str() == id).map(|c| c.spec.affects_signals.clone()).unwrap_or_default()
    };
    find_cycles(&rules, &affects).into_iter().filter(|g| g.contains(&rule.id)).collect()
}

fn condition(
    e: &Engine,
    x: &dyn Text,
    s: &EditorState,
    key: &str,
    text: &Option<String>,
    aliases: &Aliases,
) -> ConditionVm {
    let text = text.clone().unwrap_or_default();
    let parsed = parse(&text);
    let cards = if text.trim().is_empty() { Some(Cards::default()) } else { parsed.as_ref().ok().and_then(to_cards) };
    let as_text = cards.is_none() || s.text_mode.contains(key);
    let error = if text.trim().is_empty() {
        None
    } else {
        parsed.clone().and_then(|mut p| p.check(aliases)).err().map(|er| {
            x.render(
                &LocalizedText::new("context.editor.error_at").arg("pos", er.pos + 1).arg("why", x.render(&er.text)),
            )
        })
    };
    let join = cards.as_ref().map(|c| tag(&c.join)).unwrap_or_else(|| "and".into());
    ConditionVm {
        key: key.into(),
        label: x.t(&format!("context.editor.{key}")),
        as_text,
        can_use_cards: cards.is_some(),
        toggle_label: x.t(if as_text { "context.editor.as_cards" } else { "context.editor.as_text" }),
        join,
        joins: vec![choice("and", x.t("context.join.and")), choice("or", x.t("context.join.or"))],
        cards: cards.map(|c| c.items.iter().map(|c| card_vm(e, x, c, aliases)).collect()).unwrap_or_default(),
        add_label: x.t("context.editor.add_condition"),
        error,
        text,
    }
}

fn card_vm(e: &Engine, x: &dyn Text, c: &Card, aliases: &Aliases) -> CardVm {
    let spec = catalog::find(&c.signal);
    let current = e.read_signal(&c.signal);
    let now = match &current {
        Ok(Some(v)) => value_label(x, v),
        Ok(None) => x.t("context.value.none"),
        Err(cap) => cap_reason(x, cap),
    };
    let ops = spec.map(|s| operators(s.ty)).unwrap_or(&[]);
    CardVm {
        signal: c.signal.clone(),
        signal_label: signal_label(x, &c.signal),
        current: x.render(&LocalizedText::new("context.editor.now").arg("value", now)),
        op: c.op.clone(),
        ops: ops.iter().map(|o| choice(*o, if *o == "is" { x.t("context.op.is") } else { op_label(x, o) })).collect(),
        value: c.value.clone(),
        has_value: c.op != "is",
        suggestions: spec.map(|s| suggestions(x, s, current.ok().flatten(), aliases)).unwrap_or_default(),
        negated: c.negated,
        negate_label: x.t("context.op.negate"),
    }
}

/// 값 칸의 후보: 열거의 값, 지금 값, 별칭.
fn suggestions(x: &dyn Text, s: &SignalSpec, current: Option<Value>, aliases: &Aliases) -> Vec<ChoiceVm> {
    let mut out: Vec<ChoiceVm> = Vec::new();
    let mut add = |id: String, label: String| {
        if !out.iter().any(|c| c.id == id) {
            out.push(choice(id, label));
        }
    };
    match (s.ty, current) {
        (SignalType::Enum(v), _) => {
            v.iter().for_each(|o| add(format!("'{o}'"), value_label(x, &Value::str(*o))));
        }
        (_, Some(Value::Set(v))) => v.iter().for_each(|i| add(crate::expr::quote(i), i.clone())),
        (_, Some(v @ (Value::Str(_) | Value::Int(_)))) => add(v.to_string(), value_label(x, &v)),
        _ => {}
    }
    if matches!(s.ty, SignalType::Str | SignalType::Set) {
        aliases.iter().filter(|(_, v)| v.is_some()).for_each(|(n, _)| add(format!("@{n}"), format!("@{n}")));
    }
    out
}

fn arg_vm(x: &dyn Text, spec: &ArgSpec, value: Option<&Json>) -> ArgEditVm {
    let text = |v: &Json| match v {
        Json::String(s) => s.clone(),
        Json::Array(a) => a
            .iter()
            .map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))
            .collect::<Vec<_>>()
            .join(", "),
        v => v.to_string(),
    };
    let (control, options) = match &spec.kind {
        ArgKind::Bool => ("bool", vec![]),
        ArgKind::Enum { values } => ("choice", values.iter().map(|v| choice(v, v)).collect()),
        _ => ("text", vec![]),
    };
    let error = value.and_then(|v| {
        let mut one = BTreeMap::new();
        one.insert(spec.name.clone(), args::from_json(&spec.kind, v).unwrap_or(ArgValue::Str(text(v))));
        args::validate(std::slice::from_ref(spec), &mut one).err().map(|e| x.render(&e.message()))
    });
    let shown = value.map(text).or_else(|| spec.default.as_ref().map(|d| text(&d.to_json())));
    ArgEditVm {
        name: spec.name.clone(),
        label: x.render(&spec.label),
        control: control.into(),
        value: shown.unwrap_or_default(),
        placeholder: x.t(match spec.kind {
            ArgKind::Duration => "context.arg.duration",
            ArgKind::Time => "context.arg.time",
            ArgKind::Percent => "context.arg.percent",
            _ => "context.arg.text",
        }),
        options,
        required: spec.required,
        error,
    }
}

fn action_vm(
    e: &Engine,
    x: &dyn Text,
    cmds: &[CommandEntry],
    rule: &str,
    a: &DraftAction,
    state: bool,
) -> ActionEditVm {
    let entry = cmds.iter().find(|c| c.spec.id.as_str() == a.run);
    let mut notes = Vec::new();
    let undoable = entry.is_some_and(|c| c.spec.undo != UndoSupport::None);
    if state && !undoable {
        notes.push(x.t("context.editor.not_reverted"));
    }
    if entry.is_some_and(|c| c.spec.risk != Risk::Safe) {
        let args = a.args.iter().filter_map(|(k, v)| Some((k.clone(), serde_json::from_value(v.clone()).ok()?)));
        let waiting = !e.host.unapproved(rule, &a.run, &args.collect()).is_empty();
        notes.push(x.t(if waiting { "context.editor.needs_approval" } else { "context.editor.approved" }));
    }
    let reason = match entry {
        None => Some(x.render(&LocalizedText::new("context.rule.issue.unknown_command").arg("command", &a.run))),
        Some(c) => c.disabled_reason.as_ref().map(|t| x.render(t)),
    };
    ActionEditVm {
        run: a.run.clone(),
        title: command_title(x, cmds, &a.run),
        reason,
        args: entry
            .map(|c| c.spec.args.iter().map(|s| arg_vm(x, s, a.args.get(&s.name))).collect())
            .unwrap_or_default(),
        on_exit: a.on_exit.clone().unwrap_or_else(|| "revert".into()),
        exits: if state && undoable {
            vec![choice("revert", x.t("context.editor.revert")), choice("keep", x.t("context.editor.keep"))]
        } else {
            vec![]
        },
        notes,
    }
}

pub fn editor(e: &Engine, x: &dyn Text, commands: &[CommandEntry], s: &EditorState) -> RuleEditorVm {
    let d = &s.draft;
    let state = d.kind == "state";
    let aliases = e.rule_set().aliases;
    let (rule, errors) = check_draft(e, d, s.original.as_deref());
    let warnings = rule
        .map(|r| cycle_warnings(e, commands, &r, s.original.as_deref()))
        .unwrap_or_default()
        .into_iter()
        .map(|g| x.render(&LocalizedText::new("context.editor.cycle").arg("rules", g.join(" → "))))
        .collect();
    let field = |key: &str, control: &str, value: String, options: Vec<ChoiceVm>| FieldVm {
        key: key.into(),
        label: x.t(&format!("context.editor.{key}")),
        control: control.into(),
        value,
        options,
        error: None,
    };
    let text = |v: &Option<String>| v.clone().unwrap_or_default();
    let mut fields = vec![
        field("name", "text", text(&d.name), vec![]),
        field("id", "text", d.id.clone(), vec![]),
        field(
            "kind",
            "choice",
            d.kind.clone(),
            ["state", "event"].iter().map(|k| choice(*k, x.t(&format!("context.kind.{k}")))).collect(),
        ),
        field("settle", "text", text(&d.settle), vec![]),
        field("priority", "text", d.priority.to_string(), vec![]),
        field("notify", "toggle", d.notify.to_string(), vec![]),
        field("dry_run", "toggle", d.dry_run.to_string(), vec![]),
        field(
            "on_error",
            "choice",
            d.on_error.clone().unwrap_or_else(|| "stop".into()),
            ["stop", "continue"].iter().map(|k| choice(*k, x.t(&format!("context.editor.on_error_{k}")))).collect(),
        ),
    ];
    let mut conditions = Vec::new();
    if state {
        conditions.push(condition(e, x, s, "while", &d.hold, &aliases));
    } else {
        fields.push(field("cooldown", "text", text(&d.cooldown), vec![]));
        fields.push(field("at_startup", "toggle", d.at_startup.to_string(), vec![]));
        let mut signals = vec![choice("", x.t("context.editor.on_condition"))];
        signals.extend(
            catalog::all().filter(|s| !catalog::is_continuous(s.id)).map(|s| choice(s.id, signal_label(x, s.id))),
        );
        fields.push(field("on_change", "choice", text(&d.on_change), signals));
        if d.on_change.is_none() {
            conditions.push(condition(e, x, s, "on", &d.on, &aliases));
        }
        conditions.push(condition(e, x, s, "if", &d.guard, &aliases));
    }
    let id = d.id.as_str();
    RuleEditorVm {
        title: x.t(if s.original.is_some() { "context.editor.title" } else { "context.editor.new" }),
        fields,
        conditions,
        actions_label: x.t("context.editor.do"),
        actions: d.actions.iter().map(|a| action_vm(e, x, commands, id, a, state)).collect(),
        exits_label: x.t("context.editor.exit"),
        exits: state.then(|| d.exit.iter().map(|a| action_vm(e, x, commands, id, a, false)).collect()),
        signals: signal_choices(e, x),
        commands: commands
            .iter()
            .filter(|c| !c.spec.hidden)
            .map(|c| ChoiceVm {
                id: c.spec.id.to_string(),
                label: x.render(&c.spec.title),
                detail: c.disabled_reason.as_ref().map(|t| x.render(t)).unwrap_or_default(),
                enabled: c.disabled_reason.is_none(),
            })
            .collect(),
        add_action_label: x.t("context.editor.add_action"),
        name_layout: button(x, "context.editor.name_layout", "ed_name_layout", ""),
        warnings,
        can_save: errors.is_empty(),
        errors: errors.iter().map(|t| x.render(t)).collect(),
        save_label: x.t("context.button.save"),
        cancel_label: x.t("context.button.cancel"),
    }
}

/// 조건 카드 하나를 고친 식의 글.
pub fn edit_cards(text: &str, f: impl FnOnce(&mut Cards)) -> Option<String> {
    let mut c = if text.trim().is_empty() { Cards::default() } else { to_cards(&parse(text).ok()?)? };
    f(&mut c);
    Some(to_text(&c))
}

// ───────────────────────────── 활동 기록 ─────────────────────────────

pub fn log_item(x: &dyn Text, commands: &[CommandEntry], id: i64, r: &Record) -> LogItemVm {
    let mut details = Vec::new();
    let c = &r.cause;
    if let Some(s) = &c.signal {
        details.push(
            x.render(
                &LocalizedText::new("context.log.cause")
                    .arg("signal", s)
                    .arg("from", shown(x, &c.from))
                    .arg("to", shown(x, &c.to)),
            ),
        );
    } else if matches!(r.event, EventKind::Entered | EventKind::Fired) {
        details.push(x.t("context.log.startup"));
    }
    for (id, v) in &r.values {
        details.push(format!("{id} = {}", shown(x, v)));
    }
    for a in &r.actions {
        let why = a.detail.as_ref().map(|d| format!(" — {}", x.render(d))).unwrap_or_default();
        let result = x.t(&format!("context.result.{}", tag(&a.result)));
        details.push(format!("{} : {result}{why}", command_title(x, commands, &a.command)));
    }
    let event = x.t(&format!("context.event.{}", tag(&r.event)));
    let dry = r.actions.iter().any(|a| a.result == ActionResult::WouldRun);
    let summary = match &r.reason {
        Some(t) => x.render(t),
        None if dry => x.t("context.log.dry_run"),
        None => String::new(),
    };
    LogItemVm {
        id: id.to_string(),
        time: time_text(r.ts),
        title: format!("{} · {event}", r.name),
        status: if r.failed() { "failed".into() } else { tag(&r.event) },
        summary,
        details,
    }
}

/// 활동 기록을 거르는 선택지.
pub fn log_events(x: &dyn Text) -> Vec<ChoiceVm> {
    let mut out = vec![choice("", x.t("context.log.all"))];
    out.extend(
        ["entered", "exited", "fired", "manual", "skipped", "yielded", "loop_paused", "failed"]
            .iter()
            .map(|k| choice(*k, x.t(&format!("context.event.{k}")))),
    );
    out
}

// ───────────────────────────── 시뮬레이터 ─────────────────────────────

fn truth(r: Option<bool>) -> &'static str {
    match r {
        Some(true) => "true",
        Some(false) => "false",
        None => "unknown",
    }
}

fn parts(x: &dyn Text, e: &Explain, depth: usize, out: &mut Vec<SimPartVm>) {
    let text = match e.node {
        "and" => x.t("context.sim.all"),
        "or" => x.t("context.sim.any"),
        "not" => x.t("context.sim.not"),
        _ => e.text.clone(),
    };
    let current = e.current.iter().map(|(id, v)| format!("{} : {}", signal_label(x, id), shown(x, v)));
    let result = truth(e.result);
    out.push(SimPartVm {
        depth,
        text,
        result: result.into(),
        result_label: x.t(&format!("context.value.{result}")),
        current: current.collect::<Vec<_>>().join(", "),
    });
    e.children.iter().for_each(|c| parts(x, c, depth + 1, out));
}

pub fn simulator(
    e: &Engine,
    x: &dyn Text,
    over: &BTreeMap<String, Value>,
    typed: &BTreeMap<String, String>,
) -> SimulatorVm {
    let signals = catalog::all()
        .map(|s| {
            let now = e.read_signal(s.id);
            let options = match s.ty {
                SignalType::Bool => {
                    vec![choice("true", x.t("context.value.true")), choice("false", x.t("context.value.false"))]
                }
                SignalType::Enum(v) => v.iter().map(|o| choice(*o, value_label(x, &Value::str(*o)))).collect(),
                _ => vec![],
            };
            SimSignalVm {
                id: s.id.into(),
                label: signal_label(x, s.id),
                available: now.is_ok(),
                current: match &now {
                    Ok(Some(v)) => value_label(x, v),
                    Ok(None) => x.t("context.value.none"),
                    Err(cap) => cap_reason(x, cap),
                },
                value: typed.get(s.id).cloned().unwrap_or_default(),
                is_virtual: over.contains_key(s.id),
                options,
            }
        })
        .collect();
    let rules = e
        .simulate(over)
        .into_iter()
        .map(|r| {
            let mut p = Vec::new();
            r.explain.iter().for_each(|(_, x2)| parts(x, x2, 0, &mut p));
            let result = truth(r.then);
            let outcome = if r.runs {
                x.render(&LocalizedText::new("context.sim.runs").arg("commands", r.commands.join(", ")))
            } else if let Some(why) = &r.status.reason {
                x.render(why)
            } else {
                x.t("context.sim.no_run")
            };
            SimRuleVm {
                id: r.id,
                name: r.name,
                result: result.into(),
                result_label: x.t(&format!("context.value.{result}")),
                outcome,
                runs: r.runs,
                parts: p,
            }
        })
        .collect();
    SimulatorVm { signals, rules }
}

// ───────────────────────────── 갤러리 ─────────────────────────────

/// 이 환경에서 쓸 수 없는 템플릿은 이유와 함께 흐리게 보인다 (FR-CTX-038).
pub fn gallery(
    e: &Engine,
    x: &dyn Text,
    commands: &[CommandEntry],
    templates: &[Template],
    pro: bool,
    filled: &BTreeMap<String, String>,
) -> Vec<TemplateVm> {
    templates.iter().map(|t| template_vm(e, x, commands, t, pro, filled)).collect()
}

fn template_vm(
    e: &Engine,
    x: &dyn Text,
    commands: &[CommandEntry],
    t: &Template,
    pro: bool,
    filled: &BTreeMap<String, String>,
) -> TemplateVm {
    let conditions = t.conditions();
    let exprs = conditions.iter().filter_map(|s| parse(s).ok());
    let blocked_signal =
        exprs.flat_map(|p| p.required_signals()).find_map(|id| e.read_signal(&id).err().map(|cap| cap_reason(x, &cap)));
    let blocked_command =
        t.rule.actions.iter().find_map(|a| match commands.iter().find(|c| c.spec.id.as_str() == a.run) {
            None => Some(x.render(&LocalizedText::new("context.rule.issue.unknown_command").arg("command", &a.run))),
            Some(c) => c.disabled_reason.as_ref().map(|t| x.render(t)),
        });
    let tier = (t.pro && !pro).then(|| x.t("context.block.pro_command"));
    let reason = blocked_signal.or(blocked_command).or(tier);
    let prefix = format!("{}/", t.id);
    let mine = filled.iter().filter_map(|(k, v)| Some((k.strip_prefix(&prefix)?.to_string(), v.clone()))).collect();
    let slots = t
        .slot
        .iter()
        .map(|s| {
            let current = s.signal.as_ref().and_then(|id| e.read_signal(id).ok().flatten());
            let mut options: Vec<ChoiceVm> = match &current {
                Some(Value::Set(v)) => v.iter().map(|i| choice(i, i)).collect(),
                Some(Value::Str(v)) if !v.is_empty() => vec![choice(v, v)],
                _ => vec![],
            };
            if s.id == "profile" {
                options = e.profiles().iter().map(|p| choice(&p.id, &p.name)).collect();
            }
            let key = format!("{}/{}", t.id, s.id);
            FieldVm {
                value: filled.get(&key).cloned().or(s.default.clone()).unwrap_or_default(),
                key,
                label: x.t(&format!("context.gallery.slot.{}", s.id)),
                control: "text".into(),
                options,
                error: None,
            }
        })
        .collect();
    TemplateVm {
        id: t.id.clone(),
        title: x.render(&t.title(&mine)),
        description: x.try_t(&format!("context.gallery.{}.desc", t.id)).unwrap_or_default(),
        enabled: reason.is_none(),
        reason,
        slots,
        add_label: x.t("context.button.add"),
    }
}

/// 규칙 종류의 이름 (제어 API).
pub fn kind_id(k: RuleKind) -> String {
    tag(&k)
}
