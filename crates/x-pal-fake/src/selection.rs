//! `Selection`의 가짜 구현과 런처가 쓰는 상태.

use std::collections::HashMap;

use x_pal::*;

use crate::Fake;

#[derive(Debug, Default)]
pub struct LauncherWorld {
    /// 접근성으로 읽히는 선택.
    pub selection: Selected,
    /// 복사 단축키를 합성했을 때 클립보드에 들어올 내용. 없으면 아무 일도 없다.
    pub copy_yields: Option<ClipContent>,
    pub input_state: InputState,
    pub file_info: HashMap<String, FileInfo>,
    /// 클립보드 본문을 읽은 횟수.
    pub clipboard_reads: usize,
    /// 붙여넣을 때 글을 `Call::PasteText`로도 남긴다.
    pub record_text: bool,
}

impl Selection for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("selection")
    }
    fn read(&self) -> PalResult<Selected> {
        self.check("selection")?;
        Ok(self.world.lock().launcher.selection.clone())
    }
}
