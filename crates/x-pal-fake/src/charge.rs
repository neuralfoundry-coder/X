//! `ChargeControl`의 가짜 구현.

use x_pal::*;

use crate::Fake;

#[derive(Clone, Debug, Default)]
pub struct FakeCharge {
    /// `None`이면 충전 상한을 쓸 수 없는 기기다.
    pub caps: Option<ChargeCaps>,
    pub limit: Option<u8>,
    /// 쓰기를 받아들이는 척하고 값을 바꾸지 않는다.
    pub ignore_writes: bool,
    pub writes: Vec<u8>,
    pub helper: HelperState,
    /// `install_helper`가 불린 횟수.
    pub installs: u32,
    pub energy_modes: Vec<EnergyMode>,
    /// (어댑터, 배터리)로 쓸 때의 에너지 모드.
    pub energy: [Option<EnergyMode>; 2],
    /// 덮개 닫힘 모드를 지원하는 기기인가.
    pub lid: bool,
    pub lid_awake: bool,
}

impl Fake {
    /// macOS처럼 80–100%를 5% 단위로 받는 기기.
    pub fn enable_charge(&self, current: u8) {
        let mut w = self.world.lock();
        w.charge.caps = Some(ChargeCaps { limits: vec![80, 85, 90, 95, 100], extended: Vec::new() });
        w.charge.limit = Some(current);
    }
}

impl Fake {
    /// 특권 헬퍼까지 허용한 기기. 50–100%를 1% 단위로 받는다.
    pub fn enable_helper(&self) {
        let mut w = self.world.lock();
        w.charge.helper = HelperState::Ready;
        if let Some(c) = &mut w.charge.caps {
            c.extended = (50..=100).filter(|v| !c.limits.contains(v)).collect();
        }
    }
}

impl ChargeControl for Fake {
    fn capabilities(&self) -> Capability<ChargeCaps> {
        match self.world.lock().charge.caps.clone() {
            Some(c) => Capability::Available(c),
            None => {
                Capability::blocked("pal.charge.shortcuts_missing", Remedy::Manual("pal.charge.shortcuts_howto".into()))
            }
        }
    }
    fn read(&self) -> PalResult<ChargeState> {
        self.check("charge_read")?;
        Ok(ChargeState { limit: self.world.lock().charge.limit })
    }
    fn set_limit(&self, percent: u8) -> PalResult<()> {
        self.check("charge")?;
        let mut w = self.world.lock();
        w.charge.writes.push(percent);
        if !w.charge.ignore_writes {
            w.charge.limit = Some(percent);
        }
        Ok(())
    }
    fn lid_capabilities(&self) -> Capability {
        if self.world.lock().charge.lid {
            Capability::available()
        } else {
            Capability::blocked("pal.charge.lid_helper", Remedy::InstallCompanion(Companion::PrivilegedHelper))
        }
    }
    fn set_lid_awake(&self, on: bool) -> PalResult<()> {
        ChargeControl::lid_capabilities(self).require()?;
        self.world.lock().charge.lid_awake = on;
        Ok(())
    }
    fn energy_modes(&self) -> Vec<EnergyMode> {
        self.world.lock().charge.energy_modes.clone()
    }
    fn energy_mode(&self, on_battery: bool) -> PalResult<Option<EnergyMode>> {
        Ok(self.world.lock().charge.energy[usize::from(on_battery)])
    }
    fn set_energy_mode(&self, on_battery: bool, mode: EnergyMode) -> PalResult<()> {
        self.check("energy")?;
        self.world.lock().charge.energy[usize::from(on_battery)] = Some(mode);
        Ok(())
    }
    fn menu_icon_url(&self) -> Option<String> {
        Some("x-test:menubar".into())
    }
    fn helper(&self) -> HelperState {
        self.world.lock().charge.helper
    }
    fn install_helper(&self) -> PalResult<HelperState> {
        self.check("helper")?;
        let mut w = self.world.lock();
        w.charge.installs += 1;
        if w.charge.helper == HelperState::Missing {
            w.charge.helper = HelperState::NeedsApproval;
        }
        Ok(w.charge.helper)
    }
    fn settings_url(&self) -> Option<String> {
        Some("x-test:battery".into())
    }
}
