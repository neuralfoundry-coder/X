//! 포인터 설정과 입력 장치 목록.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use core_foundation::base::{CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_foundation_sys::base::kCFAllocatorDefault;
use core_foundation_sys::preferences::{
    CFPreferencesCopyValue, CFPreferencesSetValue, CFPreferencesSynchronize, kCFPreferencesAnyApplication,
    kCFPreferencesAnyHost, kCFPreferencesCurrentUser,
};
use core_foundation_sys::runloop::kCFRunLoopDefaultMode;
use parking_lot::Mutex;
use x_pal::{
    Capability, DeviceClass, Devices, InputDevice, Listener, PalError, PalResult, PointerSettings, PointerValues,
};

use crate::cf;
use crate::ffi::*;
use crate::runloop::{Teardown, spawn_forever};

const MOUSE_SCALING: &str = "com.apple.mouse.scaling";
/// 시스템 설정 슬라이더의 최댓값 (확인 필요).
const SCALING_MAX: f64 = 3.0;

fn read_scaling() -> Option<f64> {
    let key = CFString::new(MOUSE_SCALING);
    // SAFETY: 전역 도메인 조회. 결과는 Copy 규칙.
    let v = unsafe {
        CFPreferencesCopyValue(
            key.as_concrete_TypeRef(),
            kCFPreferencesAnyApplication,
            kCFPreferencesCurrentUser,
            kCFPreferencesAnyHost,
        )
    };
    let v = cf::owned(v)?;
    cf::as_f64(&v).or_else(|| cf::as_string(&v).and_then(|s| s.parse().ok()))
}

/// 전역 도메인의 불리언 설정. 값이 없으면 `None`.
fn read_global_bool(name: &str) -> Option<bool> {
    let key = CFString::new(name);
    // SAFETY: 전역 도메인 조회. 결과는 Copy 규칙.
    let v = cf::owned(unsafe {
        CFPreferencesCopyValue(
            key.as_concrete_TypeRef(),
            kCFPreferencesAnyApplication,
            kCFPreferencesCurrentUser,
            kCFPreferencesAnyHost,
        )
    })?;
    cf::as_bool(&v).or_else(|| cf::as_f64(&v).map(|n| n != 0.0))
}

/// 설정 키를 지운다. 실행 중인 HID 시스템의 값은 다음 로그인이나 장치 재연결 때 OS 기본값이 된다.
fn remove_scaling() -> PalResult<()> {
    let key = CFString::new(MOUSE_SCALING);
    // SAFETY: 값에 NULL을 주면 키를 지운다.
    let ok = unsafe {
        CFPreferencesSetValue(
            key.as_concrete_TypeRef(),
            std::ptr::null(),
            kCFPreferencesAnyApplication,
            kCFPreferencesCurrentUser,
            kCFPreferencesAnyHost,
        );
        CFPreferencesSynchronize(kCFPreferencesAnyApplication, kCFPreferencesCurrentUser, kCFPreferencesAnyHost)
    };
    if ok == 0 { Err(PalError::Os("CFPreferencesSynchronize".into())) } else { Ok(()) }
}

fn write_scaling(value: f64) -> PalResult<()> {
    let key = CFString::new(MOUSE_SCALING);
    let num = CFNumber::from(value);
    // SAFETY: 전역 도메인에 값을 쓰고 동기화한다.
    let ok = unsafe {
        CFPreferencesSetValue(
            key.as_concrete_TypeRef(),
            num.as_CFTypeRef(),
            kCFPreferencesAnyApplication,
            kCFPreferencesCurrentUser,
            kCFPreferencesAnyHost,
        );
        CFPreferencesSynchronize(kCFPreferencesAnyApplication, kCFPreferencesCurrentUser, kCFPreferencesAnyHost)
    };
    if ok == 0 {
        return Err(PalError::Os("CFPreferencesSynchronize".into()));
    }
    // 실행 중인 HID 시스템에 바로 적용한다. 값은 16.16 고정소수 (확인 필요).
    // SAFETY: 단순 클라이언트를 만들고 속성 하나를 쓴 뒤 해제한다.
    unsafe {
        let client = IOHIDEventSystemClientCreateSimpleClient(kCFAllocatorDefault);
        if let Some(_owner) = cf::owned(client as *const c_void) {
            let k = CFString::new("HIDMouseAcceleration");
            let v = CFNumber::from((value * 65536.0).round() as i64);
            IOHIDEventSystemClientSetProperty(client, k.as_concrete_TypeRef(), v.as_CFTypeRef());
        }
    }
    Ok(())
}

pub struct MacPointer;

impl PointerSettings for MacPointer {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn get(&self) -> PalResult<PointerValues> {
        let s = read_scaling();
        Ok(PointerValues {
            speed: s.filter(|v| *v >= 0.0).map(|v| (v / SCALING_MAX).clamp(0.0, 1.0)),
            // -1은 가속 끔으로 알려진 값이다 (확인 필요).
            acceleration: s.map(|v| v >= 0.0),
        })
    }

    fn set(&self, values: PointerValues) -> PalResult<()> {
        let cur = self.get()?;
        if let Some(a) = values.acceleration
            && cur.acceleration.is_some_and(|c| c != a)
        {
            // 가속 켜기·끄기는 안정적으로 바꿀 공개 경로가 없다.
            return Err(PalError::unsupported("pal.common.unsupported"));
        }
        if let Some(s) = values.speed {
            write_scaling(s.clamp(0.0, 1.0) * SCALING_MAX)?;
        }
        Ok(())
    }

    fn restore(&self, original: PointerValues) -> PalResult<()> {
        match (original.speed, original.acceleration) {
            // 원래 값이 없었다. 우리가 만든 키를 지운다.
            (None, None) => remove_scaling(),
            _ => self.set(original),
        }
    }

    fn natural_scroll(&self) -> PalResult<Option<bool>> {
        // 키가 없으면 OS 기본값인 켜짐이다.
        Ok(Some(read_global_bool("com.apple.swipescrolldirection").unwrap_or(true)))
    }
}

// ───────────────────────────── 장치 ─────────────────────────────

fn matching_dict(page: i64, usage: i64) -> CFDictionary<CFString, CFType> {
    CFDictionary::from_CFType_pairs(&[
        (CFString::new("DeviceUsagePage"), CFNumber::from(page).as_CFType()),
        (CFString::new("DeviceUsage"), CFNumber::from(usage).as_CFType()),
    ])
}

fn new_manager() -> Option<CFType> {
    // SAFETY: Create 규칙의 관리자. 매칭 배열은 호출 동안 살아 있다.
    unsafe {
        let mgr = IOHIDManagerCreate(kCFAllocatorDefault, 0);
        let owner = cf::owned(mgr as *const c_void)?;
        // 일반 데스크톱 페이지(1): 포인터(1), 마우스(2).
        let arr = core_foundation::array::CFArray::from_CFTypes(&[matching_dict(1, 1), matching_dict(1, 2)]);
        IOHIDManagerSetDeviceMatchingMultiple(mgr, arr.as_concrete_TypeRef());
        Some(owner)
    }
}

fn prop(dev: IOHIDDeviceRef, key: &str) -> Option<CFType> {
    let k = CFString::new(key);
    // SAFETY: 유효한 장치와 키. 결과는 Get 규칙.
    cf::borrowed(unsafe { IOHIDDeviceGetProperty(dev, k.as_concrete_TypeRef()) })
}

fn device_info(dev: IOHIDDeviceRef) -> InputDevice {
    let num = |k: &str| prop(dev, k).as_ref().and_then(cf::as_i64);
    let name = prop(dev, "Product").as_ref().and_then(cf::as_string).unwrap_or_default();
    let transport = prop(dev, "Transport").as_ref().and_then(cf::as_string).unwrap_or_default();
    let builtin = prop(dev, "Built-In").as_ref().and_then(cf::as_bool).unwrap_or(false)
        || matches!(transport.as_str(), "SPI" | "FIFO");
    let lower = name.to_lowercase();
    let class = if lower.contains("trackpad") || (builtin && num("PrimaryUsage") == Some(1)) {
        DeviceClass::Trackpad
    } else if lower.contains("trackball") {
        DeviceClass::Trackball
    } else if num("PrimaryUsage") == Some(2) || lower.contains("mouse") {
        DeviceClass::Mouse
    } else {
        DeviceClass::Unknown
    };
    let vendor = num("VendorID").map(|v| v as u16);
    let product = num("ProductID").map(|v| v as u16);
    let loc = num("LocationID").unwrap_or(0);
    InputDevice {
        id: format!("{:04x}:{:04x}:{loc:x}", vendor.unwrap_or(0), product.unwrap_or(0)),
        class,
        vendor_id: vendor,
        product_id: product,
        name,
        builtin,
    }
}

#[derive(Default)]
pub struct MacDevices {
    listeners: Arc<Mutex<Vec<Listener<()>>>>,
    watching: AtomicBool,
}

impl MacDevices {
    pub fn new() -> Self {
        Self::default()
    }
}

unsafe extern "C" fn hid_changed(ctx: *mut c_void, _r: i32, _s: *mut c_void, _d: IOHIDDeviceRef) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: ctx는 해제하지 않는 Arc 포인터(프로세스 수명).
    let ls = unsafe { &*(ctx as *const Mutex<Vec<Listener<()>>>) };
    for l in ls.lock().iter() {
        l(());
    }
}

impl Devices for MacDevices {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn list(&self) -> PalResult<Vec<InputDevice>> {
        let mgr = new_manager().ok_or_else(|| PalError::Os("IOHIDManagerCreate".into()))?;
        // SAFETY: 유효한 관리자. 결과는 Copy 규칙의 CFSet(없으면 NULL).
        let set = unsafe { IOHIDManagerCopyDevices(mgr.as_CFTypeRef() as IOHIDManagerRef) };
        let Some(owner) = cf::owned(set as *const c_void) else { return Ok(Vec::new()) };
        let set_ref = owner.as_CFTypeRef() as core_foundation_sys::set::CFSetRef;
        // SAFETY: set_ref는 살아 있는 CFSet. 버퍼 길이는 집합 크기와 같고 값은 Get 규칙이다.
        let devs: Vec<*const c_void> = unsafe {
            let n = core_foundation_sys::set::CFSetGetCount(set_ref).max(0) as usize;
            let mut devs = vec![std::ptr::null(); n];
            core_foundation_sys::set::CFSetGetValues(set_ref, devs.as_mut_ptr());
            devs
        };
        let mut out: Vec<InputDevice> =
            devs.into_iter().filter(|d| !d.is_null()).map(|d| device_info(d as IOHIDDeviceRef)).collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out.dedup_by(|a, b| a.id == b.id);
        Ok(out)
    }

    fn watch(&self, listener: Listener<()>) {
        self.listeners.lock().push(listener);
        if self.watching.swap(true, Ordering::AcqRel) {
            return;
        }
        let ctx = Arc::into_raw(self.listeners.clone()) as usize;
        spawn_forever("x-hid-watch", move |rl| {
            let mgr = new_manager().ok_or("IOHIDManagerCreate")?;
            let m = mgr.as_CFTypeRef() as IOHIDManagerRef;
            // SAFETY: 관리자를 이 스레드의 런루프에 붙인다. 관리자는 프로세스 수명 동안 둔다.
            unsafe {
                IOHIDManagerRegisterDeviceMatchingCallback(m, hid_changed, ctx as *mut c_void);
                IOHIDManagerRegisterDeviceRemovalCallback(m, hid_changed, ctx as *mut c_void);
                IOHIDManagerScheduleWithRunLoop(m, rl, kCFRunLoopDefaultMode);
            }
            std::mem::forget(mgr);
            let t: Teardown = Box::new(|| {});
            Ok(t)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_get_and_devices_do_not_crash() {
        let v = MacPointer.get().unwrap();
        if let Some(s) = v.speed {
            assert!((0.0..=1.0).contains(&s));
        }
        let _ = MacDevices::new().list().unwrap();
    }
}
