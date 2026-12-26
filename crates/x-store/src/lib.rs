//! `state.db` (09 §6.1): 복구 장부, 모듈 상태, 활동 기록.
//!
//! SQLite, WAL 모드. 번호 붙은 마이그레이션을 시작 시 적용하고(적용 전 파일 복사),
//! 무결성 검사에 실패하면 `.corrupt-<시각>`으로 옮기고 새로 만든다.
//! 사용 빈도(frecency) 같은 학습 데이터는 모듈이 `module_state`에 둔다.
#![forbid(unsafe_code)]

mod archive;

pub use archive::ArchiveMemoryRow;
pub mod captures;
mod context;
mod input;
mod monitor;

pub use context::RuleActivity;

use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use x_core::store::{Ledger, LedgerEntry, StateStore};

/// 번호 붙은 마이그레이션. `user_version`이 i면 `MIGRATIONS[i..]`를 적용한다. 순서를 바꾸거나 지우지 않는다.
const MIGRATIONS: &[&str] = &[
    // 1
    "CREATE TABLE recovery_ledger (
        module TEXT NOT NULL,
        kind TEXT NOT NULL,
        original TEXT NOT NULL,
        applied_at INTEGER NOT NULL,
        PRIMARY KEY (module, kind)
     );
     CREATE TABLE module_state (
        module TEXT NOT NULL,
        key TEXT NOT NULL,
        value TEXT NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (module, key)
     );
     CREATE TABLE activity (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        ts INTEGER NOT NULL,
        command TEXT NOT NULL,
        origin TEXT NOT NULL,
        status TEXT NOT NULL,
        message TEXT
     );
     CREATE INDEX activity_ts ON activity (ts);",
    // 2: 미리 허용한 호출 (specs/10 §8.6). 기기별이며 동기화하지 않는다.
    "CREATE TABLE trust (
        kind TEXT NOT NULL,
        source TEXT NOT NULL,
        command TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (kind, source, command)
     );",
    // 3: 지표 기록, 배터리 건강, 영수증
    include_str!("../migrations/003_monitor.sql"),
    // 4: 활동 기록, 규칙 상태
    include_str!("../migrations/004_context.sql"),
    // 5: 캡처 기록
    include_str!("../migrations/005_capture.sql"),
    // 6: 메뉴바 항목
    include_str!("../migrations/006_menubar.sql"),
    // 7: 압축 기록
    include_str!("../migrations/007_archive.sql"),
    // 8: 스니펫, 퀵링크 사용 기록
    include_str!("../migrations/008_launcher.sql"),
    // 9: 장치
    include_str!("../migrations/009_input.sql"),
    // 10: 배치, 구역
    include_str!("../migrations/010_window.sql"),
    // 11: 커맨드·설정
    include_str!("../migrations/011_command.sql"),
];

/// 현재 코드가 아는 스키마 버전.
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// 열 때 일어난 일. 사용자에게 알릴 거리 (09 §6.1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenReport {
    /// 무결성 검사 실패로 옮겨 둔 손상 파일.
    pub corrupt_moved_to: Option<PathBuf>,
    /// 마이그레이션 전 복사본과 원래 버전.
    pub migrated: Option<(i64, PathBuf)>,
    /// 파일이 코드보다 새 스키마다 (아는 테이블만 쓴다).
    pub newer_schema: Option<i64>,
}

/// 활동 기록 한 줄 (specs/10 §8.6). 인자 값이나 내용은 넣지 않는다.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityRecord {
    /// 유닉스 초.
    pub ts: i64,
    pub command: String,
    /// `Origin::label()`.
    pub origin: String,
    /// `done` | `failed` | `cancelled` 등.
    pub status: String,
    pub message: Option<String>,
}

/// 활동 기록 저장소.
pub trait ActivityLog: Send + Sync {
    fn record(&self, r: ActivityRecord) -> Result<(), String>;
    /// 최근 것부터 `n`개.
    fn recent(&self, n: usize) -> Vec<ActivityRecord>;
    /// `days`일보다 오래된 줄을 지우고 지운 개수를 돌려준다. `0`은 제한 없음(아무것도 지우지 않음).
    fn purge_older_than(&self, days: u32) -> usize;
}

/// `state.db`. 스레드 안전 (`Mutex<Connection>`). 호출은 블로킹이므로 비동기 문맥에서는 블로킹 풀에서 부른다.
pub struct StateDb {
    conn: Mutex<Connection>,
    path: Option<PathBuf>,
    report: OpenReport,
}

impl std::fmt::Debug for StateDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateDb").field("path", &self.path).field("report", &self.report).finish_non_exhaustive()
    }
}

fn now() -> i64 {
    x_core::unix_now()
}

fn integrity_ok(conn: &Connection) -> bool {
    conn.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0)).map(|s| s == "ok").unwrap_or(false)
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

impl StateDb {
    /// 파일을 연다 (없으면 만든다). 손상됐으면 옮기고 새로 만든다.
    pub fn open(path: impl AsRef<Path>) -> Result<StateDb, StoreError> {
        let path = path.as_ref().to_path_buf();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut report = OpenReport::default();
        let existed = path.exists();
        let mut conn = Connection::open(&path)?;
        if existed && !integrity_ok(&conn) {
            drop(conn);
            let moved = sidecar(&path, &format!(".corrupt-{}", now()));
            std::fs::rename(&path, &moved)?;
            for s in ["-wal", "-shm"] {
                let p = sidecar(&path, s);
                if p.exists() {
                    let _ = std::fs::rename(&p, sidecar(&moved, s));
                }
            }
            tracing::warn!("state.db 무결성 검사 실패: 옮기고 새로 만듦");
            report.corrupt_moved_to = Some(moved);
            conn = Connection::open(&path)?;
        }
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Self::migrate(&mut conn, Some(&path), &mut report)?;
        Ok(StateDb { conn: Mutex::new(conn), path: Some(path), report })
    }

    /// 메모리 DB (테스트).
    pub fn open_in_memory() -> Result<StateDb, StoreError> {
        let mut conn = Connection::open_in_memory()?;
        let mut report = OpenReport::default();
        Self::migrate(&mut conn, None, &mut report)?;
        Ok(StateDb { conn: Mutex::new(conn), path: None, report })
    }

    fn migrate(conn: &mut Connection, path: Option<&Path>, report: &mut OpenReport) -> Result<(), StoreError> {
        let ver: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if ver > SCHEMA_VERSION {
            tracing::warn!(found = ver, known = SCHEMA_VERSION, "state.db가 더 새 스키마");
            report.newer_schema = Some(ver);
            return Ok(());
        }
        if ver == SCHEMA_VERSION {
            return Ok(());
        }
        if ver > 0
            && let Some(p) = path
        {
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
            let bak = sidecar(p, &format!(".bak-v{ver}"));
            std::fs::copy(p, &bak)?;
            report.migrated = Some((ver, bak));
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(ver as usize) {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", (i + 1) as i64)?;
            tx.commit()?;
        }
        Ok(())
    }

    pub fn report(&self) -> &OpenReport {
        &self.report
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// 파일을 놓고, 그 뒤의 기록은 메모리에만 둔다. Windows는 열린 파일을 지우지 못한다 (FR-SET-112).
    pub fn detach(&self) -> Result<(), StoreError> {
        let mut conn = Connection::open_in_memory()?;
        Self::migrate(&mut conn, None, &mut OpenReport::default())?;
        *self.conn.lock() = conn;
        Ok(())
    }

    /// 지금 무결성 검사를 한다.
    pub fn integrity_check(&self) -> bool {
        integrity_ok(&self.conn.lock())
    }

    /// 기준 시각(유닉스 초)보다 오래된 활동 기록을 지운다.
    pub fn purge_activity_before(&self, ts: i64) -> usize {
        self.conn.lock().execute("DELETE FROM activity WHERE ts < ?1", params![ts]).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "활동 기록 정리 실패");
            0
        })
    }

    /// 미리 허용한 호출을 기록한다.
    pub fn trust_add(&self, kind: &str, source: &str, command: &str) -> Result<(), StoreError> {
        self.conn.lock().execute(
            "INSERT OR REPLACE INTO trust (kind, source, command, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![kind, source, command, now()],
        )?;
        Ok(())
    }

    /// 읽지 못하면 허용하지 않은 것으로 본다.
    pub fn trusted(&self, kind: &str, source: &str, command: &str) -> bool {
        self.conn
            .lock()
            .query_row(
                "SELECT 1 FROM trust WHERE kind = ?1 AND source = ?2 AND command = ?3",
                params![kind, source, command],
                |_| Ok(()),
            )
            .is_ok()
    }

    pub fn trust_remove(&self, kind: &str, source: &str, command: &str) -> bool {
        self.conn
            .lock()
            .execute(
                "DELETE FROM trust WHERE kind = ?1 AND source = ?2 AND command = ?3",
                params![kind, source, command],
            )
            .is_ok_and(|n| n > 0)
    }

    /// 허용 목록: (종류, 출처, 커맨드).
    pub fn trust_list(&self) -> Vec<(String, String, String)> {
        let conn = self.conn.lock();
        let read = || -> rusqlite::Result<Vec<_>> {
            conn.prepare("SELECT kind, source, command FROM trust ORDER BY kind, source, command")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect()
        };
        read().unwrap_or_default()
    }

    /// 모듈의 상태를 모두 지운다 ("모든 데이터 지우기"·모듈 초기화).
    pub fn clear_module_state(&self, module: &str) -> usize {
        self.conn.lock().execute("DELETE FROM module_state WHERE module = ?1", params![module]).unwrap_or(0)
    }

    /// 활동 기록을 모두 지운다 ("사용 기록 지우기").
    pub fn clear_activity(&self) -> usize {
        self.conn.lock().execute("DELETE FROM activity", []).unwrap_or(0)
    }

    fn ledger_rows(&self, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Vec<LedgerEntry> {
        let conn = self.conn.lock();
        let run = || -> rusqlite::Result<Vec<LedgerEntry>> {
            let mut st = conn.prepare(sql)?;
            let rows = st.query_map(p, |r| {
                let original: String = r.get(2)?;
                Ok(LedgerEntry {
                    module: r.get(0)?,
                    kind: r.get(1)?,
                    original: serde_json::from_str(&original).unwrap_or(Value::Null),
                    applied_at: r.get(3)?,
                })
            })?;
            rows.collect()
        };
        run().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "복구 장부 읽기 실패");
            Vec::new()
        })
    }
}

impl Ledger for StateDb {
    fn record(&self, module: &str, kind: &str, original: Value) -> Result<(), String> {
        let json = serde_json::to_string(&original).map_err(|e| e.to_string())?;
        self.conn
            .lock()
            .execute(
                "INSERT OR IGNORE INTO recovery_ledger (module, kind, original, applied_at) VALUES (?1, ?2, ?3, ?4)",
                params![module, kind, json, now()],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn entries(&self, module: &str) -> Vec<LedgerEntry> {
        self.ledger_rows(
            "SELECT module, kind, original, applied_at FROM recovery_ledger WHERE module = ?1 ORDER BY kind",
            &[&module],
        )
    }

    fn all(&self) -> Vec<LedgerEntry> {
        self.ledger_rows("SELECT module, kind, original, applied_at FROM recovery_ledger ORDER BY module, kind", &[])
    }

    fn clear(&self, module: &str, kind: &str) {
        if let Err(e) = self
            .conn
            .lock()
            .execute("DELETE FROM recovery_ledger WHERE module = ?1 AND kind = ?2", params![module, kind])
        {
            tracing::warn!(error = %e, "복구 장부 지우기 실패");
        }
    }
}

impl StateStore for StateDb {
    fn log_activity(&self, what: &str, origin: &str, status: &str, message: Option<&str>) {
        let _ = ActivityLog::record(
            self,
            ActivityRecord {
                ts: now(),
                command: what.into(),
                origin: origin.into(),
                status: status.into(),
                message: message.map(String::from),
            },
        );
    }
    fn metrics(&self) -> Option<&dyn x_core::metrics::MetricStore> {
        Some(self)
    }
    fn input_devices(&self) -> Option<&dyn x_core::input_store::InputDeviceStore> {
        Some(self)
    }

    fn get(&self, module: &str, key: &str) -> Option<Value> {
        let s: Option<String> = self
            .conn
            .lock()
            .query_row("SELECT value FROM module_state WHERE module = ?1 AND key = ?2", params![module, key], |r| {
                r.get(0)
            })
            .optional()
            .ok()
            .flatten();
        s.and_then(|s| serde_json::from_str(&s).ok())
    }

    fn set(&self, module: &str, key: &str, value: Value) {
        let Ok(json) = serde_json::to_string(&value) else { return };
        if let Err(e) = self.conn.lock().execute(
            "INSERT INTO module_state (module, key, value, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (module, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![module, key, json, now()],
        ) {
            tracing::warn!(error = %e, "모듈 상태 쓰기 실패");
        }
    }

    fn remove(&self, module: &str, key: &str) {
        let _ =
            self.conn.lock().execute("DELETE FROM module_state WHERE module = ?1 AND key = ?2", params![module, key]);
    }
}

impl ActivityLog for StateDb {
    fn record(&self, r: ActivityRecord) -> Result<(), String> {
        self.conn
            .lock()
            .execute(
                "INSERT INTO activity (ts, command, origin, status, message) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![r.ts, r.command, r.origin, r.status, r.message],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn recent(&self, n: usize) -> Vec<ActivityRecord> {
        let conn = self.conn.lock();
        let run = || -> rusqlite::Result<Vec<ActivityRecord>> {
            let mut st = conn.prepare(
                "SELECT ts, command, origin, status, message FROM activity ORDER BY ts DESC, id DESC LIMIT ?1",
            )?;
            let rows = st.query_map(params![n as i64], |r| {
                Ok(ActivityRecord {
                    ts: r.get(0)?,
                    command: r.get(1)?,
                    origin: r.get(2)?,
                    status: r.get(3)?,
                    message: r.get(4)?,
                })
            })?;
            rows.collect()
        };
        run().unwrap_or_default()
    }

    fn purge_older_than(&self, days: u32) -> usize {
        if days == 0 {
            return 0;
        }
        self.purge_activity_before(now() - i64::from(days) * 86_400)
    }
}
