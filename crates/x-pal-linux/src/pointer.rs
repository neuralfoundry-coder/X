//! 포인터 속도와 가속 (specs/07 §4.4). libinput의 값은 -1..1이고 X의 값은 0..1이다.

use std::sync::Arc;

use x_pal::*;
use x11rb::connection::Connection as _;
use x11rb::protocol::xinput::{ConnectionExt as _, DeviceType, XIChangePropertyAux};
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};

use crate::session::Compositor;
use crate::sway::Ipc;
use crate::util::{Roots, read, run, which};
use crate::x11::{X11, err};

const SCHEMA: &str = "org.gnome.desktop.peripherals.mouse";

enum Backend {
    X11(Arc<X11>),
    Gnome,
    Sway(Ipc),
    None,
}

pub struct LinuxPointer {
    backend: Backend,
    roots: Roots,
}

fn to_unit(v: f64) -> f64 {
    ((v + 1.0) / 2.0).clamp(0.0, 1.0)
}

fn from_unit(v: f64) -> f64 {
    v.clamp(0.0, 1.0) * 2.0 - 1.0
}

impl LinuxPointer {
    pub fn new(x11: Option<Arc<X11>>, compositor: Compositor, sway: Option<Ipc>, roots: Roots) -> Self {
        let backend = match (x11, sway) {
            (Some(x), _) => Backend::X11(x),
            (_, Some(s)) => Backend::Sway(s),
            _ if compositor == Compositor::Gnome && which("gsettings").is_some() => Backend::Gnome,
            _ => Backend::None,
        };
        Self { backend, roots }
    }

    /// 노드 이름(`event3`)이 가리키는 장치의 식별자와 종류.
    fn known(&self) -> Vec<(InputDevice, Option<String>)> {
        read(self.roots.proc.join("bus/input/devices")).map(|t| crate::devices::parse(&t)).unwrap_or_default()
    }

    /// libinput이 다루는 XInput 포인터 장치: (번호, X의 장치 식별자). 트랙패드는 마우스 설정의 대상이 아니다.
    fn x_devices(&self, x: &X11) -> PalResult<Vec<(u16, Option<String>)>> {
        let known = self.known();
        // 0은 모든 장치.
        let all = x.conn.xinput_xi_query_device(0u16).map_err(err)?.reply().map_err(err)?.infos;
        let mut out = Vec::new();
        for d in all.into_iter().filter(|d| d.type_ == DeviceType::SLAVE_POINTER) {
            if x_get(x, d.deviceid, "libinput Accel Speed")?.is_empty() {
                continue;
            }
            let node =
                String::from_utf8_lossy(&x_get(x, d.deviceid, "Device Node")?).trim_end_matches('\0').to_string();
            let node = node.rsplit('/').next().unwrap_or("").to_string();
            let dev = known.iter().find(|(_, n)| n.as_deref() == Some(&node)).map(|k| &k.0);
            if dev.is_some_and(|d| d.class == DeviceClass::Trackpad) {
                continue;
            }
            out.push((d.deviceid, dev.map(|d| d.id.clone())));
        }
        Ok(out)
    }

    fn x_target(&self, x: &X11, id: &str) -> PalResult<u16> {
        self.x_devices(x)?.into_iter().find(|d| d.1.as_deref() == Some(id)).map(|d| d.0).ok_or(PalError::NotFound)
    }
}

fn x_get(x: &X11, dev: u16, name: &str) -> PalResult<Vec<u8>> {
    let atom = x.conn.intern_atom(false, name.as_bytes()).map_err(err)?.reply().map_err(err)?.atom;
    let any = AtomEnum::ANY.into();
    Ok(x.conn
        .xinput_xi_get_property(dev, false, atom, any, 0, 64)
        .map_err(err)?
        .reply()
        .map_err(err)?
        .items
        .as_data8_or_raw())
}

/// 형식과 무관하게 바이트로.
trait Raw {
    fn as_data8_or_raw(&self) -> Vec<u8>;
}

impl Raw for x11rb::protocol::xinput::XIGetPropertyItems {
    fn as_data8_or_raw(&self) -> Vec<u8> {
        if let Some(d) = self.as_data8() {
            return d.clone();
        }
        self.as_data32().map(|d| d.iter().flat_map(|v| v.to_ne_bytes()).collect()).unwrap_or_default()
    }
}

fn x_set(x: &X11, dev: u16, name: &str, kind: &str, aux: &XIChangePropertyAux, n: u32) -> PalResult<()> {
    let atom = |s: &str| -> PalResult<u32> {
        Ok(x.conn.intern_atom(false, s.as_bytes()).map_err(err)?.reply().map_err(err)?.atom)
    };
    x.conn
        .xinput_xi_change_property(dev, PropMode::REPLACE, atom(name)?, atom(kind)?, n, aux)
        .map_err(err)?
        .check()
        .map_err(err)?;
    x.conn.flush().map_err(err)
}

fn x_values(x: &X11, dev: u16) -> PalResult<PointerValues> {
    let speed = x_get(x, dev, "libinput Accel Speed")?;
    let profile = x_get(x, dev, "libinput Accel Profile Enabled")?;
    Ok(PointerValues {
        speed: speed.first_chunk::<4>().map(|b| to_unit(f32::from_ne_bytes(*b).into())),
        // 첫 칸이 적응형(가속), 둘째 칸이 일정한 속도다.
        acceleration: profile.first().map(|a| *a != 0),
    })
}

fn x_write(x: &X11, dev: u16, v: PointerValues) -> PalResult<()> {
    if let Some(s) = v.speed {
        let aux = XIChangePropertyAux::Data32(vec![(from_unit(s) as f32).to_bits()]);
        x_set(x, dev, "libinput Accel Speed", "FLOAT", &aux, 1)?;
    }
    if let Some(a) = v.acceleration {
        // 장치마다 칸 수가 다르다(새 libinput은 사용자 곡선까지 세 칸).
        let n = x_get(x, dev, "libinput Accel Profile Enabled")?.len().max(2);
        let mut on = vec![0u8; n];
        on[usize::from(!a)] = 1;
        let aux = XIChangePropertyAux::Data8(on);
        x_set(x, dev, "libinput Accel Profile Enabled", "INTEGER", &aux, n as u32)?;
    }
    Ok(())
}

fn gsettings(args: &[&str]) -> PalResult<String> {
    run("gsettings", args).map(|s| s.trim().trim_matches('\'').to_string())
}

fn no<T>() -> PalResult<T> {
    Err(PalError::unsupported("pal.linux.no_pointer"))
}

/// sway의 포인터 장치 하나의 libinput 설정.
fn sway_pointer(s: &Ipc) -> PalResult<serde_json::Value> {
    let all = s.ask(crate::sway::GET_INPUTS, "")?;
    let p = all.as_array().and_then(|a| a.iter().find(|d| d["type"] == "pointer" && d["libinput"].is_object()));
    p.map(|d| d["libinput"].clone()).ok_or(PalError::NotFound)
}

impl PointerSettings for LinuxPointer {
    fn capabilities(&self) -> Capability {
        match self.backend {
            Backend::None => Capability::unsupported("pal.linux.no_pointer"),
            _ => Capability::available(),
        }
    }

    fn get(&self) -> PalResult<PointerValues> {
        match &self.backend {
            Backend::X11(x) => match self.x_devices(x)?.first() {
                Some(d) => x_values(x, d.0),
                None => Err(PalError::NotFound),
            },
            Backend::Gnome => Ok(PointerValues {
                speed: gsettings(&["get", SCHEMA, "speed"])?.parse().ok().map(to_unit),
                acceleration: Some(gsettings(&["get", SCHEMA, "accel-profile"])? != "flat"),
            }),
            Backend::Sway(s) => {
                let l = sway_pointer(s)?;
                Ok(PointerValues {
                    speed: l["accel_speed"].as_f64().map(to_unit),
                    acceleration: l["accel_profile"].as_str().map(|p| p != "flat"),
                })
            }
            Backend::None => no(),
        }
    }

    fn set(&self, v: PointerValues) -> PalResult<()> {
        match &self.backend {
            Backend::X11(x) => {
                let devs = self.x_devices(x)?;
                if devs.is_empty() {
                    return Err(PalError::NotFound);
                }
                devs.iter().try_for_each(|d| x_write(x, d.0, v))
            }
            Backend::Gnome => {
                if let Some(s) = v.speed {
                    gsettings(&["set", SCHEMA, "speed", &format!("{:.4}", from_unit(s))])?;
                }
                if let Some(a) = v.acceleration {
                    gsettings(&["set", SCHEMA, "accel-profile", if a { "adaptive" } else { "flat" }])?;
                }
                Ok(())
            }
            Backend::Sway(s) => {
                if let Some(v) = v.speed {
                    s.command(&format!("input type:pointer pointer_accel {:.4}", from_unit(v)))?;
                }
                if let Some(a) = v.acceleration {
                    s.command(&format!("input type:pointer accel_profile {}", if a { "adaptive" } else { "flat" }))?;
                }
                Ok(())
            }
            Backend::None => no(),
        }
    }

    fn natural_scroll(&self) -> PalResult<Option<bool>> {
        Ok(match &self.backend {
            Backend::X11(x) => {
                let Some(d) = self.x_devices(x)?.first().map(|d| d.0) else { return Ok(None) };
                x_get(x, d, "libinput Natural Scrolling Enabled")?.first().map(|b| *b != 0)
            }
            Backend::Gnome => Some(gsettings(&["get", SCHEMA, "natural-scroll"])? == "true"),
            Backend::Sway(s) => sway_pointer(s).ok().and_then(|l| l["natural_scroll"].as_str().map(|n| n == "enabled")),
            Backend::None => None,
        })
    }

    fn watch_natural_scroll(&self, listener: Listener<()>) {
        if !matches!(self.backend, Backend::Gnome) {
            return;
        }
        let mut c = std::process::Command::new("gsettings");
        c.args(["monitor", SCHEMA, "natural-scroll"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped());
        let _ = std::thread::Builder::new().name("x-gsettings".into()).spawn(move || {
            use std::io::BufRead;
            let Ok(mut child) = c.spawn() else { return };
            if let Some(o) = child.stdout.take() {
                std::io::BufReader::new(o).lines().map_while(Result::ok).for_each(|_| listener(()));
            }
            let _ = child.wait();
        });
    }

    fn device_capabilities(&self) -> Capability {
        match self.backend {
            Backend::X11(_) => Capability::available(),
            _ => Capability::unsupported("pal.pointer.per_device"),
        }
    }

    fn get_device(&self, id: &str) -> PalResult<PointerValues> {
        match &self.backend {
            Backend::X11(x) => x_values(x, self.x_target(x, id)?),
            _ => Err(PalError::unsupported("pal.pointer.per_device")),
        }
    }

    fn set_device(&self, id: &str, v: PointerValues) -> PalResult<()> {
        match &self.backend {
            Backend::X11(x) => x_write(x, self.x_target(x, id)?, v),
            _ => Err(PalError::unsupported("pal.pointer.per_device")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_maps_to_libinput_range() {
        assert_eq!((from_unit(0.0), from_unit(0.5), from_unit(1.0)), (-1.0, 0.0, 1.0));
        assert_eq!(to_unit(from_unit(0.3)), 0.3);
        assert_eq!(to_unit(5.0), 1.0);
        let p = LinuxPointer::new(None, Compositor::Other, None, Roots::from_env());
        assert!(!p.capabilities().is_available() && p.set(PointerValues::default()).is_err());
    }
}
