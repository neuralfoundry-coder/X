//! 확장 매니페스트 `extension.toml` (docs/10 §3.1). 선언만 읽는다. 확장 코드는 여기서 열지 않는다.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;
use x_i18n::LocalizedText;

pub const FILE: &str = "extension.toml";
pub const COMPONENT: &str = "component.wasm";
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_COMMANDS: usize = 100;
const MAX_TEXT: usize = 200;
const API: &str = "1";
const DEFAULT_STORAGE: u64 = 1 << 20;
const MAX_STORAGE: u64 = 10 << 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub id: String,
    pub title: String,
    /// 화면을 띄우는 커맨드.
    pub view: bool,
    pub keywords: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub commands: Vec<Command>,
    /// 통합 검색에 후보를 낸다.
    pub search: bool,
    pub storage: u64,
    /// 부르려는 X 커맨드.
    pub calls: BTreeSet<String>,
    pub signals: BTreeSet<String>,
    /// 적었지만 이 버전이 아직 주지 않는 능력.
    pub unsupported: Vec<String>,
}

#[derive(Deserialize)]
struct Raw {
    id: String,
    name: String,
    version: String,
    api: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    commands: Vec<RawCommand>,
    #[serde(default)]
    search: bool,
    #[serde(default)]
    permissions: BTreeMap<String, toml::Value>,
    #[serde(default)]
    preferences: Vec<toml::Value>,
}

#[derive(Deserialize)]
struct RawCommand {
    id: String,
    title: String,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    keywords: Vec<String>,
}

fn err(key: &str, arg: &str) -> LocalizedText {
    LocalizedText::new(format!("ext.error.{key}")).arg("what", arg.chars().take(80).collect::<String>())
}

fn segment(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// `"10MB"`, `"512KB"`.
fn size(s: &str) -> Option<u64> {
    let s = s.trim();
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let by = match unit.trim() {
        "KB" => 1 << 10,
        "MB" => 1 << 20,
        _ => return None,
    };
    n.parse::<u64>().ok()?.checked_mul(by)
}

fn text(s: String) -> String {
    s.chars().filter(|c| !c.is_control()).take(MAX_TEXT).collect()
}

fn strings(name: &str, v: &toml::Value) -> Result<BTreeSet<String>, LocalizedText> {
    let list = v.as_array().and_then(|a| a.iter().map(|v| v.as_str().map(String::from)).collect::<Option<_>>());
    list.ok_or_else(|| err("field", name))
}

/// 능력을 달라고 하지 않는 값인가.
fn empty(v: &toml::Value) -> bool {
    match v {
        toml::Value::Boolean(b) => !b,
        toml::Value::String(s) => s.is_empty() || s == "none",
        toml::Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

pub fn parse(s: &str) -> Result<Manifest, LocalizedText> {
    let raw: Raw = toml::from_str(s).map_err(|e| err("syntax", e.message()))?;
    let parts: Vec<&str> = raw.id.split('.').collect();
    if parts.len() < 2 || raw.id.len() > 128 || !parts.iter().all(|p| segment(p)) {
        return Err(err("id", &raw.id));
    }
    if raw.api != API {
        return Err(err("api", &raw.api));
    }
    if raw.commands.len() > MAX_COMMANDS {
        return Err(err("field", "commands"));
    }
    let mut seen = BTreeSet::new();
    let mut commands = Vec::new();
    for c in raw.commands {
        if !segment(&c.id) || c.id.len() > 64 || !seen.insert(c.id.clone()) {
            return Err(err("command", &c.id));
        }
        let view = match c.mode.as_deref() {
            None | Some("no-view") => false,
            Some("view") => true,
            Some(m) => return Err(err("mode", m)),
        };
        let keywords = c.keywords.into_iter().take(20).map(text).collect();
        commands.push(Command { id: c.id, title: text(c.title), view, keywords });
    }
    let mut m = Manifest {
        id: raw.id,
        name: text(raw.name),
        version: text(raw.version),
        description: text(raw.description),
        commands,
        search: raw.search,
        storage: DEFAULT_STORAGE,
        calls: BTreeSet::new(),
        signals: BTreeSet::new(),
        unsupported: Vec::new(),
    };
    for (k, v) in &raw.permissions {
        match k.as_str() {
            "storage" => {
                m.storage = v.as_str().and_then(size).filter(|n| *n <= MAX_STORAGE).ok_or_else(|| err("field", k))?;
            }
            "commands" => m.calls = strings(k, v)?,
            "signals" => m.signals = strings(k, v)?,
            _ if empty(v) => {}
            _ => m.unsupported.push(text(k.clone())),
        }
    }
    if !raw.preferences.is_empty() {
        m.unsupported.push("preferences".into());
    }
    Ok(m)
}

pub fn load(dir: &Path) -> Result<Manifest, LocalizedText> {
    let p = dir.join(FILE);
    let meta = std::fs::metadata(&p).map_err(|_| err("missing", FILE))?;
    if !meta.is_file() || meta.len() > MAX_MANIFEST {
        return Err(err("syntax", FILE));
    }
    let m = parse(&std::fs::read_to_string(&p).map_err(|_| err("syntax", FILE))?)?;
    match std::fs::metadata(dir.join(COMPONENT)) {
        Ok(c) if c.is_file() && c.len() <= x_ipc::ext::MAX_COMPONENT => Ok(m),
        _ => Err(err("missing", COMPONENT)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
id = "dev.example.github"
name = "GitHub"
version = "1.2.0"
api = "1"
search = true
[[commands]]
id = "search-repos"
title = "저장소 검색"
mode = "view"
[permissions]
network = ["api.github.com"]
clipboard = "none"
storage = "2MB"
commands = ["window.snap.left-half"]
signals = ["power.awake.active"]
"#;

    #[test]
    fn fr_cmd_044_manifest_declares_everything() {
        let m = parse(GOOD).unwrap();
        assert_eq!((m.id.as_str(), m.storage, m.search), ("dev.example.github", 2 << 20, true));
        assert!(m.commands[0].view && m.calls.contains("window.snap.left-half"));
        assert_eq!(m.unsupported, ["network"], "주지 않는 능력은 숨기지 않고 알린다");
    }

    #[test]
    fn fr_cmd_044_bad_manifests_say_why() {
        let bad = |from: &str, to: &str| parse(&GOOD.replace(from, to)).unwrap_err().key;
        assert_eq!(bad("dev.example.github", "github"), "ext.error.id");
        assert_eq!(bad("dev.example.github", "dev/../x.y"), "ext.error.id");
        assert_eq!(bad("api = \"1\"", "api = \"2\""), "ext.error.api");
        assert_eq!(bad("search-repos", "Search"), "ext.error.command");
        assert_eq!(bad("2MB", "2GB"), "ext.error.field");
        assert_eq!(bad("2MB", "900MB"), "ext.error.field");
        assert_eq!(bad("\"view\"", "\"web\""), "ext.error.mode");
        assert_eq!(bad("name =", "name"), "ext.error.syntax");
    }

    proptest::proptest! {
        #[test]
        fn fr_cmd_044_any_text_is_an_error_not_a_panic(s in "\\PC{0,200}", id in "[a-z.\\-/]{0,20}") {
            let _ = parse(&s);
            if let Ok(m) = parse(&GOOD.replace("dev.example.github", &id)) {
                proptest::prop_assert!(!m.id.contains('/') && !m.id.contains(".."));
                let command = format!("ext.{}.{}", m.id, m.commands[0].id);
                proptest::prop_assert!(x_core::CommandId::is_valid(&command));
            }
        }
    }
}
