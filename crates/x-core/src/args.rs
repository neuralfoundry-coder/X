//! 인자 파싱과 검증 (specs/10 §8.2–8.3, FR-CMD-030).
//!
//! 정규형:
//! - `Duration` → 초 단위 `Int`
//! - `Time` → `"HH:MM"` 문자열
//! - `Percent` → `Int` (0–100이 기본, 범위는 커맨드가 따로 검사)
//!
//! 기계 학습 없는 결정적 파서다. 같은 입력은 항상 같은 결과를 낸다.

use crate::command::{ArgKind, ArgSpec, ArgValue, ArgValues, CommandError};

/// 문자열 하나를 인자 타입에 맞춰 해석한다 (`xctl --arg k=v`, 팔레트 토큰).
pub fn parse_value(kind: &ArgKind, raw: &str) -> Option<ArgValue> {
    let s = raw.trim();
    match kind {
        ArgKind::Bool => match s.to_ascii_lowercase().as_str() {
            "true" | "on" | "yes" | "1" | "켜기" | "켬" => Some(ArgValue::Bool(true)),
            "false" | "off" | "no" | "0" | "끄기" | "끔" => Some(ArgValue::Bool(false)),
            _ => None,
        },
        ArgKind::Int { .. } => s.parse::<i64>().ok().map(ArgValue::Int),
        ArgKind::Float { .. } => s.parse::<f64>().ok().filter(|f| f.is_finite()).map(ArgValue::Float),
        ArgKind::String | ArgKind::Path => (!s.is_empty()).then(|| ArgValue::Str(s.to_string())),
        ArgKind::Enum { values } => values.iter().find(|v| v.eq_ignore_ascii_case(s)).map(|v| ArgValue::Str(v.clone())),
        ArgKind::Duration => parse_duration(s).map(ArgValue::Int),
        ArgKind::Time => parse_time(s).map(|(h, m)| ArgValue::Str(format!("{h:02}:{m:02}"))),
        ArgKind::Percent => parse_percent(s).map(ArgValue::Int),
        // 파일 이름에는 쉼표가 들어갈 수 있다. 경로 목록은 배열로만 여러 개를 준다.
        ArgKind::List { item } if **item == ArgKind::Path => parse_value(item, s).map(|v| ArgValue::List(vec![v])),
        ArgKind::List { item } => {
            let parts: Option<Vec<_>> =
                s.split(',').filter(|p| !p.trim().is_empty()).map(|p| parse_value(item, p)).collect();
            parts.map(ArgValue::List)
        }
    }
}

/// `2h`, `90s`, `1h30m`, `15m`, `2시간`, `30분`, `1d`. 음수(`-15m`) 허용. 초를 돌려준다.
pub fn parse_duration(s: &str) -> Option<i64> {
    let s = s.trim();
    let (neg, s) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    if s.is_empty() {
        return None;
    }
    let mut total: i64 = 0;
    let mut num = String::new();
    let mut chars = s.chars().peekable();
    let mut saw_unit = false;
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
            continue;
        }
        if c.is_whitespace() {
            continue;
        }
        let mut unit = c.to_string();
        // 두 글자 단위 (시간, 분, 초, 일, ms 제외)
        if c == '시' && chars.peek() == Some(&'간') {
            unit.push(chars.next()?);
        }
        let mult: f64 = match unit.as_str() {
            "s" | "초" => 1.0,
            "m" | "분" => 60.0,
            "h" | "시간" => 3600.0,
            "d" | "일" => 86400.0,
            _ => return None,
        };
        let n: f64 = num.parse().ok()?;
        total += (n * mult).round() as i64;
        num.clear();
        saw_unit = true;
    }
    if !num.is_empty() {
        // 단위 없는 숫자는 분으로 본다 ("awake 30")
        if saw_unit {
            return None;
        }
        let n: f64 = num.parse().ok()?;
        total += (n * 60.0).round() as i64;
    }
    Some(if neg { -total } else { total })
}

/// `07:00`, `7:5`, `17`, `오후 5시`, `오전 7시 30분`, `5pm`, `5:30pm`. (시, 분)
pub fn parse_time(s: &str) -> Option<(u32, u32)> {
    let mut t = s.trim().to_lowercase();
    let mut pm = None;
    for (pfx, is_pm) in [("오후", true), ("오전", false)] {
        if let Some(r) = t.strip_prefix(pfx) {
            pm = Some(is_pm);
            t = r.trim().to_string();
        }
    }
    for (sfx, is_pm) in [("pm", true), ("am", false)] {
        if let Some(r) = t.strip_suffix(sfx) {
            pm = Some(is_pm);
            t = r.trim().to_string();
        }
    }
    let (h, m) = if let Some((h, rest)) = t.split_once('시') {
        let m = rest.trim().trim_end_matches('분').trim();
        let m = if m.is_empty() {
            0
        } else if m == "반" {
            30
        } else {
            m.parse().ok()?
        };
        (h.trim().parse::<u32>().ok()?, m)
    } else if let Some((h, m)) = t.split_once(':') {
        (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?)
    } else {
        (t.parse::<u32>().ok()?, 0)
    };
    let h = match pm {
        Some(true) if h < 12 => h + 12,
        Some(false) if h == 12 => 0,
        _ => h,
    };
    (h < 24 && m < 60).then_some((h, m))
}

/// `80%`, `80`, `0.8`(1 미만 실수는 비율로 본다).
pub fn parse_percent(s: &str) -> Option<i64> {
    let t = s.trim().trim_end_matches('%').trim();
    if let Ok(i) = t.parse::<i64>() {
        return Some(i);
    }
    let f: f64 = t.parse().ok()?;
    if f.is_finite() && f > 0.0 && f < 1.0 { Some((f * 100.0).round() as i64) } else { None }
}

/// JSON 값을 인자 타입에 맞춘다 (제어 API).
pub fn from_json(kind: &ArgKind, v: &serde_json::Value) -> Option<ArgValue> {
    use serde_json::Value as J;
    match (kind, v) {
        (ArgKind::Bool, J::Bool(b)) => Some(ArgValue::Bool(*b)),
        (ArgKind::Int { .. } | ArgKind::Percent, J::Number(n)) => n.as_i64().map(ArgValue::Int),
        (ArgKind::Duration, J::Number(n)) => n.as_i64().map(ArgValue::Int),
        (ArgKind::Float { .. }, J::Number(n)) => n.as_f64().map(ArgValue::Float),
        (ArgKind::List { item }, J::Array(items)) => {
            items.iter().map(|i| from_json(item, i)).collect::<Option<Vec<_>>>().map(ArgValue::List)
        }
        (_, J::String(s)) => parse_value(kind, s),
        _ => None,
    }
}

/// 민감한 인자(암호)를 지운다. 호출을 기억해 둘 때 쓴다 (FR-ARC-058).
pub fn strip_sensitive(specs: &[ArgSpec], args: &mut ArgValues) {
    for s in specs.iter().filter(|s| s.sensitive) {
        args.remove(&s.name);
    }
}

/// 스키마로 검증하고 기본값을 채운다 (FR-CMD-030).
pub fn validate(specs: &[ArgSpec], args: &mut ArgValues) -> Result<(), CommandError> {
    for name in args.keys() {
        if !specs.iter().any(|s| &s.name == name) {
            return Err(CommandError::invalid(name, "error.arg.unknown"));
        }
    }
    for spec in specs {
        // 화면은 값이 없는 조작에도 빈 글을 보낸다. 선택 인자의 빈 글은 주지 않은 것과 같다.
        if !spec.required && matches!(args.get(&spec.name), Some(ArgValue::Str(s)) if s.is_empty()) {
            args.remove(&spec.name);
        }
        match args.get(&spec.name) {
            None => {
                if let Some(d) = &spec.default {
                    args.insert(spec.name.clone(), d.clone());
                } else if spec.required {
                    return Err(CommandError::invalid(&spec.name, "error.arg.missing"));
                }
            }
            Some(v) => {
                let normalized =
                    normalize(&spec.kind, v).ok_or_else(|| CommandError::invalid(&spec.name, "error.arg.type"))?;
                check_range(&spec.kind, &normalized)
                    .map_err(|_| CommandError::invalid(&spec.name, "error.arg.range"))?;
                args.insert(spec.name.clone(), normalized);
            }
        }
    }
    Ok(())
}

fn normalize(kind: &ArgKind, v: &ArgValue) -> Option<ArgValue> {
    match (kind, v) {
        (ArgKind::Bool, ArgValue::Bool(_)) => Some(v.clone()),
        (ArgKind::Int { .. } | ArgKind::Percent | ArgKind::Duration, ArgValue::Int(_)) => Some(v.clone()),
        (ArgKind::Float { .. }, ArgValue::Int(i)) => Some(ArgValue::Float(*i as f64)),
        (ArgKind::Float { .. }, ArgValue::Float(_)) => Some(v.clone()),
        (ArgKind::List { item }, ArgValue::List(items)) => {
            items.iter().map(|i| normalize(item, i)).collect::<Option<Vec<_>>>().map(ArgValue::List)
        }
        (ArgKind::List { item }, other) => normalize(item, other).map(|i| ArgValue::List(vec![i])),
        (_, ArgValue::Str(s)) => parse_value(kind, s),
        _ => None,
    }
}

fn check_range(kind: &ArgKind, v: &ArgValue) -> Result<(), ()> {
    match (kind, v) {
        (ArgKind::Int { min, max }, ArgValue::Int(i)) if min.is_some_and(|m| *i < m) || max.is_some_and(|m| *i > m) => {
            return Err(());
        }
        (ArgKind::Float { min, max }, ArgValue::Float(f))
            if min.is_some_and(|m| *f < m) || max.is_some_and(|m| *f > m) =>
        {
            return Err(());
        }
        _ => {}
    }
    Ok(())
}

/// 팔레트 입력의 나머지 토큰을 인자에 대어 본다 (specs/10 §8.3 2단계).
/// 필수 인자를 앞에서부터 채우고, 남은 토큰은 타입이 맞는 선택 인자에 넣는다.
pub fn match_tokens(specs: &[ArgSpec], tokens: &[&str]) -> (ArgValues, Vec<String>) {
    let mut out = ArgValues::new();
    let mut leftover = Vec::new();
    'tok: for tok in tokens {
        // `k=v` 형식
        if let Some((k, v)) = tok.split_once('=')
            && let Some(spec) = specs.iter().find(|s| s.name == k)
            && let Some(val) = parse_value(&spec.kind, v)
        {
            out.insert(spec.name.clone(), val);
            continue;
        }
        let order = specs.iter().filter(|s| s.required).chain(specs.iter().filter(|s| !s.required));
        for spec in order {
            if out.contains_key(&spec.name) || spec.sensitive {
                continue;
            }
            if matches!(spec.kind, ArgKind::String | ArgKind::Path) {
                continue; // 자유 문자열은 마지막에
            }
            if let Some(val) = parse_value(&spec.kind, tok) {
                out.insert(spec.name.clone(), val);
                continue 'tok;
            }
        }
        leftover.push((*tok).to_string());
    }
    if !leftover.is_empty()
        && let Some(spec) =
            specs.iter().find(|s| !out.contains_key(&s.name) && matches!(s.kind, ArgKind::String | ArgKind::Path))
    {
        out.insert(spec.name.clone(), ArgValue::Str(leftover.join(" ")));
        leftover.clear();
    }
    (out, leftover)
}

/// 필수 인자가 모두 찼는가. 안 찼으면 첫 번째 빈 인자.
pub fn first_missing<'a>(specs: &'a [ArgSpec], args: &ArgValues) -> Option<&'a ArgSpec> {
    specs.iter().find(|s| s.required && !args.contains_key(&s.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_arc_058_sensitive_args_are_not_kept() {
        let specs = [ArgSpec::new("path", ArgKind::Path), ArgSpec::new("password", ArgKind::String).sensitive()];
        let s = |v: &str| ArgValue::Str(v.into());
        let mut args = ArgValues::from([("path".into(), s("/a")), ("password".into(), s("hunter2"))]);
        strip_sensitive(&specs, &mut args);
        assert_eq!(args, ArgValues::from([("path".into(), s("/a"))]));
    }

    #[test]
    fn a_path_list_given_as_text_is_one_path() {
        let kind = ArgKind::List { item: Box::new(ArgKind::Path) };
        let one = ArgValue::List(vec![ArgValue::Str("/a/1, 2.zip".into())]);
        assert_eq!(parse_value(&kind, "/a/1, 2.zip"), Some(one));
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("2h"), Some(7200));
        assert_eq!(parse_duration("90s"), Some(90));
        assert_eq!(parse_duration("1h30m"), Some(5400));
        assert_eq!(parse_duration("2시간"), Some(7200));
        assert_eq!(parse_duration("30분"), Some(1800));
        assert_eq!(parse_duration("1시간 30분"), Some(5400));
        assert_eq!(parse_duration("-15m"), Some(-900));
        assert_eq!(parse_duration("30"), Some(1800));
        assert_eq!(parse_duration("0s"), Some(0));
        assert_eq!(parse_duration("abc"), None);
        assert_eq!(parse_duration("1h30"), None);
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("07:00"), Some((7, 0)));
        assert_eq!(parse_time("오후 5시"), Some((17, 0)));
        assert_eq!(parse_time("오전 7시 30분"), Some((7, 30)));
        assert_eq!(parse_time("오후 3시 반"), Some((15, 30)));
        assert_eq!(parse_time("5pm"), Some((17, 0)));
        assert_eq!(parse_time("12am"), Some((0, 0)));
        assert_eq!(parse_time("25:00"), None);
    }

    #[test]
    fn percents() {
        assert_eq!(parse_percent("80%"), Some(80));
        assert_eq!(parse_percent("80"), Some(80));
        assert_eq!(parse_percent("0.8"), Some(80));
    }

    #[test]
    fn natural_language_awake_2h() {
        let specs = vec![
            ArgSpec::new("duration", ArgKind::Duration),
            ArgSpec::new("until", ArgKind::Time),
            ArgSpec::new("display", ArgKind::Bool),
        ];
        let (args, rest) = match_tokens(&specs, &["2h"]);
        assert!(rest.is_empty());
        assert_eq!(args.get("duration"), Some(&ArgValue::Int(7200)));
    }

    #[test]
    fn validate_fills_defaults_and_rejects() {
        let specs = vec![
            ArgSpec::new("limit", ArgKind::Int { min: Some(80), max: Some(100) }).required(),
            ArgSpec::new("on", ArgKind::Bool).default(ArgValue::Bool(true)),
        ];
        let mut a = ArgValues::new();
        assert!(matches!(validate(&specs, &mut a), Err(CommandError::InvalidArg { .. })));
        a.insert("limit".into(), ArgValue::Str("85".into()));
        validate(&specs, &mut a).unwrap();
        assert_eq!(a["limit"], ArgValue::Int(85));
        assert_eq!(a["on"], ArgValue::Bool(true));
        a.insert("limit".into(), ArgValue::Int(50));
        assert!(validate(&specs, &mut a).is_err());
        let mut b = ArgValues::new();
        b.insert("nope".into(), ArgValue::Int(1));
        assert!(validate(&specs, &mut b).is_err());
    }
}
