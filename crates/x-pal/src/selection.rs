//! 다른 앱의 선택 텍스트·파일 (specs/01).

use crate::capability::*;
use crate::unsupported::Unsupported;

pub trait Selection: Send + Sync {
    fn capabilities(&self) -> Capability;
}

impl Selection for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
}
