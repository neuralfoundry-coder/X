//! 확장 전용 키–값 저장소. 확장마다 파일 하나고, 다른 확장의 것은 볼 수 없다.
//!
//! 부른 일 하나가 도는 동안 내용을 메모리에 두고, 일이 끝날 때 바뀌었으면 한 번만 쓴다. 확장이 값을 잇달아 저장해도
//! 디스크에는 한 번 쓴다. 에이전트가 도중에 죽으면 그 일에서 저장한 것만 잃는다.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use x_ipc::ext::MAX_VALUE;

const MAX_KEY: usize = 256;
/// 값이 비어 있어도 키마다 메모리가 든다.
const MAX_KEYS: usize = 10_000;

type Map = BTreeMap<String, Vec<u8>>;

pub struct Storage {
    path: PathBuf,
    limit: u64,
    map: Option<Map>,
    dirty: bool,
}

fn size(k: &str, v: &[u8]) -> u64 {
    (k.len() + v.len()) as u64
}

impl Storage {
    /// `id`는 매니페스트 검사를 거쳐 경로 구분자가 없다. 같은 ID를 쓰는 다른 폴더의 확장이 물려받지 않게
    /// 폴더도 이름에 넣는다.
    pub fn new(root: &Path, id: &str, folder: &str, limit: u64) -> Self {
        let tag: String = Sha256::digest(folder).iter().take(8).map(|b| format!("{b:02x}")).collect();
        Self { path: root.join(format!("{id}-{tag}.json")), limit, map: None, dirty: false }
    }

    fn map(&mut self) -> &mut Map {
        let path = &self.path;
        self.map.get_or_insert_with(|| {
            std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
        })
    }

    pub fn get(&mut self, key: &str) -> Option<Vec<u8>> {
        self.map().get(key).cloned()
    }

    pub fn set(&mut self, key: String, value: Vec<u8>) -> Result<(), &'static str> {
        if key.len() > MAX_KEY {
            return Err("key");
        }
        if value.len() > MAX_VALUE {
            return Err("too-large");
        }
        let limit = self.limit;
        let m = self.map();
        let others: u64 = m.iter().filter(|(k, _)| **k != key).map(|(k, v)| size(k, v)).sum();
        if others + size(&key, &value) > limit || (m.len() >= MAX_KEYS && !m.contains_key(&key)) {
            return Err("quota");
        }
        if m.get(&key) != Some(&value) {
            m.insert(key, value);
            self.dirty = true;
        }
        Ok(())
    }

    pub fn remove(&mut self, key: &str) {
        if self.map().remove(key).is_some() {
            self.dirty = true;
        }
    }

    /// 바뀐 것이 있으면 쓴다.
    pub fn save(&mut self) -> std::io::Result<()> {
        let Some(m) = self.map.as_ref().filter(|_| self.dirty) else { return Ok(()) };
        std::fs::create_dir_all(self.path.parent().unwrap_or(Path::new(".")))?;
        let tmp = self.path.with_extension("tmp");
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec(m)?)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &self.path)?;
        self.dirty = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_cmd_044_storage_is_separate_and_limited() {
        let root = std::env::temp_dir().join(format!("x-ext-storage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let open = |id: &str, folder: &str| Storage::new(&root, id, folder, 100);
        let mut a = open("dev.a", "one");
        a.set("k".into(), vec![1, 2]).unwrap();
        assert_eq!(a.set("big".into(), vec![0; 98]), Err("quota"));
        assert_eq!(a.set("x".repeat(300), vec![]), Err("key"));
        assert_eq!(a.get("k"), Some(vec![1, 2]), "거절하면 그대로다");
        assert!(!root.exists(), "일이 끝날 때 쓴다");
        a.save().unwrap();
        assert_eq!(open("dev.a", "one").get("k"), Some(vec![1, 2]));
        assert_eq!(open("dev.b", "one").get("k"), None);
        assert_eq!(open("dev.a", "two").get("k"), None, "같은 ID라도 다른 폴더는 물려받지 않는다");
        a.remove("k");
        a.save().unwrap();
        assert_eq!(open("dev.a", "one").get("k"), None);
        let mut wide = Storage::new(&root, "dev.c", "one", 10 << 20);
        assert_eq!(wide.set("k".into(), vec![0; MAX_VALUE + 1]), Err("too-large"));
        wide.set("k".into(), vec![0; MAX_VALUE]).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }
}
