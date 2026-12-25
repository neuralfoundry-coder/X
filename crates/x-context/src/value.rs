//! 신호 값 (specs/09 §6.3의 타입).

use std::collections::BTreeSet;

use serde_json::Value as Json;
use x_core::signal::SignalType;

/// 타입 있는 신호 값.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    /// 문자열과 열거.
    Str(String),
    Set(BTreeSet<String>),
    /// 초.
    Duration(i64),
    /// 자정부터의 분.
    Time(u16),
}

impl Value {
    pub fn str(s: impl Into<String>) -> Self {
        Value::Str(s.into())
    }

    pub fn set<S: Into<String>>(items: impl IntoIterator<Item = S>) -> Self {
        Value::Set(items.into_iter().map(Into::into).collect())
    }

    /// 크기를 비교할 수 있는 값의 수 표현.
    pub fn num(&self) -> Option<f64> {
        match self {
            Value::Int(i) | Value::Duration(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            Value::Time(m) => Some(f64::from(*m)),
            _ => None,
        }
    }

    /// 버스와 제어 API가 주고받는 JSON을 선언한 타입으로 읽는다.
    pub fn from_json(ty: SignalType, v: &Json) -> Option<Value> {
        Some(match ty {
            SignalType::Bool => Value::Bool(v.as_bool()?),
            SignalType::Int => Value::Int(v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64))?),
            SignalType::Float => Value::Float(v.as_f64()?),
            SignalType::Str | SignalType::Enum(_) => Value::Str(v.as_str()?.to_string()),
            SignalType::Set => {
                Value::Set(v.as_array()?.iter().map(|x| x.as_str().map(String::from)).collect::<Option<_>>()?)
            }
            SignalType::Duration => match v {
                Json::String(s) => Value::Duration(x_core::args::parse_duration(s)?),
                _ => Value::Duration(v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))?),
            },
            SignalType::Time => {
                let (h, m) = x_core::args::parse_time(v.as_str()?)?;
                Value::Time((h * 60 + m) as u16)
            }
        })
    }

    /// 시뮬레이터 입력란의 글자를 읽는다. 집합은 쉼표로 나눈다.
    pub fn from_text(ty: SignalType, text: &str) -> Option<Value> {
        let t = text.trim();
        match ty {
            SignalType::Bool => x_core::args::parse_value(&x_core::ArgKind::Bool, t)?.as_bool().map(Value::Bool),
            SignalType::Int => t.trim_end_matches('%').trim().parse().ok().map(Value::Int),
            SignalType::Float => {
                t.trim_end_matches('%').trim().parse().ok().filter(|f: &f64| f.is_finite()).map(Value::Float)
            }
            SignalType::Str => Some(Value::str(t)),
            SignalType::Enum(allowed) => (allowed.is_empty() || allowed.contains(&t)).then(|| Value::str(t)),
            SignalType::Set => Some(Value::set(t.split(',').map(str::trim).filter(|s| !s.is_empty()))),
            SignalType::Duration => x_core::args::parse_duration(t).map(Value::Duration),
            SignalType::Time => x_core::args::parse_time(t).map(|(h, m)| Value::Time((h * 60 + m) as u16)),
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            Value::Bool(b) => Json::Bool(*b),
            Value::Int(i) | Value::Duration(i) => Json::from(*i),
            Value::Float(f) => Json::from(*f),
            Value::Str(s) => Json::String(s.clone()),
            Value::Set(s) => Json::Array(s.iter().cloned().map(Json::String).collect()),
            Value::Time(_) => Json::String(self.to_string()),
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::Str(s) => write!(f, "'{s}'"),
            Value::Set(s) => {
                let items: Vec<_> = s.iter().map(|x| format!("'{x}'")).collect();
                write!(f, "[{}]", items.join(", "))
            }
            Value::Duration(s) => match s {
                0 => write!(f, "0s"),
                s if s % 3600 == 0 => write!(f, "{}h", s / 3600),
                s if s % 60 == 0 => write!(f, "{}m", s / 60),
                s => write!(f, "{s}s"),
            },
            Value::Time(m) => write!(f, "{:02}:{:02}", m / 60, m % 60),
        }
    }
}
