//! 주변 장치 연결 상태 (specs/09 §4.2).

use crate::capability::*;
use crate::unsupported::Unsupported;

pub trait Peripherals: Send + Sync {
    fn capabilities(&self) -> Capability;
}

impl Peripherals for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
}
