//! TOML 표 다루기: 깊은 병합과 출처 추적, 경로 탐색, 이름 제안.

use std::collections::BTreeMap;

use toml::{Table, Value};

use crate::Source;

/// 점으로 이은 경로.
pub(crate) fn join(prefix: &str, k: &str) -> String {
    if prefix.is_empty() { k.to_string() } else { format!("{prefix}.{k}") }
}

/// 값 하나의 잎 경로들에 출처를 적는다. 표는 펼치고, 빈 표는 그 자체를 잎으로 본다.
pub(crate) fn record_leaves(path: &str, v: &Value, src: Source, out: &mut BTreeMap<String, Source>) {
    match v {
        Value::Table(t) if !t.is_empty() => {
            for (k, c) in t {
                record_leaves(&join(path, k), c, src, out);
            }
        }
        _ => {
            out.insert(path.to_string(), src);
        }
    }
}

fn remove_prefix(path: &str, out: &mut BTreeMap<String, Source>) {
    let pre = format!("{path}.");
    out.retain(|k, _| k != path && !k.starts_with(&pre));
}

/// `overlay`를 `base`에 깊게 병합한다. 둘 다 표면 재귀, 아니면 교체.
pub(crate) fn merge(
    base: &mut Table,
    overlay: &Table,
    prefix: &str,
    src: Source,
    sources: &mut BTreeMap<String, Source>,
) {
    for (k, v) in overlay {
        let path = join(prefix, k);
        match (base.get_mut(k), v) {
            (Some(Value::Table(b)), Value::Table(o)) => {
                if o.is_empty() && b.is_empty() {
                    sources.insert(path, src);
                } else {
                    merge(b, o, &path, src, sources);
                }
            }
            _ => {
                remove_prefix(&path, sources);
                record_leaves(&path, v, src, sources);
                base.insert(k.clone(), v.clone());
            }
        }
    }
}

/// 점 경로로 값을 찾는다.
pub(crate) fn lookup<'a>(t: &'a Table, key: &str) -> Option<&'a Value> {
    let mut parts = key.split('.');
    let mut cur = t.get(parts.next()?)?;
    for p in parts {
        cur = cur.as_table()?.get(p)?;
    }
    Some(cur)
}

/// 점 경로의 값을 지운다.
pub(crate) fn remove_path(t: &mut Table, key: &str) -> Option<Value> {
    match key.rsplit_once('.') {
        None => t.remove(key),
        Some((parent, last)) => {
            let mut cur = t;
            for p in parent.split('.') {
                cur = cur.get_mut(p)?.as_table_mut()?;
            }
            cur.remove(last)
        }
    }
}

/// TOML 값의 타입 이름.
pub(crate) fn type_name(v: &Value) -> &'static str {
    match v {
        Value::String(_) => "string",
        Value::Integer(_) => "integer",
        Value::Float(_) => "float",
        Value::Boolean(_) => "boolean",
        Value::Datetime(_) => "datetime",
        Value::Array(_) => "array",
        Value::Table(_) => "table",
    }
}

/// 편집 거리.
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// 후보 중 가장 가까운 이름. 너무 멀면 없다.
pub(crate) fn nearest<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let limit = (name.chars().count() / 3).max(2);
    candidates
        .into_iter()
        .map(|c| (levenshtein(name, c), c))
        .filter(|(d, _)| *d <= limit)
        .min_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)))
        .map(|(_, c)| c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levenshtein_basics() {
        assert_eq!(levenshtein("gap", "gpa"), 2);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(nearest("gpa", ["gap", "ignore"]), Some("gap"));
        assert_eq!(nearest("zzzzzz", ["gap"]), None);
    }
}
