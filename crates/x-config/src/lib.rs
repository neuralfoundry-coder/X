//! 설정 (09-data-config): 디렉터리 배치, 계층 병합과 출처 추적, 검증, 주석 보존 쓰기,
//! 자동 백업, 파일 감시, JSON Schema.
//!
//! 우선순위 (09 §3):
//! 기본값 → `config.toml` → `[os.<os>]` → `local.toml` → 켜진 프로필 → 세션 덮어쓰기.
#![forbid(unsafe_code)]

mod dirs;
mod fileset;
mod history;
mod issue;
mod merge;
mod schema;
mod store;
mod tree;
mod validate;
mod watch;

pub use dirs::{CONFIG_DIR_ENV, Dirs, LOCATION_FILE, expand_tilde, resolve_config_dir};
pub use fileset::{FileSet, MAX_FILE_BYTES, RestorePoint, conflict_of, diff_lines, prune_points, read_set, valid_name};
pub use history::{BackupEntry, HistoryPolicy, atomic_write, list_backups, prune, write_new};
pub use issue::{ConfigError, ConfigIssue, IssueKind, Severity};
pub use merge::{Addr, MergeConflict, PlanItem, Seg, leaves, merge3, patch, plan, show};
pub use store::{
    COMMANDS_SECTION, ConfigChange, ConfigFile, ConfigStore, Explain, ExplainLayer, KEYMAP_SECTION, PROFILES_SECTION,
    ProfileLayer, RULES_SECTION, SUPPORTED_SCHEMA, Source, Target, parse_value_str,
};
pub use tree::levenshtein;
pub use watch::{ConfigWatcher, DEBOUNCE};
