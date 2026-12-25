//! 프로필 (specs/09 §4.4, §6.5, §8.5).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use toml::{Table, Value as Toml};
use x_i18n::LocalizedText;

use crate::rules::{Issue, valid_id};

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub priority: i32,
    pub group: Option<String>,
    pub set: Table,
    pub issues: Vec<Issue>,
}

/// 누가 켰는가. 뒤에 있을수록 우선한다.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Owner {
    Rule(String),
    Manual,
}

/// 켜짐 한 건. 같은 프로필을 사용자와 여러 규칙이 저마다 켤 수 있다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Activation {
    pub profile: String,
    pub owner: Owner,
    /// 켠 순서.
    pub seq: u64,
    /// 유닉스 초.
    #[serde(default)]
    pub until: Option<i64>,
}

fn issue(field: impl Into<String>, key: &str) -> Issue {
    Issue { field: field.into(), pos: None, text: LocalizedText::new(format!("context.profile.issue.{key}")) }
}

pub fn parse_profiles(file: &Table) -> Vec<Profile> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (i, v) in file.get("profile").and_then(Toml::as_array).into_iter().flatten().enumerate() {
        let mut issues = Vec::new();
        let id = match v.get("id").and_then(Toml::as_str) {
            Some(s) if valid_id(s) && seen.insert(s.to_string()) => s.to_string(),
            Some(s) => {
                issues.push(issue("id", if valid_id(s) { "duplicate_id" } else { "bad_id" }));
                format!("#{}", i + 1)
            }
            None => {
                issues.push(issue("id", "missing"));
                format!("#{}", i + 1)
            }
        };
        let set = match v.get("set") {
            None => Table::new(),
            Some(Toml::Table(t)) => t.clone(),
            Some(_) => {
                issues.push(issue("set", "type"));
                Table::new()
            }
        };
        out.push(Profile {
            name: v.get("name").and_then(Toml::as_str).unwrap_or(&id).to_string(),
            priority: v.get("priority").and_then(Toml::as_integer).and_then(|n| i32::try_from(n).ok()).unwrap_or(0),
            group: v.get("group").and_then(Toml::as_str).map(String::from),
            id,
            set,
            issues,
        });
    }
    out
}

/// ID나 이름으로 찾는다.
pub fn find<'a>(profiles: &'a [Profile], name: &str) -> Option<&'a Profile> {
    profiles
        .iter()
        .filter(|p| p.issues.is_empty())
        .find(|p| p.id == name)
        .or_else(|| profiles.iter().filter(|p| p.issues.is_empty()).find(|p| p.name == name))
}

/// 켜진 프로필 하나의 처지.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Active {
    pub id: String,
    pub name: String,
    pub manual: bool,
    /// 켠 규칙들.
    pub rules: Vec<String>,
    pub until: Option<i64>,
    /// 배타 그룹에서 이 프로필을 가린 프로필 (FR-CTX-044).
    pub hidden_by: Option<String>,
}

/// 앞선 것부터 (specs/09 §8.5). 수동이 규칙보다 앞서고, 다음은 `priority`, 다음은 나중에 켠 것.
pub fn resolve(profiles: &[Profile], activations: &[Activation]) -> Vec<Active> {
    let mut rows: Vec<(bool, i32, u64, Active)> = Vec::new();
    for p in profiles.iter().filter(|p| p.issues.is_empty()) {
        let mine: Vec<_> = activations.iter().filter(|a| a.profile == p.id).collect();
        if mine.is_empty() {
            continue;
        }
        let manual: Vec<_> = mine.iter().filter(|a| a.owner == Owner::Manual).collect();
        // 사용자가 켰으면 그 순서로, 아니면 규칙이 켠 순서로 견준다.
        let seq = if manual.is_empty() { mine.iter().map(|a| a.seq).max() } else { manual.iter().map(|a| a.seq).max() };
        let rules = mine
            .iter()
            .filter_map(|a| match &a.owner {
                Owner::Rule(r) => Some(r.clone()),
                Owner::Manual => None,
            })
            .collect();
        let active = Active {
            id: p.id.clone(),
            name: p.name.clone(),
            manual: !manual.is_empty(),
            rules,
            until: manual.iter().find_map(|a| a.until),
            hidden_by: None,
        };
        rows.push((!manual.is_empty(), p.priority, seq.unwrap_or(0), active));
    }
    rows.sort_by_key(|r| std::cmp::Reverse((r.0, r.1, r.2)));
    let mut out: Vec<Active> = Vec::new();
    let group = |id: &str| profiles.iter().find(|p| p.id == id).and_then(|p| p.group.clone());
    for (.., mut a) in rows {
        if let Some(g) = group(&a.id) {
            a.hidden_by =
                out.iter().find(|w| w.hidden_by.is_none() && group(&w.id).as_ref() == Some(&g)).map(|w| w.id.clone());
        }
        out.push(a);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profiles() -> Vec<Profile> {
        parse_profiles(
            &toml::from_str(
                r#"
                [[profile]]
                id = "low"
                name = "저전력"
                priority = 50
                [profile.set.monitor]
                interval = "10s"
                [[profile]]
                id = "wide"
                group = "layout"
                [[profile]]
                id = "narrow"
                group = "layout"
                priority = 5
                [[profile]]
                id = "low"
                "#,
            )
            .unwrap(),
        )
    }

    fn act(p: &str, owner: Owner, seq: u64) -> Activation {
        Activation { profile: p.into(), owner, seq, until: None }
    }

    #[test]
    fn fr_ctx_040_profiles_parse_with_isolated_errors() {
        let p = profiles();
        assert_eq!(p[0].set["monitor"]["interval"].as_str(), Some("10s"));
        assert_eq!(p[3].issues[0].text.key, "context.profile.issue.duplicate_id");
        assert_eq!(find(&p, "저전력").unwrap().id, "low");
        assert!(find(&p, "#4").is_none());
    }

    #[test]
    fn fr_ctx_043_order_is_manual_then_priority_then_recent() {
        let r = |s: &str| Owner::Rule(s.into());
        let a = [act("low", r("a"), 3), act("wide", Owner::Manual, 1)];
        let ids: Vec<_> = resolve(&profiles(), &a).into_iter().map(|a| a.id).collect();
        assert_eq!(ids, ["wide", "low"]);
        let a = [act("wide", r("a"), 9), act("low", r("b"), 1)];
        let ids: Vec<_> = resolve(&profiles(), &a).into_iter().map(|a| a.id).collect();
        assert_eq!(ids, ["low", "wide"]);
    }

    #[test]
    fn fr_ctx_044_exclusive_group_applies_only_the_first() {
        let a = [act("wide", Owner::Manual, 1), act("narrow", Owner::Rule("x".into()), 2)];
        let r = resolve(&profiles(), &a);
        assert_eq!((r[0].id.as_str(), r[0].hidden_by.clone()), ("wide", None));
        assert_eq!((r[1].id.as_str(), r[1].hidden_by.as_deref()), ("narrow", Some("wide")));
    }
}
