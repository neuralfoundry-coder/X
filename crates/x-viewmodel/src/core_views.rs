//! 코어가 직접 띄우는 화면의 뷰 모델 (`ShellSink::view`): 시트, 치트시트, 방사형 메뉴.
//! 의도는 설정 의도 통로로 `{"view": "<종류>", …}` 꼴로 돌아온다 ([`CoreViewIntent`]).

use serde::{Deserialize, Serialize};

use crate::SettingSectionVm;

/// `ShellSink::view`의 `kind`.
pub const VIEW_SHEET: &str = "dialog";
pub const VIEW_CHEATSHEET: &str = "cheatsheet";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ButtonStyle {
    #[default]
    Normal,
    /// Return으로 눌린다.
    Primary,
    /// 되돌릴 수 없는 동작. Return으로 눌리지 않는다.
    Destructive,
    /// Esc로 눌린다.
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetButtonVm {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub style: ButtonStyle,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

/// 여러 화면이 함께 쓰는 창 하나: 온보딩, 가져오기 미리보기, 스크립트 신뢰, 제거, 저장 공간.
/// 줄은 설정 창과 같은 컨트롤을 쓴다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SheetVm {
    pub id: String,
    pub visible: bool,
    pub title: String,
    pub text: String,
    /// (현재, 전체). 1부터 센다.
    pub step: Option<(u32, u32)>,
    /// 고정폭으로 보일 글 (스크립트 내용, 출력, 바뀌는 점).
    pub code: Option<String>,
    /// `code`가 읽을 글(약관)이다. 고정폭으로 그리지 않는다.
    #[serde(default)]
    pub prose: bool,
    pub sections: Vec<SettingSectionVm>,
    pub buttons: Vec<SheetButtonVm>,
    pub error: Option<String>,
    /// 파일을 끌어다 놓을 수 있다. 놓으면 경로를 `drop` 값으로 보낸다 (FR-SET-018).
    #[serde(default)]
    pub accepts_drop: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheatRowVm {
    pub keys: String,
    pub title: String,
    pub command: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheatGroupVm {
    pub title: String,
    pub rows: Vec<CheatRowVm>,
}

/// 키보드 치트시트 (FR-CMD-026).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheatSheetVm {
    pub visible: bool,
    pub title: String,
    pub query: String,
    pub placeholder: String,
    pub groups: Vec<CheatGroupVm>,
    pub empty: Option<String>,
}

/// 방사형 메뉴의 한 조각. `direction`은 위에서 시작해 시계 방향 0–7.
/// 코어 화면의 의도.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum CoreViewIntent {
    /// 버튼을 눌렀다. 창을 닫으면 `button`이 `close`다.
    SheetButton {
        id: String,
        button: String,
    },
    /// 줄의 값을 바꿨다. 값은 TOML 리터럴.
    SheetValue {
        id: String,
        key: String,
        toml_value: String,
    },
    CheatsheetSearch {
        text: String,
    },
    CheatsheetRun {
        command: String,
    },
    CheatsheetClose,
    PanelSearch {
        text: String,
    },
    PanelRun {
        command: String,
    },
    /// 타일 구성 편집 (FR-CMD-062).
    PanelTileAdd {
        id: String,
    },
    PanelTileRemove {
        id: String,
    },
    /// `before` 앞으로 옮긴다. 없으면 맨 뒤.
    PanelTileMove {
        id: String,
        before: Option<String>,
    },
    /// 자판 배열이 바뀌었다.
    KeyLayoutChanged,
}
