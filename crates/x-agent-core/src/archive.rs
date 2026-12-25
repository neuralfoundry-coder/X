//! 압축 모듈의 저장소: `state.db` (specs/04 §8.6).

use std::sync::Arc;

use x_mod_archive::memory::{ArchiveMemory, Remembered};
use x_store::{ArchiveMemoryRow, StateDb};

pub struct DbMemory(pub Arc<StateDb>);

fn logged<T: Default>(r: Result<T, impl std::fmt::Display>) -> T {
    r.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "압축 기록을 저장하지 못했다");
        T::default()
    })
}

impl ArchiveMemory for DbMemory {
    fn get(&self, fingerprint: &str) -> Option<Remembered> {
        let r = self.0.archive_memory(fingerprint)?;
        Some(Remembered { encoding: r.encoding, has_secret: r.has_secret, crashes: r.crashes })
    }
    fn set(&self, fingerprint: &str, m: &Remembered) -> Vec<String> {
        let row = ArchiveMemoryRow { encoding: m.encoding.clone(), has_secret: m.has_secret, crashes: m.crashes };
        logged(self.0.set_archive_memory(fingerprint, &row))
    }
    fn journal_add(&self, id: &str, staging: &str) -> Result<(), String> {
        self.0.archive_journal_add(id, staging).map_err(|e| e.to_string())
    }
    fn journal_remove(&self, id: &str) {
        self.0.archive_journal_remove(id);
    }
    fn journal(&self) -> Vec<(String, String)> {
        self.0.archive_journal()
    }
    fn recent(&self) -> Vec<String> {
        self.0.archive_recent()
    }
    fn recent_add(&self, path: &str) {
        logged(self.0.archive_recent_add(path));
    }
}
