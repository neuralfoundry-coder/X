//! 휴지통·교체 이동 (specs/04).

use crate::capability::*;
use crate::unsupported::Unsupported;

pub trait FileOps: Send + Sync {
    fn capabilities(&self) -> Capability;
}

impl FileOps for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
}
