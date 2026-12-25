//! 확장 화면을 에이전트와 런처가 주고받는 꼴 (docs/10 §5.1, FR-LAU-048).
//!
//! 둘 다 신호로 흐르지만 값을 남기지 않는다([`SignalBus::emit`]): 확장이 보인 내용과 사용자가 친 검색어가 들어 있다.
//!
//! [`SignalBus::emit`]: crate::bus::SignalBus::emit

use serde::{Deserialize, Serialize};

/// 에이전트 → 런처. 값은 [`ExtView`], 닫을 때는 `null`.
pub const SIGNAL_EXT_VIEW: &str = "ui.ext.view";
/// 런처 → 에이전트. 값은 [`ExtEvent`].
pub const SIGNAL_EXT_EVENT: &str = "ui.ext.event";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExtItem {
    pub id: String,
    pub title: String,
    pub subtitle: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExtView {
    pub ext: String,
    /// 확장 이름. 어느 확장의 화면인지 늘 보인다.
    pub name: String,
    pub title: String,
    pub placeholder: String,
    pub items: Vec<ExtItem>,
    /// 거르기를 확장이 한다.
    pub live: bool,
    /// 상세 화면의 본문. 있으면 목록이 아니다.
    pub body: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtAction {
    Query(String),
    Select(String),
    /// 사용자가 화면을 떠났다.
    Close,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtEvent {
    pub ext: String,
    pub action: ExtAction,
}
