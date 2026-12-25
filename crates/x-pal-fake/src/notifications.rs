//! `Notifications`의 가짜 구현.

use x_pal::*;

use crate::Fake;

impl Notifications for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("notifications")
    }
}
