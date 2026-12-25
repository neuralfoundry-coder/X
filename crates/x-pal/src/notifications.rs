//! OS 알림 (specs/05 §알림).

use crate::capability::*;
use crate::unsupported::Unsupported;

pub trait Notifications: Send + Sync {
    fn capabilities(&self) -> Capability;
}

impl Notifications for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
}
