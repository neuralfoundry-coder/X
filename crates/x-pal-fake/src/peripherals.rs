//! `Peripherals`의 가짜 구현.

use x_pal::*;

use crate::Fake;

impl Peripherals for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("peripherals")
    }
}
