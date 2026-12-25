//! 확장 전용 키–값 저장소. 확장마다 파일 하나고, 다른 확장의 것은 볼 수 없다.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_KEY: usize = 256;

type Map = BTreeMap<String, Vec<u8>>;

/// `id`는 매니페스트 검사를 거쳐 경로 구분자가 없다.
pub struct Storage {
    path: PathBuf,
    limit: u64,
}

impl Storage {
    pub fn new(root: &Path, id: &str, limit: u64) -> Self {
        Self { path: root.join(format!("{id}.json")), limit }
    }

    fn read(&self) -> Map {
        std::fs::read(&self.path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn write(&self, m: &Map) -> Result<(), &'static str> {
        let save = || -> std::io::Result<()> {
            let dir = self.path.parent().unwrap_or(Path::new("."));
            std::fs::create_dir_all(dir)?;
            let tmp = self.path.with_extension("tmp");
            let body = serde_json::to_vec(m)?;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&body)?;
            f.sync_all()?;
            std::fs::rename(&tmp, &self.path)
        };
        save().map_err(|_| "io")
    }

    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.read().remove(key)
    }

    pub fn set(&self, key: String, value: Vec<u8>) -> Result<(), &'static str> {
        if key.len() > MAX_KEY {
            return Err("key");
        }
        let mut m = self.read();
        m.insert(key, value);
        if m.iter().map(|(k, v)| (k.len() + v.len()) as u64).sum::<u64>() > self.limit {
            return Err("quota");
        }
        self.write(&m)
    }

    pub fn remove(&self, key: &str) -> Result<(), &'static str> {
        let mut m = self.read();
        if m.remove(key).is_some() { self.write(&m) } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_cmd_044_storage_is_separate_and_limited() {
        let root = std::env::temp_dir().join(format!("x-ext-storage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (a, b) = (Storage::new(&root, "dev.a", 100), Storage::new(&root, "dev.b", 100));
        a.set("k".into(), vec![1, 2]).unwrap();
        assert_eq!((a.get("k"), b.get("k")), (Some(vec![1, 2]), None));
        assert_eq!(a.set("big".into(), vec![0; 98]), Err("quota"));
        assert_eq!(a.set("x".repeat(300), vec![]), Err("key"));
        assert_eq!(a.get("k"), Some(vec![1, 2]), "거절하면 그대로다");
        a.remove("k").unwrap();
        assert_eq!(a.get("k"), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
