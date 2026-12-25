//! 입력 장치 목록과 포인터 속도.

use std::ffi::c_void;

use windows::Win32::Devices::HumanInterfaceDevice::{HidD_GetProductString, HidD_GetSerialNumberString};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use x_pal::*;

use super::{from_wide, os_err, power, rawinput};
use crate::values::{builtin_device, device_class, speed_to_unit, unit_to_speed, vid_pid};

/// Raw Input 장치 하나. 관심 없는 HID(볼륨 단추 등)는 `None`.
pub fn describe(h: HANDLE) -> Option<InputDevice> {
    let mut n = 0;
    let mut i = RID_DEVICE_INFO { cbSize: size_of::<RID_DEVICE_INFO>() as u32, ..Default::default() };
    let mut size = i.cbSize;
    // SAFETY: 이름은 글자 수를 물은 뒤 그 크기의 버퍼를, 정보는 크기를 적은 구조체를 넘긴다.
    // 공용체는 종류 값을 확인한 뒤 HID 칸만 읽는다.
    let (path, kind, page, usage) = unsafe {
        GetRawInputDeviceInfoW(Some(h), RIDI_DEVICENAME, None, &mut n);
        let mut b = vec![0u16; n as usize + 1];
        n = b.len() as u32;
        if GetRawInputDeviceInfoW(Some(h), RIDI_DEVICENAME, Some(b.as_mut_ptr() as *mut c_void), &mut n) == u32::MAX {
            return None;
        }
        if GetRawInputDeviceInfoW(Some(h), RIDI_DEVICEINFO, Some(&mut i as *mut _ as *mut c_void), &mut size)
            == u32::MAX
        {
            return None;
        }
        let (p, u) =
            if i.dwType == RIM_TYPEHID { (i.Anonymous.hid.usUsagePage, i.Anonymous.hid.usUsage) } else { (0, 0) };
        (from_wide(&b), i.dwType.0, p, u)
    };
    let class = device_class(kind, page, usage)?;
    // 원격 데스크톱의 가상 장치는 뺀다.
    if path.is_empty() || path.to_ascii_uppercase().contains("RDP_") {
        return None;
    }
    let (name, serial) = strings(&path);
    let id = vid_pid(&path);
    Some(InputDevice {
        class,
        vendor_id: id.map(|i| i.0),
        product_id: id.map(|i| i.1),
        name: name.unwrap_or_else(|| {
            match class {
                DeviceClass::Mouse => "Mouse",
                DeviceClass::Trackpad => "Touchpad",
                _ => "Keyboard",
            }
            .into()
        }),
        builtin: builtin_device(&path),
        serial,
        id: path,
    })
}

/// 제품 이름과 일련번호. OS가 독점한 마우스와 키보드도 접근 권한 0으로는 열린다.
fn strings(path: &str) -> (Option<String>, Option<String>) {
    let Ok(h) = power::open_device(path, 0) else { return (None, None) };
    let read = |f: unsafe fn(HANDLE, *mut c_void, u32) -> bool| {
        let mut b = [0u16; 127];
        // SAFETY: 유효한 핸들, 버퍼와 그 바이트 크기.
        let ok = unsafe { f(h.0, b.as_mut_ptr() as *mut c_void, size_of_val(&b) as u32) };
        ok.then(|| from_wide(&b).trim().to_string()).filter(|s| !s.is_empty())
    };
    (read(HidD_GetProductString), read(HidD_GetSerialNumberString))
}

pub struct WinDevices;

impl Devices for WinDevices {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn list(&self) -> PalResult<Vec<InputDevice>> {
        let size = size_of::<RAWINPUTDEVICELIST>() as u32;
        let mut n = 0;
        // SAFETY: 개수를 물은 뒤 그 길이의 배열을 넘긴다. 사이에 늘었으면 실패한다.
        let v = unsafe {
            GetRawInputDeviceList(None, &mut n, size);
            // 사이에 꽂힌 장치를 위한 여유.
            n += 8;
            let mut v = vec![RAWINPUTDEVICELIST::default(); n as usize];
            let got = GetRawInputDeviceList(Some(v.as_mut_ptr()), &mut n, size);
            if got == u32::MAX {
                return Err(os_err("GetRawInputDeviceList")(windows::core::Error::from_thread()));
            }
            v.truncate(got as usize);
            v
        };
        Ok(v.into_iter().filter_map(|d| describe(d.hDevice)).collect())
    }

    fn watch(&self, listener: Listener<()>) {
        rawinput::on_change(move || listener(()));
    }
}

// ───────────────────────────── 포인터 ─────────────────────────────

/// 모든 마우스에 함께 적용되는 제어판 값. 장치별 값은 OS에 없다.
pub struct WinPointer;

/// `SPI_*MOUSE`의 세 값: 문턱 둘과 "포인터 정확도 향상".
fn mouse_params() -> PalResult<[i32; 3]> {
    let mut m = [0i32; 3];
    // SAFETY: 이 조회는 정수 세 개를 쓴다.
    unsafe { SystemParametersInfoW(SPI_GETMOUSE, 0, Some(m.as_mut_ptr() as *mut c_void), Default::default()) }
        .map_err(os_err("SPI_GETMOUSE"))?;
    Ok(m)
}

impl PointerSettings for WinPointer {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn get(&self) -> PalResult<PointerValues> {
        let mut speed = 0i32;
        // SAFETY: 이 조회는 정수 하나를 쓴다.
        unsafe {
            SystemParametersInfoW(SPI_GETMOUSESPEED, 0, Some(&mut speed as *mut i32 as *mut c_void), Default::default())
        }
        .map_err(os_err("SPI_GETMOUSESPEED"))?;
        Ok(PointerValues { speed: Some(speed_to_unit(speed)), acceleration: Some(mouse_params()?[2] != 0) })
    }

    /// 사용자 설정에 저장하고 다른 프로그램에 알린다. 저장하지 않으면 로그인할 때 사라진다.
    fn set(&self, v: PointerValues) -> PalResult<()> {
        let f = SPIF_UPDATEINIFILE | SPIF_SENDCHANGE;
        if let Some(s) = v.speed {
            // SAFETY: 이 설정은 포인터 자리에 값 자체를 받는다.
            unsafe { SystemParametersInfoW(SPI_SETMOUSESPEED, 0, Some(unit_to_speed(s) as usize as *mut c_void), f) }
                .map_err(os_err("SPI_SETMOUSESPEED"))?;
        }
        if let Some(on) = v.acceleration {
            let old = mouse_params()?;
            // 끄려면 셋 다 0, 켜면 Windows 기본 문턱(6, 10). 이미 같은 상태면 사용자의 문턱을 건드리지 않는다.
            if (old[2] != 0) != on {
                let mut m = if on { [6, 10, 1] } else { [0, 0, 0] };
                // SAFETY: 이 설정은 정수 세 개를 읽는다.
                unsafe { SystemParametersInfoW(SPI_SETMOUSE, 0, Some(m.as_mut_ptr() as *mut c_void), f) }
                    .map_err(os_err("SPI_SETMOUSE"))?;
            }
        }
        Ok(())
    }
}
