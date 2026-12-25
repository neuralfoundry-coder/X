//! 네트워크 상태 (specs/09 §4.2).

use serde::{Deserialize, Serialize};

use crate::capability::*;
use crate::services::Listener;
use crate::unsupported::Unsupported;

/// 기본 경로가 쓰는 연결의 종류.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetworkKind {
    #[default]
    None,
    Wifi,
    Ethernet,
    Other,
}

impl NetworkKind {
    pub fn id(self) -> &'static str {
        match self {
            NetworkKind::None => "none",
            NetworkKind::Wifi => "wifi",
            NetworkKind::Ethernet => "ethernet",
            NetworkKind::Other => "other",
        }
    }
}

pub trait Network: Send + Sync {
    fn capabilities(&self) -> Capability;
    fn kind(&self) -> PalResult<NetworkKind>;
    /// 연결된 Wi-Fi 이름. 연결이 없으면 `None`. 위치 권한이 없으면 `Blocked`다.
    /// 이름은 위치를 드러내므로 로그에 남기지 않는다.
    fn ssid(&self) -> PalResult<Option<String>>;
    /// 연결이 바뀌면 알린다. 폴링하지 않는다.
    fn watch(&self, listener: Listener<()>);
}

impl Network for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
    fn kind(&self) -> PalResult<NetworkKind> {
        crate::unsupported::err()
    }
    fn ssid(&self) -> PalResult<Option<String>> {
        crate::unsupported::err()
    }
    fn watch(&self, _: Listener<()>) {}
}
