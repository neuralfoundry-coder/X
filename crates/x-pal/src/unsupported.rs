//! 모든 서비스가 `Unsupported`를 돌려주는 PAL. 아직 구현하지 않은 OS·서비스의 바탕이다.
//! 지원하지 않는 것을 지원하는 척하지 않는다 (18 §4 규칙 17).

use std::sync::Arc;

use crate::capability::*;
use crate::geom::*;
use crate::input::{HookCore, InputHub};
use crate::services::*;
use crate::{OsKind, Platform};

const REASON: &str = "pal.common.unsupported";

#[derive(Debug, Default, Clone, Copy)]
pub struct Unsupported;

pub(crate) fn cap() -> Capability {
    Capability::unsupported(REASON)
}
fn err<T>() -> PalResult<T> {
    Err(PalError::unsupported(REASON))
}

impl Displays for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn displays(&self) -> PalResult<Vec<Display>> {
        err()
    }
    fn watch(&self, _: Listener<()>) {}
}
impl Windows for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn focused(&self) -> PalResult<Option<WindowInfo>> {
        err()
    }
    fn get(&self, _: WindowId) -> PalResult<WindowInfo> {
        err()
    }
    fn list(&self) -> PalResult<Vec<WindowInfo>> {
        err()
    }
    fn set_frame(&self, _: WindowId, _: Rect) -> PalResult<()> {
        err()
    }
    fn focus(&self, _: WindowId) -> PalResult<()> {
        err()
    }
    fn watch(&self, _: Listener<WindowEvent>) {}
}
impl InputHub for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn install(&self, _: HookCore) -> PalResult<()> {
        err()
    }
    fn uninstall(&self) {}
    fn installed(&self) -> bool {
        false
    }
    fn synthesize_scroll(&self, _: f64, _: f64) -> PalResult<()> {
        err()
    }
    fn release_synthesized(&self) {}
}
impl PowerAssertions for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn acquire(&self, _: AwakeKind, _: &str) -> PalResult<AssertionId> {
        err()
    }
    fn release(&self, _: AssertionId) -> PalResult<()> {
        err()
    }
}
impl Battery for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn read(&self) -> PalResult<BatteryState> {
        err()
    }
}
impl Sensors for Unsupported {
    fn capabilities(&self, _: SensorGroup) -> Capability {
        cap()
    }
    fn cpu(&self) -> PalResult<CpuSample> {
        err()
    }
    fn memory(&self) -> PalResult<MemorySample> {
        err()
    }
    fn volumes(&self) -> PalResult<Vec<VolumeSample>> {
        err()
    }
    fn disk_io(&self) -> PalResult<DiskIoCounters> {
        err()
    }
    fn network(&self) -> PalResult<Vec<NetCounters>> {
        err()
    }
    fn temperatures(&self) -> PalResult<Vec<(String, f32)>> {
        err()
    }
}
impl Processes for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn list(&self) -> PalResult<Vec<ProcessSample>> {
        err()
    }
    fn terminate(&self, _: i32, _: bool) -> PalResult<()> {
        err()
    }
}
impl PointerSettings for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn get(&self) -> PalResult<PointerValues> {
        err()
    }
    fn set(&self, _: PointerValues) -> PalResult<()> {
        err()
    }
}
impl Devices for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn list(&self) -> PalResult<Vec<InputDevice>> {
        err()
    }
    fn watch(&self, _: Listener<()>) {}
}
impl Apps for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn list(&self) -> PalResult<Vec<AppEntry>> {
        err()
    }
    fn launch(&self, _: &str) -> PalResult<()> {
        err()
    }
    fn watch(&self, _: Listener<()>) {}
}
impl FileSearch for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn query(&self, _: &str, _: &[String], _: usize) -> PalResult<Vec<FileHit>> {
        err()
    }
    fn open(&self, _: &str) -> PalResult<()> {
        err()
    }
    fn reveal(&self, _: &str) -> PalResult<()> {
        err()
    }
}
impl Clipboard for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn change_count(&self) -> PalResult<u64> {
        err()
    }
    fn read(&self) -> PalResult<ClipContent> {
        err()
    }
    fn write(&self, _: &ClipContent) -> PalResult<()> {
        err()
    }
}
impl TextInjection for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn paste(&self) -> PalResult<()> {
        err()
    }
}
impl SystemActions for Unsupported {
    fn capabilities(&self, _: SystemAction) -> Capability {
        cap()
    }
    fn perform(&self, _: SystemAction) -> PalResult<()> {
        err()
    }
}
impl SystemState for Unsupported {
    fn capabilities(&self) -> Capability {
        cap()
    }
    fn idle_seconds(&self) -> PalResult<f64> {
        err()
    }
    fn lid_closed(&self) -> PalResult<Option<bool>> {
        Ok(None)
    }
    fn on_ac_power(&self) -> PalResult<Option<bool>> {
        Ok(None)
    }
    fn watch(&self, _: Listener<SystemEvent>) {}
}
impl Secrets for Unsupported {
    fn get(&self, _: &str) -> PalResult<Option<Vec<u8>>> {
        err()
    }
    fn set(&self, _: &str, _: &[u8]) -> PalResult<()> {
        err()
    }
    fn delete(&self, _: &str) -> PalResult<()> {
        err()
    }
}

/// 모든 서비스가 미지원인 [`Platform`]. OS별 구현은 이것을 바탕으로 서비스를 하나씩 바꿔 끼운다.
pub fn platform(os: OsKind) -> Platform {
    let u = Arc::new(Unsupported);
    Platform {
        os,
        displays: u.clone(),
        windows: u.clone(),
        input: u.clone(),
        power: u.clone(),
        battery: u.clone(),
        sensors: u.clone(),
        processes: u.clone(),
        pointer: u.clone(),
        devices: u.clone(),
        apps: u.clone(),
        files: u.clone(),
        clipboard: u.clone(),
        text: u.clone(),
        system_actions: u.clone(),
        system_state: u.clone(),
        secrets: u.clone(),
        capture: u.clone(),
        menubar: u.clone(),
        notifications: u.clone(),
        charge: u.clone(),
        network: u.clone(),
        peripherals: u.clone(),
        selection: u.clone(),
        file_ops: u.clone(),
        host: u.clone(),
    }
}
