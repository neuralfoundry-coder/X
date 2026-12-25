//! 충전 제어 (specs/06, ADR-012).

use crate::capability::*;
use crate::unsupported::Unsupported;

pub trait ChargeControl: Send + Sync {
    fn capabilities(&self) -> Capability;
}

impl ChargeControl for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
}
