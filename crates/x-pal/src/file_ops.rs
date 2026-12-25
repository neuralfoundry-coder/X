//! 휴지통, 출처 표식, 볼륨 성질, 덮어쓰지 않는 이동, 기본 앱 연결 (specs/04 §8.3).
//!
//! 모두 블로킹 호출이다. 오류 문구에 경로를 넣지 않는다.

use serde::{Deserialize, Serialize};

use crate::capability::*;
use crate::unsupported::Unsupported;

/// 폴더가 놓인 볼륨의 성질.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeInfo {
    /// 이 사용자가 쓸 수 있는 여유 공간.
    pub free_bytes: u64,
    pub case_sensitive: bool,
    /// Windows 계열 이름 규칙(예약 이름, 금지 문자)을 따르는 파일 시스템인가.
    pub windows_names: bool,
    /// 이름 하나의 최대 길이 (UTF-8 바이트).
    pub max_name_bytes: u32,
}

/// 다운로드 출처 표식 (macOS 격리 속성, Windows Mark-of-the-Web). 내용은 해석하지 않고 그대로 옮긴다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginMark(pub Vec<u8>);

pub trait FileOps: Send + Sync {
    fn capabilities(&self) -> Capability;

    /// 휴지통으로 옮긴다. 하나라도 실패하면 오류지만, 앞의 것은 이미 옮겨졌을 수 있다.
    fn trash(&self, paths: &[String]) -> PalResult<()>;

    fn volume(&self, dir: &str) -> PalResult<VolumeInfo>;

    /// 파일의 출처 표식. 없으면 `None`.
    fn origin_mark(&self, path: &str) -> PalResult<Option<OriginMark>>;

    /// `root`와 그 아래 모든 파일에 표식을 붙인다. 심볼릭 링크를 따라가지 않는다.
    fn set_origin_mark(&self, root: &str, mark: &OriginMark) -> PalResult<()>;

    /// 대상이 없을 때만 옮긴다(원자적). 이미 있으면 `false`.
    fn rename_new(&self, from: &str, to: &str) -> PalResult<bool>;

    /// 이 확장자의 파일을 두 번 눌렀을 때 X가 열리게 한다. 사용자가 고른 때만 부른다.
    fn claim_extension(&self, ext: &str) -> PalResult<()>;

    /// 이 확장자의 기본 앱이 X인가.
    fn owns_extension(&self, ext: &str) -> PalResult<bool>;
}

impl FileOps for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
    fn trash(&self, _: &[String]) -> PalResult<()> {
        self.capabilities().require()
    }
    fn volume(&self, _: &str) -> PalResult<VolumeInfo> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn origin_mark(&self, _: &str) -> PalResult<Option<OriginMark>> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn set_origin_mark(&self, _: &str, _: &OriginMark) -> PalResult<()> {
        self.capabilities().require()
    }
    fn rename_new(&self, _: &str, _: &str) -> PalResult<bool> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn claim_extension(&self, _: &str) -> PalResult<()> {
        self.capabilities().require()
    }
    fn owns_extension(&self, _: &str) -> PalResult<bool> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
}
