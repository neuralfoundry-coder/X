//! 클립보드 히스토리 저장소 (FR-LAU-070–081, §8.5, §12).
//!
//! - `<data_dir>/clipboard.db`(SQLite). 본문은 항목마다 AES-256-GCM으로 암호화해 `nonce‖ciphertext`로 둔다.
//! - 키(32바이트)는 PAL `Secrets`의 `clipboard.key`. 없으면 만든다.
//! - 메타데이터(종류, 시각, 고정, 출처 앱, 크기, 해시)는 평문이다. 해시는 키로 묶은 SHA-256이라
//!   저장소만으로는 내용을 추측해 맞춰 볼 수 없다.
//! - 최근 200개(와 고정 항목)의 앞 200자만 메모리에 둔다. 본문 검색은 이 캐시에서만 한다.
//! - 로그에 내용을 남기지 않는다.

use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x_pal::{ClipContent, PalResult, Secrets};

use crate::config::ClipboardCfg;

pub const SECRET_KEY: &str = "clipboard.key";
pub const CACHE_LEN: usize = 200;
const PREVIEW_CHARS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipKind {
    Text,
    Image,
    Files,
    Color,
}

impl ClipKind {
    fn as_str(self) -> &'static str {
        match self {
            ClipKind::Text => "text",
            ClipKind::Image => "image",
            ClipKind::Files => "files",
            ClipKind::Color => "color",
        }
    }
    fn parse(s: &str) -> Self {
        match s {
            "image" => ClipKind::Image,
            "files" => ClipKind::Files,
            "color" => ClipKind::Color,
            _ => ClipKind::Text,
        }
    }
    pub fn of(c: &ClipContent) -> Option<Self> {
        if c.color.is_some() {
            Some(ClipKind::Color)
        } else if c.image_png.is_some() {
            Some(ClipKind::Image)
        } else if !c.files.is_empty() {
            Some(ClipKind::Files)
        } else if c.text.as_deref().is_some_and(|t| !t.is_empty()) {
            Some(ClipKind::Text)
        } else {
            None
        }
    }
}

/// 메모리 캐시의 한 줄.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipMeta {
    pub id: i64,
    pub kind: ClipKind,
    pub created: i64,
    pub last_used: i64,
    pub pinned: bool,
    pub source_app: Option<String>,
    pub size: u64,
    /// 앞 200자 (복호화한 값, 메모리에만).
    pub preview: String,
    /// 크기 초과로 본문을 저장하지 않음 (FR-LAU-080).
    pub oversize: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inserted {
    New(i64),
    /// 같은 내용이 있어 맨 위로 올렸다 (FR-LAU-070).
    Bumped(i64),
    /// 기록할 내용이 없다.
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClearRange {
    Hour,
    Today,
    All,
}

impl ClearRange {
    pub fn parse(s: Option<&str>) -> Self {
        match s {
            Some("hour") => ClearRange::Hour,
            Some("today") => ClearRange::Today,
            _ => ClearRange::All,
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Body {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    color: Option<String>,
}

/// 비밀 저장소에서 키를 읽고, 없으면 만들어 넣는다. 읽기 실패는 "잠김"이다 (§11).
pub fn load_or_create_key(secrets: &dyn Secrets) -> PalResult<[u8; 32]> {
    if let Some(k) = secrets.get(SECRET_KEY)? {
        if k.len() == 32 {
            let mut out = [0u8; 32];
            out.copy_from_slice(&k);
            return Ok(out);
        }
        return Err(x_pal::PalError::Os("bad key length".into()));
    }
    let key: [u8; 32] = rand::random();
    secrets.set(SECRET_KEY, &key)?;
    Ok(key)
}

pub struct ClipStore {
    conn: Mutex<Connection>,
    cipher: Aes256Gcm,
    hash_key: [u8; 32],
    cache: Mutex<Vec<ClipMeta>>,
}

impl std::fmt::Debug for ClipStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipStore").field("cached", &self.cache.lock().len()).finish_non_exhaustive()
    }
}

fn db_err(e: rusqlite::Error) -> String {
    format!("clipboard db: {e}")
}

impl ClipStore {
    pub fn open(path: &Path, key: [u8; 32]) -> Result<Self, String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let conn = Connection::open(path).map_err(db_err)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS items (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL,
                created INTEGER NOT NULL,
                last_used INTEGER NOT NULL,
                seq INTEGER NOT NULL DEFAULT 0,
                pinned INTEGER NOT NULL DEFAULT 0,
                source_app TEXT,
                size INTEGER NOT NULL,
                hash BLOB NOT NULL UNIQUE,
                oversize INTEGER NOT NULL DEFAULT 0,
                payload BLOB
            );
            CREATE INDEX IF NOT EXISTS items_last_used ON items(last_used);
            CREATE INDEX IF NOT EXISTS items_seq ON items(seq);",
        )
        .map_err(db_err)?;
        let mut hk = Sha256::new();
        hk.update(key);
        hk.update(b"x.clipboard.hash.v1");
        let store = Self {
            conn: Mutex::new(conn),
            cipher: Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key)),
            hash_key: hk.finalize().into(),
            cache: Mutex::new(Vec::new()),
        };
        store.reload_cache()?;
        Ok(store)
    }

    fn hash(&self, kind: ClipKind, c: &ClipContent) -> Vec<u8> {
        let mut h = Sha256::new();
        h.update(self.hash_key);
        h.update(kind.as_str().as_bytes());
        if let Some(t) = &c.text {
            h.update(b"t");
            h.update(t.as_bytes());
        }
        for f in &c.files {
            h.update(b"f");
            h.update(f.as_bytes());
        }
        if let Some(col) = &c.color {
            h.update(b"c");
            h.update(col.as_bytes());
        }
        if let Some(img) = &c.image_png {
            h.update(b"i");
            h.update(img);
        }
        h.finalize().to_vec()
    }

    fn encrypt(&self, plain: &[u8], aad: &[u8]) -> Result<Vec<u8>, String> {
        let nonce: [u8; 12] = rand::random();
        let ct = self
            .cipher
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: plain, aad })
            .map_err(|_| "encrypt failed".to_string())?;
        let mut out = Vec::with_capacity(12 + ct.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    fn decrypt(&self, blob: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
        if blob.len() < 12 + 16 {
            return None;
        }
        let (n, ct) = blob.split_at(12);
        self.cipher.decrypt(Nonce::from_slice(n), Payload { msg: ct, aad }).ok()
    }

    /// 본문 직렬화: [u32 BE 길이][JSON 본문][PNG 바이트].
    fn encode(c: &ClipContent) -> Vec<u8> {
        let body = Body { text: c.text.clone(), files: c.files.clone(), color: c.color.clone() };
        let json = serde_json::to_vec(&body).unwrap_or_default();
        let mut out = Vec::with_capacity(4 + json.len() + c.image_png.as_ref().map_or(0, Vec::len));
        out.extend_from_slice(&(json.len() as u32).to_be_bytes());
        out.extend_from_slice(&json);
        if let Some(img) = &c.image_png {
            out.extend_from_slice(img);
        }
        out
    }

    fn decode(bytes: &[u8]) -> Option<ClipContent> {
        let len = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
        let json = bytes.get(4..4 + len)?;
        let body: Body = serde_json::from_slice(json).ok()?;
        let rest = &bytes[4 + len..];
        Some(ClipContent {
            text: body.text,
            files: body.files,
            color: body.color,
            image_png: (!rest.is_empty()).then(|| rest.to_vec()),
            ..Default::default()
        })
    }

    fn preview_of(c: &ClipContent) -> String {
        let s = if let Some(col) = &c.color {
            col.clone()
        } else if let Some(t) = &c.text {
            t.clone()
        } else if !c.files.is_empty() {
            c.files.iter().map(|f| f.rsplit('/').next().unwrap_or(f)).collect::<Vec<_>>().join(", ")
        } else {
            String::new()
        };
        s.chars().take(PREVIEW_CHARS).collect()
    }

    fn size_of(c: &ClipContent) -> u64 {
        (c.text.as_ref().map_or(0, String::len)
            + c.image_png.as_ref().map_or(0, Vec::len)
            + c.files.iter().map(String::len).sum::<usize>()
            + c.color.as_ref().map_or(0, String::len)) as u64
    }

    /// 기록한다. 같은 내용은 맨 위로 올린다. 크기 상한을 넘으면 본문 없이 표식만 남긴다.
    pub fn insert(&self, c: &ClipContent, now: i64, cfg: &ClipboardCfg) -> Result<Inserted, String> {
        let Some(kind) = ClipKind::of(c) else { return Ok(Inserted::Empty) };
        let hash = self.hash(kind, c);
        let size = Self::size_of(c);
        let conn = self.conn.lock();
        let existing: Option<i64> = conn
            .query_row("SELECT id FROM items WHERE hash = ?1", params![hash], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        if let Some(id) = existing {
            conn.execute(
                "UPDATE items SET last_used = ?1, source_app = COALESCE(?2, source_app),
                 seq = (SELECT COALESCE(MAX(seq), 0) + 1 FROM items) WHERE id = ?3",
                params![now, c.source_app, id],
            )
            .map_err(db_err)?;
            drop(conn);
            let mut cache = self.cache.lock();
            if let Some(pos) = cache.iter().position(|m| m.id == id) {
                let mut m = cache.remove(pos);
                m.last_used = now;
                cache.insert(0, m);
            }
            drop(cache);
            if !self.cache.lock().iter().any(|m| m.id == id) {
                self.reload_cache()?;
            }
            return Ok(Inserted::Bumped(id));
        }
        let oversize = match kind {
            ClipKind::Image => size > cfg.max_image_bytes(),
            _ => c.text.as_ref().map_or(0, String::len) as u64 > cfg.max_text_bytes(),
        };
        let payload = if oversize { None } else { Some(self.encrypt(&Self::encode(c), &hash)?) };
        conn.execute(
            "INSERT INTO items (kind, created, last_used, pinned, source_app, size, hash, oversize, payload, seq)
             VALUES (?1, ?2, ?2, 0, ?3, ?4, ?5, ?6, ?7, (SELECT COALESCE(MAX(seq), 0) + 1 FROM items))",
            params![kind.as_str(), now, c.source_app, size as i64, hash, oversize as i64, payload],
        )
        .map_err(db_err)?;
        let id = conn.last_insert_rowid();
        drop(conn);
        let meta = ClipMeta {
            id,
            kind,
            created: now,
            last_used: now,
            pinned: false,
            source_app: c.source_app.clone(),
            size,
            preview: if oversize { String::new() } else { Self::preview_of(c) },
            oversize,
        };
        let mut cache = self.cache.lock();
        cache.insert(0, meta);
        Self::trim_cache(&mut cache);
        drop(cache);
        self.enforce_total(cfg.max_total_bytes())?;
        Ok(Inserted::New(id))
    }

    fn trim_cache(cache: &mut Vec<ClipMeta>) {
        let mut unpinned = 0;
        cache.retain(|m| {
            if m.pinned {
                true
            } else {
                unpinned += 1;
                unpinned <= CACHE_LEN
            }
        });
    }

    /// 전체 용량 상한: 고정하지 않은 오래된 항목부터 지운다 (FR-LAU-080).
    fn enforce_total(&self, max_total: u64) -> Result<(), String> {
        let conn = self.conn.lock();
        let total: i64 = conn
            .query_row("SELECT COALESCE(SUM(size), 0) FROM items WHERE oversize = 0", [], |r| r.get(0))
            .map_err(db_err)?;
        if (total as u64) <= max_total {
            return Ok(());
        }
        let mut excess = total as u64 - max_total;
        let mut stmt = conn
            .prepare("SELECT id, size FROM items WHERE pinned = 0 ORDER BY seq ASC, id ASC")
            .map_err(db_err)?;
        let rows: Vec<(i64, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(db_err)?
            .filter_map(Result::ok)
            .collect();
        drop(stmt);
        let mut removed = Vec::new();
        for (id, size) in rows {
            if excess == 0 {
                break;
            }
            conn.execute("DELETE FROM items WHERE id = ?1", params![id]).map_err(db_err)?;
            removed.push(id);
            excess = excess.saturating_sub(size as u64);
        }
        drop(conn);
        self.cache.lock().retain(|m| !removed.contains(&m.id));
        Ok(())
    }

    /// 보존 기간 정리 (FR-LAU-077). 고정 항목은 제외.
    pub fn prune(&self, now: i64, retention_days: u32) -> Result<usize, String> {
        let cutoff = now - retention_days as i64 * 86_400;
        let n = self
            .conn
            .lock()
            .execute("DELETE FROM items WHERE pinned = 0 AND last_used < ?1", params![cutoff])
            .map_err(db_err)?;
        if n > 0 {
            self.reload_cache()?;
        }
        Ok(n)
    }

    pub fn reload_cache(&self) -> Result<(), String> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, kind, created, last_used, pinned, source_app, size, oversize, payload, hash FROM items
                 WHERE pinned = 1 OR id IN (SELECT id FROM items WHERE pinned = 0 ORDER BY seq DESC, id DESC LIMIT ?1)
                 ORDER BY seq DESC, id DESC",
            )
            .map_err(db_err)?;
        type Row = (i64, String, i64, i64, bool, Option<String>, i64, bool, Option<Vec<u8>>, Vec<u8>);
        let rows: Vec<Row> = stmt
            .query_map(params![CACHE_LEN as i64], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            })
            .map_err(db_err)?
            .filter_map(Result::ok)
            .collect();
        drop(stmt);
        drop(conn);
        let metas = rows
            .into_iter()
            .map(|(id, kind, created, last_used, pinned, source_app, size, oversize, payload, hash)| {
                let preview = payload
                    .and_then(|p| self.decrypt(&p, &hash))
                    .and_then(|b| Self::decode(&b))
                    .map(|c| Self::preview_of(&c))
                    .unwrap_or_default();
                ClipMeta {
                    id,
                    kind: ClipKind::parse(&kind),
                    created,
                    last_used,
                    pinned,
                    source_app,
                    size: size as u64,
                    preview,
                    oversize,
                }
            })
            .collect();
        *self.cache.lock() = metas;
        Ok(())
    }

    /// 본문 전체를 복호화해 읽는다.
    pub fn get(&self, id: i64) -> Option<ClipContent> {
        let (payload, hash): (Option<Vec<u8>>, Vec<u8>) = self
            .conn
            .lock()
            .query_row("SELECT payload, hash FROM items WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()??;
        let bytes = self.decrypt(&payload?, &hash)?;
        Self::decode(&bytes)
    }

    pub fn meta(&self, id: i64) -> Option<ClipMeta> {
        self.cache.lock().iter().find(|m| m.id == id).cloned()
    }

    pub fn touch(&self, id: i64, now: i64) {
        let _ = self.conn.lock().execute(
            "UPDATE items SET last_used = ?1, seq = (SELECT COALESCE(MAX(seq), 0) + 1 FROM items) WHERE id = ?2",
            params![now, id],
        );
        let mut cache = self.cache.lock();
        if let Some(pos) = cache.iter().position(|m| m.id == id) {
            let mut m = cache.remove(pos);
            m.last_used = now;
            cache.insert(0, m);
        }
    }

    pub fn set_pinned(&self, id: i64, pinned: bool) -> Result<(), String> {
        self.conn
            .lock()
            .execute("UPDATE items SET pinned = ?1 WHERE id = ?2", params![pinned, id])
            .map_err(db_err)?;
        if let Some(m) = self.cache.lock().iter_mut().find(|m| m.id == id) {
            m.pinned = pinned;
        }
        Ok(())
    }

    pub fn delete(&self, id: i64) -> Result<(), String> {
        self.conn.lock().execute("DELETE FROM items WHERE id = ?1", params![id]).map_err(db_err)?;
        self.cache.lock().retain(|m| m.id != id);
        Ok(())
    }

    /// 기간별·전체 삭제 (FR-LAU-081). 기간 삭제는 고정 항목을 남긴다.
    pub fn clear(&self, range: ClearRange, now: i64, today_start: i64) -> Result<usize, String> {
        let conn = self.conn.lock();
        let n = match range {
            ClearRange::All => conn.execute("DELETE FROM items", []),
            ClearRange::Hour => {
                conn.execute("DELETE FROM items WHERE pinned = 0 AND last_used >= ?1", params![now - 3600])
            }
            ClearRange::Today => {
                conn.execute("DELETE FROM items WHERE pinned = 0 AND last_used >= ?1", params![today_start])
            }
        }
        .map_err(db_err)?;
        drop(conn);
        self.reload_cache()?;
        Ok(n)
    }

    /// 캐시 사본 (고정 먼저, 그다음 최근 순).
    pub fn list(&self) -> Vec<ClipMeta> {
        let mut v = self.cache.lock().clone();
        // 캐시는 최근 사용 순으로 유지된다. 고정 항목만 앞으로 (안정 정렬).
        v.sort_by_key(|m| !m.pinned);
        v
    }

    /// 캐시에서만 찾는다. 원문과 한/영 변환 형태로 부분 일치 (FR-LAU-033만 적용, §4.3).
    pub fn search(&self, query: &str) -> Vec<ClipMeta> {
        let q = x_hangul::normalize(query);
        if q.is_empty() {
            return self.list();
        }
        let mut forms = vec![q.clone()];
        if let Some(en) = x_hangul::hangul_to_qwerty(&q) {
            forms.push(en);
        }
        // 대소문자가 자모를 가르므로(Shift: ㅖ, ㄲ …) 정규화 전 원문으로 바꾼다.
        if let Some(j) = x_hangul::qwerty_to_jamo(query.trim()) {
            forms.push(x_hangul::compose(&j));
        }
        self.list()
            .into_iter()
            .filter(|m| {
                let p = x_hangul::normalize(&m.preview);
                let app = m.source_app.as_deref().map(x_hangul::normalize).unwrap_or_default();
                forms.iter().any(|f| p.contains(f.as_str()) || app.contains(f.as_str()))
            })
            .collect()
    }

    /// 저장소 파일에 남은 행 수 (테스트·상태 표시).
    pub fn count(&self) -> usize {
        self.conn
            .lock()
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get::<_, i64>(0))
            .map(|n| n as usize)
            .unwrap_or(0)
    }
}

/// 기록하지 않을 이유 (FR-LAU-074/075). 내용은 보지 않고 표식과 앱만 본다.
pub fn skip_reason(c: &ClipContent, active_app: Option<&str>, cfg: &ClipboardCfg) -> Option<&'static str> {
    if c.concealed {
        return Some("concealed");
    }
    if c.transient {
        return Some("transient");
    }
    if c.from_self {
        return Some("self");
    }
    let app = c.source_app.as_deref().or(active_app);
    if app.is_some_and(|a| cfg.is_excluded(a)) {
        return Some("excluded_app");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn temp_db(name: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "x-launcher-test-{}-{}-{}",
            std::process::id(),
            name,
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("clipboard.db")
    }

    fn text(s: &str) -> ClipContent {
        ClipContent { text: Some(s.into()), ..Default::default() }
    }

    #[test]
    fn encryption_round_trip_fr_lau_076() {
        let path = temp_db("rt");
        let key = [7u8; 32];
        let cfg = ClipboardCfg::default();
        let store = ClipStore::open(&path, key).unwrap();
        let secret = "계좌 110-123-456789 비밀문구XYZ";
        let Inserted::New(id) = store.insert(&text(secret), 100, &cfg).unwrap() else { panic!() };
        assert_eq!(store.get(id).unwrap().text.as_deref(), Some(secret));
        let img = ClipContent { image_png: Some(vec![1, 2, 3, 4]), ..Default::default() };
        let Inserted::New(iid) = store.insert(&img, 101, &cfg).unwrap() else { panic!() };
        assert_eq!(store.get(iid).unwrap().image_png, Some(vec![1, 2, 3, 4]));
        drop(store);
        // 파일에 평문이 없다 (§13).
        let raw = std::fs::read(&path).unwrap();
        let needle = "비밀문구XYZ".as_bytes();
        assert!(!raw.windows(needle.len()).any(|w| w == needle));
        // 다시 열면 캐시가 복원된다.
        let store = ClipStore::open(&path, key).unwrap();
        assert_eq!(store.list()[1].preview, secret);
        // 다른 키로는 읽을 수 없다.
        drop(store);
        let other = ClipStore::open(&path, [9u8; 32]).unwrap();
        assert!(other.get(id).is_none());
    }

    #[test]
    fn dedupe_moves_to_top_fr_lau_070() {
        let store = ClipStore::open(&temp_db("dd"), [1u8; 32]).unwrap();
        let cfg = ClipboardCfg::default();
        store.insert(&text("a"), 1, &cfg).unwrap();
        store.insert(&text("b"), 2, &cfg).unwrap();
        assert!(matches!(store.insert(&text("a"), 3, &cfg).unwrap(), Inserted::Bumped(_)));
        let l = store.list();
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].preview, "a");
        assert_eq!(store.count(), 2);
    }

    #[test]
    fn caps_retention_and_clear_fr_lau_077_080_081() {
        let store = ClipStore::open(&temp_db("caps"), [2u8; 32]).unwrap();
        let cfg = ClipboardCfg { max_text_kb: 1, ..Default::default() };
        let big = "x".repeat(2000);
        let Inserted::New(id) = store.insert(&text(&big), 1, &cfg).unwrap() else { panic!() };
        assert!(store.meta(id).unwrap().oversize);
        assert!(store.get(id).is_none());
        let Inserted::New(p) = store.insert(&text("keep"), 1, &cfg).unwrap() else { panic!() };
        store.set_pinned(p, true).unwrap();
        store.insert(&text("new"), 100 * 86_400, &cfg).unwrap();
        assert_eq!(store.prune(100 * 86_400, 90).unwrap(), 1);
        assert_eq!(store.count(), 2);
        assert_eq!(store.list()[0].preview, "keep");
        store.clear(ClearRange::Hour, 100 * 86_400, 0).unwrap();
        assert_eq!(store.count(), 1);
        store.clear(ClearRange::All, 100 * 86_400, 0).unwrap();
        assert_eq!(store.count(), 0);
    }

    #[test]
    fn search_cache_with_layout_correction() {
        let store = ClipStore::open(&temp_db("search"), [3u8; 32]).unwrap();
        let cfg = ClipboardCfg::default();
        store.insert(&text("국민은행 계좌 123"), 1, &cfg).unwrap();
        store.insert(&text("hello world"), 2, &cfg).unwrap();
        assert_eq!(store.search("계좌").len(), 1);
        assert_eq!(store.search("ㅗ디ㅣㅐ").len(), 1);
        assert_eq!(store.search("rPwhk").len(), 1);
    }

    #[test]
    fn skip_rules_fr_lau_074_075() {
        let cfg = ClipboardCfg::default();
        let c = ClipContent { text: Some("pw".into()), concealed: true, ..Default::default() };
        assert_eq!(skip_reason(&c, None, &cfg), Some("concealed"));
        let c = ClipContent { text: Some("pw".into()), ..Default::default() };
        assert_eq!(skip_reason(&c, Some("com.1password.1password"), &cfg), Some("excluded_app"));
        assert_eq!(skip_reason(&c, Some("com.apple.TextEdit"), &cfg), None);
    }

    #[test]
    fn key_is_created_once() {
        let fake = x_pal_fake::Fake::new(x_pal_fake::Profile::Macos);
        let p = fake.platform();
        let k1 = load_or_create_key(p.secrets.as_ref()).unwrap();
        let k2 = load_or_create_key(p.secrets.as_ref()).unwrap();
        assert_eq!(k1, k2);
    }
}
