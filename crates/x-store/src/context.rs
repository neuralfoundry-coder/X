//! 컨텍스트 엔진의 상태와 규칙 활동 기록 (specs/09 §8.8).

use std::collections::BTreeMap;

use rusqlite::params;
use serde_json::Value;

use crate::{StateDb, StoreError, now};

/// 규칙 활동 한 건. `detail`의 모양은 엔진이 정한다.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleActivity {
    pub id: i64,
    pub ts: i64,
    pub rule: String,
    pub event: String,
    pub failed: bool,
    pub detail: Value,
}

impl StateDb {
    pub fn context_set(&self, key: &str, value: &Value) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        if value.is_null() {
            conn.execute("DELETE FROM context_state WHERE key = ?1", params![key])?;
        } else {
            conn.execute(
                "INSERT OR REPLACE INTO context_state (key, value, updated_at) VALUES (?1, ?2, ?3)",
                params![key, value.to_string(), now()],
            )?;
        }
        Ok(())
    }

    /// 저장한 상태 전부. 읽지 못하는 항목은 뺀다.
    pub fn context_all(&self) -> BTreeMap<String, Value> {
        let conn = self.conn.lock();
        let read = || -> rusqlite::Result<Vec<(String, String)>> {
            conn.prepare("SELECT key, value FROM context_state")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        };
        let rows = read().unwrap_or_default();
        rows.into_iter().filter_map(|(k, v)| Some((k, serde_json::from_str(&v).ok()?))).collect()
    }

    /// 여러 건을 한 트랜잭션으로 쓴다.
    pub fn rule_activity_add(&self, rows: &[RuleActivity]) -> Result<(), StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for r in rows {
            tx.execute(
                "INSERT INTO rule_activity (ts, rule, event, failed, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![r.ts, r.rule, r.event, r.failed, r.detail.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// 최근 것부터. 규칙과 종류(`failed` 포함)로 거른다.
    pub fn rule_activity(&self, rule: Option<&str>, event: Option<&str>, limit: usize) -> Vec<RuleActivity> {
        let conn = self.conn.lock();
        let read = || -> rusqlite::Result<Vec<_>> {
            conn.prepare(
                "SELECT id, ts, rule, event, failed, detail FROM rule_activity
                 WHERE (?1 IS NULL OR rule = ?1)
                   AND (?2 IS NULL OR event = ?2 OR (?2 = 'failed' AND failed = 1))
                 ORDER BY id DESC LIMIT ?3",
            )?
            .query_map(params![rule, event, limit as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get::<_, String>(5)?))
            })?
            .collect()
        };
        read()
            .unwrap_or_default()
            .into_iter()
            .map(|(id, ts, rule, event, failed, detail)| RuleActivity {
                id,
                ts,
                rule,
                event,
                failed,
                detail: serde_json::from_str(&detail).unwrap_or(Value::Null),
            })
            .collect()
    }

    /// 규칙마다 마지막으로 실행한 시각.
    pub fn rule_last_runs(&self) -> BTreeMap<String, i64> {
        let conn = self.conn.lock();
        let read = || -> rusqlite::Result<Vec<_>> {
            conn.prepare(
                "SELECT rule, MAX(ts) FROM rule_activity WHERE event IN ('entered', 'fired', 'manual') GROUP BY rule",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
        };
        read().unwrap_or_default().into_iter().collect()
    }

    pub fn rule_activity_purge(&self, days: u32) -> usize {
        let before = now() - i64::from(days) * 86_400;
        self.conn.lock().execute("DELETE FROM rule_activity WHERE ts < ?1", params![before]).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_ctx_070_rule_activity_filters_and_purges() {
        let db = StateDb::open_in_memory().unwrap();
        let row = |ts, rule: &str, event: &str, failed| RuleActivity {
            id: 0,
            ts,
            rule: rule.into(),
            event: event.into(),
            failed,
            detail: serde_json::json!({ "k": 1 }),
        };
        let t = now();
        let rows =
            [row(t - 40 * 86_400, "a", "entered", false), row(t, "a", "skipped", false), row(t, "b", "fired", true)];
        db.rule_activity_add(&rows).unwrap();
        assert_eq!(db.rule_activity(None, None, 10).len(), 3);
        assert_eq!(db.rule_activity(Some("a"), Some("skipped"), 10).len(), 1);
        assert_eq!(db.rule_activity(None, Some("failed"), 10)[0].rule, "b");
        assert_eq!(db.rule_last_runs()["b"], t);
        assert_eq!(db.rule_activity_purge(30), 1);
    }

    #[test]
    fn context_state_roundtrip() {
        let db = StateDb::open_in_memory().unwrap();
        db.context_set("a", &serde_json::json!([1])).unwrap();
        db.context_set("b", &serde_json::json!(2)).unwrap();
        db.context_set("b", &Value::Null).unwrap();
        assert_eq!(db.context_all().into_iter().collect::<Vec<_>>(), [("a".to_string(), serde_json::json!([1]))]);
    }
}
