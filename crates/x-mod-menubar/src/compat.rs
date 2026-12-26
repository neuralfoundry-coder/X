//! 호환 표 (08 §6, FR-MNB-084·085). 검증한 (백엔드, OS 버전, 빌드)만 적는다.
//!
//! 내장 표로 시작하고, 코어가 서명을 확인한 새 표를 버스 신호 [`SIGNAL`]로 넘기면 바꾼다.
//! 이 모듈은 네트워크를 쓰지 않는다.

pub use x_pal::compat::{CompatEntry as Entry, CompatTable};

/// 서명이 확인된 새 표가 오는 신호.
pub const SIGNAL: &str = "compat.menubar.table";

#[cfg(test)]
mod tests {
    use super::*;
    use x_pal::Backend;

    fn backend(v: [u32; 3], build: &str) -> Backend {
        Backend { id: "macos-ax".into(), os_version: v, os_build: build.into(), ..Backend::none("x") }
    }

    fn ok(t: &CompatTable, b: &Backend) -> bool {
        t.verified(&b.id, b.os_version, &b.os_build)
    }

    #[test]
    fn fr_mnb_084_only_listed_builds_are_verified() {
        let t = CompatTable::builtin();
        assert!(ok(&t, &backend([27, 2, 1], "26B131")));
        assert!(!ok(&t, &backend([27, 2, 1], "26B999")), "같은 버전의 다른 빌드");
        assert!(!ok(&t, &backend([27, 3, 0], "26B131")));
        assert!(!ok(&t, &Backend { id: "other".into(), ..backend([27, 2, 1], "26B131") }));
        let open = CompatTable { version: 2, ..Default::default() };
        let open = CompatTable {
            entries: vec![Entry { backend: "macos-ax".into(), min: [26, 0, 0], max: [26, 9, 9], builds: vec![] }],
            ..open
        };
        assert!(ok(&open, &backend([26, 4, 0], "아무거나")));
        assert!(!ok(&open, &backend([27, 0, 0], "아무거나")));
    }
}
