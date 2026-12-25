//! 검증 결과와 오류 타입.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use x_i18n::LocalizedText;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IssueKind {
    /// 파일 문법 오류. 그 파일은 마지막 정상본으로 동작한다.
    Syntax { used_last_good: bool },
    /// 값의 타입이 기본값과 다르다. 그 키는 기본값으로 동작한다.
    Type { expected: String, found: String },
    /// 숫자가 범위를 벗어났다. 그 키는 기본값으로 동작한다.
    Range { min: f64, max: f64 },
    /// 모르는 키. 경고만 하고 지우지 않는다.
    UnknownKey { suggestion: Option<String> },
    /// 더 높은 `schema` 버전. 읽을 수 있는 키만 적용하고 그 파일에는 쓰지 않는다.
    NewerSchema { found: i64, supported: i64 },
    /// 프로필이 덮어쓸 수 없는 키. 무시한다 (FR-CTX-046).
    Protected { profile: String },
}

/// 설정 문제 하나 (FR-SET-066: 파일·줄·키·이유).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigIssue {
    pub severity: Severity,
    pub file: Option<PathBuf>,
    /// 1부터 센다.
    pub line: Option<usize>,
    pub key: Option<String>,
    #[serde(flatten)]
    pub kind: IssueKind,
    /// 사용자에게 보일 문구 (`config.issue.*`).
    pub message: LocalizedText,
}

impl ConfigIssue {
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

/// `set` 등 쓰기 실패.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid value for {key}")]
    Invalid { key: String, issue: Box<ConfigIssue> },
    #[error("cannot edit {file}: {reason}")]
    Edit { file: PathBuf, reason: String },
    #[error("watch: {0}")]
    Watch(#[from] notify::Error),
}

impl ConfigError {
    /// 사용자에게 보일 문구.
    pub fn message(&self) -> LocalizedText {
        match self {
            ConfigError::Invalid { issue, .. } => issue.message.clone(),
            ConfigError::Edit { file, .. } => LocalizedText::new("config.error.edit")
                .arg("file", file.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()),
            ConfigError::Io(_) => LocalizedText::new("config.error.io"),
            ConfigError::Watch(_) => LocalizedText::new("config.error.watch"),
        }
    }
}
