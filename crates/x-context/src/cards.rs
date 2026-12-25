//! 조건을 카드로 보이고 카드를 식으로 되돌린다 (FR-CTX-057).
//!
//! `그리고`나 `또는` 하나로만 이어진 식이 카드가 된다. 더 복잡한 식은 글로 편집한다.
//! 어느 쪽으로 편집해도 [`normalize`]를 거쳐 같은 글로 저장된다.

use serde::{Deserialize, Serialize};
use x_core::signal::SignalType;

use crate::catalog;
use crate::expr::{Aliases, Expr, ExprError, Literal, Op, Operand, Test, parse, quote};
use crate::value::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Join {
    #[default]
    And,
    Or,
}

/// 조건 하나. `value`는 식에 적는 글 그대로다(`'ac'`, `20%`, `@zoom`, `['a', 'b']`, `09:00..18:00`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub signal: String,
    /// `is` `==` `!=` `<` `<=` `>` `>=` `in` `not in` `contains` `matches`
    pub op: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub negated: bool,
    /// `??` 뒤의 기본값.
    #[serde(default)]
    pub fallback: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cards {
    #[serde(default)]
    pub join: Join,
    pub items: Vec<Card>,
}

fn card(e: &Expr) -> Option<Card> {
    let (t, negated): (&Test, bool) = match e {
        Expr::Test(t) => (t, false),
        Expr::Not(e) => match &**e {
            Expr::Test(t) => (t, true),
            _ => return None,
        },
        _ => return None,
    };
    let Operand::Signal { id, default, .. } = &t.left else { return None };
    let list =
        |items: &[Operand]| format!("[{}]", items.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "));
    let neg = |n: bool| if n { "not in" } else { "in" };
    let (op, value) = match &t.op {
        Op::Truthy => ("is", String::new()),
        Op::Cmp(op, o) => (op.text(), o.to_string()),
        Op::In { negated, items } => (neg(*negated), list(items)),
        Op::Range { negated, from, to } => (neg(*negated), format!("{}..{}", from.text, to.text)),
        Op::Contains(o) => ("contains", o.to_string()),
        Op::Matches(s) => ("matches", quote(s)),
    };
    let fallback = default.as_ref().map(|d| d.text.clone());
    Some(Card { signal: id.clone(), op: op.into(), value, negated, fallback })
}

/// 카드로 나타낼 수 없으면 `None`.
pub fn to_cards(e: &Expr) -> Option<Cards> {
    let (join, items) = match e {
        Expr::And(v) => (Join::And, v.iter().map(card).collect::<Option<Vec<_>>>()?),
        Expr::Or(v) => (Join::Or, v.iter().map(card).collect::<Option<Vec<_>>>()?),
        e => (Join::And, vec![card(e)?]),
    };
    Some(Cards { join, items })
}

pub fn to_text(c: &Cards) -> String {
    let items: Vec<String> = c
        .items
        .iter()
        .map(|c| {
            let not = if c.negated { "not " } else { "" };
            let fallback = c.fallback.as_ref().map(|d| format!(" ?? {d}")).unwrap_or_default();
            let rest = if c.op == "is" { String::new() } else { format!(" {} {}", c.op, c.value) };
            format!("{not}{}{fallback}{rest}", c.signal)
        })
        .collect();
    items.join(if c.join == Join::And { " and " } else { " or " })
}

/// 검사하고 정규형으로 바꾼다.
pub fn normalize(text: &str, aliases: &Aliases) -> Result<String, ExprError> {
    let mut e = parse(text)?;
    e.check(aliases)?;
    Ok(e.to_string())
}

/// 신호를 골랐을 때 미리 채울 카드. 지금 값과 견주게 한다.
pub fn suggest(id: &str, current: Option<&Value>) -> Option<Card> {
    let spec = catalog::find(id)?;
    let now = |d: Value| Literal::of(current.cloned().unwrap_or(d)).text;
    let (op, value) = match spec.ty {
        SignalType::Bool => ("is", String::new()),
        SignalType::Int => (">=", now(Value::Int(1))),
        SignalType::Float => (">", now(Value::Float(0.0))),
        SignalType::Str => ("==", now(Value::str(""))),
        SignalType::Enum(v) => ("==", now(Value::str(v.first().copied().unwrap_or_default()))),
        SignalType::Set => {
            let first = match current {
                Some(Value::Set(s)) => s.first().cloned().unwrap_or_default(),
                _ => String::new(),
            };
            ("contains", quote(&first))
        }
        SignalType::Duration => (">=", "10m".into()),
        SignalType::Time => ("in", "09:00..18:00".into()),
    };
    Some(Card { signal: id.into(), op: op.into(), value, ..Default::default() })
}

/// 이 타입에 쓸 수 있는 연산자.
pub fn operators(ty: SignalType) -> &'static [&'static str] {
    match ty {
        SignalType::Bool => &["is"],
        SignalType::Int | SignalType::Float | SignalType::Duration => {
            &["==", "!=", "<", "<=", ">", ">=", "in", "not in"]
        }
        SignalType::Time => &["in", "not in", "<", ">="],
        SignalType::Str => &["==", "!=", "in", "not in", "matches"],
        SignalType::Enum(_) => &["==", "!=", "in", "not in"],
        SignalType::Set => &["contains"],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_ctx_057_cards_and_text_save_the_same() {
        let a = Aliases::from([("zoom".to_string(), Some(Value::str("z")))]);
        for s in [
            "env.display.external>=1 and env.power.source=='ac'",
            "env.app.running contains @zoom or not env.session.locked",
            "env.wifi.ssid ?? '' not in ['','home']",
            "env.battery.percent <= 20% and env.time.clock in 22:00..07:00 and env.audio.output matches '*Pods*'",
        ] {
            let text = normalize(s, &a).unwrap();
            let cards = to_cards(&parse(s).unwrap()).expect(s);
            assert_eq!(normalize(&to_text(&cards), &a).unwrap(), text);
        }
    }

    #[test]
    fn fr_ctx_057_nested_expressions_stay_text() {
        for s in [
            "env.session.locked and (env.lid.closed or env.focus.active)",
            "not (env.session.locked and env.lid.closed)",
            "'ac' == env.power.source",
        ] {
            assert!(to_cards(&parse(s).unwrap()).is_none(), "{s}");
        }
    }

    #[test]
    fn fr_ctx_058_suggested_cards_are_valid_for_every_signal() {
        for s in catalog::all() {
            let c = Cards { items: vec![suggest(s.id, None).unwrap()], ..Default::default() };
            normalize(&to_text(&c), &Aliases::new()).unwrap_or_else(|e| panic!("{}: {e:?}", s.id));
            assert!(operators(s.ty).contains(&c.items[0].op.as_str()));
        }
    }
}
