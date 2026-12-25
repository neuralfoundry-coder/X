//! 압축 모듈의 기록 (specs/04 §8.6): 아카이브 기억, 작업 저널, 최근 대상 폴더.

use rusqlite::{OptionalExtension, params};

use crate::{StateDb, StoreError};

/// 기억을 지우는 기준: 마지막 사용 후 1년, 최대 10,000행.
const MEMORY_DAYS: i64 = 365;
const MEMORY_ROWS: i64 = 10_000;
const RECENT: i64 = 5;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveMemoryRow {
    pub encoding: Option<String>,
    pub has_secret: bool,
    pub crashes: u32,
}

impl StateDb {
    pub fn archive_memory(&self, fingerprint: &str) -> Option<ArchiveMemoryRow> {
        let c = self.conn.lock();
        let r = c
            .query_row(
                "SELECT encoding, has_secret, crashes FROM archive_memory WHERE fingerprint = ?1",
                params![fingerprint],
                |r| Ok(ArchiveMemoryRow { encoding: r.get(0)?, has_secret: r.get(1)?, crashes: r.get(2)? }),
            )
            .optional()
            .ok()
            .flatten();
        if r.is_some() {
            let _ = c.execute(
                "UPDATE archive_memory SET used_at = ?2 WHERE fingerprint = ?1",
                params![fingerprint, x_core::unix_now()],
            );
        }
        r
    }

    /// 기억을 쓰고 오래된 것을 지운다. 지워진 행 중 암호가 있던 지문을 돌려준다(비밀 저장소에서도 지우도록).
    pub fn set_archive_memory(&self, fingerprint: &str, m: &ArchiveMemoryRow) -> Result<Vec<String>, StoreError> {
        self.set_archive_memory_at(fingerprint, m, x_core::unix_now())
    }

    fn set_archive_memory_at(&self, fp: &str, m: &ArchiveMemoryRow, now: i64) -> Result<Vec<String>, StoreError> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        if *m == ArchiveMemoryRow::default() {
            tx.execute("DELETE FROM archive_memory WHERE fingerprint = ?1", params![fp])?;
        } else {
            tx.execute(
                "INSERT OR REPLACE INTO archive_memory (fingerprint, encoding, has_secret, crashes, used_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![fp, m.encoding, m.has_secret, m.crashes, now],
            )?;
        }
        const OLD: &str = "used_at < ?1 OR fingerprint IN
            (SELECT fingerprint FROM archive_memory ORDER BY used_at DESC, fingerprint LIMIT -1 OFFSET ?2)";
        let args = params![now - MEMORY_DAYS * 86_400, MEMORY_ROWS];
        let gone = tx
            .prepare(&format!("SELECT fingerprint FROM archive_memory WHERE has_secret AND ({OLD})"))?
            .query_map(args, |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        tx.execute(&format!("DELETE FROM archive_memory WHERE {OLD}"), args)?;
        tx.commit()?;
        Ok(gone)
    }

    pub fn archive_journal_add(&self, id: &str, staging: &str) -> Result<(), StoreError> {
        self.conn.lock().execute(
            "INSERT OR REPLACE INTO archive_journal (id, staging, started_at) VALUES (?1, ?2, ?3)",
            params![id, staging, x_core::unix_now()],
        )?;
        Ok(())
    }

    pub fn archive_journal_remove(&self, id: &str) {
        let _ = self.conn.lock().execute("DELETE FROM archive_journal WHERE id = ?1", params![id]);
    }

    /// 끝나지 않은 작업들: (작업 ID, 스테이징 경로).
    pub fn archive_journal(&self) -> Vec<(String, String)> {
        let c = self.conn.lock();
        let read = || -> rusqlite::Result<Vec<_>> {
            c.prepare("SELECT id, staging FROM archive_journal ORDER BY started_at")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        };
        read().unwrap_or_default()
    }

    /// 최근 대상 폴더를 맨 앞에 넣고 5개만 남긴다 (FR-ARC-012).
    pub fn archive_recent_add(&self, path: &str) -> Result<(), StoreError> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        // 같은 초에 넣어도 순서가 남도록 가장 큰 값보다 크게 적는다.
        tx.execute(
            "INSERT OR REPLACE INTO archive_recent (path, used_at)
             VALUES (?1, max(?2, (SELECT ifnull(max(used_at), 0) + 1 FROM archive_recent)))",
            params![path, x_core::unix_now()],
        )?;
        tx.execute(
            "DELETE FROM archive_recent WHERE path NOT IN
                (SELECT path FROM archive_recent ORDER BY used_at DESC LIMIT ?1)",
            params![RECENT],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn archive_recent(&self) -> Vec<String> {
        let c = self.conn.lock();
        let read = || -> rusqlite::Result<Vec<_>> {
            c.prepare("SELECT path FROM archive_recent ORDER BY used_at DESC")?.query_map([], |r| r.get(0))?.collect()
        };
        read().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_arc_025_memory_is_kept_and_pruned() {
        let db = StateDb::open_in_memory().unwrap();
        let now = x_core::unix_now();
        let m = ArchiveMemoryRow { encoding: Some("cp949".into()), has_secret: true, crashes: 0 };
        assert!(db.set_archive_memory_at("old", &m, now - 400 * 86_400).unwrap().is_empty());
        assert_eq!(db.set_archive_memory("new", &m).unwrap(), ["old"]);
        assert_eq!(db.archive_memory("old"), None);
        assert_eq!(db.archive_memory("new"), Some(m));
        db.set_archive_memory("new", &ArchiveMemoryRow::default()).unwrap();
        assert_eq!(db.archive_memory("new"), None);
    }

    #[test]
    fn fr_arc_012_five_recent_folders() {
        let db = StateDb::open_in_memory().unwrap();
        for i in [1, 2, 3, 4, 5, 6, 3] {
            db.archive_recent_add(&format!("/{i}")).unwrap();
        }
        assert_eq!(db.archive_recent(), ["/3", "/6", "/5", "/4", "/2"]);
    }

    #[test]
    fn fr_arc_065_journal() {
        let db = StateDb::open_in_memory().unwrap();
        db.archive_journal_add("a", "/x/.x-partial-a").unwrap();
        assert_eq!(db.archive_journal(), [("a".to_string(), "/x/.x-partial-a".to_string())]);
        db.archive_journal_remove("a");
        assert!(db.archive_journal().is_empty());
    }
}
