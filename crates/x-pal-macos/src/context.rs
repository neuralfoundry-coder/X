//! 컨텍스트 신호의 원천 (specs/09 §4.2): 네트워크, 주변 장치, 디스플레이 식별, 다음 입력.
//!
//! 모두 공개 API이며 변화는 OS의 통지로만 안다. 이름들은 사용자의 위치와 행동을 드러내므로
//! 로그에 남기지 않는다.
#![allow(non_upper_case_globals)]

use std::ffi::{CString, c_char, c_void};
use std::ptr::null_mut;
use std::sync::Once;

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::string::CFString;
use core_foundation_sys::array::CFArrayRef;
use core_foundation_sys::base::{CFAllocatorRef, CFTypeRef, kCFAllocatorDefault};
use core_foundation_sys::dictionary::CFDictionaryRef;
use core_foundation_sys::runloop::{CFRunLoopAddSource, CFRunLoopSourceRef, kCFRunLoopDefaultMode};
use core_foundation_sys::string::CFStringRef;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::NSString;
use parking_lot::Mutex;
use x_pal::{
    Capability, DisplayIdentity, Listener, Network, NetworkKind, PalError, PalResult, PeripheralKind, Peripherals,
    Permission, PermissionState, Remedy,
};

use crate::ffi::*;
use crate::runloop::{Teardown, spawn_forever};
use crate::{cf, ws};

type Listeners = Mutex<Vec<Listener<()>>>;

fn tell(ls: &Listeners) {
    for l in ls.lock().iter() {
        l(());
    }
}

// ───────────────────────────── 네트워크 ─────────────────────────────

type SCDynamicStoreCallBack = unsafe extern "C" fn(store: CFTypeRef, keys: CFArrayRef, info: *mut c_void);

#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCDynamicStoreCreate(
        allocator: CFAllocatorRef,
        name: CFStringRef,
        callback: Option<SCDynamicStoreCallBack>,
        context: *mut c_void,
    ) -> CFTypeRef;
    fn SCDynamicStoreCopyValue(store: CFTypeRef, key: CFStringRef) -> CFTypeRef;
    fn SCDynamicStoreSetNotificationKeys(store: CFTypeRef, keys: CFArrayRef, patterns: CFArrayRef) -> u8;
    fn SCDynamicStoreCreateRunLoopSource(
        allocator: CFAllocatorRef,
        store: CFTypeRef,
        order: isize,
    ) -> CFRunLoopSourceRef;
    fn SCNetworkInterfaceCopyAll() -> CFArrayRef;
    fn SCNetworkInterfaceGetBSDName(interface: CFTypeRef) -> CFStringRef;
    fn SCNetworkInterfaceGetInterfaceType(interface: CFTypeRef) -> CFStringRef;
}

#[link(name = "CoreWLAN", kind = "framework")]
unsafe extern "C" {}
#[link(name = "CoreLocation", kind = "framework")]
unsafe extern "C" {}

const GLOBAL_V4: &str = "State:/Network/Global/IPv4";
const GLOBAL_V6: &str = "State:/Network/Global/IPv6";
/// Wi-Fi가 다른 이름으로 바뀌면 바뀌는 키.
const AIRPORT: &str = "State:/Network/Interface/[^/]+/AirPort";

/// 기본 경로가 쓰는 인터페이스 (`en0`).
fn primary_interface() -> Option<String> {
    let name = CFString::new("X");
    // SAFETY: 콜백 없는 저장소. Create 규칙이라 owned가 해제한다.
    let store =
        cf::owned(unsafe { SCDynamicStoreCreate(kCFAllocatorDefault, name.as_concrete_TypeRef(), None, null_mut()) })?;
    [GLOBAL_V4, GLOBAL_V6].iter().find_map(|k| {
        let key = CFString::new(k);
        // SAFETY: 살아 있는 저장소와 키. Copy 규칙.
        let v = cf::owned(unsafe { SCDynamicStoreCopyValue(store.as_CFTypeRef(), key.as_concrete_TypeRef()) })?;
        cf::dict_string(cf::as_dict_ref(&v)?, "PrimaryInterface")
    })
}

fn interface_kind(bsd: &str) -> NetworkKind {
    // SAFETY: Copy 규칙의 배열. 원소와 문자열은 Get 규칙이며 배열이 살아 있는 동안 유효하다.
    let Some(all) = cf::owned(unsafe { SCNetworkInterfaceCopyAll() } as *const c_void) else {
        return NetworkKind::Other;
    };
    let Some(all) = all.downcast::<CFArray>() else { return NetworkKind::Other };
    for i in all.iter() {
        // SAFETY: 위와 같다.
        let (name, ty) = unsafe { (SCNetworkInterfaceGetBSDName(*i), SCNetworkInterfaceGetInterfaceType(*i)) };
        let text = |s: CFStringRef| cf::borrowed(s as *const c_void).as_ref().and_then(cf::as_string);
        if text(name).as_deref() == Some(bsd) {
            return match text(ty).as_deref() {
                Some("IEEE80211") => NetworkKind::Wifi,
                Some("Ethernet") => NetworkKind::Ethernet,
                _ => NetworkKind::Other,
            };
        }
    }
    NetworkKind::Other
}

/// 위치 권한의 상태. 묻지 않고 읽기만 한다.
pub fn location_status() -> PermissionState {
    // SAFETY: +[CLLocationManager authorizationStatus]는 int를 돌려주는 클래스 메서드다.
    let s: i32 = unsafe { msg_send![class!(CLLocationManager), authorizationStatus] };
    match s {
        0 => PermissionState::NotDetermined,
        1 | 2 => PermissionState::Denied,
        3 | 4 => PermissionState::Granted,
        _ => PermissionState::Unknown,
    }
}

/// 위치 권한을 요청한다. 시스템 대화상자는 처음 한 번만 뜬다.
pub fn request_location() {
    on_main(Box::new(|| {
        // SAFETY: 메인 스레드에서 만들어 요청한다. 대화상자가 뜨는 동안 살아 있어야 하므로 놓지 않는다.
        unsafe {
            let m: Option<Retained<AnyObject>> = msg_send![class!(CLLocationManager), new];
            if let Some(m) = m {
                let _: () = msg_send![&*m, requestWhenInUseAuthorization];
                std::mem::forget(m);
            }
        }
    }));
}

static NETWORK: Listeners = Mutex::new(Vec::new());

unsafe extern "C" fn network_changed(_: CFTypeRef, _: CFArrayRef, _: *mut c_void) {
    tell(&NETWORK);
}

pub struct MacNetwork;

impl Network for MacNetwork {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn kind(&self) -> PalResult<NetworkKind> {
        Ok(primary_interface().map_or(NetworkKind::None, |i| interface_kind(&i)))
    }

    fn ssid(&self) -> PalResult<Option<String>> {
        if location_status() != PermissionState::Granted {
            return Err(PalError::Blocked {
                reason: "pal.network.location".into(),
                remedy: Remedy::GrantPermission(Permission::Location),
            });
        }
        Ok(autoreleasepool(|_| {
            // SAFETY: CWWiFiClient.sharedWiFiClient, -interface, -ssid는 객체나 nil을 돌려준다.
            unsafe {
                let client: Option<Retained<AnyObject>> = msg_send![class!(CWWiFiClient), sharedWiFiClient];
                let wifi: Option<Retained<AnyObject>> = msg_send![&*client?, interface];
                let ssid: Option<Retained<NSString>> = msg_send![&*wifi?, ssid];
                ssid.map(|s| s.to_string())
            }
        }))
    }

    fn watch(&self, listener: Listener<()>) {
        NETWORK.lock().push(listener);
        static START: Once = Once::new();
        START.call_once(|| {
            spawn_forever("x-network-watch", |rl| {
                let name = CFString::new("X");
                let keys = CFArray::from_CFTypes(&[CFString::new(GLOBAL_V4), CFString::new(GLOBAL_V6)]);
                let patterns = CFArray::from_CFTypes(&[CFString::new(AIRPORT)]);
                // SAFETY: 정적 콜백이고 문맥은 쓰지 않는다. 저장소와 소스는 프로세스 수명 동안 둔다.
                unsafe {
                    let store = SCDynamicStoreCreate(
                        kCFAllocatorDefault,
                        name.as_concrete_TypeRef(),
                        Some(network_changed),
                        null_mut(),
                    );
                    if store.is_null() {
                        return Err("SCDynamicStoreCreate".into());
                    }
                    SCDynamicStoreSetNotificationKeys(
                        store,
                        keys.as_concrete_TypeRef(),
                        patterns.as_concrete_TypeRef(),
                    );
                    let src = SCDynamicStoreCreateRunLoopSource(kCFAllocatorDefault, store, 0);
                    if src.is_null() {
                        return Err("SCDynamicStoreCreateRunLoopSource".into());
                    }
                    CFRunLoopAddSource(rl, src, kCFRunLoopDefaultMode);
                }
                let t: Teardown = Box::new(|| {});
                Ok(t)
            });
            // 권한은 시스템 설정에서 바뀐다. 거기서 돌아올 때(앱 전환) 달라졌는지만 본다.
            let last = Mutex::new(location_status());
            ws::observe_workspace("NSWorkspaceDidActivateApplicationNotification", move |_| {
                let now = location_status();
                if std::mem::replace(&mut *last.lock(), now) != now {
                    tell(&NETWORK);
                }
            });
        });
    }
}

// ───────────────────────────── IOKit 통지 ─────────────────────────────

type IONotificationPortRef = *mut c_void;
type IOServiceMatchingCallback = unsafe extern "C" fn(refcon: *mut c_void, iterator: IoObject);
type IOServiceInterestCallback =
    unsafe extern "C" fn(refcon: *mut c_void, service: IoObject, message: u32, argument: *mut c_void);

unsafe extern "C" {
    fn IONotificationPortCreate(main_port: u32) -> IONotificationPortRef;
    fn IONotificationPortGetRunLoopSource(port: IONotificationPortRef) -> CFRunLoopSourceRef;
    /// `matching`의 참조 하나를 소비한다.
    fn IOServiceAddMatchingNotification(
        port: IONotificationPortRef,
        kind: *const c_char,
        matching: CFDictionaryRef,
        callback: IOServiceMatchingCallback,
        refcon: *mut c_void,
        iterator: *mut IoObject,
    ) -> i32;
    fn IOServiceAddInterestNotification(
        port: IONotificationPortRef,
        service: IoObject,
        interest: *const c_char,
        callback: IOServiceInterestCallback,
        refcon: *mut c_void,
        notification: *mut IoObject,
    ) -> i32;
}

/// `iokit_family_msg(sub_iokit_powermanagement, 0x100)` (IOKit/pwr_mgt/IOPM.h).
const kIOPMMessageClamshellStateChange: u32 = 0xE003_4100;
const kClamshellStateBit: usize = 1;

/// 반복자를 끝까지 비운다. 비워야 다음 통지가 온다.
fn drain(iter: IoObject, mut f: impl FnMut(IoObject)) {
    loop {
        // SAFETY: 유효한 반복자. 받은 객체는 우리가 해제한다.
        let s = unsafe { IOIteratorNext(iter) };
        if s == 0 {
            return;
        }
        f(s);
        // SAFETY: 위에서 받은 객체를 한 번 해제한다.
        unsafe { IOObjectRelease(s) };
    }
}

unsafe extern "C" fn services_changed(refcon: *mut c_void, iter: IoObject) {
    drain(iter, |_| {});
    // SAFETY: refcon은 정적 목록의 주소다.
    tell(unsafe { &*(refcon as *const Listeners) });
}

/// 이 클래스의 서비스가 생기거나 없어질 때 알린다.
fn watch_services(thread: &'static str, class: &'static str, listeners: &'static Listeners) {
    let ctx = std::ptr::from_ref(listeners) as usize;
    spawn_forever(thread, move |rl| {
        let class = CString::new(class).map_err(|e| e.to_string())?;
        // SAFETY: 포트와 반복자는 프로세스 수명 동안 둔다. 맞춤 사전은 호출이 소비한다. 문맥은 정적 주소다.
        unsafe {
            let port = IONotificationPortCreate(kIOMainPortDefault);
            if port.is_null() {
                return Err("IONotificationPortCreate".into());
            }
            CFRunLoopAddSource(rl, IONotificationPortGetRunLoopSource(port), kCFRunLoopDefaultMode);
            for kind in [c"IOServiceFirstMatch", c"IOServiceTerminate"] {
                let mut iter = 0;
                let m = IOServiceMatching(class.as_ptr());
                let r = IOServiceAddMatchingNotification(
                    port,
                    kind.as_ptr(),
                    m as CFDictionaryRef,
                    services_changed,
                    ctx as *mut c_void,
                    &mut iter,
                );
                if r != 0 {
                    return Err(format!("IOServiceAddMatchingNotification {r:#x}"));
                }
                drain(iter, |_| {});
            }
        }
        let t: Teardown = Box::new(|| {});
        Ok(t)
    });
}

type LidFn = Box<dyn Fn(bool) + Send + Sync>;
static LID: Mutex<Option<LidFn>> = Mutex::new(None);

unsafe extern "C" fn power_domain_message(_: *mut c_void, _: IoObject, message: u32, argument: *mut c_void) {
    if message == kIOPMMessageClamshellStateChange
        && let Some(f) = LID.lock().as_ref()
    {
        f(argument as usize & kClamshellStateBit != 0);
    }
}

/// 덮개가 열리고 닫힐 때 알린다. 한 번만 부른다.
pub fn watch_lid(f: LidFn) {
    *LID.lock() = Some(f);
    spawn_forever("x-lid-watch", |rl| {
        // SAFETY: 포트와 통지 객체는 프로세스 수명 동안 둔다. 콜백은 정적이고 문맥은 쓰지 않는다.
        unsafe {
            let root = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching(c"IOPMrootDomain".as_ptr()));
            let port = IONotificationPortCreate(kIOMainPortDefault);
            if root == 0 || port.is_null() {
                return Err("IOPMrootDomain".into());
            }
            CFRunLoopAddSource(rl, IONotificationPortGetRunLoopSource(port), kCFRunLoopDefaultMode);
            let mut note = 0;
            let r = IOServiceAddInterestNotification(
                port,
                root,
                c"IOGeneralInterest".as_ptr(),
                power_domain_message,
                null_mut(),
                &mut note,
            );
            IOObjectRelease(root);
            if r != 0 {
                return Err(format!("IOServiceAddInterestNotification {r:#x}"));
            }
        }
        let t: Teardown = Box::new(|| {});
        Ok(t)
    });
}

/// 이 클래스의 모든 서비스에서 값을 뽑는다.
fn each_service<T>(class: &str, mut f: impl FnMut(&dyn Fn(&str) -> Option<CFType>) -> Option<T>) -> PalResult<Vec<T>> {
    let class = CString::new(class).map_err(|e| PalError::Os(e.to_string()))?;
    let mut iter = 0;
    // SAFETY: 맞춤 사전은 호출이 소비한다. 반복자는 아래에서 해제한다.
    let r = unsafe {
        IOServiceGetMatchingServices(
            kIOMainPortDefault,
            IOServiceMatching(class.as_ptr()) as CFDictionaryRef,
            &mut iter,
        )
    };
    if r != 0 {
        return Err(PalError::Os(format!("IOServiceGetMatchingServices {r:#x}")));
    }
    let mut out = Vec::new();
    drain(iter, |s| {
        let get = |key: &str| {
            let k = CFString::new(key);
            // SAFETY: 살아 있는 서비스와 키. Create 규칙.
            cf::owned(unsafe { IORegistryEntryCreateCFProperty(s, k.as_concrete_TypeRef(), kCFAllocatorDefault, 0) })
        };
        out.extend(f(&get));
    });
    // SAFETY: 다 쓴 반복자를 한 번 해제한다.
    unsafe { IOObjectRelease(iter) };
    Ok(out)
}

// ───────────────────────────── 소리 장치 ─────────────────────────────

#[repr(C)]
struct AudioAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

type AudioListener =
    unsafe extern "C" fn(object: u32, count: u32, addresses: *const AudioAddress, client: *mut c_void) -> i32;

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyDataSize(
        object: u32,
        address: *const AudioAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> i32;
    fn AudioObjectGetPropertyData(
        object: u32,
        address: *const AudioAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> i32;
    fn AudioObjectAddPropertyListener(
        object: u32,
        address: *const AudioAddress,
        listener: AudioListener,
        client: *mut c_void,
    ) -> i32;
}

const AUDIO_SYSTEM: u32 = 1;

fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

fn global(selector: &[u8; 4]) -> AudioAddress {
    AudioAddress { selector: fourcc(selector), scope: fourcc(b"glob"), element: 0 }
}

/// 크기가 정해진 속성 하나. `T`는 HAL이 채우는 평범한 값(정수나 포인터)이어야 한다.
fn audio_value<T: Copy + Default>(object: u32, selector: &[u8; 4]) -> Option<T> {
    let mut v = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: 버퍼 크기를 정확히 넘긴다. T는 아무 비트나 유효한 정수다.
    let r = unsafe {
        AudioObjectGetPropertyData(
            object,
            &global(selector),
            0,
            std::ptr::null(),
            &mut size,
            std::ptr::from_mut(&mut v).cast(),
        )
    };
    (r == 0 && size as usize == size_of::<T>()).then_some(v)
}

fn audio_name(device: u32) -> Option<String> {
    // CFStringRef를 정수로 받는다. 부르는 쪽이 해제해야 하는 속성이다.
    let p: usize = audio_value(device, b"lnam")?;
    cf::owned(p as *const c_void).as_ref().and_then(cf::as_string)
}

fn audio_devices() -> Vec<u32> {
    let mut size = 0u32;
    // SAFETY: 크기 조회 뒤 그 크기의 버퍼를 넘긴다.
    unsafe {
        if AudioObjectGetPropertyDataSize(AUDIO_SYSTEM, &global(b"dev#"), 0, std::ptr::null(), &mut size) != 0 {
            return vec![];
        }
        let mut ids = vec![0u32; size as usize / 4];
        let r = AudioObjectGetPropertyData(
            AUDIO_SYSTEM,
            &global(b"dev#"),
            0,
            std::ptr::null(),
            &mut size,
            ids.as_mut_ptr().cast(),
        );
        ids.truncate(if r == 0 { size as usize / 4 } else { 0 });
        ids
    }
}

unsafe extern "C" fn audio_changed(_: u32, _: u32, _: *const AudioAddress, client: *mut c_void) -> i32 {
    // SAFETY: client는 정적 목록의 주소다.
    tell(unsafe { &*(client as *const Listeners) });
    0
}

fn watch_audio(selector: &[u8; 4], listeners: &'static Listeners) {
    let ctx = std::ptr::from_ref(listeners) as *mut c_void;
    // SAFETY: 정적 콜백과 정적 문맥. HAL이 자기 스레드에서 부른다.
    let r = unsafe { AudioObjectAddPropertyListener(AUDIO_SYSTEM, &global(selector), audio_changed, ctx) };
    if r != 0 {
        tracing::warn!(code = r, "소리 장치 감시 실패");
    }
}

// ───────────────────────────── 주변 장치 ─────────────────────────────

static USB: Listeners = Mutex::new(Vec::new());
static BLUETOOTH: Listeners = Mutex::new(Vec::new());
static AUDIO: Listeners = Mutex::new(Vec::new());

pub struct MacPeripherals;

impl Peripherals for MacPeripherals {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn usb(&self) -> PalResult<Vec<(u16, u16)>> {
        let mut v = each_service("IOUSBHostDevice", |get| {
            let id = |k: &str| get(k).as_ref().and_then(cf::as_i64).and_then(|n| u16::try_from(n).ok());
            Some((id("idVendor")?, id("idProduct")?))
        })?;
        v.sort();
        v.dedup();
        Ok(v)
    }

    /// 블루투스 권한 없이 알 수 있는 장치: 입력 장치(HID)와 소리 장치. 다른 종류는 나오지 않는다.
    fn bluetooth(&self) -> PalResult<Vec<String>> {
        let mut v = each_service("IOHIDDevice", |get| {
            let text = |k: &str| get(k).as_ref().and_then(cf::as_string);
            text("Transport").filter(|t| t.starts_with("Bluetooth"))?;
            text("Product").filter(|p| !p.is_empty())
        })?;
        let wireless =
            |d: &u32| audio_value::<u32>(*d, b"tran").is_some_and(|t| t == fourcc(b"blue") || t == fourcc(b"blea"));
        v.extend(audio_devices().into_iter().filter(wireless).filter_map(audio_name));
        v.sort();
        v.dedup();
        Ok(v)
    }

    fn audio_output(&self) -> PalResult<Option<String>> {
        Ok(audio_value::<u32>(AUDIO_SYSTEM, b"dOut").filter(|d| *d != 0).and_then(audio_name))
    }

    fn watch(&self, kind: PeripheralKind, listener: Listener<()>) {
        static STARTED: [Once; 3] = [const { Once::new() }; 3];
        match kind {
            PeripheralKind::Usb => {
                USB.lock().push(listener);
                STARTED[0].call_once(|| watch_services("x-usb-watch", "IOUSBHostDevice", &USB));
            }
            PeripheralKind::Bluetooth => {
                BLUETOOTH.lock().push(listener);
                STARTED[1].call_once(|| {
                    watch_services("x-bluetooth-watch", "IOHIDDevice", &BLUETOOTH);
                    watch_audio(b"dev#", &BLUETOOTH);
                });
            }
            PeripheralKind::AudioOutput => {
                AUDIO.lock().push(listener);
                STARTED[2].call_once(|| watch_audio(b"dOut", &AUDIO));
            }
        }
    }
}

// ───────────────────────────── 디스플레이 식별 ─────────────────────────────

unsafe extern "C" {
    fn CGDisplayVendorNumber(display: CGDirectDisplayID) -> u32;
    fn CGDisplayModelNumber(display: CGDirectDisplayID) -> u32;
    fn CGDisplaySerialNumber(display: CGDirectDisplayID) -> u32;
    fn CGDisplayIsInMirrorSet(display: CGDirectDisplayID) -> i32;
    fn CGDisplayCopyAllDisplayModes(display: CGDirectDisplayID, options: CFDictionaryRef) -> CFArrayRef;
    fn CGDisplayModeGetPixelHeight(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetIOFlags(mode: CGDisplayModeRef) -> u32;
    fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
}

const kDisplayModeNativeFlag: u32 = 0x0200_0000;

/// 패널의 기본 해상도. 표시가 없으면 가장 큰 모드.
fn native_size(id: CGDirectDisplayID) -> Option<(i32, i32)> {
    // SAFETY: Copy 규칙의 배열. 모드는 배열이 살아 있는 동안 유효하다.
    let modes = cf::owned(unsafe { CGDisplayCopyAllDisplayModes(id, std::ptr::null()) } as *const c_void)?;
    let modes = modes.downcast::<CFArray>()?;
    let sizes = modes.iter().map(|m| {
        let m = *m as CGDisplayModeRef;
        // SAFETY: 위와 같다.
        unsafe {
            let native = CGDisplayModeGetIOFlags(m) & kDisplayModeNativeFlag != 0;
            (native, CGDisplayModeGetPixelWidth(m) as i32, CGDisplayModeGetPixelHeight(m) as i32)
        }
    });
    sizes.max().map(|(_, w, h)| (w, h))
}

pub fn display_identities() -> PalResult<Vec<DisplayIdentity>> {
    let all = crate::displays::read_displays()?;
    Ok(all
        .into_iter()
        .filter_map(|d| {
            let id = crate::displays::direct_id(&d.id)?;
            // SAFETY: 활성 디스플레이 ID의 조회.
            let (vendor, model, serial) =
                unsafe { (CGDisplayVendorNumber(id), CGDisplayModelNumber(id), CGDisplaySerialNumber(id)) };
            Some(DisplayIdentity {
                vendor,
                model,
                serial: Some(serial).filter(|s| *s != 0 && *s != u32::MAX),
                native: native_size(id).unwrap_or((d.frame.w, d.frame.h)),
                frame: d.frame,
                primary: d.primary,
                builtin: d.builtin,
            })
        })
        .collect())
}

pub fn mirrored() -> PalResult<bool> {
    let mut ids = [0u32; 32];
    let mut n = 0u32;
    // SAFETY: 버퍼 크기를 정확히 넘긴다.
    let r = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    if r != 0 {
        return Err(PalError::Os(format!("CGGetActiveDisplayList {r}")));
    }
    // SAFETY: 방금 받은 디스플레이 ID의 조회.
    Ok(ids[..(n as usize).min(ids.len())].iter().any(|d| unsafe { CGDisplayIsInMirrorSet(*d) } != 0))
}

/// 화면이 잠겨 있는가. 로그인 세션이 없으면 `None`.
pub fn screen_locked() -> Option<bool> {
    // SAFETY: Copy 규칙. 세션이 없으면 NULL이다.
    let d = cf::owned(unsafe { CGSessionCopyCurrentDictionary() } as *const c_void)?;
    // 잠기지 않았을 때는 키가 없다.
    Some(cf::dict_bool(cf::as_dict_ref(&d)?, "CGSSessionScreenIsLocked").unwrap_or(false))
}

// ───────────────────────────── 다음 입력 ─────────────────────────────

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: unsafe extern "C" fn(*mut c_void));
}

unsafe extern "C" fn run_boxed(ctx: *mut c_void) {
    // SAFETY: on_main이 into_raw한 상자를 한 번만 되찾는다.
    let f = unsafe { Box::from_raw(ctx as *mut Box<dyn FnOnce() + Send>) };
    f();
}

/// 메인 스레드에서 실행한다. 셸이 메인 런루프를 돌린다.
pub(crate) fn on_main(f: Box<dyn FnOnce() + Send>) {
    let ctx = Box::into_raw(Box::new(f)) as *mut c_void;
    // SAFETY: 메인 큐는 항상 있고 ctx의 소유권은 run_boxed로 넘어간다.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, ctx, run_boxed) };
}

/// 메인 런루프가 돌고 있는가. 셸 밖(시험, 명령줄)에서는 돌지 않아 메인 큐가 비워지지 않는다.
fn main_loop_running() -> bool {
    use core_foundation_sys::runloop::{CFRunLoopCopyCurrentMode, CFRunLoopGetMain};
    // 이벤트를 처리하는 동안에는 모드가 없다. 한 번이라도 돌았으면 계속 도는 것으로 본다.
    static SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if SEEN.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    // SAFETY: 메인 런루프는 항상 있고 이 조회는 어느 스레드에서나 할 수 있다. Copy 규칙이라 해제한다.
    unsafe {
        let mode = CFRunLoopCopyCurrentMode(CFRunLoopGetMain());
        if mode.is_null() {
            return false;
        }
        core_foundation_sys::base::CFRelease(mode as *const c_void);
    }
    SEEN.store(true, std::sync::atomic::Ordering::Relaxed);
    true
}

/// 메인 스레드가 이만큼 답하지 않으면 기다리지 않는다. 메인이 거꾸로 이쪽을 기다릴 때 서로 멈추지 않게 한다.
const MAIN_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// 메인 스레드에서 실행하고 결과를 기다린다. AppKit의 화면·상태 항목은 메인 스레드 전용이다.
/// 시간 안에 못 받으면 `None`이고, 그때도 `f`는 나중에 실행된다. 메인 런루프가 없으면 여기서 실행한다.
pub(crate) fn on_main_wait<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
    // SAFETY: 인자 없는 조회.
    if unsafe { libc::pthread_main_np() } != 0 || !main_loop_running() {
        return Some(f());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    on_main(Box::new(move || {
        let _ = tx.send(f());
    }));
    rx.recv_timeout(MAIN_WAIT).ok()
}

static WAITING: Mutex<Vec<Box<dyn FnOnce() + Send>>> = Mutex::new(Vec::new());
/// NSEvent 감시자의 주소. 메인 스레드에서만 만들고 없앤다.
static MONITOR: Mutex<usize> = Mutex::new(0);

/// 누름, 이동, 스크롤, 끌기, 키 (`NSEventMask`).
const ACTIVITY_MASK: u64 = 1 << 1 | 1 << 3 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 10 | 1 << 12 | 1 << 22 | 1 << 25;

/// 다음 입력을 한 번 알린다. 감시자는 기다리는 동안에만 둔다. 마우스는 권한이 필요 없고,
/// 키보드는 손쉬운 사용 권한이 있을 때만 온다.
pub fn on_next_activity(f: Box<dyn FnOnce() + Send>) {
    WAITING.lock().push(f);
    on_main(Box::new(|| {
        let mut slot = MONITOR.lock();
        if *slot != 0 {
            return;
        }
        let block = block2::RcBlock::new(|_: std::ptr::NonNull<AnyObject>| {
            let all = std::mem::take(&mut *WAITING.lock());
            if all.is_empty() {
                return;
            }
            all.into_iter().for_each(|f| f());
            on_main(Box::new(remove_monitor));
        });
        // SAFETY: 메인 스레드에서 부른다. 돌려받은 감시자를 retain해 두고 remove_monitor가 놓는다.
        let m: Option<Retained<AnyObject>> = unsafe {
            msg_send![class!(NSEvent), addGlobalMonitorForEventsMatchingMask: ACTIVITY_MASK, handler: &*block]
        };
        if let Some(m) = m {
            *slot = Retained::into_raw(m) as usize;
        }
    }));
}

fn remove_monitor() {
    // 그사이 다시 기다리기 시작했으면 그대로 쓴다.
    if !WAITING.lock().is_empty() {
        return;
    }
    let m = std::mem::take(&mut *MONITOR.lock());
    // SAFETY: into_raw한 감시자를 한 번만 되찾아 메인 스레드에서 없앤다.
    unsafe {
        if let Some(m) = Retained::from_raw(m as *mut AnyObject) {
            let _: () = msg_send![class!(NSEvent), removeMonitor: &*m];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 읽기만 한다. 값은 기기마다 다르므로 모양만 본다. 이름은 출력하지 않는다.
    #[test]
    fn fr_ctx_002_network_and_peripherals_can_be_read() {
        let kind = MacNetwork.kind().unwrap();
        assert_eq!(kind == NetworkKind::None, primary_interface().is_none());
        assert!(MacPeripherals.usb().unwrap().iter().all(|(v, _)| *v != 0));
        assert!(MacPeripherals.bluetooth().unwrap().iter().all(|n| !n.is_empty()));
        if !audio_devices().is_empty() {
            assert!(MacPeripherals.audio_output().unwrap().is_none_or(|n| !n.is_empty()));
        }
    }

    #[test]
    fn fr_ctx_007_display_identity_is_stable() {
        let a = display_identities().unwrap();
        assert_eq!(a, display_identities().unwrap());
        assert_eq!(a.len(), crate::displays::read_displays().unwrap().len(), "디스플레이마다 하나씩 나온다");
        assert!(a.iter().all(|d| d.native.0 > 0 && d.native.1 > 0));
        mirrored().unwrap();
    }

    /// 권한을 묻지 않고, 없으면 해결 방법과 함께 막힘을 돌려준다.
    #[test]
    fn fr_ctx_004_ssid_without_location_permission_is_blocked() {
        if location_status() != PermissionState::Granted {
            let e = MacNetwork.ssid().unwrap_err();
            assert!(matches!(e, PalError::Blocked { remedy: Remedy::GrantPermission(Permission::Location), .. }));
        }
    }

    #[test]
    fn lock_state_does_not_crash() {
        let _ = screen_locked();
    }
}
