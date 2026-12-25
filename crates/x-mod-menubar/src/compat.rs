//! 호환 표 (08 §6, FR-MNB-084·085). 검증한 (백엔드, OS 버전, 빌드)만 적는다.
//!
//! 내장 표로 시작하고, 코어가 서명을 확인한 새 표를 버스 신호 [`SIGNAL`]로 넘기면 바꾼다.
//! 이 모듈은 네트워크를 쓰지 않는다.

use serde::{Deserialize, Serialize};
use x_pal::Backend;

/// 서명이 확인된 새 표가 오는 신호.
pub const SIGNAL: &str = "compat.menubar.table";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub backend: String,
    pub min: [u32; 3],
    pub max: [u32; 3],
    /// 비어 있으면 버전 범위 안의 모든 빌드.
    #[serde(default)]
    pub builds: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompatTable {
    pub version: u32,
    pub entries: Vec<Entry>,
}

impl CompatTable {
    pub fn builtin() -> Self {
        serde_json::from_str(include_str!("compat.json")).expect("내장 호환 표는 유효해야 한다")
    }

    pub fn verified(&self, b: &Backend) -> bool {
        self.entries.iter().any(|e| {
            e.backend == b.id
                && (e.min..=e.max).contains(&b.os_version)
                && (e.builds.is_empty() || e.builds.contains(&b.os_build))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backend(v: [u32; 3], build: &str) -> Backend {
        Backend { id: "macos-ax".into(), os_version: v, os_build: build.into(), ..Backend::none("x") }
    }

    #[test]
    fn fr_mnb_084_only_listed_builds_are_verified() {
        let t = CompatTable::builtin();
        assert!(t.verified(&backend([27, 2, 1], "26B131")));
        assert!(!t.verified(&backend([27, 2, 1], "26B999")), "같은 버전의 다른 빌드");
        assert!(!t.verified(&backend([27, 3, 0], "26B131")));
        assert!(!t.verified(&Backend { id: "other".into(), ..backend([27, 2, 1], "26B131") }));
        let open = CompatTable {
            version: 2,
            entries: vec![Entry { backend: "macos-ax".into(), min: [26, 0, 0], max: [26, 9, 9], builds: vec![] }],
        };
        assert!(open.verified(&backend([26, 4, 0], "아무거나")));
        assert!(!open.verified(&backend([27, 0, 0], "아무거나")));
    }
}
