//! 메뉴바 모듈의 화면 (specs/03 §7). `ShellSink::view`로 보낸다.

use serde::{Deserialize, Serialize};

use crate::RowVm;

pub const VIEW_BAR: &str = "menubar.bar";
pub const VIEW_SEARCH: &str = "menubar.search";
pub const VIEW_EDITOR: &str = "menubar.editor";
pub const VIEW_CONSENT: &str = "menubar.consent";
pub const VIEW_APPEARANCE: &str = "menubar.appearance";

/// 전역 좌표 (왼쪽 위 원점, pt).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameVm {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 보조 바 (FR-MNB-040). 포커스를 가져가지 않는다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SecondaryBarVm {
    pub visible: bool,
    /// 이 메뉴바 바로 아래 오른쪽에 붙인다.
    pub anchor: FrameVm,
    pub items: Vec<BarItemVm>,
    pub empty: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BarItemVm {
    pub id: String,
    pub title: String,
    pub app_name: String,
    /// 셸이 앱 아이콘을 찾는 식별자.
    pub app_id: String,
    /// 항목 그림. 없으면 앱 아이콘과 제목으로 그린다 (FR-MNB-043).
    pub image_png: Option<Vec<u8>>,
}

/// 항목 검색 창 (FR-MNB-050).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ItemSearchVm {
    pub visible: bool,
    pub query: String,
    pub placeholder: String,
    pub rows: Vec<RowVm>,
    pub selected: u32,
    pub message: String,
    pub hint: String,
}

/// 구역 편집기 (FR-MNB-023).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EditorVm {
    pub visible: bool,
    pub title: String,
    /// 백엔드 상태 문구. X 패널 타일과 같다.
    pub state: String,
    pub detail: String,
    /// 상태 줄의 버튼: (이름, 커맨드).
    pub action: Option<(String, String)>,
    pub zones: Vec<EditorZoneVm>,
    /// 끌어 옮길 수 있는가. 거짓이면 `note`가 대신할 방법을 알린다.
    pub editable: bool,
    pub note: String,
    pub shortcut_label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EditorZoneVm {
    /// `shown` | `hidden` | `always-hidden`
    pub id: String,
    pub title: String,
    pub empty: String,
    pub items: Vec<EditorItemVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EditorItemVm {
    pub id: String,
    pub title: String,
    pub app_name: String,
    pub app_id: String,
    pub image_png: Option<Vec<u8>>,
    pub locked: bool,
    /// 잠긴 이유나 순번 구분 안내.
    pub note: String,
}

/// 켜기 전 동의 (FR-MNB-013, 084).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConsentVm {
    pub visible: bool,
    /// `manage` | `unverified`
    pub kind: String,
    pub title: String,
    pub body: Vec<String>,
    pub accept: String,
    pub decline: String,
    pub os_settings: String,
}

/// 꾸미기 레이어 (FR-MNB-060–063). 셸은 클릭을 통과시키는 창에 그대로 그린다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AppearanceVm {
    pub layers: Vec<LayerVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LayerVm {
    pub display: String,
    pub frame: FrameVm,
    /// 칠할 조각 (전역 좌표).
    pub segments: Vec<FrameVm>,
    pub radius: f32,
    /// `#RRGGBB` 하나(단색) 또는 둘(왼쪽 → 오른쪽 그라디언트).
    pub tint: Vec<String>,
    pub opacity: f32,
    pub border_color: String,
    pub border_width: f32,
    pub shadow: bool,
}

/// 셸 → 모듈 의도. 표면 이름은 뷰 이름과 같다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MenubarIntent {
    Close,
    /// 보조 바 위에 포인터가 있다. 있는 동안 다시 숨김 시간을 세지 않는다.
    Hover {
        on: bool,
    },
    /// `button`: `left` | `right` | `alt-left`
    Activate {
        id: String,
        #[serde(default)]
        button: String,
    },
    Query {
        text: String,
    },
    Move {
        delta: i32,
    },
    /// 선택한 검색 결과 실행.
    Submit {
        #[serde(default)]
        button: String,
    },
    /// 편집기에서 끌어 놓기.
    Place {
        id: String,
        section: String,
        index: u32,
    },
    Shortcut {
        id: String,
        chord: String,
    },
    Consent {
        kind: String,
        accept: bool,
    },
}
