//! 화면 위에 그리는 것들의 뷰 모델 (specs/02 §7). 창 모듈이 처음 쓰지만 창에 묶이지 않는다.
//!
//! 좌표는 모두 전역 왼쪽 위 원점의 논리 좌표다. 셸은 받은 표와 포인터만 대조해 그리고,
//! 고른 결과를 각 모델에 적힌 커맨드로 돌려준다.

use serde::{Deserialize, Serialize};

/// `ShellSink::view`의 경로 이름.
pub mod kind {
    pub const ZONES: &str = "overlay.zones";
    pub const SESSION: &str = "overlay.session";
    pub const RADIAL: &str = "overlay.radial";
    pub const GRID: &str = "overlay.grid";
    pub const PROMPT: &str = "overlay.prompt";
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RectVm {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerVm {
    /// 수식키 없이 끌 때.
    Base,
    /// 표의 `modifiers`를 누른 동안만. 이 레이어의 영역은 모두 윤곽으로 보인다.
    Modifier,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OverlayZoneVm {
    pub id: u16,
    pub layer: LayerVm,
    /// 포인터 판정용.
    pub trigger: RectVm,
    /// 놓았을 때의 자리.
    pub preview: RectVm,
    /// 포인터가 이만큼 머물러야 보인다.
    pub dwell_ms: u16,
    /// 윤곽으로 보일 영역인가 (합친 영역은 가리킬 때만 보인다).
    pub outline: bool,
    pub label: String,
    /// 놓았을 때 부를 커맨드. 인자는 `generation`, `zone`.
    pub command: String,
}

/// 미리 계산한 영역 표. 앞에 있는 영역이 이긴다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ZoneTableVm {
    pub generation: u64,
    pub zones: Vec<OverlayZoneVm>,
    /// `Modifier` 레이어를 켜는 수식키 (`shift`, `alt`, `ctrl`, `cmd`).
    pub modifiers: Vec<String>,
    /// `system` | `full` | `reduced`
    pub motion: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    Begin,
    /// 버튼을 뗐다. 셸은 지금 가리키는 영역(없으면 없음)을 커맨드로 돌려준다.
    Release,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DragSessionVm {
    pub generation: u64,
    pub phase: SessionPhase,
    /// 영역 밖에서 놓았을 때 부를 커맨드.
    pub command: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RadialItemVm {
    pub title: String,
    pub icon: String,
    /// 고르면 바뀔 자리. 없으면 미리보기를 그리지 않는다.
    pub preview: Option<RectVm>,
    pub enabled: bool,
}

/// 방사형 메뉴. 항목은 오른쪽에서 시계 방향이다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RadialVm {
    pub visible: bool,
    pub generation: u64,
    pub items: Vec<RadialItemVm>,
    pub dead_zone: i32,
    /// 수식키를 떼면 고른 것으로 본다. 거짓이면 클릭이나 Enter로 고른다.
    pub hold: bool,
    /// 참이면 셸이 지금 가리키는 항목을 바로 답한다. 클릭 방식에서 트리거를 다시 눌렀을 때다.
    pub commit: bool,
    pub motion: String,
    pub cancel_label: String,
    /// 고르거나 취소할 때 부른다. 인자는 `generation`, `item`(취소면 생략).
    pub choose_command: String,
    /// 휠로 크기를 바꿀 때 부른다. 인자는 `generation`, `delta`.
    pub size_command: String,
}

/// 격자 편집기. 편집 중 상태는 셸이 갖고, 저장할 때 검증은 코어가 한다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GridEditorVm {
    pub visible: bool,
    pub name: String,
    pub display: String,
    pub area: RectVm,
    pub columns: u8,
    pub rows: u8,
    pub max_columns: u8,
    pub max_rows: u8,
    pub gap: i32,
    pub gap_outer: i32,
    pub max_gap: i32,
    /// `[시작 열, 시작 행, 열 수, 행 수]`
    pub zones: Vec<[u8; 4]>,
    pub labels: GridLabelsVm,
    /// 저장할 때 부른다.
    pub save_command: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GridLabelsVm {
    pub title: String,
    pub hint: String,
    pub name: String,
    pub columns: String,
    pub rows: String,
    pub gap: String,
    pub gap_outer: String,
    pub delete: String,
    pub save: String,
    pub cancel: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptChoiceVm {
    pub label: String,
    pub detail: String,
    pub command: String,
    pub args_json: String,
}

/// 한 번 묻는 질문.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptVm {
    pub visible: bool,
    pub title: String,
    pub body: String,
    pub choices: Vec<PromptChoiceVm>,
}
