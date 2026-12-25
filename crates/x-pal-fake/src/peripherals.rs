//! `Peripherals`의 가짜 구현.

use std::collections::HashMap;

use x_pal::*;

use crate::Fake;

#[derive(Default)]
pub struct PeripheralWorld {
    pub usb: Vec<(u16, u16)>,
    pub bluetooth: Vec<String>,
    pub audio_output: Option<String>,
    pub listeners: HashMap<PeripheralKind, Vec<Listener<()>>>,
}

impl Fake {
    pub fn set_usb(&self, devices: &[(u16, u16)]) {
        self.with(|w| w.peripherals.usb = devices.to_vec());
        self.peripheral_changed(PeripheralKind::Usb);
    }
    pub fn set_bluetooth(&self, names: &[&str]) {
        self.with(|w| w.peripherals.bluetooth = names.iter().map(|s| s.to_string()).collect());
        self.peripheral_changed(PeripheralKind::Bluetooth);
    }
    pub fn set_audio_output(&self, name: Option<&str>) {
        self.with(|w| w.peripherals.audio_output = name.map(String::from));
        self.peripheral_changed(PeripheralKind::AudioOutput);
    }
    fn peripheral_changed(&self, kind: PeripheralKind) {
        self.notify(|w| w.peripherals.listeners.entry(kind).or_default(), ());
    }
    /// 그 종류에 걸린 구독 수 (지연 관찰 확인용).
    pub fn peripheral_watchers(&self, kind: PeripheralKind) -> usize {
        self.with(|w| w.peripherals.listeners.get(&kind).map_or(0, Vec::len))
    }
}

impl Peripherals for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("peripherals")
    }
    fn usb(&self) -> PalResult<Vec<(u16, u16)>> {
        self.check("peripherals")?;
        Ok(self.with(|w| w.peripherals.usb.clone()))
    }
    fn bluetooth(&self) -> PalResult<Vec<String>> {
        self.check("peripherals")?;
        Ok(self.with(|w| w.peripherals.bluetooth.clone()))
    }
    fn audio_output(&self) -> PalResult<Option<String>> {
        self.check("peripherals")?;
        Ok(self.with(|w| w.peripherals.audio_output.clone()))
    }
    fn watch(&self, kind: PeripheralKind, listener: Listener<()>) {
        self.with(|w| w.peripherals.listeners.entry(kind).or_default().push(listener));
    }
}
