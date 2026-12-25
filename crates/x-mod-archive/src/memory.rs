//! 기억하는 것들 (specs/04 §8.6): 고른 인코딩, 암호, 최근 대상, 작업 저널.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x_ipc::archive::Secret;
use x_pal::{PalResult, Secrets};
use zeroize::Zeroizing;

/// 지문 하나에 대한 기억. 경로와 이름은 없다.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Remembered {
    pub encoding: Option<String>,
    pub has_secret: bool,
    /// 작업 프로세스가 연달아 죽은 횟수.
    pub crashes: u32,
}

/// 저장소. 진짜 구현은 `state.db`이고 조립 크레이트가 넣어 준다.
pub trait ArchiveMemory: Send + Sync {
    fn get(&self, fingerprint: &str) -> Option<Remembered>;
    /// 오래되어 지운 기억 중 암호가 있던 지문을 돌려준다.
    fn set(&self, fingerprint: &str, m: &Remembered) -> Vec<String>;
    fn journal_add(&self, id: &str, staging: &str) -> Result<(), String>;
    fn journal_remove(&self, id: &str);
    fn journal(&self) -> Vec<(String, String)>;
    fn recent(&self) -> Vec<String>;
    fn recent_add(&self, path: &str);
}

/// 저장하지 않는 구현 (시험, 저장소를 열지 못한 경우).
#[derive(Debug, Default)]
pub struct Volatile {
    rows: Mutex<HashMap<String, Remembered>>,
    journal: Mutex<BTreeMap<String, String>>,
    recent: Mutex<Vec<String>>,
}

impl ArchiveMemory for Volatile {
    fn get(&self, fp: &str) -> Option<Remembered> {
        self.rows.lock().get(fp).cloned()
    }
    fn set(&self, fp: &str, m: &Remembered) -> Vec<String> {
        self.rows.lock().insert(fp.into(), m.clone());
        Vec::new()
    }
    fn journal_add(&self, id: &str, staging: &str) -> Result<(), String> {
        self.journal.lock().insert(id.into(), staging.into());
        Ok(())
    }
    fn journal_remove(&self, id: &str) {
        self.journal.lock().remove(id);
    }
    fn journal(&self) -> Vec<(String, String)> {
        self.journal.lock().iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
    fn recent(&self) -> Vec<String> {
        self.recent.lock().clone()
    }
    fn recent_add(&self, path: &str) {
        let mut r = self.recent.lock();
        r.retain(|p| p != path);
        r.insert(0, path.into());
        r.truncate(5);
    }
}

/// 아카이브 지문: 크기, 첫 64 KiB, 마지막 64 KiB의 SHA-256. 내용은 해석하지 않는다.
pub fn fingerprint(path: &Path) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    const PART: u64 = 64 << 10;
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut h = Sha256::new();
    h.update(len.to_le_bytes());
    std::io::copy(&mut (&mut f).take(PART), &mut h)?;
    f.seek(SeekFrom::Start(len.saturating_sub(PART)))?;
    std::io::copy(&mut f.take(PART), &mut h)?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

const LIST_KEY: &str = "archive.passwords";
/// 암호 목록의 상한 (FR-ARC-057).
pub const MAX_PASSWORDS: usize = 200;

/// 저장된 암호 하나.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedPassword {
    pub label: String,
    pub password: Secret,
    /// 마지막으로 통한 때 (유닉스 초).
    #[serde(default)]
    pub last_used: i64,
}

fn file_key(fingerprint: &str) -> String {
    format!("archive.file.{fingerprint}")
}

pub fn file_password(s: &dyn Secrets, fingerprint: &str) -> Option<Secret> {
    let b = Zeroizing::new(s.get(&file_key(fingerprint)).ok()??);
    std::str::from_utf8(&b).ok().map(Secret::new)
}

pub fn save_file_password(s: &dyn Secrets, fingerprint: &str, p: &Secret) -> PalResult<()> {
    s.set(&file_key(fingerprint), p.expose().as_bytes())
}

pub fn forget_file_password(s: &dyn Secrets, fingerprint: &str) {
    let _ = s.delete(&file_key(fingerprint));
}

/// 암호 목록. 최근에 통한 순서로 돌려준다.
pub fn passwords(s: &dyn Secrets) -> Vec<SavedPassword> {
    let mut v: Vec<SavedPassword> = s
        .get(LIST_KEY)
        .ok()
        .flatten()
        .map(Zeroizing::new)
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    v.sort_by_key(|p| std::cmp::Reverse(p.last_used));
    v
}

pub fn save_passwords(s: &dyn Secrets, list: &[SavedPassword]) -> PalResult<()> {
    // 도중에 버퍼를 늘리면 지우지 않은 사본이 남는다. JSON으로 적으면 글자 하나가 최대 6바이트가 된다.
    let room = list.iter().map(|p| (p.label.len() + p.password.expose().len()) * 6 + 80).sum::<usize>() + 2;
    let mut json = Zeroizing::new(Vec::with_capacity(room));
    if serde_json::to_writer(&mut *json, list).is_err() {
        return Ok(());
    }
    if list.is_empty() { s.delete(LIST_KEY) } else { s.set(LIST_KEY, &json) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_arc_025_fingerprint_follows_content_not_path() {
        let d = tempfile::tempdir().unwrap();
        let (a, b, c) = (d.path().join("a"), d.path().join("b"), d.path().join("c"));
        let mut body = vec![1u8; 300_000];
        std::fs::write(&a, &body).unwrap();
        std::fs::write(&b, &body).unwrap();
        body[299_999] = 2;
        std::fs::write(&c, &body).unwrap();
        let f = |p| fingerprint(p).unwrap();
        assert_eq!(f(&a), f(&b));
        assert_ne!(f(&a), f(&c));
        assert_eq!(f(&a).len(), 64);
        std::fs::write(&c, b"").unwrap();
        f(&c);
    }
}
