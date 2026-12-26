//! 형식 정의 데이터 (`apps.toml`).

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppDef {
    pub id: String,
    pub name: String,
    pub bundle_ids: Vec<String>,
    pub modules: Vec<String>,
    /// 표로 나타낼 수 없는 형식의 변환기 이름.
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub exports: Vec<String>,
    /// 확인한 버전 범위 `최소..최대`.
    #[serde(default)]
    pub verified: String,
    #[serde(default)]
    pub shortcut_root: String,
    #[serde(default)]
    pub shortcuts: BTreeMap<String, String>,
    #[serde(default)]
    pub map: Vec<MapDef>,
    #[serde(default)]
    pub skip: Vec<SkipDef>,
    /// 기본으로 쓰는 전역 단축키. 앱 설정을 읽지 못할 때의 충돌 검사에 쓴다 (FR-SET-045).
    #[serde(default)]
    pub hotkeys: Vec<String>,
    /// 같은 시스템 자원을 다투는 X 모듈 (FR-SET-047).
    #[serde(default)]
    pub conflicts: String,
    #[serde(default)]
    pub suggest_set: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapDef {
    pub from: Vec<String>,
    pub to: String,
    pub kind: Kind,
    #[serde(default)]
    pub values: BTreeMap<String, toml::Value>,
    #[serde(default = "one")]
    pub scale: f64,
    pub min: Option<f64>,
    pub max: Option<f64>,
    #[serde(default)]
    pub approx: bool,
}

fn one() -> f64 {
    1.0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Int,
    Float,
    Bool,
    Seconds,
    Enum,
    List,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkipDef {
    pub label: String,
    pub hint: String,
}

#[derive(Debug, Deserialize)]
struct Data {
    app: Vec<AppDef>,
    sets: BTreeMap<String, BTreeMap<String, String>>,
}

fn data() -> &'static Data {
    static D: OnceLock<Data> = OnceLock::new();
    D.get_or_init(|| toml::from_str(include_str!("apps.toml")).expect("내장 형식 정의는 유효해야 한다"))
}

pub fn apps() -> &'static [AppDef] {
    &data().app
}

pub fn app(id: &str) -> Option<&'static AppDef> {
    apps().iter().find(|a| a.id == id)
}

/// 창 관리 단축키 세트 (`rectangle`, `magnet`).
pub fn shortcut_set(name: &str) -> Option<&'static BTreeMap<String, String>> {
    data().sets.get(name)
}

/// 확인한 범위 안의 버전인가.
pub fn version_verified(def: &AppDef, version: Option<&str>) -> bool {
    let nums = |s: &str| s.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let (Some((lo, hi)), Some(v)) = (def.verified.split_once(".."), version) else { return false };
    let v = nums(v);
    nums(lo) <= v && v <= nums(hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_set_016_all_thirteen_apps_are_defined() {
        assert_eq!(apps().len(), 13);
        for a in apps() {
            assert!(!a.bundle_ids.is_empty() && !a.modules.is_empty(), "{}", a.id);
            // 가져올 것이 있거나, 못 가져오는 것을 알려 주거나, 대신 쓸 세트가 있다.
            let useful = !a.exports.is_empty() || !a.skip.is_empty() || !a.suggest_set.is_empty();
            assert!(useful, "{}", a.id);
            assert!(a.suggest_set.is_empty() || shortcut_set(&a.suggest_set).is_some());
        }
    }

    #[test]
    fn fr_set_022_version_range() {
        let mut a = app("rectangle").unwrap().clone();
        assert!(!version_verified(&a, Some("0.80")), "확인하지 않은 형식은 항상 경고한다");
        a.verified = "0.70..0.90".into();
        assert!(version_verified(&a, Some("0.80")) && version_verified(&a, Some("0.90")));
        assert!(!version_verified(&a, Some("0.91")) && !version_verified(&a, None));
    }
}
