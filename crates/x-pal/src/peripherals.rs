//! 주변 장치 연결 상태 (specs/09 §4.2).

use crate::capability::*;
use crate::services::Listener;
use crate::unsupported::Unsupported;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PeripheralKind {
    Usb,
    Bluetooth,
    AudioOutput,
}

pub trait Peripherals: Send + Sync {
    fn capabilities(&self) -> Capability;
    /// 연결된 USB 장치의 `(제조사 ID, 제품 ID)`.
    fn usb(&self) -> PalResult<Vec<(u16, u16)>>;
    /// 연결된 블루투스 장치의 이름.
    fn bluetooth(&self) -> PalResult<Vec<String>>;
    /// 기본 출력 장치의 이름.
    fn audio_output(&self) -> PalResult<Option<String>>;
    /// 그 종류의 연결이 바뀌면 알린다. 폴링하지 않는다.
    fn watch(&self, kind: PeripheralKind, listener: Listener<()>);
}

impl Peripherals for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
    fn usb(&self) -> PalResult<Vec<(u16, u16)>> {
        crate::unsupported::err()
    }
    fn bluetooth(&self) -> PalResult<Vec<String>> {
        crate::unsupported::err()
    }
    fn audio_output(&self) -> PalResult<Option<String>> {
        crate::unsupported::err()
    }
    fn watch(&self, _: PeripheralKind, _: Listener<()>) {}
}
