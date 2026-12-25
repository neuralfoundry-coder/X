//! LinearMouse 설정 → 스킴 (FR-INP-011, specs/11 §4.2).
//!
//! 파일을 찾고 미리보기를 보이고 설정 파일에 쓰는 일은 가져오기 화면이 한다. 여기는 바꾸기만 한다.
//! 공개된 설정 파일 형식(JSON)만 본다. 뜻이 맞지 않는 항목은 버리지 않고 `unsupported`로 알린다.

use serde_json::Value;
use toml::Table;
use x_pal::OsKind;

use crate::config::SchemeConfig;

/// 가져온 스킴에 붙는 출처.
pub const ORIGIN_LINEARMOUSE: &str = "import:linearmouse";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Imported {
    /// `[[input.scheme]]`에 더할 항목.
    pub schemes: Vec<Table>,
    /// 옮기지 못한 항목의 경로 (`schemes[0].buttons.mappings[1]`).
    pub unsupported: Vec<String>,
}

/// `os_natural`은 지금 OS의 스크롤 방향이다. LinearMouse의 "뒤집기"를 최종 방향으로 바꾸는 데 쓴다.
pub fn linearmouse(json: &str, os_natural: bool) -> Result<Imported, String> {
    let root: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let mut out = Imported::default();
    let schemes = root.get("schemes").and_then(Value::as_array).ok_or("schemes")?;
    for (i, s) in schemes.iter().enumerate() {
        let path = format!("schemes[{i}]");
        let conds: Vec<Value> = match s.get("if") {
            None | Some(Value::Null) => vec![Value::Null],
            Some(Value::Array(a)) => a.clone(),
            Some(o) => vec![o.clone()],
        };
        let mut body = Table::new();
        scroll(s, &path, os_natural, &mut body, &mut out.unsupported);
        pointer(s, &path, &mut body, &mut out.unsupported);
        buttons(s, &path, &mut body, &mut out.unsupported);
        if body.is_empty() {
            continue;
        }
        // 조건이 여럿이면 그중 하나만 맞아도 된다는 뜻이다. 조건마다 스킴을 만든다.
        for (j, c) in conds.iter().enumerate() {
            let Some(cond) = condition(c) else {
                out.unsupported.push(format!("{path}.if"));
                continue;
            };
            let mut t = body.clone();
            let name = if conds.len() == 1 {
                format!("LinearMouse {}", i + 1)
            } else {
                format!("LinearMouse {}-{}", i + 1, j + 1)
            };
            t.insert("name".into(), name.into());
            t.insert("origin".into(), ORIGIN_LINEARMOUSE.into());
            t.insert("if".into(), cond.into());
            let valid = toml::Value::Table(t.clone())
                .try_into::<SchemeConfig>()
                .is_ok_and(|s| s.validate(OsKind::Macos).is_ok());
            if valid { out.schemes.push(t) } else { out.unsupported.push(path.clone()) }
        }
    }
    Ok(out)
}

fn hex_id(v: &Value) -> Option<String> {
    let n = match v {
        Value::Number(n) => u16::try_from(n.as_u64()?).ok()?,
        Value::String(s) => u16::from_str_radix(s.trim_start_matches("0x"), 16).ok()?,
        _ => return None,
    };
    Some(format!("{n:04x}"))
}

/// 하나라도 옮길 수 없는 조건이면 `None`. 조건을 빼면 더 넓게 적용되므로 스킴을 만들지 않는다.
fn condition(c: &Value) -> Option<Table> {
    let mut t = Table::new();
    let Some(o) = c.as_object() else { return c.is_null().then_some(t) };
    for (k, v) in o {
        match k.as_str() {
            "app" => drop(t.insert("app".into(), v.as_str()?.into())),
            "device" => {
                let d = v.as_object()?;
                if d.keys().any(|k| {
                    !["category", "vendorID", "productID", "serialNumber", "productName"].contains(&k.as_str())
                }) {
                    return None;
                }
                if let Some(c) = d.get("category") {
                    t.insert("device-class".into(), c.as_str().filter(|c| ["mouse", "trackpad"].contains(c))?.into());
                }
                match (d.get("vendorID"), d.get("productID")) {
                    (Some(v), Some(p)) => {
                        let mut id = format!("{}:{}", hex_id(v)?, hex_id(p)?);
                        if let Some(s) = d.get("serialNumber") {
                            id = format!("{id}:{}", s.as_str()?);
                        }
                        t.insert("device".into(), id.into());
                    }
                    (None, None) if !d.contains_key("productName") && !d.contains_key("serialNumber") => {}
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    Some(t)
}

fn put(body: &mut Table, group: &str, key: &str, v: impl Into<toml::Value>) {
    let t = body.entry(group).or_insert_with(|| Table::new().into());
    if let Some(t) = t.as_table_mut() {
        t.insert(key.into(), v.into());
    }
}

fn scroll(s: &Value, path: &str, os_natural: bool, body: &mut Table, bad: &mut Vec<String>) {
    let Some(o) = s.get("scrolling").and_then(Value::as_object) else { return };
    let dir = |reverse: bool| if reverse == os_natural { "standard" } else { "natural" };
    for (k, v) in o {
        let mut fail = || bad.push(format!("{path}.scrolling.{k}"));
        match (k.as_str(), v) {
            ("reverse", Value::Bool(b)) => {
                put(body, "scroll", "direction", dir(*b));
                put(body, "scroll", "direction_horizontal", dir(*b));
            }
            ("reverse", Value::Object(r)) => {
                for (axis, key) in [("vertical", "direction"), ("horizontal", "direction_horizontal")] {
                    if let Some(b) = r.get(axis).and_then(Value::as_bool) {
                        put(body, "scroll", key, dir(b));
                    }
                }
            }
            ("modifiers", Value::Object(m)) => {
                let mut t = Table::new();
                for (name, action) in m {
                    let key = match name.as_str() {
                        "command" => "cmd",
                        "option" => "alt",
                        "control" => "ctrl",
                        "shift" => "shift",
                        _ => "",
                    };
                    let kind = action.get("type").and_then(Value::as_str).or(action.as_str());
                    let value: Option<toml::Value> = match kind {
                        Some("alterOrientation") => Some("horizontal".into()),
                        Some("zoom" | "pinchZoom") => Some("zoom".into()),
                        Some("changeSpeed") => action.get("scale").and_then(Value::as_f64).map(|f| {
                            let mut fast = Table::new();
                            fast.insert("fast".into(), f.into());
                            fast.into()
                        }),
                        Some("auto" | "ignore") => Some("none".into()),
                        _ => None,
                    };
                    match value.filter(|_| !key.is_empty()) {
                        Some(v) => drop(t.insert(key.into(), v)),
                        None => bad.push(format!("{path}.scrolling.modifiers.{name}")),
                    }
                }
                if !t.is_empty() {
                    put(body, "scroll", "modifier", t);
                }
            }
            // 거리·가속은 X의 배율과 뜻이 다르다.
            _ => fail(),
        }
    }
}

fn pointer(s: &Value, path: &str, body: &mut Table, bad: &mut Vec<String>) {
    let Some(o) = s.get("pointer").and_then(Value::as_object) else { return };
    for (k, v) in o {
        match (k.as_str(), v) {
            ("disableAcceleration", Value::Bool(b)) => {
                put(body, "pointer", "acceleration", if *b { "off" } else { "on" });
            }
            ("speed", Value::Number(n)) if n.as_f64().is_some_and(|f| (0.0..=1.0).contains(&f)) => {
                put(body, "pointer", "speed", n.as_f64().unwrap_or_default());
            }
            _ => bad.push(format!("{path}.pointer.{k}")),
        }
    }
}

fn buttons(s: &Value, path: &str, body: &mut Table, bad: &mut Vec<String>) {
    let Some(o) = s.get("buttons").and_then(Value::as_object) else { return };
    for (k, v) in o {
        match (k.as_str(), v) {
            ("universalBackForward", Value::Bool(true)) => {
                put(body, "buttons", "button4", "back");
                put(body, "buttons", "button5", "forward");
            }
            ("universalBackForward", Value::Bool(false)) => {}
            ("mappings", Value::Array(a)) => {
                for (i, m) in a.iter().enumerate() {
                    match mapping(m) {
                        Some((name, value)) => put(body, "buttons", &name, value),
                        None => bad.push(format!("{path}.buttons.mappings[{i}]")),
                    }
                }
            }
            _ => bad.push(format!("{path}.buttons.{k}")),
        }
    }
}

/// 수식키가 붙은 매핑과 스크롤 매핑은 X의 버튼 배정으로 옮길 수 없다.
fn mapping(m: &Value) -> Option<(String, toml::Value)> {
    let o = m.as_object()?;
    if o.keys().any(|k| k != "button" && k != "action") {
        return None;
    }
    // LinearMouse의 버튼 번호는 0부터다 (3 = 네 번째 버튼).
    let name = match o.get("button")?.as_u64()? {
        2 => "middle".to_string(),
        n @ 3..=15 => format!("button{}", n + 1),
        _ => return None,
    };
    let value: toml::Value = match o.get("action")? {
        Value::String(s) => match s.as_str() {
            "auto" => "default",
            "none" => "none",
            "mouse.button.back" => "back",
            "mouse.button.forward" => "forward",
            "mouse.button.left" => "left",
            "mouse.button.right" => "right",
            "mouse.button.middle" => "middle",
            _ => return None,
        }
        .into(),
        Value::Object(a) => {
            let keys: Option<Vec<&str>> = a.get("keyPress")?.as_array()?.iter().map(Value::as_str).collect();
            let mut t = Table::new();
            t.insert("keys".into(), keys?.join("+").into());
            t.into()
        }
        _ => return None,
    };
    Some((name, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::ButtonValue;
    use crate::config::InputConfig;

    /// FR-INP-011: 옮길 수 있는 항목은 스킴이 되고 출처가 붙는다. 나머지는 목록으로 알린다.
    #[test]
    fn fr_inp_011_linearmouse_becomes_schemes() {
        let src = r#"{ "schemes": [
          { "if": { "device": { "category": "mouse" } },
            "scrolling": { "reverse": { "vertical": true }, "distance": 3,
                           "modifiers": { "option": { "type": "changeSpeed", "scale": 2 }, "command": { "type": "zoom" } } },
            "pointer": { "disableAcceleration": true } },
          { "if": [ { "device": { "vendorID": "0x46d", "productID": 50475 }, "app": "com.a" }, { "app": "com.b" } ],
            "buttons": { "universalBackForward": true, "mappings": [
              { "button": 2, "action": { "keyPress": ["command", "tab"] } },
              { "button": 3, "command": true, "action": "missionControl" } ] } },
          { "if": { "processName": "x" }, "pointer": { "disableAcceleration": true } }
        ] }"#;
        let got = linearmouse(src, true).unwrap();
        assert_eq!(
            got.unsupported,
            vec!["schemes[0].scrolling.distance", "schemes[1].buttons.mappings[1]", "schemes[2].if"]
        );
        let mut root = Table::new();
        root.insert("scheme".into(), toml::Value::Array(got.schemes.into_iter().map(Into::into).collect()));
        let (cfg, skipped) = InputConfig::parse(&root.into(), OsKind::Macos).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        assert_eq!(cfg.scheme.len(), 3);
        assert!(cfg.scheme.iter().all(|s| s.origin.as_deref() == Some(ORIGIN_LINEARMOUSE)));
        assert_eq!(cfg.scheme[0].scroll.direction, Some(x_pal::input::ScrollDirection::Standard));
        assert_eq!(cfg.scheme[0].scroll.modifier.len(), 2);
        assert_eq!(cfg.scheme[1].cond.device.as_deref(), Some("046d:c52b"));
        assert_eq!(cfg.scheme[2].buttons["middle"], ButtonValue::Keys { keys: "command+tab".into() });
        assert_eq!(cfg.scheme[2].buttons["button4"], ButtonValue::Word("back".into()));
    }

    #[test]
    fn fr_inp_011_broken_file_is_an_error() {
        assert!(linearmouse("{", true).is_err());
        assert!(linearmouse("{}", true).is_err());
    }
}
