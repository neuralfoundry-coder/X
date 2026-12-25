//! 사용자가 만든 커맨드: 프리셋(FR-CMD-006)과 매크로(FR-CMD-007). `commands.toml`에서 읽는다.

use std::collections::BTreeSet;

use toml::{Table, Value};
use x_core::{ArgValues, CommandId, CommandSpec, Concurrency, Risk, Tier};
use x_i18n::LocalizedText;

use crate::registry::Registry;

/// 레지스트리에서 사용자 커맨드가 속하는 모듈 이름.
pub const USER_MODULE: &str = "user";
/// 확장 커맨드의 모듈 이름.
pub const EXT_MODULE: &str = "ext";

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub command: CommandId,
    pub args: ArgValues,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UserCommand {
    Preset(Step),
    Macro {
        steps: Vec<Step>,
        /// 중간에 실패하면 멈춘다. 아니면 남은 단계를 계속한다.
        stop_on_error: bool,
    },
}

impl UserCommand {
    /// 실제로 실행되는 커맨드들.
    pub fn targets(&self) -> Vec<CommandId> {
        let set: BTreeSet<_> = match self {
            UserCommand::Preset(s) => [s.command.clone()].into(),
            UserCommand::Macro { steps, .. } => steps.iter().map(|s| s.command.clone()).collect(),
        };
        set.into_iter().collect()
    }
}

/// `commands.toml`의 항목 하나가 왜 쓰이지 못하는가.
#[derive(Clone, Debug, PartialEq)]
pub struct UserIssue {
    pub id: String,
    pub reason: LocalizedText,
}

#[derive(Clone, Debug, Default)]
pub struct UserCommands {
    pub items: Vec<(CommandSpec, UserCommand)>,
    pub issues: Vec<UserIssue>,
}

fn step(v: &Value, reg: &Registry) -> Result<Step, LocalizedText> {
    let id = v.get("command").and_then(Value::as_str).unwrap_or_default();
    // 매크로 안의 매크로와, 사용자 커맨드를 거친 순환을 막는다.
    if id.starts_with("user.macro.") || id == "command.macro.run" || id.starts_with("command.history.") {
        return Err(LocalizedText::new("command.user.nested").arg("command", id));
    }
    let command = CommandId::new(id);
    let spec =
        &reg.get(&command).ok_or_else(|| LocalizedText::new("command.user.unknown_target").arg("command", id))?.spec;
    let mut args = ArgValues::new();
    if let Some(t) = v.get("args").and_then(Value::as_table) {
        for (k, raw) in t {
            let bad = || LocalizedText::new("command.user.bad_arg").arg("command", id).arg("arg", k);
            let kind = &spec.args.iter().find(|a| &a.name == k).ok_or_else(bad)?.kind;
            let json = serde_json::to_value(raw).map_err(|_| bad())?;
            args.insert(k.clone(), x_core::args::from_json(kind, &json).ok_or_else(bad)?);
        }
    }
    Ok(Step { command, args })
}

fn title(v: &Value, name: &str) -> LocalizedText {
    // 사용자가 쓴 글자는 사전에 없으므로 그대로 나온다.
    LocalizedText::new(v.get("title").and_then(Value::as_str).unwrap_or(name))
}

fn preset(v: &Value, id: &str, name: &str, reg: &Registry) -> Result<(CommandSpec, UserCommand), LocalizedText> {
    let s = step(v, reg)?;
    if s.command.as_str().starts_with("user.") {
        return Err(LocalizedText::new("command.user.nested").arg("command", s.command.as_str()));
    }
    let mut spec = reg.get(&s.command).expect("step이 확인했다").spec.clone();
    spec.id = CommandId::new(id);
    spec.title = title(v, name);
    // 채운 인자는 숨기고 남은 인자만 받는다.
    spec.args.retain(|a| !s.args.contains_key(&a.name));
    spec.hidden = false;
    Ok((spec, UserCommand::Preset(s)))
}

fn make_macro(v: &Value, id: &str, name: &str, reg: &Registry) -> Result<(CommandSpec, UserCommand), LocalizedText> {
    let list = v.get("steps").and_then(Value::as_array).filter(|l| !l.is_empty());
    let steps = list
        .ok_or_else(|| LocalizedText::new("command.user.no_steps"))?
        .iter()
        .map(|s| step(s, reg))
        .collect::<Result<Vec<_>, _>>()?;
    let mut spec = CommandSpec::new(id, "icon.command");
    spec.title = title(v, name);
    spec.description = LocalizedText::new("command.user.macro_desc").arg("count", steps.len());
    spec.tier = Tier::Pro;
    spec.concurrency = Concurrency::Ignore;
    let rank = |r: Risk| match r {
        Risk::Safe => 0,
        Risk::Confirm => 1,
        Risk::Privileged => 2,
    };
    for s in &steps {
        let target = &reg.get(&s.command).expect("step이 확인했다").spec;
        if rank(target.risk) > rank(spec.risk) {
            spec.risk = target.risk;
        }
        spec.affects_signals.extend(target.affects_signals.iter().cloned());
        spec.uses_os_grants |= target.uses_os_grants;
    }
    let stop_on_error = v.get("on_error").and_then(Value::as_str) != Some("continue");
    Ok((spec, UserCommand::Macro { steps, stop_on_error }))
}

impl UserCommands {
    /// `commands.toml` 해석. 틀린 항목은 빼고 이유를 남긴다. 매크로는 프리셋을 단계로 쓸 수 있다.
    pub fn parse(file: &Table, reg: &Registry) -> Self {
        let mut out = Self::default();
        let mut reg = reg.clone();
        reg.set_user(Vec::new());
        type Make = fn(&Value, &str, &str, &Registry) -> Result<(CommandSpec, UserCommand), LocalizedText>;
        for (key, make) in [("preset", preset as Make), ("macro", make_macro as Make)] {
            let mut specs = Vec::new();
            for v in file.get(key).and_then(Value::as_array).into_iter().flatten() {
                let name = v.get("name").and_then(Value::as_str).unwrap_or_default();
                let id = format!("user.{key}.{name}");
                let r = if !CommandId::is_valid(&id) {
                    Err(LocalizedText::new("command.user.bad_name").arg("name", name))
                } else if out.items.iter().chain(&specs).any(|(s, _): &(CommandSpec, _)| s.id.as_str() == id) {
                    Err(LocalizedText::new("command.user.duplicate").arg("name", name))
                } else {
                    make(v, &id, name, &reg)
                };
                match r {
                    Ok(x) => specs.push(x),
                    Err(reason) => out.issues.push(UserIssue { id, reason }),
                }
            }
            out.items.extend(specs);
            reg.set_user(out.items.iter().map(|(s, _)| s.clone()).collect());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use x_core::{ArgKind, ArgSpec, ArgValue, ModuleManifest};

    fn reg() -> Registry {
        let mut m = ModuleManifest::new("power", "i");
        m.commands = vec![
            CommandSpec::new("power.awake.start", "i")
                .arg(ArgSpec::new("duration", ArgKind::Duration))
                .arg(ArgSpec::new("display", ArgKind::Bool)),
            CommandSpec::new("power.awake.stop", "i").risk(Risk::Confirm),
        ];
        Registry::from_manifests(&[m])
    }

    #[test]
    fn fr_cmd_006_007_parse() {
        let f: Table = r#"
[[preset]]
name = "awake-2h"
title = "2시간 동안 깨어 있기"
command = "power.awake.start"
args = { duration = "2h" }
[[macro]]
name = "focus"
on_error = "continue"
steps = [{ command = "user.preset.awake-2h" }, { command = "power.awake.stop" }]
"#
        .parse()
        .unwrap();
        let u = UserCommands::parse(&f, &reg());
        assert!(u.issues.is_empty(), "{:?}", u.issues);
        let (spec, cmd) = &u.items[0];
        assert_eq!(spec.id.as_str(), "user.preset.awake-2h");
        assert_eq!(spec.args.len(), 1, "채운 인자는 다시 묻지 않는다");
        let UserCommand::Preset(s) = cmd else { panic!() };
        assert_eq!(s.args["duration"], ArgValue::Int(7200));
        let (spec, cmd) = &u.items[1];
        assert_eq!((spec.risk, spec.tier), (Risk::Confirm, Tier::Pro), "가장 위험한 단계를 따른다");
        assert!(matches!(cmd, UserCommand::Macro { stop_on_error: false, steps } if steps.len() == 2));
    }

    #[test]
    fn fr_cmd_007_rejects_bad_items() {
        let f: Table = r#"
preset = [
  { name = "Bad Name", command = "power.awake.start" },
  { name = "missing", command = "power.awake.nope" },
  { name = "arg", command = "power.awake.start", args = { duration = "abc" } },
  { name = "loop", command = "command.macro.run", args = { name = "m" } },
]
macro = [
  { name = "empty", steps = [] },
  { name = "nested", steps = [{ command = "user.macro.nested" }] },
]
"#
        .parse()
        .unwrap();
        let u = UserCommands::parse(&f, &reg());
        assert!(u.items.is_empty(), "{:?}", u.items);
        assert_eq!(u.issues.len(), 6);
    }
}
