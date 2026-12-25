//! 버튼과 제스처에 배정하는 동작 (FR-INP-050–056).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use x_core::{ArgValues, CommandId};
use x_pal::OsKind;
use x_pal::input::{ButtonAction, Chord, Key, MAX_BUTTONS, Mods};

use crate::config::Invalid;

/// 커맨드를 부르는 방식 (FR-INP-052).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PressMode {
    /// 누를 때 한 번.
    #[default]
    Press,
    /// 누를 때 부르고 뗄 때 끝을 알린다.
    Hold,
}

/// 설정 파일의 버튼 값: 낱말, `{ keys = "…" }`, `{ command = "…" }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ButtonValue {
    /// `default` `none` `back` `forward` `left` `right` `middle` `button4`…`button16`
    Word(String),
    Keys {
        keys: String,
    },
    Command {
        command: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        args: ArgValues,
        #[serde(default)]
        mode: PressMode,
    },
}

/// 코어가 실행하는 동작.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Keys(Chord),
    Command { id: CommandId, args: ArgValues, mode: PressMode },
}

/// 풀어 낸 버튼 값.
#[derive(Clone, Debug, PartialEq)]
pub enum Resolved {
    Hook(ButtonAction),
    Run(Action),
}

/// 설정 키(`middle`, `button4`…)를 버튼 번호로.
pub fn button_index(name: &str) -> Option<u8> {
    match name {
        "left" => Some(0),
        "right" => Some(1),
        "middle" => Some(2),
        _ => name
            .strip_prefix("button")?
            .parse::<u8>()
            .ok()
            .filter(|n| (4..=MAX_BUTTONS as u8).contains(n))
            .map(|n| n - 1),
    }
}

/// 바꿀 수 있는 버튼인가. 왼쪽 버튼은 언제나 주 클릭으로 남는다 (FR-INP-054).
pub fn assignable(name: &str) -> Result<u8, Invalid> {
    match button_index(name) {
        Some(0) => Err(Invalid::new(format!("buttons.{name}"), "input.invalid.primary_click")),
        Some(1) | None => Err(Invalid::new(format!("buttons.{name}"), "input.invalid.button")),
        Some(i) => Ok(i),
    }
}

/// `Mod+Shift+Tab` 꼴. `Mod`는 macOS에서 Cmd, 그 밖에서 Ctrl이다.
pub fn parse_chord(s: &str, os: OsKind) -> Option<Chord> {
    let mut mods = Mods::NONE;
    let mut key = None;
    for part in s.split('+').map(str::trim) {
        let m = match part.to_ascii_lowercase().as_str() {
            "mod" if os == OsKind::Macos => Mods::CMD,
            "mod" | "ctrl" | "control" => Mods::CTRL,
            "cmd" | "command" | "super" | "win" => Mods::CMD,
            "alt" | "option" | "opt" => Mods::ALT,
            "shift" => Mods::SHIFT,
            _ => {
                if key.is_some() {
                    return None;
                }
                key = Some(Key::parse(part)?);
                continue;
            }
        };
        mods = mods | m;
    }
    key.map(|key| Chord { mods, key })
}

/// 앱이 받는 뒤로·앞으로 (FR-INP-050). macOS에는 표준 버튼 이벤트가 없어 모든 표준 앱이 받는
/// `⌘[`·`⌘]`를 낸다. 그 밖의 OS는 4·5번 버튼이 그 뜻이다.
fn navigate(back: bool, os: OsKind) -> Resolved {
    if os == OsKind::Macos {
        let key = if back { Key::LeftBracket } else { Key::RightBracket };
        Resolved::Run(Action::Keys(Chord { mods: Mods::CMD, key }))
    } else {
        Resolved::Hook(ButtonAction::Remap(if back { 3 } else { 4 }))
    }
}

impl ButtonValue {
    pub fn resolve(&self, os: OsKind) -> Result<Resolved, &'static str> {
        match self {
            ButtonValue::Word(w) => match w.as_str() {
                "default" => Ok(Resolved::Hook(ButtonAction::Pass)),
                "none" => Ok(Resolved::Hook(ButtonAction::Block)),
                "back" => Ok(navigate(true, os)),
                "forward" => Ok(navigate(false, os)),
                other => {
                    button_index(other).map(|b| Resolved::Hook(ButtonAction::Remap(b))).ok_or("input.invalid.action")
                }
            },
            ButtonValue::Keys { keys } => {
                parse_chord(keys, os).map(|c| Resolved::Run(Action::Keys(c))).ok_or("input.invalid.keys")
            }
            ButtonValue::Command { command, args, mode } => {
                if !CommandId::is_valid(command) {
                    return Err("input.invalid.command");
                }
                let id = CommandId::new(command);
                Ok(Resolved::Run(Action::Command { id, args: args.clone(), mode: *mode }))
            }
        }
    }

    /// 커맨드 인자의 글자 표기: 낱말, `keys:Mod+Tab`, `command:window.snap.maximize`, `hold:command.radial.show`.
    pub fn parse_text(s: &str) -> ButtonValue {
        let command = |c: &str, mode| ButtonValue::Command { command: c.trim().into(), args: ArgValues::new(), mode };
        match s.split_once(':') {
            Some(("keys", k)) => ButtonValue::Keys { keys: k.trim().into() },
            Some(("command", c)) => command(c, PressMode::Press),
            Some(("hold", c)) => command(c, PressMode::Hold),
            _ => ButtonValue::Word(s.trim().into()),
        }
    }
}

pub type Buttons = BTreeMap<String, ButtonValue>;

/// 버튼 묶음 하나를 검사한다: 이름, 값, 주 클릭 보호, 순환 매핑 (§6).
pub fn validate_buttons(buttons: &Buttons, os: OsKind) -> Result<(), Invalid> {
    let mut to = BTreeMap::new();
    for (name, value) in buttons {
        let i = assignable(name)?;
        match value.resolve(os) {
            Ok(Resolved::Hook(ButtonAction::Remap(b))) => {
                to.insert(i, b);
            }
            Ok(_) => {}
            Err(key) => return Err(Invalid::new(format!("buttons.{name}"), key)),
        }
    }
    // 버튼 수만큼 따라가도 끝나지 않으면 순환이다.
    for start in to.keys() {
        let mut at = Some(start);
        for _ in 0..to.len() {
            at = at.and_then(|b| to.get(b));
        }
        if at.is_some_and(|b| to.contains_key(b)) {
            return Err(Invalid::new("buttons", "input.invalid.cycle"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buttons(v: &[(&str, &str)]) -> Buttons {
        v.iter().map(|(k, a)| (k.to_string(), ButtonValue::parse_text(a))).collect()
    }

    /// FR-INP-054: 왼쪽 버튼은 어떤 설정으로도 바꿀 수 없으므로 주 클릭이 항상 남는다.
    #[test]
    fn fr_inp_054_primary_click_cannot_be_reassigned() {
        for action in ["none", "right", "back", "keys:Mod+Tab", "command:a.b.c", "left"] {
            let e = validate_buttons(&buttons(&[("left", action)]), OsKind::Macos).unwrap_err();
            assert_eq!(e.key, "input.invalid.primary_click");
        }
        assert!(validate_buttons(&buttons(&[("button4", "left"), ("middle", "none")]), OsKind::Macos).is_ok());
    }

    /// 버튼끼리 서로를 가리키는 순환은 거부한다. 순환이 아닌 사슬은 받는다.
    #[test]
    fn fr_inp_053_cycle_is_rejected() {
        let bad = [
            vec![("middle", "button4"), ("button4", "middle")],
            vec![("middle", "middle")],
            vec![("middle", "button4"), ("button4", "button5"), ("button5", "button4")],
        ];
        for b in bad {
            assert_eq!(validate_buttons(&buttons(&b), OsKind::Macos).unwrap_err().key, "input.invalid.cycle", "{b:?}");
        }
        let chain = [("middle", "button4"), ("button4", "button5"), ("button5", "back")];
        assert!(validate_buttons(&buttons(&chain), OsKind::Macos).is_ok());
    }

    #[test]
    fn names_and_values() {
        assert_eq!(button_index("button16"), Some(15));
        for bad in ["button3", "button17", "button", "wheel"] {
            assert_eq!(button_index(bad), None, "{bad}");
        }
        for (v, key) in [
            ("nope", "input.invalid.action"),
            ("keys:Mod+Nope", "input.invalid.keys"),
            ("command:x", "input.invalid.command"),
        ] {
            assert_eq!(validate_buttons(&buttons(&[("middle", v)]), OsKind::Macos).unwrap_err().key, key);
        }
        let c = parse_chord("Mod+Shift+←", OsKind::Macos).unwrap();
        assert_eq!(c, Chord { mods: Mods::CMD | Mods::SHIFT, key: Key::Left });
        assert_eq!(parse_chord("Mod+A", OsKind::Linux).unwrap().mods, Mods::CTRL);
        assert_eq!(parse_chord("A+B", OsKind::Macos), None);
        assert_eq!(parse_chord("Shift", OsKind::Macos), None);
    }
}
