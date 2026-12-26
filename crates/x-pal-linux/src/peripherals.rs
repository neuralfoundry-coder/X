//! USB·블루투스·오디오 출력 (specs/09 §4.2).

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::Duration;

use x_pal::*;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

use crate::bus::{Buses, SignalRule, call, changed, on_signals, proxy};
use crate::util::{Roots, entries, read, run, watch_dirs, which};

const BLUEZ: &str = "org.bluez";
const DEVICE: &str = "org.bluez.Device1";

pub struct LinuxPeripherals {
    roots: Roots,
    buses: Buses,
}

impl LinuxPeripherals {
    pub fn new(roots: Roots, buses: Buses) -> Self {
        Self { roots, buses }
    }
}

/// `pactl -f json list sinks`에서 이 이름의 설명.
fn sink_description(json: &str, name: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let s = v.as_array()?.iter().find(|s| s["name"] == name)?;
    Some(s["description"].as_str().unwrap_or(name).to_string())
}

impl Peripherals for LinuxPeripherals {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn usb(&self) -> PalResult<Vec<(u16, u16)>> {
        let hex = |p: std::path::PathBuf| u16::from_str_radix(&read(p)?, 16).ok();
        Ok(entries(self.roots.sys.join("bus/usb/devices"))
            .into_iter()
            .filter_map(|d| Some((hex(d.join("idVendor"))?, hex(d.join("idProduct"))?)))
            // 리눅스가 만든 루트 허브.
            .filter(|(v, _)| *v != 0x1d6b)
            .collect())
    }

    fn bluetooth(&self) -> PalResult<Vec<String>> {
        type Objects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;
        let p = proxy(&self.buses.system()?, BLUEZ, "/", "org.freedesktop.DBus.ObjectManager")?;
        let all: Objects = call(&p, "GetManagedObjects", &())?;
        let mut names: Vec<String> = all
            .values()
            .filter_map(|o| o.get(DEVICE))
            .filter(|d| d.get("Connected").and_then(|v| bool::try_from(v).ok()) == Some(true))
            .filter_map(|d| <&str>::try_from(d.get("Alias").or(d.get("Name"))?).ok().map(String::from))
            .collect();
        names.sort();
        Ok(names)
    }

    fn audio_output(&self) -> PalResult<Option<String>> {
        if which("pactl").is_none() {
            return Err(PalError::unsupported("pal.linux.no_pactl"));
        }
        let name = run("pactl", &["get-default-sink"])?.trim().to_string();
        if name.is_empty() || name == "@DEFAULT_SINK@" || name == "auto_null" {
            return Ok(None);
        }
        let list = run("pactl", &["-f", "json", "list", "sinks"]).unwrap_or_default();
        Ok(Some(sink_description(&list, &name).unwrap_or(name)))
    }

    fn watch(&self, kind: PeripheralKind, listener: Listener<()>) {
        match kind {
            PeripheralKind::Usb => {
                watch_dirs(
                    vec![self.roots.dev.join("bus/usb")],
                    true,
                    Duration::from_millis(300),
                    move || listener(()),
                );
            }
            PeripheralKind::Bluetooth => {
                let Ok(c) = self.buses.system() else { return };
                let rule = SignalRule {
                    iface: Some("org.freedesktop.DBus.Properties"),
                    member: Some("PropertiesChanged"),
                    path: None,
                };
                let _ = on_signals(&c, &[rule], "x-bluetooth", move |m| {
                    if changed(m).is_some_and(|(i, p)| i == DEVICE && p.contains_key("Connected")) {
                        listener(());
                    }
                    true
                });
            }
            PeripheralKind::AudioOutput => {
                let mut c = Command::new("pactl");
                c.arg("subscribe").env("LC_ALL", "C").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
                let _ = std::thread::Builder::new().name("x-audio".into()).spawn(move || {
                    let Ok(mut child) = c.spawn() else { return };
                    let Some(out) = child.stdout.take() else { return };
                    // 기본 장치가 바뀌면 서버 이벤트가, 장치가 꽂히고 빠지면 싱크 이벤트가 온다.
                    for l in BufReader::new(out).lines().map_while(Result::ok) {
                        if l.contains(" on server") || (l.contains(" on sink ") && !l.contains("'change'")) {
                            listener(());
                        }
                    }
                    let _ = child.wait();
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testfs::tree;

    #[test]
    fn usb_ids_skip_root_hubs() {
        let d = tree(&[
            ("sys/bus/usb/devices/usb1/idVendor", "1d6b"),
            ("sys/bus/usb/devices/usb1/idProduct", "0002"),
            ("sys/bus/usb/devices/1-1/idVendor", "046d"),
            ("sys/bus/usb/devices/1-1/idProduct", "c52b"),
            ("sys/bus/usb/devices/1-1:1.0/bInterfaceClass", "03"),
        ]);
        let p = LinuxPeripherals::new(Roots::under(d.path()), Buses::from_env());
        assert_eq!(p.usb().unwrap(), [(0x046d, 0xc52b)]);
    }

    #[test]
    fn sink_names_are_readable() {
        let j = r#"[{"name":"a","description":"스피커"},{"name":"b"}]"#;
        assert_eq!(sink_description(j, "a").as_deref(), Some("스피커"));
        assert_eq!(sink_description(j, "b").as_deref(), Some("b"));
        assert_eq!(sink_description(j, "c"), None);
    }
}
