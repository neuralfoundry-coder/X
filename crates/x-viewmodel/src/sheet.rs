//! 모듈이 쓰는 공용 시트 화면(상세 패널, 프로세스 목록, 영수증, 알림 설정, 배터리 화면).
//!
//! 화면마다 뷰 모델과 셸 코드를 따로 만들지 않는다. 코어가 글과 배치를 모두 정하고 셸은 순서대로 그린다.
//! 사용자가 한 일은 `command`에 `{sheet, id, value}` 인자로 돌아온다.

use serde::{Deserialize, Serialize};

use crate::{ControlVm, Level};

/// 셸 `ViewRouter`의 경로 이름.
pub const SHEET_KIND: &str = "sheet";
/// 셸이 시트를 닫았을 때 보내는 의도.
pub const SHEET_CLOSED: &str = "close";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetVm {
    /// 시트의 이름. 같은 이름이면 내용을 바꾼다.
    pub id: String,
    pub visible: bool,
    /// 붙일 곳: 상태 항목 ID, `"panel"`(X 패널 안), `""`(독립 창).
    pub anchor: String,
    pub icon: String,
    pub title: String,
    /// 크게 보일 현재 값.
    pub value: String,
    pub subtitle: String,
    pub level: Level,
    /// 의도를 받을 커맨드.
    pub command: String,
    pub tabs: Vec<SheetTabVm>,
    pub chart: Option<ChartVm>,
    pub search: Option<SheetSearchVm>,
    pub sections: Vec<SheetSectionVm>,
    pub buttons: Vec<SheetButtonVm>,
    /// 맨 아래 설명.
    pub note: String,
    /// 파일 목록처럼 긴 글이 많은 화면. 폭을 넓히고 목록의 높이를 고정한다.
    #[serde(default)]
    pub wide: bool,
}

impl SheetVm {
    pub fn new(id: &str, command: &str) -> Self {
        Self {
            id: id.into(),
            visible: true,
            anchor: String::new(),
            icon: String::new(),
            title: String::new(),
            value: String::new(),
            subtitle: String::new(),
            level: Level::Normal,
            command: command.into(),
            tabs: Vec::new(),
            chart: None,
            search: None,
            sections: Vec::new(),
            buttons: Vec::new(),
            note: String::new(),
            wide: false,
        }
    }

    pub fn hidden(id: &str) -> Self {
        Self { visible: false, ..Self::new(id, "") }
    }
}

/// 묶음 안에서 하나를 고르는 단추. `group`이 바뀌면 줄을 바꾼다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetTabVm {
    pub id: String,
    pub group: String,
    pub label: String,
    pub selected: bool,
    /// Pro 전용이라 잠겨 있다.
    pub locked: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetSearchVm {
    pub id: String,
    pub value: String,
    pub placeholder: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SheetSectionVm {
    pub title: String,
    pub rows: Vec<SheetRowVm>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetRowVm {
    pub id: String,
    /// 앞에 붙는 아이콘. 비어 있으면 없다.
    #[serde(default)]
    pub icon: String,
    /// 여러 줄을 고르는 확인란. 있으면 줄 앞에 그리고, 누르면 행의 값을 `true`·`false`로 보낸다.
    #[serde(default)]
    pub check: Option<bool>,
    pub title: String,
    pub subtitle: String,
    pub value: String,
    pub level: Level,
    /// 막대 (0–1).
    pub fraction: Option<f32>,
    pub control: Option<ControlVm>,
    pub actions: Vec<SheetButtonVm>,
}

impl SheetRowVm {
    pub fn new(id: impl Into<String>, title: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            icon: String::new(),
            check: None,
            title: title.into(),
            subtitle: String::new(),
            value: value.into(),
            level: Level::Normal,
            fraction: None,
            control: None,
            actions: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetButtonVm {
    pub id: String,
    pub label: String,
    pub destructive: bool,
    /// 있으면 셸이 이 이름을 제안하는 저장 창을 띄우고, 고른 경로를 의도의 값으로 보낸다.
    pub save_as: Option<String>,
}

impl SheetButtonVm {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self { id: id.into(), label: label.into(), destructive: false, save_as: None }
    }
    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }
}

/// 선 그래프. 좌표는 0–1로 정규화돼 있고 값이 없던 구간은 선이 끊긴다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChartVm {
    pub series: Vec<ChartSeriesVm>,
    pub top: String,
    pub bottom: String,
    pub start: String,
    pub end: String,
    /// 보조 기술이 읽을 요약.
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChartSeriesVm {
    pub label: String,
    /// 색 토큰 번호 (`color.chart.<n>`).
    pub color: u8,
    /// 최댓값 선처럼 옅게 그릴 것.
    pub faint: bool,
    pub segments: Vec<Vec<(f32, f32)>>,
}

/// 부하 애니메이션 아이콘 (specs/05 §4.8). 경로 이름은 `runner`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunnerVm {
    pub active: bool,
    pub character: String,
    /// 초당 프레임. 0이면 멈춘다.
    pub fps: f32,
    /// 움직이지 않고 부하 막대만 있는 그림을 쓴다.
    pub still: bool,
    /// 정지 그림의 막대 높이 (0–1, 0.1 단위).
    pub load: f32,
}

pub const RUNNER_KIND: &str = "runner";

/// 상태 항목의 보조 클릭 메뉴와 패널 타일 아래 빠른 선택. 경로 이름은 `actions`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionsVm {
    /// 상태 항목 ID 또는 타일 ID.
    pub target: String,
    /// 패널의 같은 ID 타일 아래에도 단추로 보인다.
    pub on_tile: bool,
    pub items: Vec<ActionVm>,
    /// 그림 단추의 줄. 있으면 타일은 스위치 없이 이 단추들만 가진다.
    #[serde(default)]
    pub groups: Vec<ActionGroupVm>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionGroupVm {
    pub label: String,
    pub items: Vec<IconActionVm>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IconActionVm {
    pub icon: String,
    /// 도구 설명과 화면 낭독에 쓴다.
    pub label: String,
    pub command: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionVm {
    pub label: String,
    pub command: String,
    /// 커맨드 인자(JSON 객체). 비어 있으면 인자 없음.
    pub args_json: String,
    pub selected: bool,
}

pub const ACTIONS_KIND: &str = "actions";
