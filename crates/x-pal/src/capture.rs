//! 화면 캡처·녹화 (specs/08).

use crate::capability::*;
use crate::unsupported::Unsupported;

pub trait ScreenCapture: Send + Sync {
    fn capabilities(&self) -> Capability;
}

impl ScreenCapture for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
}
