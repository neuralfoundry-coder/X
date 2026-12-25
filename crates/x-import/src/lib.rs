//! 밖에서 온 설정을 X의 설정 파일 모양으로 바꾼다 (FR-SET-015–022, 069, 070).
//!
//! 입력은 신뢰하지 않는다. 에이전트는 [`Request`]를 격리된 작업 프로세스(`x-worker import`)에 넘기고
//! [`Response`]만 받는다. 이 크레이트는 파일을 읽기만 하며 다른 앱의 파일을 고치지 않는다.
#![forbid(unsafe_code)]

mod app;
pub mod bundle;
mod keys;
mod mapping;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use toml::Table;
use x_i18n::LocalizedText;

pub use mapping::{AppDef, app, apps, shortcut_set, version_verified};

/// 읽을 원본 하나의 상한.
pub const MAX_INPUT_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Request {
    /// 다른 앱의 설정. `path`는 사용자가 고른 파일이거나 형식 정의에 있는 자리다.
    App {
        app: String,
        path: PathBuf,
        /// 지금 OS의 스크롤 방향. "뒤집기"를 최종 방향으로 바꾸는 데 쓴다.
        #[serde(default)]
        os_natural: bool,
    },
    /// `.xbundle` 또는 규칙·스니펫 등을 담은 공유 TOML 파일.
    Bundle { path: PathBuf },
}

/// 그대로 옮기지 못한 것.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    /// 원본에서의 이름.
    pub label: String,
    pub reason: LocalizedText,
}

/// 해석 결과. 값은 아직 어디에도 쓰지 않았다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Imported {
    /// 설정 파일 이름 → 넣을 내용.
    pub files: BTreeMap<String, Table>,
    /// 뜻이 정확히 같지 않은 값 (파일, 점 경로).
    pub approx: Vec<(String, String)>,
    pub skipped: Vec<Note>,
    /// 스크립트 (이름, 내용). 가져와도 신뢰하지 않는다.
    pub scripts: BTreeMap<String, String>,
    /// 번들을 만든 OS와 버전.
    pub made_on: Option<String>,
    pub made_by: Option<String>,
}

impl Imported {
    pub(crate) fn set(&mut self, file: &str, key: &str, v: impl Into<toml::Value>) {
        let mut t = self.files.entry(file.into()).or_default();
        let mut parts = key.split('.').peekable();
        while let Some(p) = parts.next() {
            if parts.peek().is_none() {
                t.insert(p.into(), v.into());
                return;
            }
            let e = t.entry(p).or_insert_with(|| Table::new().into());
            let Some(n) = e.as_table_mut() else { return };
            t = n;
        }
    }

    pub(crate) fn bind(&mut self, command: &str, chord: String) {
        let t = self.files.entry("keymap.toml".into()).or_default();
        let b = t.entry("bindings").or_insert_with(|| Table::new().into());
        if let Some(b) = b.as_table_mut() {
            b.insert(command.into(), chord.into());
        }
    }

    pub(crate) fn push(&mut self, file: &str, list: &str, item: Table) {
        let t = self.files.entry(file.into()).or_default();
        if let Some(a) = t.entry(list).or_insert_with(|| toml::Value::Array(vec![])).as_array_mut() {
            a.push(item.into());
        }
    }

    pub(crate) fn skip(&mut self, label: impl Into<String>, hint: &str) {
        let label: String = label.into().chars().take(120).collect();
        self.skipped.push(Note { label, reason: LocalizedText::new(hint) });
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Ok(Imported),
    Err(LocalizedText),
}

pub(crate) type Parsed<T> = Result<T, LocalizedText>;

pub(crate) fn bad(key: &str) -> LocalizedText {
    LocalizedText::new(key)
}

pub(crate) fn read_limited(path: &Path) -> Parsed<Vec<u8>> {
    let f = std::fs::File::open(path).map_err(|e| {
        bad(match e.kind() {
            std::io::ErrorKind::PermissionDenied => "import.error.permission",
            std::io::ErrorKind::NotFound => "import.error.not_found",
            _ => "import.error.unreadable",
        })
    })?;
    // 장치 파일이나 파이프면 끝없이 읽게 된다.
    if !f.metadata().is_ok_and(|m| m.is_file()) {
        return Err(bad("import.error.unreadable"));
    }
    let mut v = Vec::new();
    f.take(MAX_INPUT_BYTES + 1).read_to_end(&mut v).map_err(|_| bad("import.error.unreadable"))?;
    if v.len() as u64 > MAX_INPUT_BYTES {
        return Err(bad("import.error.too_large"));
    }
    Ok(v)
}

pub fn handle(req: &Request) -> Response {
    let r = match req {
        Request::App { app: id, path, os_natural } => match app(id) {
            Some(def) => app::convert(def, path, *os_natural),
            None => Err(bad("import.error.format")),
        },
        Request::Bundle { path } => read_limited(path).and_then(|b| bundle::parse(&b)),
    };
    match r {
        Ok(i) => Response::Ok(i),
        Err(e) => Response::Err(e),
    }
}

/// 별도 프로세스의 본문: 표준 입력으로 요청 하나를 받고 표준 출력으로 답 하나를 낸다.
/// `isolate`는 이 경로만 읽을 수 있게 프로세스를 가두고, 링크를 푼 경로를 돌려준다.
/// 실패하면 파일을 열지 않는다.
pub fn serve(
    input: impl Read,
    mut output: impl Write,
    isolate: impl FnOnce(&Path) -> Result<PathBuf, String>,
) -> std::io::Result<()> {
    let r = match serde_json::from_reader::<_, Request>(input.take(64 * 1024)) {
        Ok(mut req) => {
            let (Request::App { path, .. } | Request::Bundle { path }) = &mut req;
            match isolate(path) {
                Ok(real) => {
                    *path = real;
                    handle(&req)
                }
                Err(_) => Response::Err(bad("import.error.helper")),
            }
        }
        Err(_) => Response::Err(bad("import.error.format")),
    };
    output.write_all(&serde_json::to_vec(&r)?)?;
    output.flush()
}
