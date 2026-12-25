//! 메뉴바 항목 열거·숨김 (specs/03).

use crate::capability::*;
use crate::unsupported::Unsupported;

pub trait MenuBarItems: Send + Sync {
    fn capabilities(&self) -> Capability;
}

impl MenuBarItems for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
}
