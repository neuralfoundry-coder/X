//! 캡처 기록 (specs/08 §8.6). 암호화는 부르는 쪽이 한다: 여기서는 `*_enc`를 뜻 모를 바이트로 다룬다.

use std::path::Path;

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::{StateDb, StoreError};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptureRow {
    pub id: i64,
    /// 유닉스 초.
    pub created_at: i64,
    /// `image` | `video`
    pub kind: String,
    pub mode: String,
    pub app_id: String,
    pub app_name: String,
    pub w: u32,
    pub h: u32,
    pub scale: f64,
    /// 사용자가 보관으로 표시했다.
    pub kept: bool,
    /// 원본과 썸네일의 디스크 크기.
    pub bytes: u64,
    /// `blobs/` 아래 파일 이름.
    pub blob: Option<String>,
    pub thumb: Option<String>,
    pub title_enc: Option<Vec<u8>>,
    pub file_enc: Option<Vec<u8>>,
    pub doc_enc: Option<Vec<u8>>,
    /// `None`이면 아직 색인하지 않았다.
    pub text_enc: Option<Vec<u8>>,
    pub link_enc: Option<Vec<u8>>,
}

/// 암호화해 저장하는 열.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureColumn {
    File,
    Doc,
    Text,
    Link,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptureFilter {
    pub app_id: Option<String>,
    pub mode: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
}

const COLS: &str = "id, created_at, kind, mode, app_id, app_name, w, h, scale, kept, bytes, blob, thumb, title_enc, \
                    file_enc, doc_enc, text_enc, link_enc";

fn row(r: &Row<'_>) -> rusqlite::Result<CaptureRow> {
    Ok(CaptureRow {
        id: r.get(0)?,
        created_at: r.get(1)?,
        kind: r.get(2)?,
        mode: r.get(3)?,
        app_id: r.get(4)?,
        app_name: r.get(5)?,
        w: r.get(6)?,
        h: r.get(7)?,
        scale: r.get(8)?,
        kept: r.get(9)?,
        bytes: r.get::<_, i64>(10)?.max(0) as u64,
        blob: r.get(11)?,
        thumb: r.get(12)?,
        title_enc: r.get(13)?,
        file_enc: r.get(14)?,
        doc_enc: r.get(15)?,
        text_enc: r.get(16)?,
        link_enc: r.get(17)?,
    })
}

/// `state.db`에 붙는 별도 연결. 모듈이 로드된 동안만 연다.
pub struct CaptureStore {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for CaptureStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CaptureStore")
    }
}

impl CaptureStore {
    /// 스키마가 없으면 [`StateDb::open`]으로 마이그레이션한 뒤 연다.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let ready = path.exists()
            && Connection::open(path)?
                .query_row("SELECT 1 FROM sqlite_master WHERE name = 'captures'", [], |_| Ok(()))
                .optional()?
                .is_some();
        if !ready {
            drop(StateDb::open(path)?);
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // 지운 내용을 빈 페이지에 남기지 않는다 (FR-CAP-079).
        conn.pragma_update(None, "secure_delete", "ON")?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// `row.id`는 무시하고 새 ID를 돌려준다.
    pub fn insert(&self, c: &CaptureRow) -> Result<i64, StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO captures (created_at, kind, mode, app_id, app_name, w, h, scale, kept, bytes, blob, thumb,
             title_enc, file_enc, doc_enc, text_enc, link_enc)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
            params![
                c.created_at,
                c.kind,
                c.mode,
                c.app_id,
                c.app_name,
                c.w,
                c.h,
                c.scale,
                c.kept,
                c.bytes as i64,
                c.blob,
                c.thumb,
                c.title_enc,
                c.file_enc,
                c.doc_enc,
                c.text_enc,
                c.link_enc
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn get(&self, id: i64) -> Result<Option<CaptureRow>, StoreError> {
        Ok(self.conn.lock().query_row(&format!("SELECT {COLS} FROM captures WHERE id = ?1"), [id], row).optional()?)
    }

    /// 최근 것부터 하나씩 넘긴다. 콜백이 `false`를 돌려주면 멈춘다. 콜백 안에서 저장소를 부르지 않는다.
    pub fn scan(&self, f: &CaptureFilter, mut each: impl FnMut(CaptureRow) -> bool) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        let mut q = conn.prepare_cached(&format!(
            "SELECT {COLS} FROM captures
             WHERE (?1 IS NULL OR app_id = ?1) AND (?2 IS NULL OR mode = ?2)
               AND (?3 IS NULL OR created_at >= ?3) AND (?4 IS NULL OR created_at < ?4)
             ORDER BY created_at DESC, id DESC"
        ))?;
        let mut rows = q.query(params![f.app_id, f.mode, f.since, f.until])?;
        while let Some(r) = rows.next()? {
            if !each(row(r)?) {
                break;
            }
        }
        Ok(())
    }

    pub fn set_column(&self, id: i64, col: CaptureColumn, v: Option<&[u8]>) -> Result<(), StoreError> {
        let name = match col {
            CaptureColumn::File => "file_enc",
            CaptureColumn::Doc => "doc_enc",
            CaptureColumn::Text => "text_enc",
            CaptureColumn::Link => "link_enc",
        };
        self.conn.lock().execute(&format!("UPDATE captures SET {name} = ?2 WHERE id = ?1"), params![id, v])?;
        Ok(())
    }

    pub fn set_kept(&self, id: i64, kept: bool) -> Result<(), StoreError> {
        self.conn.lock().execute("UPDATE captures SET kept = ?2 WHERE id = ?1", params![id, kept])?;
        Ok(())
    }

    /// 원본을 다른 이미지로 바꾼다. 주석과 인식한 글자는 옛 원본의 것이라 함께 지운다.
    pub fn replace_image(&self, id: i64, c: &CaptureRow) -> Result<(), StoreError> {
        self.conn.lock().execute(
            "UPDATE captures SET w = ?2, h = ?3, bytes = ?4, blob = ?5, thumb = ?6, doc_enc = NULL, text_enc = NULL
             WHERE id = ?1",
            params![id, c.w, c.h, c.bytes as i64, c.blob, c.thumb],
        )?;
        Ok(())
    }

    /// 행을 지우고 지울 파일 이름을 돌려준다.
    pub fn delete(&self, ids: &[i64]) -> Result<Vec<String>, StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut files = Vec::new();
        for id in ids {
            let r: Option<(Option<String>, Option<String>)> = tx
                .query_row("SELECT blob, thumb FROM captures WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            if let Some((a, b)) = r {
                files.extend(a);
                files.extend(b);
                tx.execute("DELETE FROM captures WHERE id = ?1", [id])?;
            }
        }
        tx.commit()?;
        Ok(files)
    }

    /// 보존 규칙을 어긴 항목 (FR-CAP-078). 보관한 항목은 넣지 않지만 용량에는 센다.
    pub fn expired(&self, before: Option<i64>, max_bytes: u64) -> Result<Vec<i64>, StoreError> {
        let conn = self.conn.lock();
        let mut total: i64 = conn.query_row("SELECT COALESCE(SUM(bytes), 0) FROM captures", [], |r| r.get(0))?;
        let mut q =
            conn.prepare_cached("SELECT id, created_at, bytes FROM captures WHERE kept = 0 ORDER BY created_at, id")?;
        let mut out = Vec::new();
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let (id, at, bytes): (i64, i64, i64) = (r.get(0)?, r.get(1)?, r.get(2)?);
            if before.is_some_and(|b| at < b) || total > max_bytes as i64 {
                out.push(id);
                total -= bytes;
            } else {
                break;
            }
        }
        Ok(out)
    }

    /// 기록에 있는 앱 (ID, 이름).
    pub fn apps(&self) -> Result<Vec<(String, String)>, StoreError> {
        let conn = self.conn.lock();
        let mut q = conn.prepare_cached(
            "SELECT app_id, MAX(app_name) FROM captures WHERE app_id <> '' GROUP BY app_id ORDER BY 2",
        )?;
        let v = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        Ok(v)
    }

    /// 글자 색인이 없는 스크린샷, 최근 것부터.
    pub fn unindexed(&self, limit: u32) -> Result<Vec<i64>, StoreError> {
        let conn = self.conn.lock();
        let mut q = conn.prepare_cached(
            "SELECT id FROM captures WHERE text_enc IS NULL AND kind = 'image' ORDER BY id DESC LIMIT ?1",
        )?;
        let v = q.query_map([limit], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(v)
    }

    /// 어떤 행도 가리키지 않는 파일을 찾기 위한 전체 이름 목록.
    pub fn files(&self) -> Result<std::collections::HashSet<String>, StoreError> {
        let conn = self.conn.lock();
        let mut q = conn.prepare(
            "SELECT blob FROM captures WHERE blob IS NOT NULL UNION SELECT thumb FROM captures WHERE thumb IS NOT NULL",
        )?;
        let v = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(name: &str) -> (CaptureStore, std::path::PathBuf) {
        let d = std::env::temp_dir().join(format!("x-store-cap-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        (CaptureStore::open(&d.join("state.db")).unwrap(), d)
    }

    fn cap(at: i64, app: &str, bytes: u64) -> CaptureRow {
        CaptureRow {
            created_at: at,
            kind: "image".into(),
            mode: "area".into(),
            app_id: app.into(),
            app_name: app.to_uppercase(),
            w: 10,
            h: 20,
            scale: 2.0,
            bytes,
            blob: Some(format!("b{at}")),
            thumb: Some(format!("t{at}")),
            title_enc: Some(vec![1, 2]),
            ..Default::default()
        }
    }

    #[test]
    fn fr_cap_075_rows_roundtrip_and_filter() {
        let (s, d) = open("rows");
        let a = s.insert(&cap(100, "a", 5)).unwrap();
        let b = s.insert(&CaptureRow { mode: "window".into(), ..cap(200, "b", 5) }).unwrap();
        assert_eq!(s.get(a).unwrap().unwrap(), CaptureRow { id: a, ..cap(100, "a", 5) });
        let ids = |f: CaptureFilter| {
            let mut v = Vec::new();
            s.scan(&f, |r| {
                v.push(r.id);
                true
            })
            .unwrap();
            v
        };
        assert_eq!(ids(CaptureFilter::default()), [b, a]);
        assert_eq!(ids(CaptureFilter { app_id: Some("a".into()), ..Default::default() }), [a]);
        assert_eq!(ids(CaptureFilter { mode: Some("window".into()), ..Default::default() }), [b]);
        assert_eq!(ids(CaptureFilter { since: Some(150), ..Default::default() }), [b]);
        assert_eq!(ids(CaptureFilter { until: Some(150), ..Default::default() }), [a]);
        assert_eq!(s.apps().unwrap(), [("a".into(), "A".into()), ("b".into(), "B".into())]);
        assert_eq!(s.unindexed(9).unwrap(), [b, a]);
        s.set_column(b, CaptureColumn::Text, Some(b"x")).unwrap();
        assert_eq!(s.unindexed(9).unwrap(), [a]);
        // Windows는 열린 파일을 지우지 못한다.
        drop(s);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn fr_cap_078_oldest_go_first_and_kept_stay() {
        let (s, d) = open("keep");
        let ids: Vec<i64> = (1..=5).map(|i| s.insert(&cap(i * 100, "a", 10)).unwrap()).collect();
        s.set_kept(ids[0], true).unwrap();
        assert_eq!(s.expired(Some(250), 1000).unwrap(), [ids[1]]);
        assert_eq!(s.expired(None, 30).unwrap(), [ids[1], ids[2]], "보관한 것도 용량에는 센다");
        assert_eq!(s.expired(None, 50).unwrap(), Vec::<i64>::new());
        assert_eq!(s.delete(&[ids[1], 999]).unwrap(), ["b200", "t200"]);
        assert_eq!(s.files().unwrap().len(), 8);
        // Windows는 열린 파일을 지우지 못한다.
        drop(s);
        std::fs::remove_dir_all(d).unwrap();
    }
}
