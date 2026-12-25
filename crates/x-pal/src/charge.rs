//! 충전 제어 (specs/06, ADR-012). OS가 제공하는 충전 상한을 조정할 뿐이며 SMC를 쓰지 않는다.

use serde::{Deserialize, Serialize};

use crate::capability::*;
use crate::unsupported::Unsupported;

/// 백엔드가 받아들이는 상한 값 (FR-PWR-041).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChargeCaps {
    /// 설정할 수 있는 값(%). 오름차순이며 공식 범위(80–100) 안이다.
    pub limits: Vec<u8>,
    /// 80% 미만 값 (FR-PWR-042). 문서화되지 않은 경로를 쓰는 백엔드만 채운다.
    pub extended: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChargeState {
    /// OS가 지금 적용 중인 상한. 읽을 수 없으면 `None`.
    pub limit: Option<u8>,
}

pub trait ChargeControl: Send + Sync {
    /// 상한을 바꿀 수 있는가. 바꿀 수 없어도 [`ChargeControl::read`]는 될 수 있다.
    fn capabilities(&self) -> Capability<ChargeCaps>;
    fn read(&self) -> PalResult<ChargeState>;
    /// 상한을 쓴다. 호출 쪽이 바꾸기 전에 원래 값을 장부에 적고, 쓴 뒤 `read`로 확인한다.
    fn set_limit(&self, percent: u8) -> PalResult<()>;
    /// 덮개 닫힘 모드 (FR-PWR-011).
    fn lid_capabilities(&self) -> Capability;
    fn set_lid_awake(&self, on: bool) -> PalResult<()>;
    /// OS의 배터리 설정 화면 URL.
    fn settings_url(&self) -> Option<String> {
        None
    }
}

impl ChargeControl for Unsupported {
    fn capabilities(&self) -> Capability<ChargeCaps> {
        Capability::unsupported("pal.common.unsupported")
    }
    fn read(&self) -> PalResult<ChargeState> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn set_limit(&self, _: u8) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn lid_capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
    fn set_lid_awake(&self, _: bool) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
}
