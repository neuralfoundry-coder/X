//! `MenuBarItems`의 가짜 구현.

use x_pal::*;

use crate::Fake;

impl MenuBarItems for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("menubar")
    }
}
