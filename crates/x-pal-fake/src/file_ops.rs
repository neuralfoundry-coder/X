//! `FileOps`의 가짜 구현.

use x_pal::*;

use crate::Fake;

impl FileOps for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("file_ops")
    }
}
