//! 추천 규칙 (FR-CTX-038). 템플릿은 앱과 함께 제공하는 `gallery.toml`이다.

use std::collections::BTreeMap;

use serde::Deserialize;
use x_i18n::LocalizedText;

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
    /// 제목의 사전 키. 없으면 `context.gallery.<id>.title`. 칸의 값을 인자로 받는다.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub pro: bool,
    #[serde(default)]
    pub slot: Vec<Slot>,
    pub rule: Draft,
}

impl Template {
    /// 채운 값을 넣은 제목.
    pub fn title(&self, values: &BTreeMap<String, String>) -> LocalizedText {
        let key = self.title.clone().unwrap_or_else(|| format!("context.gallery.{}.title", self.id));
        self.slot.iter().fold(LocalizedText::new(key), |t, s| {
            let v = values.get(&s.id).cloned().or(s.default.clone()).unwrap_or_default();
            t.arg(&s.id, v)
        })
    }

    /// 조건의 빈칸을 기본값으로 채운 식. 쓸 수 있는 신호인지 볼 때 쓴다.
    pub fn conditions(&self) -> Vec<String> {
        let all = [&self.rule.on, &self.rule.guard, &self.rule.hold].into_iter().flatten();
        all.map(|c| {
            self.slot.iter().fold(c.clone(), |c, s| c.replace(&hole(&s.id), s.default.as_deref().unwrap_or("0")))
        })
        .collect()
    }
}

fn hole(slot: &str) -> String {
    format!("{{{slot}}}")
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
        let hole = hole(&s.id);
        for c in [&mut draft.on, &mut draft.guard, &mut draft.hold].into_iter().flatten() {
            if c.contains(&hole) {
                // 식에 글자를 그대로 넣으면 다른 식이 될 수 있다. 숫자만 받고 글자는 별칭으로 쓴다.
                v.parse::<f64>().ok().filter(|n| n.is_finite()).ok_or_else(|| s.id.clone())?;
                *c = c.replace(&hole, &v);
            }
        }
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
