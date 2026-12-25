//! `ScreenCapture`의 가짜 구현.

use x_pal::*;

use crate::Fake;

impl ScreenCapture for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("capture")
    }
}
