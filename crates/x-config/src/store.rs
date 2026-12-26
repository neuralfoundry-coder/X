//! 계층 병합한 유효 설정과 쓰기 (09 §3–5).

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use toml::{Table, Value};
use x_i18n::LocalizedText;

use crate::dirs::Dirs;
use crate::history::{self, HistoryPolicy};
use crate::issue::{ConfigError, ConfigIssue, IssueKind, Severity};
use crate::tree;
use crate::validate::{FileCtx, Schema, line_of, offset_to_line, validate_layer};

/// 지원하는 설정 파일 `schema` 버전.
pub const SUPPORTED_SCHEMA: i64 = 1;
/// `ConfigChange::sections`에서 `keymap.toml`이 바뀌었음을 뜻하는 이름.
pub const KEYMAP_SECTION: &str = "@keymap";
/// `ConfigChange::sections`에서 `commands.toml`이 바뀌었음을 뜻하는 이름.
pub const COMMANDS_SECTION: &str = "@commands";

/// `ConfigChange::sections`에서 `rules.toml`이 바뀌었음을 뜻하는 이름.
pub const RULES_SECTION: &str = "@rules";
/// `ConfigChange::sections`에서 `profiles.toml`이 바뀌었음을 뜻하는 이름.
pub const PROFILES_SECTION: &str = "@profiles";

/// 다루는 설정 파일.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigFile {
    Config,
    Keymap,
    Commands,
    Rules,
    Profiles,
    Local,
}

impl ConfigFile {
    pub const ALL: [ConfigFile; 6] = [
        ConfigFile::Config,
        ConfigFile::Keymap,
        ConfigFile::Commands,
        ConfigFile::Rules,
        ConfigFile::Profiles,
        ConfigFile::Local,
    ];

    pub fn file_name(self) -> &'static str {
        match self {
            ConfigFile::Config => "config.toml",
            ConfigFile::Keymap => "keymap.toml",
            ConfigFile::Commands => "commands.toml",
            ConfigFile::Rules => "rules.toml",
            ConfigFile::Profiles => "profiles.toml",
            ConfigFile::Local => "local.toml",
        }
    }

    pub fn from_file_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.file_name() == name)
    }
}

/// `set`이 쓸 파일.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    #[default]
    Config,
    Local,
}

impl Target {
    pub fn file(self) -> ConfigFile {
        match self {
            Target::Config => ConfigFile::Config,
            Target::Local => ConfigFile::Local,
        }
    }
}

/// 값의 출처 (09 §3). 뒤에 있을수록 우선한다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Default,
    File,
    OsOverride,
    Local,
    /// 켜진 프로필 (specs/09 §8.5).
    Profile,
    Session,
}

/// 켜진 프로필 하나의 설정 덮어쓰기.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProfileLayer {
    pub id: String,
    pub name: String,
    pub set: Table,
}

/// `get_explain` 결과.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Explain {
    pub key: String,
    pub value: Value,
    /// 유효 값을 정한 출처. 표이면 그 아래 잎 중 가장 우선하는 출처.
    pub source: Source,
    pub default: Option<Value>,
    /// 이 키에 값을 준 모든 층 (낮은 우선순위부터, 검증 통과한 값만).
    pub layers: Vec<ExplainLayer>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExplainLayer {
    pub source: Source,
    pub value: Value,
    pub file: Option<PathBuf>,
    pub line: Option<usize>,
    /// 프로필 층이면 (ID, 이름).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<(String, String)>,
}

/// 다시 읽은 결과. 파일 감시 콜백으로 전달된다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigChange {
    /// 값이 바뀐 최상위 구획(모듈 ID). `keymap.toml`·`commands.toml`은 [`KEYMAP_SECTION`]·[`COMMANDS_SECTION`].
    pub sections: Vec<String>,
    /// 현재 모든 문제 (오류와 경고).
    pub errors: Vec<ConfigIssue>,
}

#[derive(Clone, Debug, Default)]
struct Loaded {
    path: PathBuf,
    table: Table,
    doc: Option<toml_edit::Document<String>>,
    issues: Vec<ConfigIssue>,
    hash: Option<u64>,
    newer_schema: bool,
}

#[derive(Clone, Debug)]
struct Layer {
    source: Source,
    table: Table,
    file: Option<ConfigFile>,
    doc_prefix: Vec<String>,
    profile: Option<(String, String)>,
}

#[derive(Clone, Debug, Default)]
struct State {
    effective: Table,
    sources: BTreeMap<String, Source>,
    layers: Vec<Layer>,
    issues: Vec<ConfigIssue>,
    files: HashMap<ConfigFile, Loaded>,
    keymap: Table,
    commands: Table,
}

/// 설정 저장소. 공유하려면 `Arc`로 감싼다 (감시는 `Arc<Self>`가 필요하다).
pub struct ConfigStore {
    dirs: Dirs,
    os_key: String,
    schema: RwLock<Schema>,
    history: RwLock<HistoryPolicy>,
    state: RwLock<State>,
    session: Mutex<Table>,
    /// 낮은 우선순위부터.
    profiles: Mutex<Vec<ProfileLayer>>,
    write_lock: Mutex<()>,
}

impl std::fmt::Debug for ConfigStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigStore").field("dirs", &self.dirs).field("os_key", &self.os_key).finish_non_exhaustive()
    }
}

/// 프로필이 정할 수 없는 키를 빼고 경고를 남긴다.
fn drop_protected(t: &mut Table, path: &str, schema: &Schema, profile: &str, issues: &mut Vec<ConfigIssue>) {
    let keys: Vec<String> = t.keys().cloned().collect();
    for k in keys {
        let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
        if schema.is_protected(&p) {
            t.remove(&k);
            issues.push(ConfigIssue {
                severity: Severity::Warning,
                file: None,
                line: None,
                message: LocalizedText::new("config.issue.protected").arg("key", &p).arg("profile", profile),
                key: Some(p),
                kind: IssueKind::Protected { profile: profile.to_string() },
            });
        } else if let Some(Value::Table(sub)) = t.get_mut(&k) {
            drop_protected(sub, &p, schema, profile, issues);
        }
    }
}

fn hash_bytes(b: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

fn without_os(t: &Table) -> Table {
    let mut t = t.clone();
    t.remove("os");
    t
}

fn os_table(t: &Table, os: &str) -> Option<Table> {
    t.get("os")?.as_table()?.get(os)?.as_table().cloned()
}

/// `xctl config set` 값 문자열: TOML 값으로 읽히면 그 값, 아니면 문자열.
pub fn parse_value_str(s: &str) -> Value {
    if let Ok(mut t) = toml::from_str::<Table>(&format!("v = {s}"))
        && t.len() == 1
        && let Some(v) = t.remove("v")
    {
        return v;
    }
    Value::String(s.to_string())
}

pub(crate) fn to_edit_value(v: &Value) -> Result<toml_edit::Value, String> {
    let mut t = Table::new();
    t.insert("v".into(), v.clone());
    let s = toml::to_string(&t).map_err(|e| e.to_string())?;
    let doc: toml_edit::DocumentMut = s.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    match doc.get("v") {
        Some(toml_edit::Item::Value(v)) => {
            let mut v = v.clone();
            v.decor_mut().clear();
            Ok(v)
        }
        // 표는 인라인 표로 쓴다.
        Some(toml_edit::Item::Table(t)) => Ok(toml_edit::Value::InlineTable(t.clone().into_inline_table())),
        Some(toml_edit::Item::ArrayOfTables(a)) => Ok(toml_edit::Value::Array(a.clone().into_array())),
        _ => Err("unsupported value".into()),
    }
}

impl ConfigStore {
    /// 파일은 아직 읽지 않는다. 범위·열린 접두어를 등록한 뒤 [`reload`](Self::reload)를 부른다.
    pub fn new(dirs: Dirs, defaults: Table, os_key: &str) -> Self {
        let store = Self {
            dirs,
            os_key: os_key.to_string(),
            schema: RwLock::new(Schema { defaults, ..Default::default() }),
            history: RwLock::new(HistoryPolicy::default()),
            state: RwLock::new(State::default()),
            session: Mutex::new(Table::new()),
            profiles: Mutex::default(),
            write_lock: Mutex::new(()),
        };
        let st = store.compute(HashMap::new());
        *store.state.write() = st;
        store
    }

    /// 숫자 범위 (점 경로 → (최소, 최대)). 기존 등록에 더한다.
    pub fn with_ranges(self, ranges: HashMap<String, (f64, f64)>) -> Self {
        self.schema.write().ranges.extend(ranges);
        self
    }

    /// 아무 키나 받는 표 (예: `input.scheme`, `window.quirk`).
    /// 문자열 값의 선택지 (JSON Schema의 `enum`).
    pub fn with_choices(self, choices: HashMap<String, Vec<String>>) -> Self {
        self.schema.write().choices = choices;
        self
    }

    pub fn with_open_prefixes(self, prefixes: &[&str]) -> Self {
        self.schema.write().open.extend(prefixes.iter().map(|s| s.to_string()));
        self
    }

    /// 프로필이 덮어쓸 수 없는 접두어 (FR-CTX-046).
    pub fn with_protected(self, prefixes: &[&str]) -> Self {
        self.schema.write().protected.extend(prefixes.iter().map(|s| s.to_string()));
        self
    }

    pub fn with_history(self, policy: HistoryPolicy) -> Self {
        *self.history.write() = policy;
        self
    }

    pub fn set_history_policy(&self, policy: HistoryPolicy) {
        *self.history.write() = policy;
    }

    pub fn dirs(&self) -> &Dirs {
        &self.dirs
    }

    pub fn os_key(&self) -> &str {
        &self.os_key
    }

    pub fn file_path(&self, f: ConfigFile) -> PathBuf {
        self.dirs.config.join(f.file_name())
    }

    fn last_good_path(&self, f: ConfigFile) -> PathBuf {
        self.dirs.cache.join("config-last-good").join(f.file_name())
    }

    // ---------- 읽기 ----------

    fn read_file(&self, f: ConfigFile, save_last_good: bool) -> Loaded {
        let path = self.file_path(f);
        let mut l = Loaded { path: path.clone(), ..Default::default() };
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return l,
            Err(e) => {
                tracing::warn!(file = f.file_name(), error = %e, "설정 파일을 읽지 못함");
                return l;
            }
        };
        l.hash = Some(hash_bytes(content.as_bytes()));
        match parse_both(&content) {
            Ok((doc, table)) => {
                if save_last_good {
                    let lg = self.last_good_path(f);
                    if std::fs::read_to_string(&lg).ok().as_deref() != Some(content.as_str())
                        && let Err(e) = history::atomic_write(&lg, content.as_bytes())
                    {
                        tracing::warn!(error = %e, "마지막 정상본 저장 실패");
                    }
                }
                l.doc = Some(doc);
                l.table = table;
            }
            Err((line, detail)) => {
                let fallback = std::fs::read_to_string(self.last_good_path(f)).ok().and_then(|c| parse_both(&c).ok());
                let used_last_good = fallback.is_some();
                if let Some((doc, table)) = fallback {
                    l.doc = Some(doc);
                    l.table = table;
                }
                l.issues.push(ConfigIssue {
                    severity: Severity::Error,
                    file: Some(path.clone()),
                    line,
                    key: None,
                    kind: IssueKind::Syntax { used_last_good },
                    message: LocalizedText::new(if used_last_good {
                        "config.issue.syntax_last_good"
                    } else {
                        "config.issue.syntax"
                    })
                    .arg("file", f.file_name())
                    .arg("line", line.map(|n| n.to_string()).unwrap_or_default())
                    .arg("detail", detail),
                });
            }
        }
        if let Some(v) = l.table.get("schema").and_then(Value::as_integer)
            && v > SUPPORTED_SCHEMA
        {
            l.newer_schema = true;
            l.issues.push(ConfigIssue {
                severity: Severity::Warning,
                file: Some(path.clone()),
                line: l.doc.as_ref().and_then(|d| line_of(d, &["schema"])),
                key: Some("schema".into()),
                kind: IssueKind::NewerSchema { found: v, supported: SUPPORTED_SCHEMA },
                message: LocalizedText::new("config.issue.newer_schema").arg("file", f.file_name()),
            });
        }
        l
    }

    fn read_all(&self, save_last_good: bool) -> HashMap<ConfigFile, Loaded> {
        ConfigFile::ALL.into_iter().map(|f| (f, self.read_file(f, save_last_good))).collect()
    }

    fn compute(&self, files: HashMap<ConfigFile, Loaded>) -> State {
        let schema = self.schema.read();
        let os = self.os_key.as_str();
        let empty = Loaded::default();
        let config = files.get(&ConfigFile::Config).unwrap_or(&empty);
        let local = files.get(&ConfigFile::Local).unwrap_or(&empty);

        let mut issues: Vec<ConfigIssue> = Vec::new();
        for f in ConfigFile::ALL {
            if let Some(l) = files.get(&f) {
                issues.extend(l.issues.iter().cloned());
            }
        }

        let os_prefix = vec!["os".to_string(), os.to_string()];
        type Raw = (Source, Table, Option<ConfigFile>, Vec<String>, Option<(String, String)>);
        let mut raw_layers: Vec<Raw> =
            vec![(Source::File, without_os(&config.table), Some(ConfigFile::Config), vec![], None)];
        if let Some(t) = os_table(&config.table, os) {
            raw_layers.push((Source::OsOverride, t, Some(ConfigFile::Config), os_prefix.clone(), None));
        }
        raw_layers.push((Source::Local, without_os(&local.table), Some(ConfigFile::Local), vec![], None));
        if let Some(t) = os_table(&local.table, os) {
            raw_layers.push((Source::Local, t, Some(ConfigFile::Local), os_prefix, None));
        }
        let mut keymap_over = Vec::new();
        for p in self.profiles.lock().iter() {
            let mut set = p.set.clone();
            // 단축키 세트는 `keymap.toml`과 같은 모양이다 (FR-CTX-050).
            if let Some(Value::Table(k)) = set.remove("keymap") {
                keymap_over.push(k);
            }
            drop_protected(&mut set, "", &schema, &p.name, &mut issues);
            raw_layers.push((Source::Profile, set, None, vec![], Some((p.id.clone(), p.name.clone()))));
        }
        raw_layers.push((Source::Session, self.session.lock().clone(), None, vec![], None));

        let mut effective = Table::new();
        let mut sources = BTreeMap::new();
        tree::merge(&mut effective, &schema.defaults, "", Source::Default, &mut sources);
        let mut layers = vec![Layer {
            source: Source::Default,
            table: schema.defaults.clone(),
            file: None,
            doc_prefix: vec![],
            profile: None,
        }];
        for (source, table, file, doc_prefix, profile) in raw_layers {
            if table.is_empty() {
                continue;
            }
            let loaded = file.and_then(|f| files.get(&f));
            let ctx = FileCtx {
                file: loaded.map(|l| l.path.as_path()),
                doc: loaded.and_then(|l| l.doc.as_ref()),
                doc_prefix: doc_prefix.clone(),
            };
            let mut cleaned = validate_layer(&table, &schema, &ctx, &mut issues);
            cleaned.remove("schema");
            tree::merge(&mut effective, &cleaned, "", source, &mut sources);
            layers.push(Layer { source, table: cleaned, file, doc_prefix, profile });
        }

        let flat = |f: ConfigFile| -> Table {
            let Some(l) = files.get(&f) else { return Table::new() };
            let mut base = without_os(&l.table);
            if let Some(o) = os_table(&l.table, os) {
                tree::merge(&mut base, &o, "", Source::OsOverride, &mut BTreeMap::new());
            }
            base
        };
        let mut keymap = flat(ConfigFile::Keymap);
        for k in &keymap_over {
            tree::merge(&mut keymap, k, "", Source::Profile, &mut BTreeMap::new());
        }
        let commands = flat(ConfigFile::Commands);
        drop(schema);
        State { effective, sources, layers, issues, keymap, commands, files }
    }

    /// 모든 파일을 다시 읽어 적용하고 바뀐 구획을 돌려준다.
    pub fn reload(&self) -> ConfigChange {
        let files = self.read_all(true);
        let new = self.compute(files);
        self.swap(new)
    }

    fn swap(&self, new: State) -> ConfigChange {
        let mut st = self.state.write();
        let mut sections = BTreeSet::new();
        for k in st.effective.keys().chain(new.effective.keys()) {
            if st.effective.get(k) != new.effective.get(k) {
                sections.insert(k.clone());
            }
        }
        if st.keymap != new.keymap {
            sections.insert(KEYMAP_SECTION.to_string());
        }
        if st.commands != new.commands {
            sections.insert(COMMANDS_SECTION.to_string());
        }
        for (f, name) in [(ConfigFile::Rules, RULES_SECTION), (ConfigFile::Profiles, PROFILES_SECTION)] {
            if st.files.get(&f).map(|l| &l.table) != new.files.get(&f).map(|l| &l.table) {
                sections.insert(name.to_string());
            }
        }
        let errors = new.issues.clone();
        *st = new;
        ConfigChange { sections: sections.into_iter().collect(), errors }
    }

    /// 마지막으로 읽은 파일 내용의 해시 (감시가 자기 쓰기·무변경을 거르는 데 쓴다).
    pub(crate) fn loaded_hashes(&self) -> HashMap<ConfigFile, Option<u64>> {
        let st = self.state.read();
        ConfigFile::ALL.into_iter().map(|f| (f, st.files.get(&f).and_then(|l| l.hash))).collect()
    }

    pub(crate) fn disk_hashes(&self) -> HashMap<ConfigFile, Option<u64>> {
        ConfigFile::ALL
            .into_iter()
            .map(|f| (f, std::fs::read(self.file_path(f)).ok().map(|b| hash_bytes(&b))))
            .collect()
    }

    // ---------- 조회 ----------

    /// 구획 하나의 유효 값. 없으면 빈 표.
    pub fn effective(&self, section: &str) -> Value {
        self.state.read().effective.get(section).cloned().unwrap_or_else(|| Value::Table(Table::new()))
    }

    pub fn effective_all(&self) -> Table {
        self.state.read().effective.clone()
    }

    /// 점 경로의 유효 값.
    pub fn get(&self, key: &str) -> Option<Value> {
        tree::lookup(&self.state.read().effective, key).cloned()
    }

    /// 값과 출처 (`xctl config get --explain`).
    pub fn get_explain(&self, key: &str) -> Option<Explain> {
        let st = self.state.read();
        let value = tree::lookup(&st.effective, key)?.clone();
        let pre = format!("{key}.");
        let source = st
            .sources
            .iter()
            .filter(|(k, _)| k.as_str() == key || k.starts_with(&pre))
            .map(|(_, s)| *s)
            .max()
            .unwrap_or(Source::Default);
        let default = tree::lookup(&self.schema.read().defaults, key).cloned();
        let layers = st
            .layers
            .iter()
            .filter_map(|l| {
                let v = tree::lookup(&l.table, key)?.clone();
                let loaded = l.file.and_then(|f| st.files.get(&f));
                let line = loaded.and_then(|ld| {
                    let doc = ld.doc.as_ref()?;
                    let mut segs: Vec<&str> = l.doc_prefix.iter().map(String::as_str).collect();
                    segs.extend(key.split('.'));
                    line_of(doc, &segs)
                });
                Some(ExplainLayer {
                    source: l.source,
                    value: v,
                    file: loaded.map(|ld| ld.path.clone()),
                    line,
                    profile: l.profile.clone(),
                })
            })
            .collect();
        Some(Explain { key: key.to_string(), value, source, default, layers })
    }

    /// 현재 적용 중인 설정의 문제.
    pub fn issues(&self) -> Vec<ConfigIssue> {
        self.state.read().issues.clone()
    }

    /// 디스크의 파일을 지금 다시 검증한다. 적용하지 않는다 (`xctl config check`).
    pub fn check(&self) -> Vec<ConfigIssue> {
        self.compute(self.read_all(false)).issues
    }

    /// `keymap.toml` (현재 OS 덮어쓰기 적용, `os` 표 제외).
    pub fn keymap(&self) -> Table {
        self.state.read().keymap.clone()
    }

    /// `commands.toml` (현재 OS 덮어쓰기 적용, `os` 표 제외).
    pub fn commands(&self) -> Table {
        self.state.read().commands.clone()
    }

    /// `rules.toml`. OS별 차이는 별칭이 맡으므로 그대로 준다.
    pub fn rules(&self) -> Table {
        self.loaded_table(ConfigFile::Rules)
    }

    /// `profiles.toml`.
    pub fn profiles(&self) -> Table {
        self.loaded_table(ConfigFile::Profiles)
    }

    fn loaded_table(&self, f: ConfigFile) -> Table {
        self.state.read().files.get(&f).map(|l| l.table.clone()).unwrap_or_default()
    }

    /// 이 키를 프로필이 덮어쓸 수 있는가.
    pub fn is_protected(&self, key: &str) -> bool {
        self.schema.read().is_protected(key)
    }

    /// 쓰기 전에 값을 검사한다. 모르는 키는 통과한다.
    pub fn check_value(&self, key: &str, v: &Value) -> Result<(), ConfigError> {
        self.validate_for_write(key, v, None).map(|_| ())
    }

    /// 켜진 프로필을 바꾼다 (낮은 우선순위부터). 바뀐 구획을 돌려준다.
    pub fn set_profiles(&self, layers: Vec<ProfileLayer>) -> ConfigChange {
        {
            let mut p = self.profiles.lock();
            if *p == layers {
                return ConfigChange { sections: vec![], errors: self.issues() };
            }
            *p = layers;
        }
        self.recompute()
    }

    /// 파일 하나를 문서로 고친다 (주석·순서 보존, 원자적, 백업). 닫힘이 `false`를 주면 쓰지 않는다.
    pub fn edit(
        &self,
        f: ConfigFile,
        edit: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<bool, String>,
    ) -> Result<ConfigChange, ConfigError> {
        self.edit_file(f, edit)
    }

    /// 디스크에 있는 문서. 없거나 읽을 수 없으면 빈 문서.
    pub fn document(&self, f: ConfigFile) -> toml_edit::DocumentMut {
        std::fs::read_to_string(self.file_path(f)).ok().and_then(|s| s.parse().ok()).unwrap_or_default()
    }

    /// JSON Schema (`xctl config schema`).
    pub fn schema_json(&self) -> serde_json::Value {
        crate::schema::schema_json(&self.schema.read())
    }

    // ---------- 세션 덮어쓰기 ----------

    /// 파일에 쓰지 않는 임시 값. 바뀐 구획을 돌려준다.
    pub fn session_set(&self, key: &str, value: Value) -> Result<ConfigChange, ConfigError> {
        let v = self.validate_for_write(key, &value, None)?;
        {
            let mut s = self.session.lock();
            insert_path(&mut s, key, v);
        }
        Ok(self.recompute())
    }

    pub fn session_clear(&self, key: &str) -> ConfigChange {
        tree::remove_path(&mut self.session.lock(), key);
        self.recompute()
    }

    fn recompute(&self) -> ConfigChange {
        let files = self.state.read().files.clone();
        let new = self.compute(files);
        self.swap(new)
    }

    // ---------- 쓰기 ----------

    pub(crate) fn lock_writes(&self) -> parking_lot::MutexGuard<'_, ()> {
        self.write_lock.lock()
    }

    fn validate_for_write(&self, key: &str, v: &Value, file: Option<&Path>) -> Result<Value, ConfigError> {
        if key.is_empty() || key.split('.').any(str::is_empty) {
            return Err(ConfigError::Edit {
                file: file.map(Path::to_path_buf).unwrap_or_default(),
                reason: "empty key".into(),
            });
        }
        self.schema.read().check_value(key, v).map_err(|(kind, message)| ConfigError::Invalid {
            key: key.to_string(),
            issue: Box::new(ConfigIssue {
                severity: Severity::Error,
                file: file.map(Path::to_path_buf),
                line: None,
                key: Some(key.to_string()),
                kind,
                message,
            }),
        })
    }

    /// 값 문자열을 TOML 값으로 읽어 파일에 쓴다 (주석·순서 보존, 원자적, 백업).
    pub fn set(&self, key: &str, value: &str, target: Target) -> Result<ConfigChange, ConfigError> {
        self.set_value(key, parse_value_str(value), target)
    }

    pub fn set_value(&self, key: &str, value: Value, target: Target) -> Result<ConfigChange, ConfigError> {
        let path = self.file_path(target.file());
        let v = self.validate_for_write(key, &value, Some(&path))?;
        let ev = to_edit_value(&v).map_err(|reason| ConfigError::Edit { file: path.clone(), reason })?;
        let segs: Vec<String> = key.split('.').map(str::to_string).collect();
        self.edit_file(target.file(), move |doc| edit_insert(doc, &segs, ev))
    }

    /// 키 하나를 파일에서 지운다 → 아래 층(보통 기본값)이 적용된다.
    pub fn reset_key(&self, key: &str, target: Target) -> Result<ConfigChange, ConfigError> {
        let segs: Vec<String> = key.split('.').map(str::to_string).collect();
        self.edit_file(target.file(), move |doc| Ok(edit_remove(doc, &segs)))
    }

    /// 구획(최상위 표) 하나를 파일에서 지운다.
    pub fn reset_section(&self, section: &str, target: Target) -> Result<ConfigChange, ConfigError> {
        let section = section.to_string();
        self.edit_file(target.file(), move |doc| Ok(doc.as_table_mut().remove(&section).is_some()))
    }

    /// 파일 하나를 기본 상태로 되돌린다 (단축키 구획 초기화). 변경 전 내용은 백업에 남는다.
    pub fn reset_file(&self, file: ConfigFile) -> Result<ConfigChange, ConfigError> {
        self.edit_file(file, |doc| {
            let keys: Vec<String> =
                doc.as_table().iter().map(|(k, _)| k.to_string()).filter(|k| k != "schema").collect();
            for k in &keys {
                doc.as_table_mut().remove(k);
            }
            Ok(!keys.is_empty())
        })
    }

    fn edit_file(
        &self,
        f: ConfigFile,
        edit: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<bool, String>,
    ) -> Result<ConfigChange, ConfigError> {
        let _g = self.write_lock.lock();
        let path = self.file_path(f);
        let old = match std::fs::read_to_string(&path) {
            Ok(c) => Some(c),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let src = old.as_deref().unwrap_or("");
        // 문법 오류가 있는 파일은 고쳐 쓰지 않는다 (FR-SET-066).
        let mut doc: toml_edit::DocumentMut = src.parse().map_err(|e: toml_edit::TomlError| ConfigError::Edit {
            file: path.clone(),
            reason: e.message().to_string(),
        })?;
        if doc.get("schema").and_then(|i| i.as_integer()).is_some_and(|v| v > SUPPORTED_SCHEMA) {
            return Err(ConfigError::Edit { file: path, reason: "newer schema".into() });
        }
        let changed = edit(&mut doc).map_err(|reason| ConfigError::Edit { file: path.clone(), reason })?;
        let new = doc.to_string();
        if !changed || new == src {
            return Ok(ConfigChange { sections: vec![], errors: self.issues() });
        }
        if let Some(old) = &old {
            let dir = self.dirs.config_history();
            history::backup(&dir, f.file_name(), old.as_bytes(), history::now_ms())?;
            let policy = *self.history.read();
            history::prune(&dir, policy, history::now_ms());
            crate::fileset::prune_points(&dir, policy.max_days, history::now_ms());
        }
        history::atomic_write(&path, new.as_bytes())?;
        Ok(self.reload())
    }

    /// 백업 목록 (오래된 것부터).
    pub fn backups(&self) -> Vec<history::BackupEntry> {
        history::list_backups(&self.dirs.config_history())
    }
}

fn parse_both(content: &str) -> Result<(toml_edit::Document<String>, Table), (Option<usize>, String)> {
    let doc = toml_edit::Document::parse(content.to_string())
        .map_err(|e| (e.span().map(|s| offset_to_line(content, s.start)), e.message().to_string()))?;
    let table: Table = toml::from_str(content)
        .map_err(|e| (e.span().map(|s| offset_to_line(content, s.start)), e.message().to_string()))?;
    Ok((doc, table))
}

fn insert_path(t: &mut Table, key: &str, v: Value) {
    let segs: Vec<&str> = key.split('.').collect();
    let mut cur = t;
    for s in &segs[..segs.len() - 1] {
        let e = cur.entry(s.to_string()).or_insert_with(|| Value::Table(Table::new()));
        if !e.is_table() {
            *e = Value::Table(Table::new());
        }
        cur = e.as_table_mut().expect("table");
    }
    cur.insert(segs[segs.len() - 1].to_string(), v);
}

fn edit_insert(doc: &mut toml_edit::DocumentMut, segs: &[String], val: toml_edit::Value) -> Result<bool, String> {
    use toml_edit::{InlineTable, Item, Table as ETable};
    let (last, parents) = segs.split_last().ok_or("empty key")?;
    let mut cur: &mut dyn toml_edit::TableLike = doc.as_table_mut();
    let mut inline = false;
    for s in parents {
        if cur.get(s).is_none() {
            if inline {
                cur.insert(s, Item::Value(toml_edit::Value::InlineTable(InlineTable::new())));
            } else {
                let mut t = ETable::new();
                t.set_implicit(true);
                cur.insert(s, Item::Table(t));
            }
        }
        let item = cur.get_mut(s).ok_or("missing")?;
        inline = inline || item.is_inline_table();
        cur = item.as_table_like_mut().ok_or_else(|| format!("{s} is not a table"))?;
    }
    match cur.get_mut(last) {
        Some(Item::Value(old)) => {
            let decor = old.decor().clone();
            *old = val;
            *old.decor_mut() = decor;
        }
        Some(other) => *other = Item::Value(val),
        None => {
            cur.insert(last, Item::Value(val));
        }
    }
    Ok(true)
}

fn edit_remove(doc: &mut toml_edit::DocumentMut, segs: &[String]) -> bool {
    let Some((last, parents)) = segs.split_last() else { return false };
    let mut cur: &mut dyn toml_edit::TableLike = doc.as_table_mut();
    for s in parents {
        match cur.get_mut(s).and_then(|i| i.as_table_like_mut()) {
            Some(t) => cur = t,
            None => return false,
        }
    }
    cur.remove(last).is_some()
}
