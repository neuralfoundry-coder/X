//! 압축 화면의 뷰 모델 (specs/04 §7).
//!
//! 묻는 창(암호, 한도, 충돌, 인코딩, 압축 옵션 …)은 모두 [`DialogVm`] 하나로 그린다. 어떤 창이 뜰지와
//! 값의 검사는 모듈이 정하고, 셸은 칸과 버튼을 그려 값을 돌려주기만 한다.

use serde::{Deserialize, Serialize};

use crate::ActionVm;

/// `ShellSink::view`의 종류 이름.
pub const VIEW_DIALOG: &str = "archive_dialog";
pub const VIEW_PICK: &str = "archive_pick";
pub const VIEW_JOBS: &str = "archive_jobs";
pub const VIEW_BROWSER: &str = "archive_browser";
pub const VIEW_PROMISE: &str = "archive_promise";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    /// 읽기 전용 글.
    Info,
    Text,
    Secure,
    Toggle,
    /// 펼침 목록.
    Choice,
    /// 모두 펼친 선택지. 선택지마다 설명이 붙는다.
    Radio,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OptionVm {
    pub value: String,
    pub label: String,
    /// 아래에 보일 줄들 (인코딩 후보의 실제 이름 등).
    #[serde(default)]
    pub detail: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldVm {
    pub id: String,
    pub kind: FieldKind,
    pub label: String,
    /// 토글은 `"true"`·`"false"`.
    pub value: String,
    pub options: Vec<OptionVm>,
    /// 바뀌는 즉시 돌려받는다.
    pub live: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ButtonVm {
    pub id: String,
    pub label: String,
    /// Enter로 눌린다.
    pub default: bool,
    /// Esc와 창 닫기로 눌린다.
    pub cancel: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DialogVm {
    pub id: u64,
    /// 거짓이면 닫는다.
    pub visible: bool,
    pub title: String,
    pub message: String,
    pub error: String,
    pub fields: Vec<FieldVm>,
    pub buttons: Vec<ButtonVm>,
}

/// 폴더·파일 고르기.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PickVm {
    pub id: u64,
    /// 참이면 폴더 하나, 거짓이면 파일과 폴더 여러 개.
    pub folder: bool,
    pub title: String,
    pub button: String,
    pub start: String,
    /// 최근 대상 (FR-ARC-012).
    pub recent: Vec<String>,
    pub recent_label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobVm {
    pub id: String,
    pub icon: String,
    pub title: String,
    pub detail: String,
    /// 0.0–1.0. 크기를 모르면 없다.
    pub fraction: Option<f32>,
    pub running: bool,
    pub buttons: Vec<ActionVm>,
    /// 거부·건너뜀·이름 바뀜 목록.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobsVm {
    /// 참이면 창을 앞으로 띄운다. 거짓이면 열려 있을 때 내용만 바꾼다.
    pub show: bool,
    pub title: String,
    pub empty: String,
    pub jobs: Vec<JobVm>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColumnVm {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntryRowVm {
    /// 압축 파일 안의 경로. 의도를 돌려줄 때 쓴다.
    pub path: String,
    pub name: String,
    pub icon: String,
    pub depth: u32,
    pub dir: bool,
    pub expanded: bool,
    pub size: String,
    pub packed: String,
    pub modified: String,
    pub encrypted: bool,
    /// 풀 때 거부될 항목이면 이유.
    pub warning: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EntryPreviewVm {
    pub path: String,
    pub title: String,
    pub text: String,
    /// 워커가 해석한 픽셀 (RGBA, base64). 셸은 원본 이미지를 해석하지 않는다.
    pub rgba: String,
    pub width: u32,
    pub height: u32,
    pub note: String,
}

/// 탐색 창 하나. 보이는 범위의 행만 담는다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BrowserVm {
    pub id: u64,
    pub visible: bool,
    pub title: String,
    /// 확장자와 실제 형식이 다를 때의 안내 등.
    pub notice: String,
    pub search: String,
    pub search_label: String,
    pub columns: Vec<ColumnVm>,
    pub sort: String,
    pub descending: bool,
    /// 전체 행 수와, 담은 행의 시작 위치.
    pub total: u32,
    pub offset: u32,
    pub rows: Vec<EntryRowVm>,
    pub status: String,
    /// 이름 인코딩이 선언되지 않은 압축 파일에서만 채운다 (FR-ARC-024).
    pub encodings: Vec<OptionVm>,
    pub encoding: String,
    pub encoding_label: String,
    pub preview: Option<EntryPreviewVm>,
    pub extract_selected: String,
    pub extract_all: String,
}

/// 파일 약속(탐색 창에서 끌어내기)의 끝.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromiseVm {
    pub token: u64,
    pub ok: bool,
}
