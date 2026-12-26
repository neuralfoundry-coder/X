//! 전원 요청, 배터리, 덮개 닫힘 동작 (specs/06).

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Power::*;
use windows::Win32::System::SystemServices::{GUID_LIDCLOSE_ACTION, GUID_SYSTEM_BUTTON_SUBGROUP};
use windows::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
use windows::core::{GUID, HSTRING, PWSTR};
use x_pal::charge::{ChargeCaps, ChargeControl, ChargeState};
use x_pal::{
    AssertionId, AwakeKind, Battery, BatteryState, Capability, Listener, PalError, PalResult, PowerAssertions,
};

use super::{Handle, hub, os_err, system, wide, win32};
use crate::values::{BatteryDetail, PowerStatus, battery_state};

// ───────────────────────────── 전원 요청 ─────────────────────────────

/// 핸들을 닫으면 요청도 풀린다. 프로세스가 죽어도 OS가 푼다.
#[derive(Default)]
pub struct WinPower {
    held: Mutex<HashMap<u64, Handle>>,
    next: AtomicU64,
}

impl PowerAssertions for WinPower {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn acquire(&self, kind: AwakeKind, reason: &str) -> PalResult<AssertionId> {
        let mut text = wide(reason);
        let ctx = REASON_CONTEXT {
            // POWER_REQUEST_CONTEXT_VERSION
            Version: 0,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 { SimpleReasonString: PWSTR(text.as_mut_ptr()) },
        };
        // SAFETY: ctx와 text는 호출 동안 살아 있고 OS가 이유를 복사한다.
        let h = Handle(unsafe { PowerCreateRequest(&ctx) }.map_err(os_err("PowerCreateRequest"))?);
        // 화면 보호기는 디스플레이 요청이 있으면 시작하지 않는다.
        let wants = [
            (kind.system, PowerRequestSystemRequired),
            (kind.display || kind.screensaver, PowerRequestDisplayRequired),
        ];
        for (_, t) in wants.into_iter().filter(|w| w.0) {
            // SAFETY: 방금 만든 요청 핸들.
            unsafe { PowerSetRequest(h.0, t) }.map_err(os_err("PowerSetRequest"))?;
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.held.lock().insert(id, h);
        Ok(AssertionId(id))
    }

    fn release(&self, id: AssertionId) -> PalResult<()> {
        self.held.lock().remove(&id.0).map(drop).ok_or(PalError::NotFound)
    }
}

// ───────────────────────────── 장치 인터페이스 ─────────────────────────────

/// 연결된 장치 인터페이스의 경로들.
pub fn interfaces(class: &GUID) -> Vec<String> {
    let mut out = Vec::new();
    // SAFETY: 받은 목록은 끝에서 없앤다. 크기를 물은 뒤 그 크기의, 4바이트로 정렬된 버퍼를 넘긴다.
    unsafe {
        let Ok(set) = SetupDiGetClassDevsW(Some(class), None, None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) else {
            return out;
        };
        for i in 0.. {
            let mut d =
                SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInterfaces(set, None, class, i, &mut d).is_err() {
                break;
            }
            let mut need = 0;
            let _ = SetupDiGetDeviceInterfaceDetailW(set, &d, None, 0, Some(&mut need), None);
            if need < 8 {
                continue;
            }
            let mut b = vec![0u32; (need as usize).div_ceil(4)];
            // 머리의 크기만 적는다. 경로는 4바이트 뒤에서 시작한다.
            b[0] = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(set, &d, Some(b.as_mut_ptr() as *mut _), need, None, None).is_ok() {
                let path = std::slice::from_raw_parts(b.as_ptr().add(1) as *const u16, (b.len() - 1) * 2);
                out.push(super::from_wide(path));
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    out
}

pub fn open_device(path: &str, access: u32) -> windows::core::Result<Handle> {
    // SAFETY: 살아 있는 문자열. 성공한 핸들은 Handle이 닫는다.
    unsafe {
        CreateFileW(
            &HSTRING::from(path),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map(Handle)
}

/// 입력과 출력이 고정 크기인 제어 요청. `I`와 `O`는 C 배치의 단순 값이어야 한다.
pub fn ioctl<I: Copy, O: Copy + Default>(h: &Handle, code: u32, input: Option<&I>) -> Option<O> {
    let mut out = O::default();
    let mut n = 0;
    // SAFETY: 두 버퍼의 크기를 함께 넘긴다. OS는 그보다 많이 쓰지 않는다.
    unsafe {
        DeviceIoControl(
            h.0,
            code,
            input.map(|i| i as *const I as *const c_void),
            input.map_or(0, |_| size_of::<I>() as u32),
            Some(&mut out as *mut O as *mut c_void),
            size_of::<O>() as u32,
            Some(&mut n),
            None,
        )
    }
    .ok()?;
    (n as usize == size_of::<O>()).then_some(out)
}

// ───────────────────────────── 배터리 ─────────────────────────────

fn detail() -> Option<BatteryDetail> {
    // UPS가 함께 보일 수 있어 시스템 배터리만 고른다.
    interfaces(&GUID_DEVCLASS_BATTERY).iter().find_map(|p| detail_of(p))
}

fn detail_of(path: &str) -> Option<BatteryDetail> {
    let h = open_device(path, FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0).ok()?;
    let tag: u32 = ioctl(&h, IOCTL_BATTERY_QUERY_TAG, Some(&0u32))?;
    if tag == BATTERY_TAG_INVALID {
        return None;
    }
    let query = |level| BATTERY_QUERY_INFORMATION { BatteryTag: tag, InformationLevel: level, AtRate: 0 };
    let i: BATTERY_INFORMATION = ioctl(&h, IOCTL_BATTERY_QUERY_INFORMATION, Some(&query(BatteryInformation)))?;
    if i.Capabilities & BATTERY_SYSTEM_BATTERY == 0 {
        return None;
    }
    let wait = BATTERY_WAIT_STATUS { BatteryTag: tag, ..Default::default() };
    let s: Option<BATTERY_STATUS> = ioctl(&h, IOCTL_BATTERY_QUERY_STATUS, Some(&wait));
    Some(BatteryDetail {
        relative: i.Capabilities & BATTERY_CAPACITY_RELATIVE != 0,
        designed: i.DesignedCapacity,
        full: i.FullChargedCapacity,
        cycles: i.CycleCount,
        rate: s.map(|s| s.Rate).filter(|r| *r as u32 != BATTERY_UNKNOWN_RATE),
        remaining: s.map(|s| s.Capacity).filter(|c| *c != BATTERY_UNKNOWN_CAPACITY),
        temperature_dk: ioctl(&h, IOCTL_BATTERY_QUERY_INFORMATION, Some(&query(BatteryTemperature))),
    })
}

pub fn status() -> PalResult<PowerStatus> {
    let mut s = SYSTEM_POWER_STATUS::default();
    // SAFETY: 출력 구조체 하나.
    unsafe { GetSystemPowerStatus(&mut s) }.map_err(os_err("GetSystemPowerStatus"))?;
    Ok(PowerStatus {
        ac_line: s.ACLineStatus,
        flag: s.BatteryFlag,
        percent: s.BatteryLifePercent,
        saver: s.SystemStatusFlag != 0,
        life_secs: s.BatteryLifeTime,
    })
}

pub struct WinBattery;

impl Battery for WinBattery {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn read(&self) -> PalResult<BatteryState> {
        Ok(battery_state(&status()?, detail().as_ref()))
    }

    fn watch(&self, listener: Listener<()>) {
        hub::subscribe(move |e| {
            if matches!(e, hub::Event::PowerSource(_) | hub::Event::BatteryPercent) {
                listener(());
            }
        });
    }
}

// ───────────────────────────── 충전 상한·덮개 ─────────────────────────────

/// 충전 상한은 제조사마다 다르고 공개된 공통 API가 없다. 덮개는 전원 구성의 "덮개를 닫을 때" 값을 쓴다.
pub struct WinCharge;

/// 바꾸기 전 값: 전원 구성 GUID와 AC 값. 이 파일이 있으면 X가 바꾼 상태다.
fn lid_file() -> PalResult<PathBuf> {
    Ok(system::data_dir("state")?.join("lid-close-action"))
}

fn active_scheme() -> PalResult<GUID> {
    let mut p: *mut GUID = std::ptr::null_mut();
    // SAFETY: 성공하면 OS가 잡은 GUID를 가리킨다. 복사한 뒤 푼다.
    unsafe {
        win32("PowerGetActiveScheme", PowerGetActiveScheme(None, &mut p).0)?;
        let g = *p;
        LocalFree(Some(HLOCAL(p as *mut c_void)));
        Ok(g)
    }
}

fn read_lid(scheme: &GUID) -> PalResult<u32> {
    let mut v = 0;
    // SAFETY: 살아 있는 GUID들과 출력 값 하나.
    let r = unsafe {
        PowerReadACValueIndex(
            None,
            Some(scheme),
            Some(&GUID_SYSTEM_BUTTON_SUBGROUP),
            Some(&GUID_LIDCLOSE_ACTION),
            &mut v,
        )
    };
    win32("PowerReadACValueIndex", r.0).map(|()| v)
}

/// 값을 쓰고, 지금 쓰는 구성이면 다시 적용한다.
fn write_lid(scheme: &GUID, v: u32) -> PalResult<()> {
    // SAFETY: 살아 있는 GUID들.
    unsafe {
        let r =
            PowerWriteACValueIndex(None, scheme, Some(&GUID_SYSTEM_BUTTON_SUBGROUP), Some(&GUID_LIDCLOSE_ACTION), v);
        win32("PowerWriteACValueIndex", r.0)?;
        if active_scheme()? == *scheme {
            win32("PowerSetActiveScheme", PowerSetActiveScheme(None, Some(scheme)).0)?;
        }
    }
    Ok(())
}

fn io(call: &'static str) -> impl Fn(std::io::Error) -> PalError {
    move |e| PalError::Os(format!("{call} {}", e.kind()))
}

impl ChargeControl for WinCharge {
    fn capabilities(&self) -> Capability<ChargeCaps> {
        Capability::unsupported("pal.win.charge_vendor")
    }

    fn read(&self) -> PalResult<ChargeState> {
        Ok(ChargeState::default())
    }

    fn set_limit(&self, _: u8) -> PalResult<()> {
        Err(PalError::unsupported("pal.win.charge_vendor"))
    }

    fn lid_capabilities(&self) -> Capability {
        let mut c = SYSTEM_POWER_CAPABILITIES::default();
        // SAFETY: 출력 구조체 하나.
        let ok = unsafe { GetPwrCapabilities(&mut c) };
        if ok && c.LidPresent { Capability::available() } else { Capability::unsupported("pal.win.no_lid") }
    }

    /// AC 전원에서만 바꾼다. 원래 값을 먼저 파일에 적으므로 비정상 종료 뒤에도 `false`로 되돌릴 수 있다.
    fn set_lid_awake(&self, on: bool) -> PalResult<()> {
        let file = lid_file()?;
        let saved = match std::fs::read_to_string(&file) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(io("lid state read")(e)),
        };
        let original = saved
            .trim()
            .split_once(' ')
            .and_then(|(g, v)| Some((GUID::from_u128(u128::from_str_radix(g, 16).ok()?), v.parse::<u32>().ok()?)));
        match (on, original) {
            (true, Some((scheme, _))) => write_lid(&scheme, 0),
            (true, None) => {
                let scheme = active_scheme()?;
                let text = format!("{:032x} {}", scheme.to_u128(), read_lid(&scheme)?);
                std::fs::write(&file, text).map_err(io("lid state write"))?;
                write_lid(&scheme, 0)
            }
            (false, Some((scheme, v))) => {
                write_lid(&scheme, v)?;
                std::fs::remove_file(&file).map_err(io("lid state remove"))
            }
            (false, None) => Ok(()),
        }
    }

    fn settings_url(&self) -> Option<String> {
        Some("ms-settings:powersleep".into())
    }
}
