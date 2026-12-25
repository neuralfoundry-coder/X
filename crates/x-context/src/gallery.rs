//! 추천 규칙 (FR-CTX-038). 템플릿은 앱과 함께 제공하는 `gallery.toml`이다.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::edit::Draft;

const FILE: &str = include_str!("gallery.toml");

/// 채워야 할 칸.
#[derive(Clone, Debug, Deserialize)]
pub struct Slot {
    pub id: String,
    /// 지금 값으로 미리 채울 신호. 집합이면 원소 가운데서 고른다.
    #[serde(default)]
    pub signal: Option<String>,
    #[serde(default)]
    pub default: Option<String>,
    /// 별칭으로 저장하는 칸 (`@id`로 쓴다). 아니면 액션 인자에 넣는다.
    #[serde(default)]
    pub alias: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Template {
    pub id: String,
    #[serde(default)]
    pub slot: Vec<Slot>,
    pub rule: Draft,
}

#[derive(Deserialize)]
struct File {
    template: Vec<Template>,
}

/// 템플릿 전체. 파일이 바이너리에 들어 있으므로 실패는 시험이 잡는다.
pub fn templates() -> Vec<Template> {
    toml::from_str::<File>(FILE).map(|f| f.template).unwrap_or_default()
}

/// 채운 값으로 만든 규칙과 새 별칭.
#[derive(Debug)]
pub struct Filled {
    pub draft: Draft,
    pub aliases: Vec<(String, String)>,
}

/// 빈칸이 있으면 그 칸의 ID를 돌려준다.
pub fn fill(t: &Template, name: String, values: &BTreeMap<String, String>) -> Result<Filled, String> {
    let mut draft = t.rule.clone();
    draft.id = t.id.clone();
    draft.name = Some(name);
    draft.enabled = true;
    let mut aliases = Vec::new();
    for s in &t.slot {
        let v = values.get(&s.id).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).or(s.default.clone());
        let v = v.ok_or_else(|| s.id.clone())?;
        if s.alias {
            aliases.push((s.id.clone(), v));
            continue;
        }
        let hole = format!("{{{}}}", s.id);
        for a in draft.actions.iter_mut().chain(&mut draft.exit) {
            for x in a.args.values_mut() {
                if let serde_json::Value::String(text) = x {
                    *text = text.replace(&hole, &v);
                }
            }
        }
    }
    Ok(Filled { draft, aliases })
}
