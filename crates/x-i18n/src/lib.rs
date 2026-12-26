//! UI 문자열 사전 (`locales/<lang>.toml`)과 지역화 텍스트.
//!
//! 규칙 (18 §4 규칙 13): UI 문자열은 코드에 직접 쓰지 않고 키로 참조한다.
//! 키 형식은 `<모듈>.<화면>.<요소>`다. 제품 이름은 [`PRODUCT_NAME`] 한 곳에서만 가져온다.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fmt;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// 코드명. 정식 이름이 정해지면 여기만 바꾼다 (18 §8.3).
pub const PRODUCT_NAME: &str = "X";
/// 식별자 접두어 (번들 ID, 소켓 이름 등).
pub const PRODUCT_ID: &str = "x";
/// macOS 번들 식별자.
pub const BUNDLE_ID: &str = "dev.x.agent";

/// 사전 키와 치환 인자. 화면에 그릴 때 [`Catalog::render`]로 문자열이 된다.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LocalizedText {
    pub key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<(String, String)>,
}

impl LocalizedText {
    pub fn new(key: impl Into<String>) -> Self {
        Self { key: key.into(), args: Vec::new() }
    }

    pub fn arg(mut self, name: impl Into<String>, value: impl fmt::Display) -> Self {
        self.args.push((name.into(), value.to_string()));
        self
    }
}

impl From<&str> for LocalizedText {
    fn from(key: &str) -> Self {
        Self::new(key)
    }
}

/// 지원 언어. 1.0은 한국어와 영어 (NFR-I18N-001).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Ko,
    En,
    Ja,
    ZhHans,
    ZhHant,
    De,
    Fr,
    Es,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::Ko => "ko",
            Lang::En => "en",
            Lang::Ja => "ja",
            Lang::ZhHans => "zh-Hans",
            Lang::ZhHant => "zh-Hant",
            Lang::De => "de",
            Lang::Fr => "fr",
            Lang::Es => "es",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        let c = code.to_ascii_lowercase().replace('_', "-");
        let c = c.split(['.', '@']).next().unwrap_or_default();
        Some(match c.split('-').next().unwrap_or_default() {
            "ko" => Lang::Ko,
            "en" => Lang::En,
            "ja" => Lang::Ja,
            // 대만·홍콩·마카오는 번체다.
            "zh" if ["hant", "tw", "hk", "mo"].iter().any(|t| c.split('-').any(|p| p == *t)) => Lang::ZhHant,
            "zh" => Lang::ZhHans,
            "de" => Lang::De,
            "fr" => Lang::Fr,
            "es" => Lang::Es,
            _ => return None,
        })
    }

    /// 정식 지원 언어 (NFR-I18N-001).
    pub const ALL: [Lang; 2] = [Lang::Ko, Lang::En];
    /// 고를 수 있는 언어. 순서는 [`BUILTIN`]과 같다. 빠진 문구는 영어로 나온다.
    pub const SUPPORTED: [Lang; 8] =
        [Lang::Ko, Lang::En, Lang::Ja, Lang::ZhHans, Lang::ZhHant, Lang::De, Lang::Fr, Lang::Es];
}

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("사전 파싱 실패 ({lang}): {source}")]
    Parse { lang: &'static str, source: toml::de::Error },
}

type Table = HashMap<String, String>;

/// 언어별 문자열 사전. 키를 찾지 못하면 영어, 그다음 키 자체로 대체한다.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    tables: HashMap<Lang, Table>,
    /// 내장 사전도 찾는다. 쓰는 언어만 처음 찾을 때 한 번 읽는다.
    builtin: bool,
}

const BUILTIN: [&str; 8] = [
    include_str!(concat!(env!("OUT_DIR"), "/ko.toml")),
    include_str!(concat!(env!("OUT_DIR"), "/en.toml")),
    include_str!(concat!(env!("OUT_DIR"), "/ja.toml")),
    include_str!(concat!(env!("OUT_DIR"), "/zh-Hans.toml")),
    include_str!(concat!(env!("OUT_DIR"), "/zh-Hant.toml")),
    include_str!(concat!(env!("OUT_DIR"), "/de.toml")),
    include_str!(concat!(env!("OUT_DIR"), "/fr.toml")),
    include_str!(concat!(env!("OUT_DIR"), "/es.toml")),
];

fn builtin_table(lang: Lang) -> &'static Table {
    static TABLES: [OnceLock<Table>; 8] = [const { OnceLock::new() }; 8];
    let i = lang as usize;
    TABLES[i].get_or_init(|| {
        let mut t = Table::new();
        for part in BUILTIN[i].split("\n#@@FILE@@\n") {
            flatten("", &toml::from_str(part).expect("내장 사전은 유효해야 한다"), &mut t);
        }
        t
    })
}

impl Catalog {
    /// 앱에 내장된 사전.
    pub fn builtin() -> Self {
        Self { builtin: true, ..Self::default() }
    }

    fn sources(&self, lang: Lang) -> impl Iterator<Item = &Table> {
        self.tables.get(&lang).into_iter().chain(self.builtin.then(|| builtin_table(lang)))
    }

    /// TOML 사전을 읽는다. 중첩 표는 점으로 이은 키로 편다.
    pub fn load(&mut self, lang: Lang, src: &str) -> Result<(), CatalogError> {
        let value: toml::Table =
            toml::from_str(src).map_err(|source| CatalogError::Parse { lang: lang.code(), source })?;
        let table = self.tables.entry(lang).or_default();
        flatten("", &value, table);
        Ok(())
    }

    pub fn get(&self, lang: Lang, key: &str) -> Option<&str> {
        self.sources(lang).find_map(|t| t.get(key)).map(String::as_str)
    }

    pub fn has(&self, lang: Lang, key: &str) -> bool {
        self.get(lang, key).is_some()
    }

    pub fn keys(&self, lang: Lang) -> impl Iterator<Item = &str> {
        self.sources(lang).flat_map(|t| t.keys().map(String::as_str))
    }

    /// `{name}` 자리에 인자를 넣어 문자열을 만든다.
    pub fn render(&self, lang: Lang, text: &LocalizedText) -> String {
        let template = self.get(lang, &text.key).or_else(|| self.get(Lang::En, &text.key)).unwrap_or(&text.key);
        let mut out = template.replace("{product}", PRODUCT_NAME);
        for (name, value) in &text.args {
            out = out.replace(&format!("{{{name}}}"), value);
        }
        out
    }

    pub fn text(&self, lang: Lang, key: &str) -> String {
        self.render(lang, &LocalizedText::new(key))
    }
}

fn flatten(prefix: &str, table: &toml::Table, out: &mut Table) {
    for (k, v) in table {
        let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        match v {
            toml::Value::String(s) => {
                out.insert(key, s.clone());
            }
            toml::Value::Table(t) => flatten(&key, t, out),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_dictionaries_have_same_keys() {
        let c = Catalog::builtin();
        let mut ko: Vec<_> = c.keys(Lang::Ko).collect();
        let mut en: Vec<_> = c.keys(Lang::En).collect();
        ko.sort();
        en.sort();
        let missing_en: Vec<_> = ko.iter().filter(|k| !c.has(Lang::En, k)).collect();
        let missing_ko: Vec<_> = en.iter().filter(|k| !c.has(Lang::Ko, k)).collect();
        assert!(missing_en.is_empty(), "en에 없는 키: {missing_en:?}");
        assert!(missing_ko.is_empty(), "ko에 없는 키: {missing_ko:?}");
    }

    fn slots(s: &str) -> Vec<&str> {
        let mut v: Vec<_> = s.split('{').skip(1).filter_map(|p| p.split_once('}')).map(|(n, _)| n).collect();
        v.sort_unstable();
        v
    }

    /// FR-SET-121: 8개 언어가 같은 키를 모두 갖고, 자리 표시자의 이름과 수가 같다.
    #[test]
    fn fr_set_121_every_language_has_every_string() {
        let c = Catalog::builtin();
        assert!(c.keys(Lang::En).count() > 3000);
        for lang in Lang::SUPPORTED {
            let missing: Vec<_> = c.keys(Lang::En).filter(|k| !c.has(lang, k)).collect();
            assert!(missing.is_empty(), "{lang:?}에 없는 문구: {missing:?}");
            for k in c.keys(lang) {
                assert!(c.has(Lang::En, k), "{lang:?}: 영어에 없는 문구 {k}");
                assert_eq!(slots(&c.text(lang, k)), slots(&c.text(Lang::En, k)), "{lang:?} {k}");
                assert!(!c.text(lang, k).trim().is_empty(), "{lang:?} {k}");
            }
            // 한국어를 그대로 옮겨 두지 않았는가.
            let hangul = |s: &str| s.chars().any(|ch| ('가'..='힣').contains(&ch));
            if lang != Lang::Ko {
                let left: Vec<_> =
                    c.keys(lang).filter(|k| hangul(&c.text(lang, k)) && !hangul(&c.text(Lang::En, k))).collect();
                assert!(left.is_empty(), "{lang:?}: {left:?}");
            }
        }
    }

    /// FR-SET-122: 빠진 문구는 영어로 보인다.
    #[test]
    fn fr_set_122_missing_string_falls_back_to_english() {
        let mut c = Catalog::default();
        c.load(Lang::En, "[a]\nb = \"Open\"").unwrap();
        c.load(Lang::Ja, "[a]\nc = \"x\"").unwrap();
        for lang in Lang::SUPPORTED {
            assert_eq!(c.text(lang, "a.b"), "Open", "{lang:?}");
        }
    }

    #[test]
    fn render_substitutes_args() {
        let mut c = Catalog::default();
        c.load(Lang::Ko, "[a.b]\nc = \"{n}개 남음 ({product})\"").unwrap();
        let t = LocalizedText::new("a.b.c").arg("n", 3);
        assert_eq!(c.render(Lang::Ko, &t), "3개 남음 (X)");
    }

    #[test]
    fn missing_key_falls_back_to_key() {
        let c = Catalog::default();
        assert_eq!(c.text(Lang::Ko, "nope.nope.nope"), "nope.nope.nope");
    }
}
