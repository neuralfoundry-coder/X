//! 충전 상한 (08 §5.3 충전 제어, FR-PWR-070). 커널 드라이버가 임계값 파일을 줄 때만 된다.
//!
//! 1. 임계값 파일에 쓸 수 있으면(패키지의 udev 규칙이나 헬퍼가 권한을 준 경우) 임의의 상한을 쓴다.
//! 2. 아니면 UPower의 "배터리 건강 보존"을 켜고 끈다. 값은 UPower가 정한다.
//! 3. 둘 다 안 되면 헬퍼가 필요하다고 알린다.

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use x_pal::*;

use crate::battery::system_batteries;
use crate::bus::{Buses, LOGIND, UPOWER, call, prop, proxy};
use crate::util::{Roots, io_err, read_num};

const END: &str = "charge_control_end_threshold";
const START: &str = "charge_control_start_threshold";

pub struct LinuxCharge {
    roots: Roots,
    buses: Buses,
    lid: Mutex<Option<OwnedFd>>,
}

enum Backend {
    Sysfs(Vec<PathBuf>),
    Upower(zbus::blocking::Proxy<'static>, u8),
}

fn writable(p: &Path) -> bool {
    // 열기만 하고 쓰지 않는다.
    std::fs::OpenOptions::new().write(true).open(p).is_ok()
}

impl LinuxCharge {
    pub fn new(roots: Roots, buses: Buses) -> Self {
        Self { roots, buses, lid: Mutex::new(None) }
    }

    fn batteries(&self) -> Result<Vec<PathBuf>, Capability<ChargeCaps>> {
        let all = system_batteries(&self.roots);
        if all.is_empty() {
            return Err(Capability::unsupported("pal.charge.no_battery"));
        }
        let with: Vec<_> = all.into_iter().filter(|b| b.join(END).exists()).collect();
        if with.is_empty() { Err(Capability::unsupported("pal.charge.no_driver")) } else { Ok(with) }
    }

    fn backend(&self) -> Result<Backend, Capability<ChargeCaps>> {
        let b = self.batteries()?;
        if b.iter().all(|b| writable(&b.join(END))) {
            return Ok(Backend::Sysfs(b));
        }
        self.upower().map(|(p, end)| Backend::Upower(p, end)).ok_or_else(|| {
            Capability::blocked("pal.charge.helper", Remedy::InstallCompanion(Companion::PrivilegedHelper))
        })
    }

    /// UPower가 상한을 켜고 끌 수 있다고 하는 배터리.
    fn upower(&self) -> Option<(zbus::blocking::Proxy<'static>, u8)> {
        let c = self.buses.system().ok()?;
        let up = self.buses.proxy(UPOWER).ok()?;
        let devices: Vec<zbus::zvariant::OwnedObjectPath> = call(&up, "EnumerateDevices", &()).ok()?;
        devices.iter().find_map(|d| {
            let p = proxy(&c, UPOWER.name, d.as_str(), "org.freedesktop.UPower.Device").ok()?;
            prop::<bool>(&p, "ChargeThresholdSupported").ok().filter(|s| *s)?;
            let end = prop::<u32>(&p, "ChargeEndThreshold").ok().filter(|e| (50..100).contains(e)).unwrap_or(80);
            Some((p, end as u8))
        })
    }
}

fn write(p: &Path, v: u8) -> PalResult<()> {
    std::fs::write(p, v.to_string()).map_err(io_err)
}

impl ChargeControl for LinuxCharge {
    fn capabilities(&self) -> Capability<ChargeCaps> {
        match self.backend() {
            Ok(Backend::Sysfs(_)) => Capability::Available(ChargeCaps {
                limits: (80..=100).step_by(5).collect(),
                extended: (50..80).step_by(5).collect(),
            }),
            Ok(Backend::Upower(_, end)) => {
                Capability::Available(ChargeCaps { limits: vec![end.max(80), 100], extended: Vec::new() })
            }
            Err(c) => c,
        }
    }

    fn read(&self) -> PalResult<ChargeState> {
        let b = self.batteries().map_err(|c| c.require().err().unwrap_or(PalError::NotFound))?;
        // UPower로 껐으면 드라이버 값은 100이 된다. 파일이 언제나 실제 값이다.
        let limit = read_num::<u8>(b[0].join(END)).map(|v| if v == 0 { 100 } else { v.min(100) });
        Ok(ChargeState { limit })
    }

    fn set_limit(&self, percent: u8) -> PalResult<()> {
        let caps = self.capabilities();
        caps.require()?;
        let Capability::Available(c) = &caps else { return Err(PalError::NotFound) };
        if !c.limits.contains(&percent) && !c.extended.contains(&percent) {
            return Err(PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.charge.value_not_supported") });
        }
        match self.backend() {
            Ok(Backend::Sysfs(b)) => b.iter().try_for_each(|b| {
                // 드라이버는 시작 값이 끝 값보다 작기를 요구한다. 걸리는 때만 먼저 낮춘다.
                let start = b.join(START);
                if read_num::<u8>(&start).is_some_and(|s| s >= percent) {
                    write(&start, percent - 5)?;
                }
                write(&b.join(END), percent)
            }),
            Ok(Backend::Upower(p, _)) => call(&p, "EnableChargeThreshold", &(percent < 100,)),
            Err(c) => c.require(),
        }
    }

    /// 덮개 스위치를 억제한다. logind가 활성 세션의 사용자에게 허락하므로 헬퍼가 필요 없다.
    fn lid_capabilities(&self) -> Capability {
        if self.buses.has(true, LOGIND.name) {
            Capability::available()
        } else {
            Capability::unsupported("pal.linux.no_logind")
        }
    }

    fn set_lid_awake(&self, on: bool) -> PalResult<()> {
        let mut held = self.lid.lock();
        if !on {
            // 파일을 닫으면 억제가 풀린다. X가 죽어도 같다.
            *held = None;
        } else if held.is_none() {
            *held = Some(crate::power::inhibit(&self.buses, "handle-lid-switch", "X")?);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testfs::{put, tree};
    use std::os::unix::fs::PermissionsExt;

    const B: &str = "sys/class/power_supply/BAT0";

    fn no_bus() -> Buses {
        Buses::with(Some("unix:path=/nonexistent".into()), Some("unix:path=/nonexistent".into()))
    }

    fn fixture() -> (tempfile::TempDir, LinuxCharge) {
        let d =
            tree(&[(&format!("{B}/type"), "Battery"), (&format!("{B}/{END}"), "100"), (&format!("{B}/{START}"), "90")]);
        let c = LinuxCharge::new(Roots::under(d.path()), no_bus());
        (d, c)
    }

    fn file(d: &tempfile::TempDir, n: &str) -> String {
        std::fs::read_to_string(d.path().join(B).join(n)).unwrap()
    }

    #[test]
    fn fr_pwr_041_072_writes_the_threshold_and_keeps_start_below_end() {
        let (d, c) = fixture();
        let Capability::Available(caps) = ChargeControl::capabilities(&c) else { panic!() };
        assert_eq!(caps.limits, [80, 85, 90, 95, 100]);
        assert_eq!(caps.extended, [50, 55, 60, 65, 70, 75]);
        c.set_limit(80).unwrap();
        assert_eq!((file(&d, END).as_str(), file(&d, START).as_str()), ("80", "75"));
        assert_eq!(c.read().unwrap().limit, Some(80));
        // 이미 낮은 시작 값은 건드리지 않는다.
        c.set_limit(95).unwrap();
        assert_eq!((file(&d, END).as_str(), file(&d, START).as_str()), ("95", "75"));
        assert!(matches!(c.set_limit(83), Err(PalError::Rejected { .. })));
        assert_eq!(file(&d, END), "95");
    }

    #[test]
    fn reports_why_it_cannot() {
        let (d, c) = fixture();
        std::fs::set_permissions(d.path().join(B).join(END), std::fs::Permissions::from_mode(0o444)).unwrap();
        assert!(matches!(ChargeControl::capabilities(&c), Capability::Blocked { .. }));
        assert!(matches!(c.set_limit(80), Err(PalError::Blocked { .. })));
        assert_eq!(c.read().unwrap().limit, Some(100));
        let d = tree(&[(&format!("{B}/type"), "Battery")]);
        let c = LinuxCharge::new(Roots::under(d.path()), no_bus());
        assert!(
            matches!(ChargeControl::capabilities(&c), Capability::Unsupported { reason } if reason.key == "pal.charge.no_driver")
        );
        put(d.path(), &format!("{B}/type"), "Mains");
        assert!(
            matches!(ChargeControl::capabilities(&c), Capability::Unsupported { reason } if reason.key == "pal.charge.no_battery")
        );
        assert!(!c.lid_capabilities().is_available());
    }
}
