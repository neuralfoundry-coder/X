//! 다른 앱 제어 권한의 대상 앱별 상태 (macOS 27.3 이상, FR-SET-034·035, FR-WIN-084).
//!
//! 공개 API(`AXIsProcessTrustedWithOptions`의 대상 옵션)는 "모든 앱에 허용됐는가"와 "이 앱에 허용됐는가"만
//! 답한다. 거부와 아직 묻지 않음, "매번 묻기"인지는 답하지 않으므로 화면은 실제 호출에서 본 결과를 더한다.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// 이 앱만 제어가 허용되지 않았을 때의 이유. 권한 전체가 없는 경우와 구분한다.
pub const NOT_ALLOWED: &str = "pal.windows.app_not_allowed";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppAccess {
    Allowed,
    Denied,
    NotAsked,
}

/// OS의 답.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppControl {
    pub all: bool,
    /// 물어본 앱 가운데 허용된 것. `all`이면 비어 있다.
    pub allowed: BTreeSet<String>,
}
