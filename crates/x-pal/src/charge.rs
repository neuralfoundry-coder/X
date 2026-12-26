//! 충전 제어 (specs/06, ADR-012). OS가 제공하는 충전 상한을 조정할 뿐이며 SMC를 쓰지 않는다.
//! 충전 전류와 온도 보호는 언제나 펌웨어가 맡는다.

use serde::{Deserialize, Serialize};

use crate::capability::*;
use crate::unsupported::Unsupported;

/// 백엔드가 받아들이는 상한 값 (FR-PWR-041).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChargeCaps {
    /// 설정할 수 있는 값(%). 오름차순이며 공식 범위(80–100) 안이다.
    pub limits: Vec<u8>,
    /// 공식 목록에 없는 값 (FR-PWR-042). 80% 미만과, 열 보호가 지금 잔량에 멈추는 데 쓰는 1% 단위 값이다.
    /// 문서화되지 않은 경로를 쓰는 백엔드만 채운다.
    pub extended: Vec<u8>,
}

impl ChargeCaps {
    /// 화면에서 고르게 할 값. 1% 단위를 모두 늘어놓지 않는다.
    pub fn choices(&self, extended: bool) -> Vec<u8> {
        let mut v = self.limits.clone();
        if extended {
            v.extend(self.extended.iter().filter(|p| **p % 5 == 0));
        }
        v.sort_unstable();
        v.dedup();
        v
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChargeState {
    /// OS가 지금 적용 중인 상한. 읽을 수 없으면 `None`.
    pub limit: Option<u8>,
}

/// 80% 미만 상한에 필요한 특권 헬퍼의 상태.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HelperState {
    /// 이 OS에는 헬퍼로 하는 일이 없다.
    #[default]
    None,
    Missing,
    /// 등록했고 사용자가 시스템 설정에서 허용하기를 기다린다.
    NeedsApproval,
    Ready,
}

/// OS의 에너지 모드 (FR-PWR-080).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnergyMode {
    Automatic,
    Low,
    High,
}

impl EnergyMode {
    pub const ALL: [EnergyMode; 3] = [EnergyMode::Automatic, EnergyMode::Low, EnergyMode::High];

    pub fn id(self) -> &'static str {
        ["automatic", "low", "high"][self as usize]
    }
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
    fn helper(&self) -> HelperState {
        HelperState::None
    }
    /// 헬퍼를 등록한다. 승인이 필요하면 그 설정 화면을 연다. 승인은 사용자만 할 수 있다.
    fn install_helper(&self) -> PalResult<HelperState> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// 고를 수 있는 에너지 모드. 비어 있으면 이 기기에는 없다.
    fn energy_modes(&self) -> Vec<EnergyMode> {
        Vec::new()
    }
    /// 그 전원으로 쓸 때의 에너지 모드.
    fn energy_mode(&self, _on_battery: bool) -> PalResult<Option<EnergyMode>> {
        Ok(None)
    }
    fn set_energy_mode(&self, _on_battery: bool, _mode: EnergyMode) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// OS 자신의 메뉴바 배터리 아이콘을 끄는 설정 화면의 URL.
    fn menu_icon_url(&self) -> Option<String> {
        None
    }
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
