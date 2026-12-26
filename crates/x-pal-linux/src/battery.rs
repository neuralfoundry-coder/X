//! 배터리와 어댑터 (specs/06 §4.3). 값은 sysfs, 변화 알림은 UPower.

use std::path::PathBuf;

use x_pal::*;

use crate::bus::{Buses, SignalRule, on_signals};
use crate::util::{Roots, entries, read, read_num};

pub struct LinuxBattery {
    roots: Roots,
    buses: Buses,
}

impl LinuxBattery {
    pub fn new(roots: Roots, buses: Buses) -> Self {
        Self { roots, buses }
    }
}

fn supplies(roots: &Roots) -> Vec<PathBuf> {
    entries(roots.sys.join("class/power_supply"))
}

/// 기기를 돌리는 배터리. 마우스·헤드셋의 배터리(`scope = Device`)는 뺀다.
pub fn system_batteries(roots: &Roots) -> Vec<PathBuf> {
    supplies(roots)
        .into_iter()
        .filter(|p| {
            read(p.join("type")).as_deref() == Some("Battery")
                && read(p.join("scope")).as_deref() != Some("Device")
                && read(p.join("present")).as_deref() != Some("0")
        })
        .collect()
}

/// 어댑터가 꽂혀 있는가. 어댑터도 배터리도 없으면(데스크톱) 알 수 없다.
pub fn on_ac(roots: &Roots) -> Option<bool> {
    let online: Vec<bool> = supplies(roots)
        .iter()
        .filter(|p| matches!(read(p.join("type")).as_deref(), Some("Mains" | "USB" | "Wireless")))
        .filter(|p| read(p.join("scope")).as_deref() != Some("Device"))
        .filter_map(|p| Some(read_num::<u8>(p.join("online"))? != 0))
        .collect();
    (!online.is_empty()).then(|| online.contains(&true))
}

/// 배터리 하나의 원시 값. 단위는 Wh와 W.
struct Raw {
    now: f64,
    full: f64,
    design: f64,
    watts: Option<f64>,
}

fn raw(p: &std::path::Path) -> Option<Raw> {
    let v = |n: &str| read_num::<f64>(p.join(n)).map(|v| v.abs() / 1e6);
    let volts = v("voltage_now").or_else(|| v("voltage_min_design"));
    let energy = |k: &str| v(&format!("energy_{k}")).or_else(|| Some(v(&format!("charge_{k}"))? * volts?));
    Some(Raw {
        now: energy("now")?,
        full: energy("full")?,
        design: energy("full_design").unwrap_or(0.0),
        watts: v("power_now").or_else(|| Some(v("current_now")? * volts?)),
    })
}

impl LinuxBattery {
    fn state(&self) -> BatteryState {
        let bats = system_batteries(&self.roots);
        let on_ac = on_ac(&self.roots);
        let Some(first) = bats.first() else { return BatteryState { on_ac, ..Default::default() } };
        let status: Vec<String> = bats.iter().filter_map(|b| read(b.join("status"))).collect();
        let charging = status.iter().any(|s| s == "Charging");
        let raws: Vec<Raw> = bats.iter().filter_map(|b| raw(b)).collect();
        let sum = |f: fn(&Raw) -> f64| raws.iter().map(f).sum::<f64>();
        let (now, full, design) = (sum(|r| r.now), sum(|r| r.full), sum(|r| r.design));
        let watts = raws.iter().filter_map(|r| r.watts).sum::<f64>();
        let minutes = |wh: f64| {
            let m = wh / watts * 60.0;
            (watts > 0.1 && m.is_finite() && m < 60.0 * 48.0).then_some(m.max(0.0) as u32)
        };
        let percent = match bats.len() {
            1 => read_num(first.join("capacity")),
            _ if full > 0.0 => Some((now / full * 100.0) as f32),
            _ => None,
        };
        BatteryState {
            present: true,
            percent,
            charging: (!status.is_empty()).then_some(charging),
            // 어댑터 항목이 없는 기기는 배터리 상태로 안다.
            on_ac: on_ac.or_else(|| (!status.is_empty()).then(|| !status.iter().any(|s| s == "Discharging"))),
            time_to_empty_min: if status.iter().any(|s| s == "Discharging") { minutes(now) } else { None },
            time_to_full_min: if charging { minutes(full - now) } else { None },
            cycle_count: read_num(first.join("cycle_count")).filter(|c| *c > 0),
            health_percent: (design > 0.0 && full > 0.0).then(|| (full / design * 100.0).min(100.0) as f32),
            temperature_c: read_num::<f32>(first.join("temp")).map(|t| t / 10.0),
            power_watts: (!raws.is_empty() && raws.iter().any(|r| r.watts.is_some())).then_some(watts as f32),
            adapter_watts: self.adapter_watts(),
            condition: match read(first.join("health")).as_deref() {
                Some("Good") => Some(BatteryCondition::Normal),
                Some("Dead" | "Unspecified failure" | "Over voltage" | "Cell imbalance") => {
                    Some(BatteryCondition::ServiceRecommended)
                }
                _ => None,
            },
            // 커널이 주는 값은 하나뿐이라 따로 알릴 것이 없다.
            raw_percent: None,
        }
    }

    /// USB-C 어댑터가 협상한 최대 전력. 구형 어댑터는 값을 주지 않는다.
    fn adapter_watts(&self) -> Option<f32> {
        supplies(&self.roots)
            .iter()
            .filter(|p| {
                read(p.join("type")).as_deref() == Some("USB") && read(p.join("online")).as_deref() == Some("1")
            })
            .filter_map(|p| {
                let (v, a): (f64, f64) = (read_num(p.join("voltage_max"))?, read_num(p.join("current_max"))?);
                Some((v / 1e6 * a / 1e6).round() as f32)
            })
            .find(|w| *w > 0.0)
    }
}

impl Battery for LinuxBattery {
    fn capabilities(&self) -> Capability {
        if system_batteries(&self.roots).is_empty() {
            Capability::unsupported("pal.charge.no_battery")
        } else {
            Capability::available()
        }
    }

    fn read(&self) -> PalResult<BatteryState> {
        Ok(self.state())
    }

    fn watch(&self, listener: Listener<()>) {
        let Ok(c) = self.buses.system() else { return };
        let rules = [
            SignalRule::props("/org/freedesktop/UPower/devices/DisplayDevice"),
            SignalRule::props("/org/freedesktop/UPower"),
        ];
        let _ = on_signals(&c, &rules, "x-battery", move |_| {
            listener(());
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testfs::{put, tree};

    fn battery(d: &tempfile::TempDir) -> BatteryState {
        LinuxBattery::new(Roots::under(d.path()), Buses::from_env()).read().unwrap()
    }

    #[test]
    fn fr_pwr_030_031_032_reads_battery_health_and_adapter() {
        let b = "sys/class/power_supply/BAT0";
        let d = tree(&[
            (&format!("{b}/type"), "Battery"),
            (&format!("{b}/present"), "1"),
            (&format!("{b}/status"), "Discharging"),
            (&format!("{b}/capacity"), "50"),
            (&format!("{b}/energy_now"), "25000000"),
            (&format!("{b}/energy_full"), "50000000"),
            (&format!("{b}/energy_full_design"), "57000000"),
            (&format!("{b}/power_now"), "10000000"),
            (&format!("{b}/cycle_count"), "321"),
            (&format!("{b}/temp"), "315"),
            (&format!("{b}/health"), "Good"),
            ("sys/class/power_supply/AC/type", "Mains"),
            ("sys/class/power_supply/AC/online", "0"),
            // 무선 마우스의 배터리는 세지 않는다.
            ("sys/class/power_supply/hidpp_battery_0/type", "Battery"),
            ("sys/class/power_supply/hidpp_battery_0/scope", "Device"),
            ("sys/class/power_supply/hidpp_battery_0/capacity", "5"),
        ]);
        let s = battery(&d);
        assert_eq!((s.present, s.percent, s.charging, s.on_ac), (true, Some(50.0), Some(false), Some(false)));
        assert_eq!((s.time_to_empty_min, s.time_to_full_min, s.cycle_count), (Some(150), None, Some(321)));
        assert_eq!((s.temperature_c, s.power_watts), (Some(31.5), Some(10.0)));
        assert_eq!(s.condition, Some(BatteryCondition::Normal));
        assert!((s.health_percent.unwrap() - 87.7).abs() < 0.1);

        put(d.path(), &format!("{b}/status"), "Charging");
        put(d.path(), "sys/class/power_supply/ucsi/type", "USB");
        put(d.path(), "sys/class/power_supply/ucsi/online", "1");
        put(d.path(), "sys/class/power_supply/ucsi/voltage_max", "20000000");
        put(d.path(), "sys/class/power_supply/ucsi/current_max", "3250000");
        let s = battery(&d);
        assert_eq!(
            (s.charging, s.on_ac, s.adapter_watts, s.time_to_full_min),
            (Some(true), Some(true), Some(65.0), Some(150))
        );
    }

    #[test]
    fn charge_units_use_voltage_and_desktops_have_no_battery() {
        let b = "sys/class/power_supply/BAT1";
        let d = tree(&[
            (&format!("{b}/type"), "Battery"),
            (&format!("{b}/status"), "Full"),
            (&format!("{b}/capacity"), "100"),
            (&format!("{b}/charge_now"), "4000000"),
            (&format!("{b}/charge_full"), "4000000"),
            (&format!("{b}/charge_full_design"), "5000000"),
            (&format!("{b}/current_now"), "-500000"),
            (&format!("{b}/voltage_now"), "12000000"),
        ]);
        let s = battery(&d);
        assert_eq!((s.health_percent, s.power_watts, s.on_ac), (Some(80.0), Some(6.0), Some(true)));
        let none = tree(&[]);
        assert!(!battery(&none).present);
        assert!(!LinuxBattery::new(Roots::under(none.path()), Buses::from_env()).capabilities().is_available());
    }
}
