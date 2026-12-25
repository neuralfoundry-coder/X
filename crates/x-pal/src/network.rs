//! 네트워크 상태 (specs/09 §4.2).

use crate::capability::*;
use crate::unsupported::Unsupported;

pub trait Network: Send + Sync {
    fn capabilities(&self) -> Capability;
}

impl Network for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
}
