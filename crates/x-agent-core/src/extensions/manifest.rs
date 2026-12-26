//! 확장 매니페스트 `extension.toml` (docs/10 §3.1). 선언만 읽는다. 확장 코드는 여기서 열지 않는다.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use x_i18n::LocalizedText;
use x_ipc::ext::{MAX_COMPONENT, clean_name};

pub const FILE: &str = "extension.toml";
pub const COMPONENT: &str = "component.wasm";
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_COMMANDS: usize = 100;
const MAX_TEXT: usize = 200;
/// 화면마다 붙는 이름이라 짧아야 한다.
const MAX_NAME: usize = 40;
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
    clean_name(&s).chars().take(MAX_TEXT).collect()
}

/// 보이는 글자가 있는 이름.
fn name(s: &str, max: usize, field: &str) -> Result<String, LocalizedText> {
    let s = clean_name(s);
    let s: String = s.chars().take(max).collect();
    if s.is_empty() { Err(err("field", field)) } else { Ok(s) }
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
        commands.push(Command { id: c.id, title: name(&c.title, MAX_TEXT, "title")?, view, keywords });
    }
    let mut m = Manifest {
        id: raw.id,
        name: name(&raw.name, MAX_NAME, "name")?,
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

/// 읽어 둔 확장 하나. 동의는 `digest`에, 실행은 `component`에 묶인다.
#[derive(Clone, Debug)]
pub struct Loaded {
    pub m: Manifest,
    /// 매니페스트와 컴포넌트 내용의 해시.
    pub digest: String,
    /// 컴포넌트의 SHA-256. 호스트가 실행 직전에 읽은 바이트와 견준다.
    pub component: [u8; 32],
}

/// 매니페스트는 해시한 그 바이트를 해석한다. 컴포넌트는 해석하지 않고 해시만 한다.
pub fn load(dir: &Path) -> Result<Loaded, LocalizedText> {
    // 파이프 같은 것을 열다 멈추지 않게 종류를 먼저 본다.
    let open = |name: &str| -> Result<(std::fs::File, u64), LocalizedText> {
        let p = dir.join(name);
        let meta = std::fs::metadata(&p).ok().filter(|m| m.is_file()).ok_or_else(|| err("missing", name))?;
        Ok((std::fs::File::open(&p).map_err(|_| err("missing", name))?, meta.len()))
    };
    let (f, _) = open(FILE)?;
    let mut body = Vec::new();
    f.take(MAX_MANIFEST + 1).read_to_end(&mut body).map_err(|_| err("syntax", FILE))?;
    if body.len() as u64 > MAX_MANIFEST {
        return Err(err("syntax", FILE));
    }
    let m = parse(std::str::from_utf8(&body).map_err(|_| err("syntax", FILE))?)?;
    let (f, len) = open(COMPONENT)?;
    let mut h = Sha256::new();
    // 읽는 사이 늘어나는 파일도 한도에서 멈춘다.
    let read = if len > MAX_COMPONENT {
        u64::MAX
    } else {
        io::copy(&mut f.take(MAX_COMPONENT + 1), &mut h).unwrap_or(u64::MAX)
    };
    if read > MAX_COMPONENT {
        return Err(err("missing", COMPONENT));
    }
    let component: [u8; 32] = h.finalize().into();
    let both = Sha256::new().chain_update(Sha256::digest(&body)).chain_update(component).finalize();
    Ok(Loaded { m, digest: both.iter().map(|b| format!("{b:02x}")).collect(), component })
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
        assert_eq!(bad("\"GitHub\"", "\"\u{202e}\u{3164} \""), "ext.error.field", "보이지 않는 이름");
    }

    #[test]
    fn fr_cmd_044_names_cannot_hide_or_flip_text() {
        let m = parse(&GOOD.replace("\"GitHub\"", "\"X\u{202e} \u{200b}설정\"")).unwrap();
        assert_eq!(m.name, "X 설정");
        let m = parse(&GOOD.replace("\"GitHub\"", &format!("\"{}\"", "가".repeat(500)))).unwrap();
        assert_eq!(m.name.chars().count(), MAX_NAME);
        let m = parse(&GOOD.replace("저장소 검색", "저장소\u{2066} 검색")).unwrap();
        assert_eq!(m.commands[0].title, "저장소 검색");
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
