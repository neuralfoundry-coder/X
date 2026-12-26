//! 클립보드 히스토리 저장소 (FR-LAU-070–081, §8.5, §12).
//!
//! - `<data_dir>/clipboard.db`(SQLite). 본문은 항목마다 AES-256-GCM으로 암호화해 `nonce‖ciphertext`로 둔다.
//! - 키(32바이트)는 PAL `Secrets`의 `clipboard.key`. 없으면 만든다.
//! - 메타데이터(종류, 시각, 고정, 출처 앱, 크기, 해시)는 평문이다. 해시는 키로 묶은 SHA-256이라
//!   저장소만으로는 내용을 추측해 맞춰 볼 수 없다.
//! - 최근 200개(와 고정 항목)의 앞 200자만 메모리에 둔다.
//! - 본문 검색([`ClipStore::search_all`])은 정규화한 본문을 따로 암호화해 둔 `search` 열을 훑는다.
//!   결과를 다 쓰면 메모리에 남지 않는다 (FR-LAU-071).
//! - 로그에 내용을 남기지 않는다.

use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x_pal::{ClipContent, ClipFormats, PalResult, Secrets};

use crate::config::ClipboardCfg;

pub const SECRET_KEY: &str = "clipboard.key";
pub const CACHE_LEN: usize = 200;
const PREVIEW_CHARS: usize = 200;
/// 항목마다 검색할 수 있는 본문의 앞부분.
const SEARCH_CHARS: usize = 64 * 1024;
/// 한 번에 보여 줄 검색 결과.
pub const MAX_RESULTS: usize = 1000;
/// Free로 바뀐 뒤 오래된 항목을 지우지 않고 숨겨 두는 기간 (§11).
pub const GRACE_DAYS: i64 = 30;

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
        } else {
            // 색상 값만 든 글은 색상 항목이다 (FR-LAU-083).
            let t = c.text.as_deref().filter(|t| !t.is_empty())?;
            Some(if crate::color::parse(t).is_some() { ClipKind::Color } else { ClipKind::Text })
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    html: Option<String>,
    /// JSON 뒤에 이어지는 RTF 바이트 수 (FR-LAU-070).
    #[serde(default, skip_serializing_if = "is_zero")]
    rtf_len: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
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

/// 저장소와 키의 짝을 맞춰 연다. `Err(true)`는 "잠김": 키를 읽을 수 없거나, 기록은 있는데 키가 사라졌거나
/// 맞지 않는다 (§11). 그때 기존 저장소에는 손대지 않는다.
pub fn open_with_secrets(path: &Path, secrets: &dyn Secrets) -> Result<ClipStore, bool> {
    let known = secrets.get(SECRET_KEY).map_err(|_| true)?.is_some();
    if !known && ClipStore::has_items(path) {
        return Err(true);
    }
    let key = load_or_create_key(secrets).map_err(|_| true)?;
    let store = ClipStore::open(path, key).map_err(|e| {
        tracing::warn!(target: "launcher", "클립보드 저장소를 열지 못했다: {e}");
        false
    })?;
    if store.readable() { Ok(store) } else { Err(true) }
}

/// 사용자가 고르면 새 키로 새 저장소를 시작한다 (§11). 읽을 수 없는 옛 저장소는 이름만 바꿔 남긴다.
pub fn start_over(path: &Path, secrets: &dyn Secrets, now: i64) -> Result<(), String> {
    let key: [u8; 32] = rand::random();
    // 키를 쓸 수 없으면 아무것도 바꾸지 않는다.
    secrets.set(SECRET_KEY, &key).map_err(|e| e.to_string())?;
    if path.exists() {
        std::fs::rename(path, path.with_extension(format!("locked-{now}.db"))).map_err(|e| e.to_string())?;
    }
    Ok(())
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
    fn has_items(path: &Path) -> bool {
        path.exists()
            && Connection::open(path)
                .and_then(|c| c.query_row("SELECT EXISTS(SELECT 1 FROM items)", [], |r| r.get(0)))
                .unwrap_or(false)
    }

    /// 가장 최근 항목이 지금 키로 풀리는가.
    fn readable(&self) -> bool {
        let id = self.conn.lock().query_row(
            "SELECT id FROM items WHERE oversize = 0 AND payload IS NOT NULL ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get::<_, i64>(0),
        );
        id.map_or(true, |id| self.get(id).is_some())
    }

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
                payload BLOB,
                search BLOB
            );
            CREATE INDEX IF NOT EXISTS items_last_used ON items(last_used);
            CREATE INDEX IF NOT EXISTS items_seq ON items(seq);",
        )
        .map_err(db_err)?;
        // 예전 저장소에는 search 열이 없다.
        let has_search = conn.prepare("SELECT search FROM items LIMIT 0").is_ok();
        if !has_search {
            conn.execute_batch("ALTER TABLE items ADD COLUMN search BLOB").map_err(db_err)?;
        }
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

    /// 본문 직렬화: [u32 BE 길이][JSON 본문][RTF 바이트][PNG 바이트].
    fn encode(c: &ClipContent) -> Vec<u8> {
        let body = Body {
            text: c.text.clone(),
            files: c.files.clone(),
            color: c.color.clone(),
            html: c.html.clone(),
            rtf_len: c.rtf.as_ref().map_or(0, Vec::len),
        };
        let json = serde_json::to_vec(&body).unwrap_or_default();
        let mut out = Vec::with_capacity(4 + json.len() + c.image_png.as_ref().map_or(0, Vec::len));
        out.extend_from_slice(&(json.len() as u32).to_be_bytes());
        out.extend_from_slice(&json);
        if let Some(rtf) = &c.rtf {
            out.extend_from_slice(rtf);
        }
        if let Some(img) = &c.image_png {
            out.extend_from_slice(img);
        }
        out
    }

    fn decode(bytes: &[u8]) -> Option<ClipContent> {
        let len = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
        let json = bytes.get(4..4 + len)?;
        let body: Body = serde_json::from_slice(json).ok()?;
        let (rtf, rest) = bytes[4 + len..].split_at_checked(body.rtf_len)?;
        Some(ClipContent {
            text: body.text,
            files: body.files,
            color: body.color,
            rtf: (!rtf.is_empty()).then(|| rtf.to_vec()),
            html: body.html,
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

    /// 검색용 본문: 정규화한 글이나 파일 이름.
    fn search_text(c: &ClipContent) -> String {
        let raw = match (&c.text, c.files.is_empty()) {
            (Some(t), _) => t.chars().take(SEARCH_CHARS).collect(),
            (None, false) => c.files.join("\n"),
            _ => c.color.clone().unwrap_or_default(),
        };
        x_hangul::normalize(&raw)
    }

    fn size_of(c: &ClipContent) -> u64 {
        (c.rtf.as_ref().map_or(0, Vec::len)
            + c.html.as_ref().map_or(0, String::len)
            + c.text.as_ref().map_or(0, String::len)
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
            // 상한을 넘어 표식만 남긴 것이 이제 들어가면 본문을 채운다.
            let revived = fits(kind, c, size, cfg)
                && conn
                    .execute(
                        "UPDATE items SET payload = ?1, search = ?2, size = ?3, oversize = 0
                         WHERE id = ?4 AND oversize = 1",
                        params![
                            self.encrypt(&Self::encode(c), &hash)?,
                            self.encrypt(Self::search_text(c).as_bytes(), &search_aad(&hash))?,
                            size as i64,
                            id
                        ],
                    )
                    .map_err(db_err)?
                    > 0;
            // 같은 글을 서식과 함께 다시 복사했으면 새 서식을 보관한다.
            if (c.rtf.is_some() || c.html.is_some()) && fits(kind, c, size, cfg) {
                conn.execute(
                    "UPDATE items SET payload = ?1, size = ?2 WHERE id = ?3 AND oversize = 0",
                    params![self.encrypt(&Self::encode(c), &hash)?, size as i64, id],
                )
                .map_err(db_err)?;
            }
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
                if revived {
                    (m.oversize, m.size, m.preview) = (false, size, Self::preview_of(c));
                }
                cache.insert(0, m);
            }
            drop(cache);
            if !self.cache.lock().iter().any(|m| m.id == id) {
                self.reload_cache()?;
            }
            if revived {
                self.enforce_total(cfg.max_total_bytes())?;
            }
            return Ok(Inserted::Bumped(id));
        }
        // 서식 때문에 상한을 넘으면 서식만 버리고 글은 남긴다.
        let plain;
        let c = if (c.rtf.is_some() || c.html.is_some()) && !fits(kind, c, size, cfg) {
            plain = ClipContent { rtf: None, html: None, ..c.clone() };
            &plain
        } else {
            c
        };
        let size = Self::size_of(c);
        let oversize = !fits(kind, c, size, cfg);
        let (payload, search) = if oversize {
            (None, None)
        } else {
            let s = self.encrypt(Self::search_text(c).as_bytes(), &search_aad(&hash))?;
            (Some(self.encrypt(&Self::encode(c), &hash)?), Some(s))
        };
        conn.execute(
            "INSERT INTO items (kind, created, last_used, pinned, source_app, size, hash, oversize, payload, search, seq)
             VALUES (?1, ?2, ?2, 0, ?3, ?4, ?5, ?6, ?7, ?8, (SELECT COALESCE(MAX(seq), 0) + 1 FROM items))",
            params![kind.as_str(), now, c.source_app, size as i64, hash, oversize as i64, payload, search],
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
        let mut stmt =
            conn.prepare("SELECT id, size FROM items WHERE pinned = 0 ORDER BY seq ASC, id ASC").map_err(db_err)?;
        let rows: Vec<(i64, i64)> =
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_err)?.filter_map(Result::ok).collect();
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
        if let Some(m) = self.cache.lock().iter().find(|m| m.id == id) {
            return Some(m.clone());
        }
        let row = self
            .conn
            .lock()
            .query_row(&format!("SELECT {META_COLS} FROM items WHERE id = ?1"), params![id], read_meta)
            .optional()
            .ok()??;
        Some(self.with_preview(row))
    }

    fn with_preview(&self, mut m: ClipMeta) -> ClipMeta {
        m.preview = self.get(m.id).map(|c| Self::preview_of(&c)).unwrap_or_default();
        m
    }

    /// 보관한 모든 항목에서 찾는다. `cancelled`가 참이 되면 멈춘다.
    /// 잠금을 묶음 단위로만 쥐어 그사이 기록이 밀리지 않게 한다.
    pub fn search_all(&self, f: &ClipFilter, cancelled: &dyn Fn() -> bool) -> Vec<ClipMeta> {
        const WORKERS: usize = 4;
        const BATCH: usize = 512 * WORKERS;
        let forms = search_forms(&f.text);
        let mut found = Vec::new();
        let mut before = i64::MAX;
        while !cancelled() && found.len() < MAX_RESULTS {
            type Row = (ClipMeta, i64, Vec<u8>, Option<Vec<u8>>);
            let rows: Vec<Row> = {
                let conn = self.conn.lock();
                let sql = format!(
                    "SELECT {META_COLS}, seq, hash, search FROM items WHERE seq < ?1 ORDER BY seq DESC LIMIT ?2"
                );
                let Ok(mut st) = conn.prepare_cached(&sql) else { break };
                let rows = st.query_map(params![before, BATCH as i64], |r| {
                    Ok((read_meta(r)?, r.get(8)?, r.get(9)?, r.get(10)?))
                });
                match rows {
                    Ok(r) => r.filter_map(Result::ok).collect(),
                    Err(_) => break,
                }
            };
            let Some(last) = rows.last() else { break };
            before = last.1;
            let matched = |(m, _, hash, search): &Row| {
                f.accepts(m)
                    && (forms.is_empty()
                        || match search.as_ref().and_then(|b| self.decrypt(b, &search_aad(hash))) {
                            Some(b) => {
                                std::str::from_utf8(&b).is_ok_and(|t| forms.iter().any(|q| t.contains(q.as_str())))
                            }
                            // search 열이 생기기 전에 기록한 항목
                            None => self.get(m.id).is_some_and(|c| {
                                let t = Self::search_text(&c);
                                forms.iter().any(|q| t.contains(q.as_str()))
                            }),
                        }
                        || app_matches(m, &forms))
            };
            // 복호화가 시간의 대부분이라 나눠서 한다 (§10: 10,000개 본문 검색 30 ms).
            let hits: Vec<bool> = if forms.is_empty() || rows.len() < 256 {
                rows.iter().map(matched).collect()
            } else {
                let matched = &matched;
                std::thread::scope(|t| {
                    let parts: Vec<_> = rows
                        .chunks(rows.len().div_ceil(WORKERS))
                        .map(|c| (c.len(), t.spawn(move || c.iter().map(matched).collect::<Vec<bool>>())))
                        .collect();
                    parts.into_iter().flat_map(|(n, h)| h.join().unwrap_or_else(|_| vec![false; n])).collect()
                })
            };
            found.extend(rows.into_iter().zip(hits).filter(|(_, hit)| *hit).map(|(r, _)| r.0));
        }
        found.truncate(MAX_RESULTS);
        let mut out: Vec<ClipMeta> = found.into_iter().map(|m| self.with_preview(m)).collect();
        out.sort_by_key(|m| !m.pinned);
        out
    }

    /// `cutoff`보다 오래됐고 고정하지 않은 항목 수 (§11의 삭제 예정 개수).
    pub fn count_older_than(&self, cutoff: i64) -> usize {
        self.conn
            .lock()
            .query_row("SELECT COUNT(*) FROM items WHERE pinned = 0 AND last_used < ?1", params![cutoff], |r| {
                r.get::<_, i64>(0)
            })
            .map_or(0, |n| n as usize)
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
        self.conn.lock().execute("UPDATE items SET pinned = ?1 WHERE id = ?2", params![pinned, id]).map_err(db_err)?;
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

    /// 캐시에서만 찾는다. 전체 결과가 오기 전에 먼저 보여 줄 것 (FR-LAU-021).
    pub fn search(&self, f: &ClipFilter) -> Vec<ClipMeta> {
        let forms = search_forms(&f.text);
        self.list()
            .into_iter()
            .filter(|m| {
                f.accepts(m)
                    && (forms.is_empty() || app_matches(m, &forms) || {
                        let p = x_hangul::normalize(&m.preview);
                        forms.iter().any(|q| p.contains(q.as_str()))
                    })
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

const META_COLS: &str = "id, kind, created, last_used, pinned, source_app, size, oversize";

/// [`META_COLS`] 한 줄. 미리보기는 비워 둔다.
fn read_meta(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClipMeta> {
    Ok(ClipMeta {
        id: r.get(0)?,
        kind: ClipKind::parse(&r.get::<_, String>(1)?),
        created: r.get(2)?,
        last_used: r.get(3)?,
        pinned: r.get(4)?,
        source_app: r.get(5)?,
        size: r.get::<_, i64>(6)? as u64,
        preview: String::new(),
        oversize: r.get(7)?,
    })
}

/// 본문과 검색 열을 서로 바꿔 끼울 수 없게 한다.
fn search_aad(hash: &[u8]) -> Vec<u8> {
    [hash, b"search"].concat()
}

fn fits(kind: ClipKind, c: &ClipContent, size: u64, cfg: &ClipboardCfg) -> bool {
    match kind {
        ClipKind::Image => size <= cfg.max_image_bytes(),
        _ => {
            let rich = c.rtf.as_ref().map_or(0, Vec::len) + c.html.as_ref().map_or(0, String::len);
            (c.text.as_ref().map_or(0, String::len) + rich) as u64 <= cfg.max_text_bytes()
        }
    }
}

/// 원문과 한/영 변환 형태 (FR-LAU-033만 적용, §4.3).
fn search_forms(query: &str) -> Vec<String> {
    let q = x_hangul::normalize(query);
    if q.is_empty() {
        return Vec::new();
    }
    let mut forms = vec![q.clone()];
    if let Some(en) = x_hangul::hangul_to_qwerty(&q) {
        forms.push(en);
    }
    // 대소문자가 자모를 가르므로(Shift: ㅖ, ㄲ …) 정규화 전 원문으로 바꾼다.
    if let Some(j) = x_hangul::qwerty_to_jamo(query.trim()) {
        forms.push(x_hangul::compose(&j));
    }
    forms
}

fn app_matches(m: &ClipMeta, forms: &[String]) -> bool {
    let Some(app) = m.source_app.as_deref().map(x_hangul::normalize) else { return false };
    forms.iter().any(|f| app.contains(f.as_str()))
}

/// 클립보드 화면의 검색 조건 (FR-LAU-071). `종류:이미지 앱:safari 본문`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipFilter {
    pub text: String,
    pub kind: Option<ClipKind>,
    pub app: Option<String>,
    /// 이보다 오래된 항목은 숨긴다. 고정 항목은 남긴다.
    pub since: Option<i64>,
}

impl ClipFilter {
    pub fn parse(q: &str) -> Self {
        let mut f = Self::default();
        let mut words = Vec::new();
        for w in q.split_whitespace() {
            let kv = w.split_once(':').filter(|(_, v)| !v.is_empty());
            match kv {
                Some(("종류" | "kind", v)) if kind_from(v).is_some() => f.kind = kind_from(v),
                Some(("앱" | "app", v)) => f.app = Some(x_hangul::normalize(v)),
                _ => words.push(w),
            }
        }
        // 조건이 없으면 공백까지 친 그대로 찾는다.
        f.text = if f.kind.is_none() && f.app.is_none() { q.trim().to_string() } else { words.join(" ") };
        f
    }

    fn accepts(&self, m: &ClipMeta) -> bool {
        self.kind.is_none_or(|k| k == m.kind)
            && self.since.is_none_or(|s| m.pinned || m.last_used >= s)
            && self
                .app
                .as_ref()
                .is_none_or(|a| m.source_app.as_deref().is_some_and(|x| x_hangul::normalize(x).contains(a.as_str())))
    }
}

fn kind_from(v: &str) -> Option<ClipKind> {
    Some(match v.to_lowercase().as_str() {
        "텍스트" | "글" | "text" => ClipKind::Text,
        "이미지" | "그림" | "image" => ClipKind::Image,
        "파일" | "file" | "files" => ClipKind::Files,
        "색" | "색상" | "color" => ClipKind::Color,
        _ => return None,
    })
}

/// 지금 적용할 보존 규칙 (FR-LAU-077, 078, §11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    Unlimited,
    Days(u32),
    /// Free로 바뀌었다. 90일이 넘은 항목을 숨기기만 하고 `until`에 지운다.
    Grace {
        until: i64,
    },
}

/// 무제한 보존을 쓴 적이 있는지와 Free로 바뀐 시각. 모듈 상태에 둔다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionState {
    pub unlimited: bool,
    pub lapsed_at: Option<i64>,
}

impl RetentionState {
    pub fn step(&mut self, configured: u32, pro: bool, now: i64) -> Retention {
        if configured != 0 {
            *self = Self::default();
            return Retention::Days(configured.min(90));
        }
        if pro {
            *self = Self { unlimited: true, lapsed_at: None };
            return Retention::Unlimited;
        }
        if !self.unlimited {
            return Retention::Days(90);
        }
        let until = *self.lapsed_at.get_or_insert(now) + GRACE_DAYS * 86_400;
        if now < until {
            return Retention::Grace { until };
        }
        *self = Self::default();
        Retention::Days(90)
    }
}

/// 기록하지 않을 이유 (FR-LAU-074/075). 형식 표식과 앱만 본다. 내용을 읽기 전에 부른다.
pub fn skip_reason(c: &ClipFormats, active_app: Option<&str>, cfg: &ClipboardCfg) -> Option<&'static str> {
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

    /// 상한을 넘어 표식만 남은 항목은 상한을 늘리고 다시 복사하면 본문이 채워진다.
    #[test]
    fn oversize_entry_is_filled_when_it_fits_fr_lau_080() {
        let store = ClipStore::open(&temp_db("oversize"), [7u8; 32]).unwrap();
        let big = text(&"가".repeat(2000));
        let small = ClipboardCfg { max_text_kb: 1, ..Default::default() };
        let Inserted::New(id) = store.insert(&big, 1, &small).unwrap() else { panic!() };
        assert!(store.get(id).is_none());
        assert_eq!(store.insert(&big, 2, &ClipboardCfg::default()).unwrap(), Inserted::Bumped(id));
        assert_eq!(store.get(id).unwrap().text, big.text);
        let m = store.meta(id).unwrap();
        assert!(!m.oversize && !m.preview.is_empty() && m.size == 6000);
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
        assert_eq!(store.search(&ClipFilter::parse("계좌")).len(), 1);
        assert_eq!(store.search(&ClipFilter::parse("ㅗ디ㅣㅐ")).len(), 1);
        assert_eq!(store.search(&ClipFilter::parse("rPwhk")).len(), 1);
    }

    #[test]
    fn skip_rules_fr_lau_074_075() {
        let cfg = ClipboardCfg::default();
        let c = ClipFormats { concealed: true, ..Default::default() };
        assert_eq!(skip_reason(&c, None, &cfg), Some("concealed"));
        let c = ClipFormats::default();
        assert_eq!(skip_reason(&c, Some("com.1password.1password"), &cfg), Some("excluded_app"));
        assert_eq!(skip_reason(&c, Some("com.apple.TextEdit"), &cfg), None);
    }

    #[test]
    fn rich_text_is_kept_encrypted_fr_lau_070() {
        let path = temp_db("rich");
        let store = ClipStore::open(&path, [4u8; 32]).unwrap();
        let cfg = ClipboardCfg { max_text_kb: 1, ..Default::default() };
        let rich = |t: &str, rtf: &str| ClipContent {
            rtf: Some(rtf.as_bytes().to_vec()),
            html: Some("<b>굵게</b>".into()),
            ..text(t)
        };
        let Inserted::New(id) = store.insert(&rich("굵게", "{\\rtf1 A}"), 1, &cfg).unwrap() else { panic!() };
        let c = store.get(id).unwrap();
        assert_eq!((c.text.as_deref(), c.html.as_deref()), (Some("굵게"), Some("<b>굵게</b>")));
        assert_eq!(c.rtf.as_deref(), Some(b"{\\rtf1 A}".as_slice()));
        // 서식만 다르면 같은 항목이고 새 서식으로 바뀐다. 서식 없이 다시 복사해도 서식을 잃지 않는다.
        assert_eq!(store.insert(&rich("굵게", "{\\rtf1 B}"), 2, &cfg).unwrap(), Inserted::Bumped(id));
        assert_eq!(store.insert(&text("굵게"), 3, &cfg).unwrap(), Inserted::Bumped(id));
        assert_eq!(store.get(id).unwrap().rtf.as_deref(), Some(b"{\\rtf1 B}".as_slice()));
        // 서식이 상한을 넘으면 글만 남긴다.
        let Inserted::New(big) = store.insert(&rich("짧은 글", &"x".repeat(5000)), 4, &cfg).unwrap() else {
            panic!()
        };
        let c = store.get(big).unwrap();
        assert!(c.text.is_some() && c.rtf.is_none() && c.html.is_none());
        drop(store);
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(5).any(|w| w == b"{\\rtf"));
    }

    #[test]
    fn searches_whole_body_beyond_cache_fr_lau_071() {
        let path = temp_db("all");
        let store = ClipStore::open(&path, [5u8; 32]).unwrap();
        let cfg = ClipboardCfg::default();
        let deep = format!("{}찾을말 끝", "앞부분 ".repeat(200));
        let src = ClipContent { source_app: Some("com.apple.Safari".into()), ..text(&deep) };
        store.insert(&src, 1, &cfg).unwrap();
        for i in 0..700 {
            store.insert(&text(&format!("항목 {i}")), 2 + i, &cfg).unwrap();
        }
        store.insert(&ClipContent { image_png: Some(vec![1]), ..Default::default() }, 1000, &cfg).unwrap();
        let all = |q: &str| store.search_all(&ClipFilter::parse(q), &|| false);
        assert!(store.search(&ClipFilter::parse("찾을말")).is_empty(), "캐시에는 없다");
        let hit = all("찾을말");
        assert_eq!(hit.len(), 1);
        assert!(hit[0].preview.starts_with("앞부분"));
        assert_eq!(store.meta(hit[0].id).unwrap(), hit[0], "캐시 밖의 항목도 읽는다");
        assert_eq!(all("ckwdmfakf").len(), 1, "자판 오타 보정");
        assert_eq!(all("종류:이미지").len(), 1);
        assert_eq!(all("앱:safari 찾을말").len(), 1);
        assert!(all("앱:chrome 찾을말").is_empty());
        assert_eq!(all("safari").len(), 1, "출처 앱으로도 찾는다");
        assert_eq!(all("").len(), 702);
        assert!(store.search_all(&ClipFilter::parse("항목"), &|| true).is_empty(), "취소하면 멈춘다");
        assert_eq!(all("a:b").len(), 0);
        // 검색 열도 평문이 아니다.
        drop(store);
        let raw = std::fs::read(&path).unwrap();
        let needle = "찾을말".as_bytes();
        assert!(!raw.windows(needle.len()).any(|w| w == needle));
    }

    /// search 열이 없던 저장소를 열어도 찾을 수 있다.
    #[test]
    fn old_store_is_upgraded_fr_lau_071() {
        let path = temp_db("old");
        let store = ClipStore::open(&path, [6u8; 32]).unwrap();
        store.insert(&text("옛 항목"), 1, &ClipboardCfg::default()).unwrap();
        store.conn.lock().execute_batch("ALTER TABLE items DROP COLUMN search").unwrap();
        drop(store);
        let store = ClipStore::open(&path, [6u8; 32]).unwrap();
        assert_eq!(store.search_all(&ClipFilter::parse("옛"), &|| false).len(), 1);
    }

    #[test]
    fn retention_and_grace_fr_lau_078() {
        const DAY: i64 = 86_400;
        let mut s = RetentionState::default();
        assert_eq!(s.step(0, false, 0), Retention::Days(90), "Free의 0은 90일이다");
        assert_eq!(s.step(30, true, 0), Retention::Days(30));
        assert_eq!(s.step(0, true, 0), Retention::Unlimited);
        // Free로 바뀌면 30일 동안 숨기기만 한다.
        let until = 30 * DAY + 5;
        assert_eq!(s.step(0, false, 5), Retention::Grace { until });
        assert_eq!(s.step(0, false, 20 * DAY), Retention::Grace { until });
        // 그 안에 Pro로 돌아오면 아무것도 잃지 않는다.
        let mut back = s;
        assert_eq!(back.step(0, true, 20 * DAY), Retention::Unlimited);
        assert_eq!(s.step(0, false, until), Retention::Days(90));

        let store = ClipStore::open(&temp_db("grace"), [7u8; 32]).unwrap();
        let cfg = ClipboardCfg::default();
        for (t, at) in [("old", 0), ("pinned", 0), ("new", 100 * DAY)] {
            let Inserted::New(id) = store.insert(&text(t), at, &cfg).unwrap() else { panic!() };
            store.set_pinned(id, t == "pinned").unwrap();
        }
        let since = 100 * DAY - 90 * DAY;
        assert_eq!(store.count_older_than(since), 1);
        let shown = store.search_all(&ClipFilter { since: Some(since), ..Default::default() }, &|| false);
        assert_eq!(shown.len(), 2, "숨기지만 지우지 않는다");
        assert_eq!(store.count(), 3);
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
