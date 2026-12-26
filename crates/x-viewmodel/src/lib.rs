//! 셸에 넘기는 뷰 모델 (07 §8.2).
//!
//! - 코어가 화면 상태를 만들어 민다. 셸은 그대로 그린다.
//! - 문자열은 코어가 사전으로 지역화해서 넣는다. 셸은 문자열을 만들지 않는다.
//! - 아이콘은 의미 이름(`icon.window.snap-left`)이다. 셸이 SF Symbols 등으로 바꾼다.
//! - 색과 간격은 디자인 토큰 이름으로만 가리킨다.
#![forbid(unsafe_code)]

pub mod archive;
pub mod capture;
pub mod capture_select;
mod context;
pub mod frames;
pub mod menubar;
pub mod overlay;
pub mod sheet;
pub use context::*;

use serde::{Deserialize, Serialize};

pub mod core_views;
pub use core_views::*;

// ───────────────────────────── HUD ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HudKind {
    Info,
    Success,
    Warning,
    Error,
    Progress,
}

/// 실행 결과 한 줄 (05 HUD). 쌓지 않고 내용을 바꾼다. 포커스를 가져가지 않는다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HudVm {
    pub kind: HudKind,
    pub icon: String,
    pub text: String,
    /// 버튼 (예: "다시 켜기", "되돌리기"). 누르면 셸이 이 커맨드를 실행한다.
    pub action: Option<ActionVm>,
    /// 두 번째 버튼 (예: "항상 허용").
    #[serde(default)]
    pub secondary: Option<ActionVm>,
    pub duration_ms: u32,
    pub progress: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionVm {
    pub label: String,
    /// 실행할 커맨드 ID.
    pub command: String,
    /// JSON 문자열 인자 (없으면 빈 객체).
    pub args_json: String,
}

// ───────────────────────────── 팔레트 ─────────────────────────────

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum PaletteMode {
    Root,
    /// 인자 입력: 왼쪽 커맨드 칩, 오른쪽 필요한 인자 이름 (FR-LAU-007).
    Args {
        chip: String,
        arg_label: String,
    },
    /// 하위 화면 (클립보드, 파일 …).
    Sub {
        title: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RowVm {
    /// 코어가 정한 결과 식별자. 의도를 돌려줄 때 쓴다.
    pub id: String,
    pub icon: String,
    pub title: String,
    pub subtitle: String,
    /// 출처 표시 ("커맨드", "앱" …).
    pub source: String,
    pub shortcut: String,
    pub badge: String,
    /// 비활성이면 이유. 부제 자리에 보인다.
    pub disabled_reason: Option<String>,
    /// 제목에서 강조할 글자 위치 (유니코드 스칼라 인덱스, 시작–끝).
    pub highlight: Vec<(u32, u32)>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SectionVm {
    pub title: String,
    pub rows: Vec<RowVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PreviewVm {
    pub title: String,
    pub body: String,
    pub image_png: Option<Vec<u8>>,
    pub meta: Vec<(String, String)>,
    /// 셸이 OS 섬네일 서비스로 그릴 파일 (FR-LAU-009).
    #[serde(default)]
    pub thumbnail_path: Option<String>,
    /// 색 견본 `#RRGGBB[AA]` (FR-LAU-083).
    #[serde(default)]
    pub swatch: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HintVm {
    pub keys: String,
    pub label: String,
}

/// 팔레트 화면 전체. 보이는 행만 담는다 (specs/01 §8).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaletteVm {
    /// 질의 세대. 셸은 더 낮은 세대의 뷰 모델을 버린다.
    pub generation: u64,
    pub visible: bool,
    pub query: String,
    pub placeholder: String,
    pub mode: PaletteMode,
    pub sections: Vec<SectionVm>,
    /// 평탄화한 행 기준 선택 위치.
    pub selected: u32,
    pub total: u32,
    pub preview: Option<PreviewVm>,
    pub footer: Vec<HintVm>,
    /// 빈 상태·오류 문구.
    pub message: Option<String>,
    /// 액션 패널이 열려 있으면 그 목록.
    pub actions: Option<Vec<RowVm>>,
    /// 포커스를 잃어도 닫지 않는다 (`launcher.palette.close_on_blur = false`).
    #[serde(default)]
    pub keep_on_blur: bool,
    /// 활성 창이 아니라 포인터가 있는 디스플레이에 띄운다 (`launcher.palette.display`).
    #[serde(default)]
    pub on_pointer_display: bool,
    /// 닫으면서 다른 앱이나 창을 앞으로 가져온다. 셸은 이전 앱으로 포커스를 돌려주지 않는다 (FR-LAU-003).
    #[serde(default)]
    pub handoff: bool,
}

impl PaletteVm {
    pub fn hidden(generation: u64) -> Self {
        Self {
            generation,
            visible: false,
            query: String::new(),
            placeholder: String::new(),
            mode: PaletteMode::Root,
            sections: Vec::new(),
            selected: 0,
            total: 0,
            preview: None,
            footer: Vec::new(),
            message: None,
            actions: None,
            keep_on_blur: false,
            on_pointer_display: false,
            handoff: false,
        }
    }

    pub fn rows(&self) -> impl Iterator<Item = &RowVm> {
        self.sections.iter().flat_map(|s| s.rows.iter())
    }
}

/// 셸 → 코어 의도 (07 §8.2 원칙 2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "intent", rename_all = "snake_case")]
pub enum PaletteIntent {
    /// 조합 중인 글자를 포함한 입력 (FR-LAU-031).
    QueryChanged {
        text: String,
        composing: bool,
    },
    Move {
        delta: i32,
    },
    /// Enter (`secondary`는 ⌘Enter).
    Activate {
        secondary: bool,
    },
    /// ⌘1–9 또는 클릭.
    ActivateRow {
        id: String,
    },
    /// Tab: 인자 입력으로 들어가거나 제목으로 완성한다 (FR-LAU-005).
    Complete,
    /// ⌘(Ctrl)과 함께 누른 액션 키 (FR-LAU-060). 표시한 그대로다: `⇧C`, `⌫`.
    Shortcut {
        key: String,
    },
    /// ⌘K
    ToggleActions,
    Back,
    Close,
    /// 다음 범위 요청 (스크롤).
    RequestMore,
}

// ───────────────────────────── 상태 항목·패널 ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WidgetStyle {
    Icon,
    Text,
    Bar,
    Sparkline,
    /// 아이콘 옆에 글자.
    Label,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Normal,
    Warning,
    Critical,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatusItemVm {
    pub id: String,
    pub style: WidgetStyle,
    pub icon: String,
    /// 고정폭 숫자로 그릴 텍스트 (FR-MON-033).
    pub text: String,
    /// 두 줄 위젯의 아랫줄.
    pub text2: String,
    /// 0.0–1.0
    pub fraction: Option<f32>,
    pub series: Vec<f32>,
    pub level: Level,
    pub tooltip: String,
    /// 클릭 시 실행할 커맨드.
    pub command: String,
    /// 커맨드 인자(JSON 객체). 비어 있으면 인자 없음.
    #[serde(default)]
    pub args_json: String,
}

/// X 아이콘이 차례로 보일 정보 하나.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CycleVm {
    pub icon: String,
    /// 아이콘 옆의 짧은 값. 없으면 빈 글.
    pub text: String,
    /// 도구 설명에 쓸 이름.
    #[serde(default)]
    pub name: String,
    /// 아이콘의 색: 상태(`ok`, `warning`, `critical`, `paused`)나 항목 고유의 색 이름. 비어 있으면 메뉴바 글자색.
    #[serde(default)]
    pub tone: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatusItemsVm {
    pub items: Vec<StatusItemVm>,
    /// X 아이콘의 상태 표시 (깨어 있음, 비상 해제 등).
    pub main_icon: String,
    pub main_badge: String,
    /// X 아이콘이 차례로 보일 그림 (FR-MNB-007). 비었으면 `main_icon`에 머문다.
    #[serde(default)]
    pub main_cycle: Vec<CycleVm>,
    /// 한 그림에 머무는 시간.
    #[serde(default)]
    pub main_cycle_ms: u32,
    /// X 아이콘을 메뉴바에 두는가 (FR-MNB-004).
    pub main_visible: bool,
    /// 셸이 그리는 고정 문구 (번역된 것).
    #[serde(default)]
    pub labels: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TileState {
    Off,
    On,
    Busy,
    Unavailable,
    Attention,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TileVm {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub icon: String,
    pub state: TileState,
    pub command: String,
    /// 커맨드 인자(JSON 객체). 비어 있으면 인자 없음.
    #[serde(default)]
    pub args_json: String,
    /// 1×1, 2×1, 2×2
    pub cols: u8,
    pub rows: u8,
    /// 재는 값이면 숫자와 그래프로 보인다 (FR-MON-041).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric: Option<TileMetricVm>,
    /// 진행 중인 작업들. 패널이 타일 아래에 진행 막대와 버튼을 그린다 (FR-ARC-060).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<TileJobVm>,
    /// 누르면 상세 화면이 열린다.
    #[serde(default)]
    pub detail: bool,
}

/// 숫자로 보이는 타일의 값.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TileMetricVm {
    /// 크게 보일 값 (단위 포함).
    pub value: String,
    /// 값 옆의 짧은 설명. 없으면 빈 글.
    pub note: String,
    /// 0–1. 비율이 아닌 값이면 `None`.
    pub fraction: Option<f32>,
    /// 최근 값 0–1, 오래된 것부터.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<f32>,
    /// 그래프 색 번호 (`chart.1`–`chart.4`).
    pub accent: u8,
}

/// 타일에 딸린 작업 하나.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TileJobVm {
    pub id: String,
    pub title: String,
    pub detail: String,
    /// 0–1. 없으면 끝을 알 수 없는 막대다.
    pub fraction: Option<f32>,
    pub buttons: Vec<ActionVm>,
}

/// 모듈이 `ui.tiles.<모듈>` 신호로 내는 타일 상태 (FR-CMD-061). 크기·커맨드·상세 유무는 매니페스트에 있다.
/// 목록에 없는 타일은 지금 보일 것이 없다는 뜻이다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TileUpdate {
    pub id: String,
    pub subtitle: String,
    pub state: TileState,
    /// 상태에 따라 바뀌는 이름과 아이콘 (예: 일시 정지 ↔ 이어서).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// 매니페스트에 선언한 커맨드 가운데 지금 쓸 것. 없으면 첫 번째다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric: Option<TileMetricVm>,
    /// 진행 중인 작업들 (FR-ARC-060).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<TileJobVm>,
}

impl TileUpdate {
    pub fn new(id: impl Into<String>, subtitle: impl Into<String>, state: TileState) -> Self {
        Self {
            id: id.into(),
            subtitle: subtitle.into(),
            state,
            title: None,
            icon: None,
            command: None,
            metric: None,
            jobs: vec![],
        }
    }
}

/// X 패널 (specs/10 §4.7).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PanelVm {
    pub visible: bool,
    pub tiles: Vec<TileVm>,
    /// 가장 최근의 자동화 활동 한 줄 (FR-CMD-065). 누르면 활동 기록을 연다.
    #[serde(default)]
    pub automation: String,
    /// 검색란 (FR-CMD-063). 비어 있지 않으면 타일 대신 `results`를 보인다.
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub placeholder: String,
    #[serde(default)]
    pub results: Vec<RowVm>,
    #[serde(default)]
    pub empty: Option<String>,
    /// 편집할 때 더할 수 있는 타일: (ID, 이름).
    #[serde(default)]
    pub available: Vec<(String, String)>,
    /// 붙일 아이콘이 없으니 작은 창으로 연다 (FR-CMD-066).
    #[serde(default)]
    pub as_window: bool,
    /// 상세를 펼친 채로 열 타일.
    #[serde(default)]
    pub focus_tile: Option<String>,
    /// 셸이 그리는 고정 문구 (번역된 것).
    #[serde(default)]
    pub labels: std::collections::BTreeMap<String, String>,
}

// ───────────────────────────── 설정 창 ─────────────────────────────

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlVm {
    Toggle {
        on: bool,
    },
    Number {
        value: f64,
        min: f64,
        max: f64,
        step: f64,
        unit: String,
    },
    Text {
        value: String,
    },
    Choice {
        value: String,
        options: Vec<(String, String)>,
    },
    List {
        values: Vec<String>,
        /// 고를 수 있는 값: (값, 이름). 비어 있으면 자유롭게 적는다. 고른 순서가 곧 순서다.
        #[serde(default)]
        options: Vec<(String, String)>,
    },
    Shortcut {
        value: String,
        conflict: Option<String>,
    },
    /// 읽기 전용 표시.
    Info {
        value: String,
    },
    /// 누르는 버튼. `command`가 있으면 그 커맨드를 부르고, 없으면 행의 값을 `true`로 보낸다.
    Button {
        label: String,
        #[serde(default)]
        command: Option<String>,
        /// 커맨드 인자 (JSON 객체).
        #[serde(default)]
        args_json: String,
        #[serde(default)]
        destructive: bool,
    },
}

impl Default for ControlVm {
    fn default() -> Self {
        ControlVm::Info { value: String::new() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingRowVm {
    /// 설정 키 (FR-SET-053). `window.gap`
    pub key: String,
    pub label: String,
    pub description: String,
    pub control: ControlVm,
    /// 기본값과 다른가.
    pub modified: bool,
    /// 값의 출처 층 ("기본값", "config.toml", "local.toml" …) (FR-SET-060).
    pub source: String,
    /// 설정 키를 행에 함께 보일지 (`settings.show_config_keys`).
    #[serde(default)]
    pub show_key: bool,
    pub disabled_reason: Option<String>,
    pub pro: bool,
    /// "이 기기에만 적용" 스위치의 상태. 없으면 고를 수 없는 행이다 (FR-SET-077).
    #[serde(default)]
    pub local: Option<bool>,
    /// 다른 층이 덮어쓰고 있을 때 기본 설정 파일의 값 (FR-SET-060).
    #[serde(default)]
    pub base: Option<String>,
    /// 이 항목의 설정 파일 오류 (FR-SET-066).
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SettingSectionVm {
    pub title: String,
    pub rows: Vec<SettingRowVm>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NavItemVm {
    pub id: String,
    pub title: String,
    pub icon: String,
    pub badge: String,
    /// 구분선 앞에서 새 묶음을 시작하는가.
    pub group_start: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AvailabilityVm {
    /// 그대로 쓸 수 있다. 셸은 카드 대신 작은 표식으로 보인다.
    #[serde(default)]
    pub ok: bool,
    /// "사용 가능", "권한 필요" …
    pub status: String,
    pub reason: String,
    pub remedy_label: Option<String>,
    pub remedy_command: Option<String>,
    /// 해결 커맨드의 인자 (JSON 객체).
    #[serde(default)]
    pub remedy_args: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingsPageVm {
    pub id: String,
    pub title: String,
    /// 사이드바와 같은 아이콘.
    #[serde(default)]
    pub icon: String,
    /// 이 화면이 하는 일 한 줄.
    #[serde(default)]
    pub about: String,
    /// 모듈 페이지면 켜고 끄는 스위치 (FR-SET-057).
    pub module_enabled: Option<bool>,
    /// 수명주기 상태와 리소스 사용 한 줄.
    pub usage: String,
    pub sections: Vec<SettingSectionVm>,
    pub availability: Vec<AvailabilityVm>,
    pub errors: Vec<String>,
    /// `errors`와 같은 순서. `settings.config.edit`에 넘기면 그 줄을 연다 (FR-SET-066).
    #[serde(default)]
    pub error_args: Vec<String>,
    /// `error_args` 버튼의 이름.
    #[serde(default)]
    pub error_open: String,
    /// 모듈 전체의 요약 상태: 사용 가능, 일부 사용 가능, 사용 불가 (FR-SET-055).
    #[serde(default)]
    pub summary: String,
    /// 강조하고 보이는 곳까지 옮길 행의 키 (FR-SET-051, 052).
    #[serde(default)]
    pub highlight: Option<String>,
    /// 이 화면의 링크 (`x://settings/…`).
    #[serde(default)]
    pub link: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SettingsVm {
    pub visible: bool,
    pub nav: Vec<NavItemVm>,
    pub page: SettingsPageVm,
    pub search: String,
    pub search_results: Vec<RowVm>,
    /// 셸이 그리는 고정 문구 (번역된 것).
    #[serde(default)]
    pub labels: std::collections::BTreeMap<String, String>,
}

/// 설정 창 의도.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "intent", rename_all = "snake_case")]
pub enum SettingsIntent {
    Navigate {
        page: String,
    },
    Search {
        text: String,
    },
    /// 값은 TOML 리터럴 문자열 (`8`, `true`, `"text"`, `["a"]`).
    SetValue {
        key: String,
        toml_value: String,
    },
    ResetKey {
        key: String,
    },
    /// "이 기기에만 적용" (FR-SET-077). 켜면 값을 `local.toml`로, 끄면 기본 설정 파일로 옮긴다.
    SetLocal {
        key: String,
        local: bool,
    },
    /// "설정 파일에서 보기" (FR-SET-053).
    RevealKey {
        key: String,
    },
    ResetSection {
        section: String,
    },
    SetModuleEnabled {
        module: String,
        enabled: bool,
    },
    RevealConfig,
    /// 단축키 칸이 누른 조합을 받기 시작했거나 마쳤다 (FR-CMD-020).
    RecordShortcut {
        on: bool,
    },
    Close,
}

// ───────────────────────────── 안전 모드 ─────────────────────────────

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SafeModeModuleVm {
    pub id: String,
    pub title: String,
    pub suspect: bool,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SafeModeVm {
    pub visible: bool,
    pub title: String,
    pub reason: String,
    pub reverted: Vec<String>,
    pub modules: Vec<SafeModeModuleVm>,
    /// 되돌린 목록의 제목과 의심 모듈의 표식.
    #[serde(default)]
    pub reverted_label: String,
    #[serde(default)]
    pub suspect_label: String,
    /// 다시 켠 모듈이 또 문제를 일으켜 껐다는 안내.
    #[serde(default)]
    pub note: Option<String>,
    /// 누르면 시트 `safe-mode`의 버튼으로 보낸다.
    #[serde(default)]
    pub buttons: Vec<SheetButtonVm>,
}

// ───────────────────────────── 셸 콜백 ─────────────────────────────

/// 코어 → 셸 콜백. 임의 스레드에서 올 수 있고 셸이 UI 스레드로 옮긴다 (07 §8.2 원칙 4).
pub trait ShellSink: Send + Sync {
    fn palette(&self, vm: PaletteVm);
    fn hud(&self, vm: HudVm);
    fn status_items(&self, vm: StatusItemsVm);
    fn panel(&self, vm: PanelVm);
    fn settings(&self, vm: SettingsVm);
    fn safe_mode(&self, vm: SafeModeVm);
    /// 셸이 해야 하는 일 (URL 열기, 권한 설정 열기 등).
    fn request(&self, request: ShellRequest);
    /// 모듈별 화면(오버레이, 편집기 등). `kind`는 셸 `ViewRouter`의 경로 이름이고 `vm`은 뷰 모델 JSON이다.
    /// 화면마다 메서드를 늘리지 않기 위한 공용 통로다.
    fn view(&self, _kind: &str, _vm: serde_json::Value) {}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case")]
pub enum ShellRequest {
    OpenUrl {
        url: String,
    },
    /// 기본 편집기로 연다. 줄로 갈 수 없는 편집기면 파일만 연다.
    EditFile {
        path: String,
        line: Option<u32>,
    },
    RevealFile {
        path: String,
    },
    OpenPermissionSettings {
        permission: String,
    },
    RequestPermission {
        permission: String,
    },
    /// `"system"` | `"light"` | `"dark"`
    SetTheme {
        theme: String,
    },
    Quit,
    /// 제거를 마쳤다. 자동으로 되살리는 등록까지 지우고 끝낸다 (FR-SET-112).
    QuitForGood,
    Restart,
}

/// 아무것도 하지 않는 싱크 (테스트, 헤드리스).
#[derive(Debug, Default)]
pub struct NullSink;

impl ShellSink for NullSink {
    fn palette(&self, _: PaletteVm) {}
    fn hud(&self, _: HudVm) {}
    fn status_items(&self, _: StatusItemsVm) {}
    fn panel(&self, _: PanelVm) {}
    fn settings(&self, _: SettingsVm) {}
    fn safe_mode(&self, _: SafeModeVm) {}
    fn request(&self, _: ShellRequest) {}
}

/// 팔레트를 새로 열 때의 시작 세대. 셸은 낮은 세대를 버리므로, 런처와 최소 팔레트가 번갈아 열리거나
/// 런처가 다시 시작돼도 항상 앞선 값에서 시작해야 한다.
pub fn next_palette_epoch() -> u64 {
    static EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst) << 32
}
