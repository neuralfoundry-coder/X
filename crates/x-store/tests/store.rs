//! 09 §6.1 state.db.

use serde_json::json;
use x_core::store::{Ledger, StateStore};
use x_store::*;

#[test]
fn ledger_keeps_first_original_and_survives_reopen() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("data/state.db");
    {
        let db = StateDb::open(&p).unwrap();
        Ledger::record(&db, "input", "pointer", json!(0.3)).unwrap();
        Ledger::record(&db, "input", "pointer", json!(0.9)).unwrap();
        Ledger::record(&db, "power", "charge_limit", json!({"limit": 100})).unwrap();
        assert_eq!(db.entries("input").len(), 1);
        assert_eq!(db.entries("input")[0].original, json!(0.3));
    }
    let db = StateDb::open(&p).unwrap();
    assert_eq!(db.report(), &OpenReport::default());
    let all = db.all();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].module, "input");
    assert_eq!(all[0].original, json!(0.3));
    assert_eq!(all[1].original, json!({"limit": 100}));
    db.clear("input", "pointer");
    assert!(db.entries("input").is_empty());
    Ledger::record(&db, "input", "pointer", json!(0.5)).unwrap();
    assert_eq!(db.entries("input")[0].original, json!(0.5), "지운 뒤에는 새 원래 값");
}

#[test]
fn module_state_round_trip() {
    let db = StateDb::open_in_memory().unwrap();
    assert_eq!(db.get("launcher", "frecency"), None);
    db.set("launcher", "frecency", json!({"a": 3}));
    db.set("launcher", "frecency", json!({"a": 4}));
    assert_eq!(db.get("launcher", "frecency"), Some(json!({"a": 4})));
    db.remove("launcher", "frecency");
    assert_eq!(db.get("launcher", "frecency"), None);
}

#[test]
fn activity_recent_and_purge() {
    let db = StateDb::open_in_memory().unwrap();
    let now = x_core::unix_now();
    for (i, age_days) in [40i64, 31, 2, 0].iter().enumerate() {
        ActivityLog::record(
            &db,
            ActivityRecord {
                ts: now - age_days * 86_400,
                command: format!("power.awake.cmd{i}"),
                origin: "cli".into(),
                status: "done".into(),
                message: None,
            },
        )
        .unwrap();
    }
    let r = db.recent(10);
    assert_eq!(r.len(), 4);
    assert_eq!(r[0].command, "power.awake.cmd3", "최근 것부터");
    assert_eq!(db.purge_older_than(0), 0, "0은 제한 없음");
    assert_eq!(db.purge_older_than(30), 2);
    assert_eq!(db.recent(10).len(), 2);
}

#[test]
fn corrupt_db_is_moved_and_recreated() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("state.db");
    std::fs::write(&p, b"this is definitely not a sqlite database, just garbage bytes ......").unwrap();
    let db = StateDb::open(&p).unwrap();
    let moved = db.report().corrupt_moved_to.clone().expect("손상 파일을 옮겨야 함");
    assert!(moved.file_name().unwrap().to_string_lossy().starts_with("state.db.corrupt-"));
    assert!(moved.exists());
    Ledger::record(&db, "m", "k", json!(1)).unwrap();
    assert!(db.integrity_check());
    assert_eq!(db.all().len(), 1);
}

#[test]
fn wal_mode_and_schema_version() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("state.db");
    drop(StateDb::open(&p).unwrap());
    let c = rusqlite::Connection::open(&p).unwrap();
    let mode: String = c.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert_eq!(mode, "wal");
    let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, SCHEMA_VERSION);
}
