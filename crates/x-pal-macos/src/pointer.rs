//! 포인터 설정과 입력 장치 목록.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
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
/// 시스템 설정의 "포인터 가속" 스위치. 참이면 가속 없이 속도에만 비례한다.
const MOUSE_LINEAR: &str = "com.apple.mouse.linear";
const NATURAL_SCROLL: &str = "com.apple.swipescrolldirection";
/// 시스템 설정 슬라이더의 최댓값 (확인 필요).
const SCALING_MAX: f64 = 3.0;

// IOHIDEventServiceKeys.h의 서비스 속성. 가속 값은 16.16 고정소수다.
const HID_MOUSE_ACCELERATION: &str = "HIDMouseAcceleration";
const HID_TRACKPAD_ACCELERATION: &str = "HIDTrackpadAcceleration";
const HID_LINEAR: &str = "HIDUseLinearScalingMouseAcceleration";

fn to_speed(scaling: f64) -> f64 {
    (scaling / SCALING_MAX).clamp(0.0, 1.0)
}

fn to_scaling(speed: f64) -> f64 {
    speed.clamp(0.0, 1.0) * SCALING_MAX
}

fn fixed(scaling: f64) -> CFNumber {
    CFNumber::from((scaling * 65536.0).round() as i64)
}

/// 옛 방식은 `scaling = -1`로 가속을 껐다. 그때 속도는 알 수 없다.
fn values_from(scaling: Option<f64>, linear: Option<bool>) -> PointerValues {
    PointerValues {
        speed: scaling.filter(|v| *v >= 0.0).map(to_speed),
        acceleration: match (scaling, linear) {
            (_, Some(true)) => Some(false),
            (Some(v), _) if v < 0.0 => Some(false),
            (_, Some(false)) => Some(true),
            (Some(_), None) => Some(true),
            (None, None) => None,
        },
    }
}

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

/// 전역 도메인에 값을 쓴다. `None`이면 키를 지운다.
fn write_global(name: &str, value: Option<CFType>) -> PalResult<()> {
    let key = CFString::new(name);
    let v = value.as_ref().map_or(std::ptr::null(), |v| v.as_CFTypeRef());
    // SAFETY: 전역 도메인에 값을 쓰고 동기화한다. NULL은 키를 지운다.
    let ok = unsafe {
        CFPreferencesSetValue(
            key.as_concrete_TypeRef(),
            v,
            kCFPreferencesAnyApplication,
            kCFPreferencesCurrentUser,
            kCFPreferencesAnyHost,
        );
        CFPreferencesSynchronize(kCFPreferencesAnyApplication, kCFPreferencesCurrentUser, kCFPreferencesAnyHost)
    };
    if ok == 0 { Err(PalError::Os("CFPreferencesSynchronize".into())) } else { Ok(()) }
}

/// 실행 중인 HID 시스템의 모든 마우스에 바로 적용한다.
fn set_live(key: &str, value: &CFType) {
    // SAFETY: 단순 클라이언트를 만들고 속성 하나를 쓴 뒤 해제한다.
    unsafe {
        let client = IOHIDEventSystemClientCreateSimpleClient(kCFAllocatorDefault);
        if let Some(_owner) = cf::owned(client as *const c_void) {
            let k = CFString::new(key);
            IOHIDEventSystemClientSetProperty(client, k.as_concrete_TypeRef(), value.as_CFTypeRef());
        }
    }
}

/// 연결된 장치 하나의 HID 서비스. 클라이언트가 살아 있어야 서비스도 쓸 수 있다.
struct Service {
    service: CFType,
    _client: CFType,
    trackpad: bool,
}

impl Service {
    /// `id`는 [`device_info`]가 만든 `제조사:제품:위치`.
    fn find(id: &str) -> PalResult<Service> {
        // SAFETY: Create 규칙의 클라이언트. owned가 해제를 맡는다.
        let raw = unsafe { IOHIDEventSystemClientCreateSimpleClient(kCFAllocatorDefault) };
        let client = cf::owned(raw as *const c_void).ok_or_else(|| PalError::Os("IOHIDEventSystemClient".into()))?;
        // SAFETY: 살아 있는 클라이언트. 결과는 Copy 규칙의 배열이고 원소는 배열이 쥔다.
        let services = unsafe {
            let arr = IOHIDEventSystemClientCopyServices(raw);
            let Some(owner) = cf::owned(arr as *const c_void) else { return Err(PalError::NotFound) };
            let arr = owner.as_CFTypeRef() as CFArrayRef;
            (0..core_foundation_sys::array::CFArrayGetCount(arr))
                .filter_map(|i| cf::borrowed(core_foundation_sys::array::CFArrayGetValueAtIndex(arr, i)))
                .collect::<Vec<_>>()
        };
        for service in services {
            let s = Service { service, _client: client.clone(), trackpad: false };
            let num = |k| s.read(k).as_ref().and_then(cf::as_i64).unwrap_or(0);
            // 한 장치가 키보드 등 다른 서비스도 낼 수 있다. 포인터 서비스만 고른다.
            let pointing = num("PrimaryUsagePage") == 1 && matches!(num("PrimaryUsage"), 1 | 2);
            let (v, p) = (num("VendorID") as u16, num("ProductID") as u16);
            if pointing && format!("{v:04x}:{p:04x}:{:x}", num("LocationID")) == id {
                let kind = s.read("HIDAccelerationType").as_ref().and_then(cf::as_string);
                return Ok(Service { trackpad: kind.as_deref() == Some(HID_TRACKPAD_ACCELERATION), ..s });
            }
        }
        Err(PalError::NotFound)
    }

    fn read(&self, key: &str) -> Option<CFType> {
        let k = CFString::new(key);
        // SAFETY: 살아 있는 서비스와 키. 결과는 Copy 규칙.
        cf::owned(unsafe {
            IOHIDServiceClientCopyProperty(self.service.as_CFTypeRef() as *mut c_void, k.as_concrete_TypeRef())
        })
    }

    fn write(&self, key: &str, value: &CFType) -> PalResult<()> {
        let k = CFString::new(key);
        // SAFETY: 살아 있는 서비스, 키, 값.
        let ok = unsafe {
            IOHIDServiceClientSetProperty(
                self.service.as_CFTypeRef() as *mut c_void,
                k.as_concrete_TypeRef(),
                value.as_CFTypeRef(),
            )
        };
        if ok == 0 { Err(PalError::Os("IOHIDServiceClientSetProperty".into())) } else { Ok(()) }
    }

    fn acceleration_key(&self) -> &'static str {
        if self.trackpad { HID_TRACKPAD_ACCELERATION } else { HID_MOUSE_ACCELERATION }
    }

    fn values(&self) -> PointerValues {
        let scaling = self.read(self.acceleration_key()).as_ref().and_then(cf::as_f64).map(|v| v / 65536.0);
        let linear = self.read(HID_LINEAR).as_ref().and_then(|v| cf::as_bool(v).or(cf::as_f64(v).map(|n| n != 0.0)));
        values_from(scaling, linear)
    }

    fn apply(&self, v: PointerValues) -> PalResult<()> {
        if let Some(s) = v.speed {
            self.write(self.acceleration_key(), &fixed(to_scaling(s)).as_CFType())?;
        }
        if let Some(on) = v.acceleration {
            self.write(HID_LINEAR, &CFNumber::from(!on as i64).as_CFType())?;
        }
        Ok(())
    }
}

pub struct MacPointer;

impl PointerSettings for MacPointer {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn get(&self) -> PalResult<PointerValues> {
        Ok(values_from(read_scaling(), read_global_bool(MOUSE_LINEAR)))
    }

    /// 설정 파일(다음 로그인에도 유지)과 실행 중인 HID 시스템(바로 적용)에 함께 쓴다.
    fn set(&self, values: PointerValues) -> PalResult<()> {
        if let Some(s) = values.speed {
            let v = to_scaling(s);
            write_global(MOUSE_SCALING, Some(CFNumber::from(v).as_CFType()))?;
            set_live(HID_MOUSE_ACCELERATION, &fixed(v).as_CFType());
        }
        if let Some(on) = values.acceleration
            && self.get()?.acceleration != Some(on)
        {
            write_global(MOUSE_LINEAR, Some(CFBoolean::from(!on).as_CFType()))?;
            set_live(HID_LINEAR, &CFNumber::from(!on as i64).as_CFType());
        }
        Ok(())
    }

    /// 없던 값은 키를 지운다. 이때 실행 중인 속도는 다음 로그인이나 장치 재연결 때 OS 기본값이 된다.
    fn restore(&self, original: PointerValues) -> PalResult<()> {
        // 가속을 껐던 스위치는 언제나 켜짐이 기본이므로 바로 되돌린다.
        if original.acceleration != Some(false) {
            write_global(MOUSE_LINEAR, None)?;
            set_live(HID_LINEAR, &CFNumber::from(0i64).as_CFType());
        }
        match (original.speed, original.acceleration) {
            (None, None | Some(true)) => write_global(MOUSE_SCALING, None),
            // 옛 방식(-1)으로 가속이 꺼져 있었다.
            (None, Some(false)) => {
                write_global(MOUSE_LINEAR, None)?;
                set_live(HID_LINEAR, &CFNumber::from(0i64).as_CFType());
                write_global(MOUSE_SCALING, Some(CFNumber::from(-1.0f64).as_CFType()))?;
                set_live(HID_MOUSE_ACCELERATION, &CFNumber::from(-65536i64).as_CFType());
                Ok(())
            }
            (Some(_), _) => self.set(original),
        }
    }

    fn natural_scroll(&self) -> PalResult<Option<bool>> {
        // 키가 없으면 OS 기본값인 켜짐이다.
        Ok(Some(read_global_bool(NATURAL_SCROLL).unwrap_or(true)))
    }

    /// 시스템 설정이 보내는 분산 알림. 문서에 없는 이름이라 오지 않을 수 있고, 그때는 입력 모듈이
    /// 앱을 바꿀 때 값을 다시 읽어 따라잡는다.
    fn watch_natural_scroll(&self, listener: Listener<()>) {
        crate::ws::observe_distributed("SwipeScrollDirectionDidChangeNotification", move |_| listener(()));
    }

    fn device_capabilities(&self) -> Capability {
        Capability::available()
    }

    fn get_device(&self, id: &str) -> PalResult<PointerValues> {
        Ok(Service::find(id)?.values())
    }

    /// 장치별 값은 실행 중인 HID 서비스에만 있다. 장치를 다시 꽂으면 사라지므로 연결될 때마다 적용한다.
    fn set_device(&self, id: &str, values: PointerValues) -> PalResult<()> {
        Service::find(id)?.apply(values)
    }

    fn restore_device(&self, id: &str, original: PointerValues) -> PalResult<()> {
        // 속성을 지울 수 없으므로 없던 스위치는 기본값(가속 켜짐)으로, 없던 속도는 전체 값으로 되돌린다.
        let speed = original.speed.or_else(|| read_scaling().filter(|v| *v >= 0.0).map(to_speed));
        Service::find(id)?.apply(PointerValues { speed, acceleration: Some(original.acceleration.unwrap_or(true)) })
    }
}

// ───────────────────────────── 장치 ─────────────────────────────

fn matching_dict(page: i64, usage: i64) -> CFDictionary<CFString, CFType> {
    CFDictionary::from_CFType_pairs(&[
        (CFString::new("DeviceUsagePage"), CFNumber::from(page).as_CFType()),
        (CFString::new("DeviceUsage"), CFNumber::from(usage).as_CFType()),
    ])
}

pub(crate) fn new_manager() -> Option<CFType> {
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

pub(crate) fn device_info(dev: IOHIDDeviceRef) -> InputDevice {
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
        serial: prop(dev, "SerialNumber").as_ref().and_then(cf::as_string).filter(|s| !s.trim().is_empty()),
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
        for d in MacDevices::new().list().unwrap() {
            assert!(d.key().starts_with(&d.id[..9]));
            // 장치별 값은 읽기만 한다. 가상 장치처럼 HID 서비스가 없으면 NotFound다.
            match MacPointer.get_device(&d.id) {
                Ok(v) => assert!(v.speed.is_none_or(|s| (0.0..=1.0).contains(&s))),
                Err(e) => assert_eq!(e, PalError::NotFound),
            }
        }
        assert_eq!(MacPointer.get_device("dead:beef:0"), Err(PalError::NotFound));
        assert!(MacPointer.natural_scroll().unwrap().is_some());
        assert!(!MacPointer.curve_capabilities().is_available());
    }

    /// FR-INP-040, 041: 속도의 정규화와 가속 스위치 해석. 옛 방식(-1)도 가속 끔으로 읽는다.
    #[test]
    fn fr_inp_040_041_scaling_and_linear_switch() {
        let v = |s, l| {
            let v = values_from(s, l);
            (v.speed, v.acceleration)
        };
        assert_eq!(v(None, None), (None, None));
        assert_eq!(v(Some(1.5), None), (Some(0.5), Some(true)));
        assert_eq!(v(Some(1.5), Some(true)), (Some(0.5), Some(false)));
        assert_eq!(v(Some(-1.0), None), (None, Some(false)));
        assert_eq!(v(Some(3.0), Some(false)), (Some(1.0), Some(true)));
        for s in [0.0, 0.25, 1.0] {
            assert_eq!(to_speed(to_scaling(s)), s);
        }
    }
}
