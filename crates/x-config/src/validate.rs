//! 가벼운 스키마 검증: 기본값이 타입을 정하고, 범위와 열린 접두어는 호출자가 등록한다.

use std::collections::HashMap;
use std::path::Path;

use toml::{Table, Value};
use x_i18n::LocalizedText;

use crate::issue::{ConfigIssue, IssueKind, Severity};
use crate::tree::{join, nearest, type_name};

/// 기본값 + 범위 + 열린 접두어.
#[derive(Clone, Debug, Default)]
pub(crate) struct Schema {
    pub defaults: Table,
    pub ranges: HashMap<String, (f64, f64)>,
    pub open: Vec<String>,
    /// 문자열 값의 선택지. 공개하는 JSON Schema에만 쓰고, 값의 검증은 읽는 쪽이 한다.
    pub choices: HashMap<String, Vec<String>>,
    /// 프로필이 덮어쓸 수 없는 접두어 (동의, 보안, 라이선스 …).
    pub protected: Vec<String>,
}

impl Schema {
    /// 프로필이 덮어쓸 수 없는 키인가.
    pub fn is_protected(&self, path: &str) -> bool {
        self.protected.iter().any(|o| path == o || (path.starts_with(o.as_str()) && path[o.len()..].starts_with('.')))
    }

    pub fn is_open(&self, path: &str) -> bool {
        self.open.iter().any(|o| path == o || (path.starts_with(o.as_str()) && path[o.len()..].starts_with('.')))
    }

    /// 쓰기 전에 값 하나를 검사한다. 모르는 키는 통과(경고는 다시 읽을 때 낸다).
    pub fn check_value(&self, key: &str, v: &Value) -> Result<Value, (IssueKind, LocalizedText)> {
        if self.is_open(key) {
            return Ok(v.clone());
        }
        match crate::tree::lookup(&self.defaults, key) {
            None => Ok(v.clone()),
            Some(dv) => self.check_known(key, dv, v),
        }
    }

    fn check_known(&self, path: &str, dv: &Value, v: &Value) -> Result<Value, (IssueKind, LocalizedText)> {
        // 기본값이 "system" 같은 낱말이고 범위가 등록된 키는 숫자도 받는다 (`input.default.pointer.speed`).
        // 설정 창은 글자로 보내므로 숫자로 읽히는 글자도 숫자로 바꾼다.
        let word_or_number = matches!(dv, Value::String(_)) && self.ranges.contains_key(path);
        let v = match (dv, v) {
            (Value::String(_), Value::Integer(i)) if word_or_number => Value::Float(*i as f64),
            (Value::String(_), Value::Float(_)) if word_or_number => v.clone(),
            (Value::String(_), Value::String(s)) if word_or_number && s.trim().parse::<f64>().is_ok() => {
                Value::Float(s.trim().parse().expect("방금 확인했다"))
            }
            (Value::Float(_), Value::Integer(i)) => Value::Float(*i as f64),
            (Value::Table(_), Value::Table(_)) => return Ok(v.clone()),
            _ if type_name(dv) == type_name(v) => v.clone(),
            _ => {
                return Err((
                    IssueKind::Type { expected: type_name(dv).into(), found: type_name(v).into() },
                    LocalizedText::new("config.issue.type")
                        .arg("key", path)
                        .arg("expected", type_name(dv))
                        .arg("found", type_name(v)),
                ));
            }
        };
        if let Some(&(min, max)) = self.ranges.get(path) {
            let n = match &v {
                Value::Integer(i) => Some(*i as f64),
                Value::Float(f) => Some(*f),
                _ => None,
            };
            if let Some(n) = n
                && !(min..=max).contains(&n)
            {
                return Err((
                    IssueKind::Range { min, max },
                    LocalizedText::new("config.issue.range").arg("key", path).arg("min", min).arg("max", max),
                ));
            }
        }
        Ok(v)
    }
}

/// 줄 번호 찾기용 문맥.
pub(crate) struct FileCtx<'a> {
    pub file: Option<&'a Path>,
    pub doc: Option<&'a toml_edit::Document<String>>,
    /// 문서 안에서 이 층이 시작하는 경로 (예: `["os", "macos"]`).
    pub doc_prefix: Vec<String>,
}

impl FileCtx<'_> {
    pub fn line(&self, key_path: &str) -> Option<usize> {
        let doc = self.doc?;
        let mut segs: Vec<&str> = self.doc_prefix.iter().map(String::as_str).collect();
        segs.extend(key_path.split('.'));
        line_of(doc, &segs)
    }

    fn issue(&self, sev: Severity, key: &str, kind: IssueKind, message: LocalizedText) -> ConfigIssue {
        ConfigIssue {
            severity: sev,
            file: self.file.map(Path::to_path_buf),
            line: self.line(key),
            key: Some(key.to_string()),
            kind,
            message,
        }
    }
}

/// 바이트 위치 → 줄 번호(1부터).
pub(crate) fn offset_to_line(raw: &str, off: usize) -> usize {
    raw.as_bytes()[..off.min(raw.len())].iter().filter(|b| **b == b'\n').count() + 1
}

/// 문서에서 경로의 줄 번호. 끝까지 못 가면 찾은 데까지의 줄.
pub(crate) fn line_of(doc: &toml_edit::Document<String>, segs: &[&str]) -> Option<usize> {
    let mut item = doc.as_item();
    let mut best: Option<usize> = None;
    for s in segs {
        let Some(t) = item.as_table_like() else { break };
        let Some((k, i)) = t.get_key_value(s) else { break };
        if let Some(sp) = k.span().or_else(|| i.span()) {
            best = Some(sp.start);
        }
        item = i;
    }
    best.map(|o| offset_to_line(doc.raw(), o))
}

/// 사용자 층을 검증해 적용할 값만 남긴다.
pub(crate) fn validate_layer(layer: &Table, schema: &Schema, ctx: &FileCtx, issues: &mut Vec<ConfigIssue>) -> Table {
    walk(layer, Some(&schema.defaults), "", schema, ctx, issues)
}

fn walk(
    user: &Table,
    defaults: Option<&Table>,
    path: &str,
    schema: &Schema,
    ctx: &FileCtx,
    issues: &mut Vec<ConfigIssue>,
) -> Table {
    let mut out = Table::new();
    for (k, v) in user {
        let p = join(path, k);
        if path.is_empty() && k == "schema" {
            out.insert(k.clone(), v.clone());
            continue;
        }
        if schema.is_open(&p) {
            out.insert(k.clone(), v.clone());
            continue;
        }
        match defaults.and_then(|d| d.get(k)) {
            None => {
                // 빈 표로 정의된 기본값은 아무 키나 받는 열린 표로 본다.
                let open_parent = defaults.is_some_and(|d| d.is_empty()) && !path.is_empty();
                if !open_parent {
                    let suggestion =
                        defaults.and_then(|d| nearest(k, d.keys().map(String::as_str))).map(|s| join(path, s));
                    let message = match &suggestion {
                        Some(s) => {
                            LocalizedText::new("config.issue.unknown_suggest").arg("key", &p).arg("suggestion", s)
                        }
                        None => LocalizedText::new("config.issue.unknown").arg("key", &p),
                    };
                    issues.push(ctx.issue(Severity::Warning, &p, IssueKind::UnknownKey { suggestion }, message));
                }
                out.insert(k.clone(), v.clone());
            }
            Some(Value::Table(dt)) if v.is_table() => {
                let ut = v.as_table().expect("checked");
                let cleaned = if dt.is_empty() { ut.clone() } else { walk(ut, Some(dt), &p, schema, ctx, issues) };
                out.insert(k.clone(), Value::Table(cleaned));
            }
            Some(dv) => match schema.check_known(&p, dv, v) {
                Ok(v) => {
                    out.insert(k.clone(), v);
                }
                Err((kind, message)) => issues.push(ctx.issue(Severity::Error, &p, kind, message)),
            },
        }
    }
    out
}
