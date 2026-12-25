//! 다른 앱의 선택 텍스트·파일 (specs/01).

use crate::capability::*;
use crate::unsupported::Unsupported;

/// 접근성으로 읽은 선택.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Selected {
    pub text: Option<String>,
    pub files: Vec<String>,
}

impl std::fmt::Debug for Selected {
    /// 선택한 내용을 남기지 않는다.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Selected {{ text: {}, files: {} }}", self.text.is_some(), self.files.len())
    }
}

impl Selected {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.text.as_deref().is_none_or(|t| t.trim().is_empty())
    }
}

pub trait Selection: Send + Sync {
    fn capabilities(&self) -> Capability;
    /// 활성 앱의 현재 선택을 접근성 API로 읽는다. 클립보드는 건드리지 않는다.
    /// 앱이 접근성으로 선택을 주지 않으면 빈 값이다. 그때는 호출 쪽이 복사 합성으로 넘어간다.
    fn read(&self) -> PalResult<Selected> {
        self.capabilities().require()?;
        Err(PalError::unsupported("pal.common.unsupported"))
    }
}

impl Selection for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
}
