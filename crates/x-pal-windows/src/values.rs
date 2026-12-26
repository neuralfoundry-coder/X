//! OS 값 → PAL 값. 모두 순수 함수다.

use std::collections::BTreeMap;

use x_pal::{BatteryCondition, BatteryState, CpuTicks, DeviceClass, GpuSample};

// ───────────────────────────── 전원 ─────────────────────────────

/// `SYSTEM_POWER_STATUS`의 값.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerStatus {
    pub ac_line: u8,
    pub flag: u8,
    pub percent: u8,
    pub saver: bool,
    pub life_secs: u32,
}

impl PowerStatus {
    pub fn on_ac(&self) -> Option<bool> {
        match self.ac_line {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn no_battery(&self) -> bool {
        self.flag != 255 && self.flag & 128 != 0
    }
}

/// 배터리 드라이버(`IOCTL_BATTERY_*`)의 값. 단위는 mWh·mW·0.1 K.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BatteryDetail {
    /// 용량이 mWh가 아니라 상대 값이다. 전력을 계산할 수 없다.
    pub relative: bool,
    pub designed: u32,
    pub full: u32,
    pub cycles: u32,
    /// 양수면 충전, 음수면 방전. 모르면 `None`.
    pub rate: Option<i32>,
    pub remaining: Option<u32>,
    pub temperature_dk: Option<u32>,
}

/// 이 비율 아래면 점검을 권한다. Windows는 배터리 상태 판정을 제공하지 않는다.
const SERVICE_BELOW: f32 = 60.0;

pub fn battery_state(s: &PowerStatus, d: Option<&BatteryDetail>) -> BatteryState {
    if s.no_battery() {
        return BatteryState { present: false, on_ac: s.on_ac(), ..Default::default() };
    }
    let mut b = BatteryState {
        present: true,
        percent: (s.percent <= 100).then_some(s.percent as f32),
        charging: (s.flag != 255).then_some(s.flag & 8 != 0),
        on_ac: s.on_ac(),
        time_to_empty_min: (s.life_secs != u32::MAX).then_some(s.life_secs / 60),
        ..Default::default()
    };
    let Some(d) = d else { return b };
    b.cycle_count = (d.cycles > 0).then_some(d.cycles);
    if d.designed > 0 && d.full > 0 {
        let h = (d.full as f32 / d.designed as f32 * 100.0).min(100.0);
        b.health_percent = Some(h);
        b.condition =
            Some(if h < SERVICE_BELOW { BatteryCondition::ServiceRecommended } else { BatteryCondition::Normal });
    }
    b.temperature_c = d.temperature_dk.map(|t| t as f32 / 10.0 - 273.15).filter(|t| (-40.0..=120.0).contains(t));
    let Some(rate) = d.rate.filter(|_| !d.relative) else { return b };
    b.power_watts = Some(rate.unsigned_abs() as f32 / 1000.0);
    if rate > 0
        && let Some(left) = d.remaining.map(|r| d.full.saturating_sub(r))
    {
        b.time_to_full_min = Some((left as f32 / rate as f32 * 60.0).round() as u32);
    }
    b
}

// ───────────────────────────── CPU·GPU ─────────────────────────────

/// Windows의 커널 시간은 유휴 시간을 포함한다 (100 ns 단위).
pub fn cpu_ticks(idle: u64, kernel: u64, user: u64) -> CpuTicks {
    CpuTicks { user, system: kernel.saturating_sub(idle), idle, nice: 0 }
}

/// FILETIME(1601년부터 100 ns) → 유닉스 µs.
pub fn filetime_to_unix_us(t: u64) -> u64 {
    (t / 10).saturating_sub(11_644_473_600_000_000)
}

/// PDH 인스턴스 이름의 어댑터 부분 (`luid_0x…_0x…_phys_0`).
fn adapter(instance: &str) -> Option<&str> {
    let rest = &instance[instance.find("luid_")?..];
    let end = rest.find("_eng_").unwrap_or(rest.len());
    Some(&rest[..end])
}

/// `GPU Engine`(프로세스 × 엔진)과 `GPU Adapter Memory` → 어댑터마다 하나.
/// 엔진마다 프로세스를 더하고 가장 바쁜 엔진을 그 GPU의 사용률로 본다(작업 관리자와 같은 방식).
pub fn gpu_samples(engines: &[(String, f64)], memory: &[(String, f64)]) -> Vec<GpuSample> {
    let mut by: BTreeMap<&str, (BTreeMap<&str, f64>, Option<f64>)> = BTreeMap::new();
    for (name, v) in engines {
        if let (Some(a), Some(i)) = (adapter(name), name.find("_eng_")) {
            *by.entry(a).or_default().0.entry(&name[i..]).or_default() += v.max(0.0);
        }
    }
    for (name, v) in memory {
        if let Some(a) = adapter(name) {
            *by.entry(a).or_default().1.get_or_insert(0.0) += v.max(0.0);
        }
    }
    by.into_values()
        .map(|(eng, mem)| GpuSample {
            percent: eng.values().copied().reduce(f64::max).map(|p| p.min(100.0) as f32),
            memory_used_bytes: mem.map(|m| m as u64),
        })
        .collect()
}

// ───────────────────────────── 장치 ─────────────────────────────

/// 장치 경로의 제조사·제품 번호. USB는 `VID_046D&PID_C52B`, 블루투스 HID는 `VID&0002046d_PID&b023` 꼴이다.
pub fn vid_pid(path: &str) -> Option<(u16, u16)> {
    let up = path.to_ascii_uppercase();
    let hex = |tag: &str| -> Option<u16> {
        let rest = up.split_once(tag)?.1.strip_prefix(['_', '&'])?;
        let digits: String = rest.chars().take_while(char::is_ascii_hexdigit).collect();
        u16::from_str_radix(digits.get(digits.len().checked_sub(4)?..)?, 16).ok()
    };
    Some((hex("VID")?, hex("PID")?))
}

/// Raw Input 장치의 종류. HID는 (사용 페이지, 사용)으로 가른다. 관심 없는 장치는 `None`.
pub fn device_class(raw_type: u32, usage_page: u16, usage: u16) -> Option<DeviceClass> {
    match (raw_type, usage_page, usage) {
        (0, ..) => Some(DeviceClass::Mouse),
        (1, ..) => Some(DeviceClass::Keyboard),
        // 디지타이저의 정밀 터치패드.
        (2, 0x0D, 0x05) => Some(DeviceClass::Trackpad),
        _ => None,
    }
}

/// 내장 장치인가. USB·블루투스로 연결된 장치에는 제품 번호가 있고, 내장 장치는 ACPI·I2C로 붙는다.
pub fn builtin_device(path: &str) -> bool {
    let up = path.to_ascii_uppercase();
    up.contains("ACPI#") || (up.contains("HID#") && !up.contains("VID_") && !up.contains("VID&"))
}

/// 포인터 속도 1–20 → 0.0–1.0.
pub fn speed_to_unit(v: i32) -> f64 {
    (v.clamp(1, 20) - 1) as f64 / 19.0
}

pub fn unit_to_speed(v: f64) -> i32 {
    (v.clamp(0.0, 1.0) * 19.0).round() as i32 + 1
}

// ───────────────────────────── 권한 수준·프로세스 ─────────────────────────────

/// 이 무결성 수준의 창을 다룰 수 있는가 (UIPI). `target`이 `None`이면 토큰을 읽지 못한 것이고,
/// 같은 사용자의 토큰을 못 읽는 것은 더 높은 수준이라는 뜻이다.
pub fn can_control(own: u32, own_ui_access: bool, target: Option<u32>) -> bool {
    own_ui_access || target.is_some_and(|t| t <= own)
}

/// 끝내면 로그아웃되거나 시스템이 멈추는 프로세스.
pub fn essential_process(pid: i32, name: &str) -> bool {
    const NAMES: [&str; 14] = [
        "system",
        "registry",
        "secure system",
        "memory compression",
        "smss.exe",
        "csrss.exe",
        "wininit.exe",
        "winlogon.exe",
        "services.exe",
        "lsass.exe",
        "lsaiso.exe",
        "svchost.exe",
        "dwm.exe",
        "fontdrvhost.exe",
    ];
    pid <= 4 || NAMES.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// 경로의 마지막 이름. 앱 식별자는 실행 파일 이름이다 (specs/09 §4.2).
pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// 길이 제한이 없는 형태(`\\?\`)의 절대 경로. 상대 경로와 이미 그런 형태인 경로는 그대로 둔다.
pub fn verbatim(path: &str) -> String {
    let p = path.replace('/', "\\");
    let b = p.as_bytes();
    if p.starts_with(r"\\?\") || p.starts_with(r"\\.\") {
        p
    } else if let Some(share) = p.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{share}")
    } else if b.len() > 2 && b[0].is_ascii_alphabetic() && &b[1..3] == b":\\" {
        format!(r"\\?\{p}")
    } else {
        p
    }
}

/// 다운로드 출처를 적는 대체 데이터 스트림의 경로.
pub fn zone_stream(path: &str) -> String {
    verbatim(path) + ":Zone.Identifier"
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const S: PowerStatus = PowerStatus { ac_line: 0, flag: 0, percent: 57, saver: false, life_secs: 5400 };

    #[test]
    fn fr_pwr_030_battery_status_without_driver_detail() {
        let b = battery_state(&S, None);
        assert_eq!((b.percent, b.charging, b.on_ac), (Some(57.0), Some(false), Some(false)));
        assert_eq!((b.time_to_empty_min, b.cycle_count), (Some(90), None));
        let unknown =
            battery_state(&PowerStatus { ac_line: 255, flag: 255, percent: 255, life_secs: u32::MAX, ..S }, None);
        assert_eq!(unknown, BatteryState { present: true, ..Default::default() });
    }

    #[test]
    fn desktop_has_no_battery() {
        let b = battery_state(&PowerStatus { ac_line: 1, flag: 128, percent: 255, life_secs: u32::MAX, ..S }, None);
        assert_eq!(b, BatteryState { present: false, on_ac: Some(true), ..Default::default() });
    }

    #[test]
    fn fr_pwr_031_battery_health_power_and_time_to_full() {
        let d = BatteryDetail {
            designed: 60_000,
            full: 48_000,
            cycles: 212,
            rate: Some(30_000),
            remaining: Some(33_000),
            temperature_dk: Some(3031),
            ..Default::default()
        };
        let b = battery_state(&PowerStatus { ac_line: 1, flag: 8, ..S }, Some(&d));
        assert_eq!((b.charging, b.cycle_count, b.time_to_full_min), (Some(true), Some(212), Some(30)));
        assert!((b.health_percent.unwrap() - 80.0).abs() < 0.01);
        assert!((b.power_watts.unwrap() - 30.0).abs() < 0.01 && (b.temperature_c.unwrap() - 29.95).abs() < 0.01);
        assert_eq!(b.condition, Some(BatteryCondition::Normal));
        // 상대 용량이면 전력을 지어내지 않는다.
        let b = battery_state(&S, Some(&BatteryDetail { relative: true, ..d }));
        assert_eq!((b.power_watts, b.time_to_full_min), (None, None));
    }

    #[test]
    fn fr_mon_001_kernel_time_excludes_idle() {
        let t = cpu_ticks(700, 1000, 50);
        assert_eq!((t.user, t.system, t.idle), (50, 300, 700));
        // 2024-01-01T00:00:00Z
        assert_eq!(filetime_to_unix_us(133_485_408_000_000_000), 1_704_067_200_000_000);
        assert_eq!(filetime_to_unix_us(0), 0);
    }

    #[test]
    fn fr_mon_012_gpu_uses_the_busiest_engine_per_adapter() {
        let e = |pid: u32, luid: &str, eng: u32, ty: &str, v: f64| {
            (format!("pid_{pid}_luid_0x00000000_{luid}_phys_0_eng_{eng}_engtype_{ty}"), v)
        };
        let engines = [
            e(10, "0x0000AAAA", 0, "3D", 30.0),
            e(11, "0x0000AAAA", 0, "3D", 25.0),
            e(10, "0x0000AAAA", 3, "VideoDecode", 40.0),
            e(10, "0x0000BBBB", 0, "3D", 5.0),
            ("이상한 이름".to_string(), 99.0),
        ];
        let memory = [("luid_0x00000000_0x0000AAAA_phys_0".to_string(), 1024.0)];
        let g = gpu_samples(&engines, &memory);
        assert_eq!(g.len(), 2);
        assert_eq!((g[0].percent, g[0].memory_used_bytes), (Some(55.0), Some(1024)));
        assert_eq!((g[1].percent, g[1].memory_used_bytes), (Some(5.0), None));
    }

    #[test]
    fn fr_inp_003_device_paths() {
        assert_eq!(vid_pid(r"\\?\HID#VID_046D&PID_C52B&MI_01#8&1#{guid}"), Some((0x046D, 0xC52B)));
        assert_eq!(vid_pid(r"\\?\HID#{00001812-0000}_Dev_VID&0002046d_PID&b023_REV&0011#a"), Some((0x046D, 0xB023)));
        assert_eq!(vid_pid(r"\\?\ACPI#MSFT0001#4&1"), None);
        assert_eq!(vid_pid("VID_12"), None);
        assert!(builtin_device(r"\\?\ACPI#MSFT0001#4&1") && !builtin_device(r"\\?\HID#VID_046D&PID_C52B#1"));
        assert_eq!(device_class(2, 0x0D, 0x05), Some(DeviceClass::Trackpad));
        assert_eq!(device_class(2, 0x0C, 0x01), None);
    }

    #[test]
    fn fr_win_015_elevated_windows_are_not_controllable() {
        assert!(can_control(0x2000, false, Some(0x2000)));
        assert!(!can_control(0x2000, false, Some(0x3000)));
        assert!(!can_control(0x2000, false, None));
        assert!(can_control(0x2000, true, Some(0x3000)));
    }

    #[test]
    fn fr_mon_074_system_processes_are_essential() {
        assert!(essential_process(4, "System") && essential_process(900, "CSRSS.EXE"));
        assert!(!essential_process(900, "notepad.exe"));
        assert_eq!(file_name(r"C:\Program Files\Zoom\Zoom.exe"), "Zoom.exe");
    }

    proptest! {
        #[test]
        fn fr_inp_040_pointer_speed_round_trips(v in 1i32..=20) {
            prop_assert_eq!(unit_to_speed(speed_to_unit(v)), v);
        }

        #[test]
        fn device_path_parser_never_panics(s in ".{0,60}") {
            let _ = vid_pid(&s);
        }
    }

    #[test]
    fn fr_arc_077_mark_paths_keep_their_target() {
        assert_eq!(zone_stream(r"C:\받기\a.zip"), r"\\?\C:\받기\a.zip:Zone.Identifier");
        assert_eq!(verbatim(r"\\srv\d\a"), r"\\?\UNC\srv\d\a");
        assert_eq!(verbatim("C:/a/b"), r"\\?\C:\a\b");
        for same in [r"\\?\C:\a", r"\\.\pipe\a", r"a\b", "C:a", ""] {
            assert_eq!(verbatim(same), same);
        }
    }
}
