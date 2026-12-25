//! 캡처 모듈의 뷰 모델 (specs/08 §7). 셸 경로 이름은 `capture.*`다.

use serde::{Deserialize, Serialize};

use crate::frames::FrameRef;

/// 소수 사각형. 화면이면 전역 논리 좌표, 이미지면 픽셀. 왼쪽 위 원점.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RectVm {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectVm {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(&self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    /// 두 점을 잇는 사각형.
    pub fn from_points(a: (f64, f64), b: (f64, f64)) -> Self {
        Self::new(a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs())
    }
    pub fn intersect(&self, o: &RectVm) -> RectVm {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        RectVm::new(x, y, (self.right().min(o.right()) - x).max(0.0), (self.bottom().min(o.bottom()) - y).max(0.0))
    }
    pub fn union(&self, o: &RectVm) -> RectVm {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        RectVm::new(x, y, self.right().max(o.right()) - x, self.bottom().max(o.bottom()) - y)
    }
    pub fn inflate(&self, d: f64) -> RectVm {
        RectVm::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }
}

/// 버튼 하나. `id`는 의도에 실어 돌려준다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ButtonVm {
    pub id: String,
    pub icon: String,
    pub label: String,
    #[serde(default)]
    pub on: bool,
    /// 비활성이면 이유.
    #[serde(default)]
    pub disabled: Option<String>,
}

impl ButtonVm {
    pub fn new(id: &str, icon: &str, label: String) -> Self {
        Self { id: id.into(), icon: icon.into(), label, on: false, disabled: None }
    }
}

/// `capture.overlay`: 선택 오버레이를 띄우거나(초기값) 내린다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OverlayVm {
    pub visible: bool,
    pub session: u64,
    /// `capture_select::SelectInit` JSON. 셸은 뜯어보지 않고 선택 모델에 넘긴다.
    pub init: String,
    pub displays: Vec<OverlayDisplayVm>,
    /// 화면을 멈춘 채 고르는가. 참이면 `frame`을 배경으로 그린다.
    pub freeze: bool,
    /// 안내 줄 (처음 다섯 번만).
    pub hint: Option<String>,
    pub toolbar: Vec<ButtonVm>,
    pub ratios: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OverlayDisplayVm {
    pub id: String,
    pub frame: RectVm,
    pub image: Option<FrameRef>,
}

/// `capture.countdown`
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CountdownVm {
    pub visible: bool,
    pub seconds: u32,
    /// 이 사각형 가운데에 그린다.
    pub area: RectVm,
}

/// `capture.thumbs`
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThumbsVm {
    pub corner: String,
    /// 새것이 앞.
    pub items: Vec<ThumbVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThumbVm {
    pub id: i64,
    pub image: FrameRef,
    pub label: String,
    pub buttons: Vec<ButtonVm>,
    /// 끌어낼 파일. 준비되기 전에는 없다.
    pub file: Option<String>,
}

/// `capture.pins`
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PinsVm {
    pub items: Vec<PinVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PinVm {
    pub id: i64,
    pub image: FrameRef,
    pub frame: RectVm,
    pub opacity: f64,
    pub click_through: bool,
    pub label: String,
    pub menu: Vec<ButtonVm>,
}

// ───────────────────────────── 편집기 ─────────────────────────────

/// 그리기 명령. 내보낼 때 코어가 쓰는 것과 같은 목록이다. 좌표는 원본 이미지 픽셀.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Prim {
    /// `cmds`는 `["M",x,y]`, `["L",x,y]`, `["C",x1,y1,x2,y2,x,y]`, `["Z"]`를 숫자로 편 것.
    Path {
        cmds: Vec<PathCmd>,
        fill: Option<[u8; 4]>,
        stroke: Option<[u8; 4]>,
        width: f64,
        /// 형광펜: 아래 그림에 곱한다.
        multiply: bool,
    },
    Text {
        x: f64,
        y: f64,
        text: String,
        font: String,
        size: f64,
        bold: bool,
        color: [u8; 4],
    },
    /// 이미 구운 조각 (흐림·모자이크).
    Patch {
        rect: RectVm,
        image: FrameRef,
    },
}

/// JSON으로는 `{"M":[x,y]}`, `{"C":[…]}`, `"Z"`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum PathCmd {
    M(f64, f64),
    L(f64, f64),
    C(f64, f64, f64, f64, f64, f64),
    Z,
}

/// `capture.editor`
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EditorVm {
    pub visible: bool,
    pub title: String,
    pub image: FrameRef,
    /// 자른 영역 (원본 픽셀).
    pub crop: RectVm,
    pub prims: Vec<Prim>,
    /// 고른 주석의 테두리와 손잡이.
    pub selection: Option<RectVm>,
    pub handles: Vec<(f64, f64)>,
    /// 자르기 도구가 고르는 중인 영역.
    pub crop_draft: Option<RectVm>,
    pub tools: Vec<ButtonVm>,
    pub colors: Vec<[u8; 4]>,
    pub color: [u8; 4],
    pub width: f64,
    pub width_range: (f64, f64),
    pub width_label: String,
    pub options: Vec<ButtonVm>,
    pub fonts: Vec<String>,
    pub font: String,
    pub actions: Vec<ButtonVm>,
    pub status: String,
    /// 가림 제안 (점선 상자).
    pub suggestions: Vec<SuggestionVm>,
    pub suggestion_label: Option<String>,
    pub accept_all: String,
    /// 글자를 입력받는 중이면 그 자리. 셸은 여기에 입력 칸을 띄운다.
    pub text_input: Option<TextInputVm>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SuggestionVm {
    pub id: u32,
    pub rect: RectVm,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextInputVm {
    pub token: u64,
    pub x: f64,
    pub y: f64,
    pub text: String,
    pub font: String,
    pub size: f64,
    pub bold: bool,
    pub color: [u8; 4],
}

/// 편집기 의도 (`editor`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "intent", rename_all = "snake_case")]
pub enum EditorIntent {
    /// 좌표는 원본 이미지 픽셀. `zoom`은 화면 배율(손잡이 판정용).
    Down {
        x: f64,
        y: f64,
        #[serde(default)]
        shift: bool,
        #[serde(default)]
        clicks: u32,
        #[serde(default)]
        zoom: f64,
    },
    Drag {
        x: f64,
        y: f64,
        #[serde(default)]
        shift: bool,
    },
    Up,
    /// 한 글자 키, `delete`, `escape`, `enter`, 화살표.
    Key {
        key: String,
        #[serde(default)]
        shift: bool,
        #[serde(default)]
        command: bool,
    },
    Tool {
        id: String,
    },
    Color {
        color: [u8; 4],
    },
    Width {
        value: f64,
    },
    Font {
        name: String,
    },
    Option {
        id: String,
    },
    Text {
        token: u64,
        text: String,
    },
    AcceptSuggestion {
        id: u32,
    },
    AcceptAll,
    Action {
        id: String,
    },
    Close,
}

// ───────────────────────────── 녹화·스크롤·기록 ─────────────────────────────

/// `capture.record`: 시작 전 옵션 막대, 녹화 중 테두리, 자르기 화면.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RecordVm {
    /// `off` | `setup` | `recording` | `trim`
    pub phase: String,
    pub area: RectVm,
    /// 창 녹화처럼 테두리를 고정할 수 없으면 거짓.
    pub show_border: bool,
    pub toggles: Vec<ButtonVm>,
    pub start: String,
    pub cancel: String,
    pub paused: bool,
    /// 자르기 화면.
    pub path: String,
    pub duration_ms: u64,
    pub start_ms: u64,
    pub end_ms: u64,
    pub save: String,
    pub discard: String,
    pub range_label: String,
}

/// `capture.scroll`: 스크롤 캡처 진행 표시.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ScrollVm {
    pub visible: bool,
    pub area: RectVm,
    pub text: String,
    pub stop: String,
}

/// `capture.permission`: 화면 기록 권한 안내 (FR-CAP-094).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PermissionVm {
    pub visible: bool,
    pub title: String,
    pub body: String,
    pub buttons: Vec<ButtonVm>,
}

/// `capture.history`
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryVm {
    pub visible: bool,
    pub title: String,
    pub query: String,
    pub placeholder: String,
    pub items: Vec<HistoryItemVm>,
    /// (값, 이름). 첫 항목은 "전체".
    pub apps: Vec<(String, String)>,
    pub modes: Vec<(String, String)>,
    pub dates: Vec<(String, String)>,
    pub app: String,
    pub mode: String,
    pub date: String,
    pub message: Option<String>,
    pub more: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryItemVm {
    pub id: i64,
    pub image: Option<FrameRef>,
    pub title: String,
    pub subtitle: String,
    pub kept: bool,
    pub menu: Vec<ButtonVm>,
}

/// `capture.code`: QR·바코드 결과 (FR-CAP-067). URL을 스스로 열지 않는다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeVm {
    pub visible: bool,
    pub text: String,
    pub buttons: Vec<ButtonVm>,
}
