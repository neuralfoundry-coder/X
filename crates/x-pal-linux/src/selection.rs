//! 다른 앱의 선택 글 (specs/01 FR-LAU-062). X11에서는 고른 글이 PRIMARY 선택으로 나온다.
//!
//! PRIMARY에는 예전에 고른 다른 앱의 글이 남아 있을 수 있다. 활성 창과 같은 앱이 내놓은 것만 읽는다.
//! 파일 관리자는 고른 파일을 여기에 두지 않는다. 그때는 빈 값을 주고 호출 쪽이 복사 합성으로 넘어간다.

use std::sync::Arc;

use x_pal::*;

use crate::x11::X11;
use crate::x11::clipboard::X11Clipboard;

pub struct LinuxSelection {
    x11: Option<(Arc<X11>, Arc<X11Clipboard>)>,
}

impl LinuxSelection {
    pub fn new(x11: Option<(Arc<X11>, Arc<X11Clipboard>)>) -> Self {
        Self { x11 }
    }
}

impl Selection for LinuxSelection {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn read(&self) -> PalResult<Selected> {
        // Wayland의 PRIMARY는 어느 앱의 것인지 알 수 없다. 복사 합성을 쓰게 빈 값을 준다.
        let Some((x, clip)) = &self.x11 else { return Ok(Selected::default()) };
        let active = x.prop32(x.root, x.atoms._NET_ACTIVE_WINDOW)?.first().copied().unwrap_or(0);
        let text = clip.primary_of(active)?.filter(|t| !t.is_empty());
        Ok(Selected { text, files: Vec::new() })
    }
}
