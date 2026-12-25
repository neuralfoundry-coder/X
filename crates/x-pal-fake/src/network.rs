//! `Network`의 가짜 구현.

use x_pal::*;

use crate::Fake;

#[derive(Default)]
pub struct NetworkWorld {
    pub kind: NetworkKind,
    pub ssid: Option<String>,
    pub listeners: Vec<Listener<()>>,
}

impl Fake {
    pub fn set_network(&self, kind: NetworkKind, ssid: Option<&str>) {
        self.with(|w| {
            w.net.kind = kind;
            w.net.ssid = ssid.map(String::from);
        });
        self.notify(|w| &mut w.net.listeners, ());
    }
}

impl Network for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("network")
    }
    fn kind(&self) -> PalResult<NetworkKind> {
        self.check("network")?;
        Ok(self.with(|w| w.net.kind))
    }
    fn ssid(&self) -> PalResult<Option<String>> {
        self.check("ssid")?;
        Ok(self.with(|w| w.net.ssid.clone()))
    }
    fn watch(&self, listener: Listener<()>) {
        self.with(|w| w.net.listeners.push(listener));
    }
}
