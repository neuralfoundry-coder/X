//! OS 버전 호환 표 (08 §6, ADR-011). 비공개 API나 문서화되지 않은 동작에 기대는 백엔드가 어느 OS 빌드에서
//! 확인됐는지 적는다. 원본은 저장소의 `compat/table.json`이고 앱에 넣어 둔다. 코어가 서명을 확인한 새 표를
//! 받으면 그것으로 바꾼다. 표는 켜고 끄는 범위만 정한다.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompatEntry {
    pub backend: String,
    pub min: [u32; 3],
    pub max: [u32; 3],
    /// 비어 있으면 버전 범위 안의 모든 빌드.
    #[serde(default)]
    pub builds: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompatTable {
    pub version: u32,
    /// 발행 시각(유닉스 초). 이미 본 것보다 오래된 표는 받지 않는다.
    #[serde(default)]
    pub issued_at: i64,
    pub entries: Vec<CompatEntry>,
    /// 앱 식별자 → 창 보정 플래그 (FR-WIN-080).
    #[serde(default)]
    pub quirks: BTreeMap<String, Vec<String>>,
}

impl CompatTable {
    pub fn builtin() -> Self {
        serde_json::from_str(include_str!("../../../compat/table.json")).expect("내장 호환 표는 유효해야 한다")
    }

    pub fn verified(&self, backend: &str, os: [u32; 3], build: &str) -> bool {
        self.entries.iter().any(|e| {
            e.backend == backend
                && (e.min..=e.max).contains(&os)
                && (e.builds.is_empty() || e.builds.iter().any(|b| b == build))
        })
    }
}

/// 호환 표가 통제하는 백엔드 하나. PAL이 자기 것을 알려 준다.
#[derive(Clone, Debug, PartialEq)]
pub struct GatedBackend {
    pub id: &'static str,
    /// 이 백엔드를 쓰는 모듈. 그 모듈의 설정 화면에 보인다.
    pub module: &'static str,
    pub os_version: [u32; 3],
    pub os_build: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_set_056_builtin_ranges() {
        let t = CompatTable::builtin();
        for id in ["macos-thermal", "macos-battlimit"] {
            assert!(t.verified(id, [27, 2, 1], "x"));
            for v in [[27, 3, 0], [27, 1, 9], [26, 6, 0], [28, 0, 0]] {
                assert!(!t.verified(id, v, "x"), "{id} {v:?}");
            }
        }
        assert!(!t.verified("unknown", [27, 2, 1], "x"));
    }
}
