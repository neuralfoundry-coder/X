//! GPU, 온도, 팬, 전력 센서 (SP-04, FR-MON-011·013–015).
//!
//! GPU 통계는 공개 함수(IORegistry)로 읽는다. 키 이름은 문서화되지 않았으므로 없으면 `Unsupported`가 될 뿐이고,
//! 호환 표로 막지 않는다 (§11: 표 밖에서는 온도·팬·전력만 꺼진다). 온도·팬·시스템 전력은 공개 API가 없어
//! ADR-011의 조건으로 쓴다:
//! - 이 파일 안에만 있고, 심볼이나 서비스가 없으면 그 값만 `Unsupported`가 된다.
//! - 호환 표([`VERIFIED`]) 밖의 OS에서는 읽지 않고 이유를 돌려준다.
//! - **읽기 전용**이다. SMC에 쓰는 명령은 이 코드에 없다 (ADR-012). 시스템 상태를 바꾸지 않으므로 복원할 것도 없다.
//! - 관리자 권한과 헬퍼가 필요 없다(일반 사용자 프로세스에서 읽힌다).

use std::ffi::{CStr, CString, c_char, c_void};
use std::mem::{size_of, transmute};
use std::sync::OnceLock;

use core_foundation::base::{CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetValueAtIndex};
use core_foundation_sys::base::{CFAllocatorRef, CFRelease, kCFAllocatorDefault};
use x_pal::{Capability, GpuSample, PalError, PalResult, SensorGroup, SensorKind, SensorReading};

use crate::cf;
use crate::ffi::*;

/// 검증한 macOS 버전 범위 (주, 부). 새 OS는 확인한 뒤 넓힌다 (08 §6).
const VERIFIED: ((u32, u32), (u32, u32)) = ((27, 2), (27, 2));

pub fn os_version() -> (u32, u32) {
    static V: OnceLock<(u32, u32)> = OnceLock::new();
    *V.get_or_init(|| {
        let mut buf = [0u8; 32];
        let mut len = buf.len();
        // SAFETY: 버퍼 길이를 정확히 넘긴다. 실패하면 buf가 0으로 남는다.
        unsafe {
            libc::sysctlbyname(
                c"kern.osproductversion".as_ptr(),
                buf.as_mut_ptr() as *mut c_void,
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        let s = CStr::from_bytes_until_nul(&buf).map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
        let mut p = s.split('.').map(|x| x.parse().unwrap_or(0));
        (p.next().unwrap_or(0), p.next().unwrap_or(0))
    })
}

pub fn verified(v: (u32, u32)) -> bool {
    v >= VERIFIED.0 && v <= VERIFIED.1
}

// ───────────────────────────── GPU ─────────────────────────────

pub fn gpu() -> PalResult<Vec<GpuSample>> {
    let name = CString::new("IOAccelerator").unwrap_or_default();
    let mut iter = 0u32;
    // SAFETY: IOServiceMatching의 +1 사전은 IOServiceGetMatchingServices가 소비한다.
    let r = unsafe { IOServiceGetMatchingServices(kIOMainPortDefault, IOServiceMatching(name.as_ptr()), &mut iter) };
    if r != 0 {
        return Err(PalError::Os(format!("IOAccelerator {r:#x}")));
    }
    let key = CFString::new("PerformanceStatistics");
    let mut out = Vec::new();
    loop {
        // SAFETY: 유효한 반복자.
        let svc = unsafe { IOIteratorNext(iter) };
        if svc == 0 {
            break;
        }
        // SAFETY: 유효한 서비스와 키. 결과는 Create 규칙. 서비스는 해제한다.
        let stats = unsafe {
            let v = IORegistryEntryCreateCFProperty(svc, key.as_concrete_TypeRef(), kCFAllocatorDefault, 0);
            IOObjectRelease(svc);
            cf::owned(v)
        };
        if let Some(d) = stats.as_ref().and_then(cf::as_dict_ref) {
            out.push(GpuSample {
                percent: cf::dict_i64(d, "Device Utilization %").map(|v| (v as f32).clamp(0.0, 100.0)),
                memory_used_bytes: cf::dict_i64(d, "In use system memory").filter(|v| *v >= 0).map(|v| v as u64),
            });
        }
    }
    // SAFETY: 반복자를 해제한다.
    unsafe { IOObjectRelease(iter) };
    out.retain(|g| g.percent.is_some());
    if out.is_empty() { Err(PalError::unsupported("pal.sensors.unsupported")) } else { Ok(out) }
}

// ───────────────────────────── 온도 (HID 이벤트 시스템) ─────────────────────────────

type CreateFn = unsafe extern "C" fn(CFAllocatorRef) -> *mut c_void;
type SetMatchingFn = unsafe extern "C" fn(*mut c_void, CFDictionaryRef) -> i32;
type CopyServicesFn = unsafe extern "C" fn(*mut c_void) -> CFArrayRef;
type CopyEventFn = unsafe extern "C" fn(*const c_void, i64, i32, i64) -> *const c_void;
type CopyPropertyFn = unsafe extern "C" fn(*const c_void, CFStringRef) -> CFTypeRef;
type FloatValueFn = unsafe extern "C" fn(*const c_void, u32) -> f64;

struct Hid {
    client: *mut c_void,
    copy_services: CopyServicesFn,
    copy_event: CopyEventFn,
    copy_property: CopyPropertyFn,
    float_value: FloatValueFn,
}
// SAFETY: 클라이언트는 만든 뒤 읽기 호출에만 쓰고 [`HID`]의 뮤텍스로 한 스레드만 만진다.
unsafe impl Send for Hid {}

const EVENT_TEMPERATURE: i64 = 15;
const FIELD_TEMPERATURE: u32 = 15 << 16;

fn symbol(name: &CStr) -> Option<*mut c_void> {
    // SAFETY: 이미 링크된 IOKit에서 이름으로 찾는다. 없으면 NULL이다.
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!p.is_null()).then_some(p)
}

impl Hid {
    fn open() -> Option<Hid> {
        // SAFETY: 각 심볼의 시그니처는 위 타입과 같다. 하나라도 없으면 열지 않는다.
        unsafe {
            let create: CreateFn = transmute(symbol(c"IOHIDEventSystemClientCreate")?);
            let set_matching: SetMatchingFn = transmute(symbol(c"IOHIDEventSystemClientSetMatching")?);
            let copy_services: CopyServicesFn = transmute(symbol(c"IOHIDEventSystemClientCopyServices")?);
            let copy_event: CopyEventFn = transmute(symbol(c"IOHIDServiceClientCopyEvent")?);
            let copy_property: CopyPropertyFn = transmute(symbol(c"IOHIDServiceClientCopyProperty")?);
            let float_value: FloatValueFn = transmute(symbol(c"IOHIDEventGetFloatValue")?);
            let client = create(kCFAllocatorDefault);
            if client.is_null() {
                return None;
            }
            // Apple 온도 센서: 사용 페이지 0xff00, 사용 5.
            let m = CFDictionary::from_CFType_pairs(&[
                (CFString::new("PrimaryUsagePage"), CFNumber::from(0xff00i32)),
                (CFString::new("PrimaryUsage"), CFNumber::from(5i32)),
            ]);
            set_matching(client, m.as_concrete_TypeRef());
            Some(Hid { client, copy_services, copy_event, copy_property, float_value })
        }
    }

    fn read(&self) -> Vec<SensorReading> {
        let mut out: Vec<SensorReading> = Vec::new();
        let product = CFString::new("Product");
        // SAFETY: 클라이언트는 살아 있다. 목록과 이벤트는 Copy 규칙이라 다 쓰고 해제한다. 서비스는 목록에 묶인다.
        unsafe {
            let list = (self.copy_services)(self.client);
            if list.is_null() {
                return out;
            }
            for i in 0..CFArrayGetCount(list) {
                let svc = CFArrayGetValueAtIndex(list, i);
                let Some(id) = cf::owned((self.copy_property)(svc, product.as_concrete_TypeRef()))
                    .as_ref()
                    .and_then(cf::as_string)
                else {
                    continue;
                };
                let ev = (self.copy_event)(svc, EVENT_TEMPERATURE, 0, 0);
                if ev.is_null() {
                    continue;
                }
                let v = (self.float_value)(ev, FIELD_TEMPERATURE) as f32;
                CFRelease(ev);
                // 이름이 같은 센서(다이 위 여러 지점)는 가장 뜨거운 값 하나로 합친다.
                match out.iter_mut().find(|r| r.id == id) {
                    Some(r) => r.value = r.value.max(v),
                    None => out.push(SensorReading { id, kind: SensorKind::Temperature, value: v }),
                }
            }
            CFRelease(list as *const c_void);
        }
        // 범위를 벗어난 값은 버린다 (specs/05 §11).
        out.retain(|r| plausible(&r.id, r.value, 0.0, 130.0));
        out
    }
}

/// 그럴듯한 값인가. 아니면 센서마다 한 번 진단 기록에 남긴다 (specs/05 §11).
fn plausible(id: &str, v: f32, over: f32, under: f32) -> bool {
    static SEEN: parking_lot::Mutex<std::collections::BTreeSet<String>> =
        parking_lot::Mutex::new(std::collections::BTreeSet::new());
    let ok = v > over && v < under;
    if !ok && SEEN.lock().insert(id.to_string()) {
        tracing::info!(sensor = id, value = v, "센서 값이 범위를 벗어나 버린다");
    }
    ok
}

static HID: OnceLock<Option<parking_lot::Mutex<Hid>>> = OnceLock::new();

fn temperatures() -> Vec<SensorReading> {
    HID.get_or_init(|| Hid::open().map(parking_lot::Mutex::new)).as_ref().map(|h| h.lock().read()).unwrap_or_default()
}

/// 배터리 온도(FR-PWR-032). 배터리 게이지가 내는 센서만 본다.
pub fn battery_temperature() -> Option<f32> {
    require_verified().ok()?;
    temperatures().into_iter().find(|r| r.id.to_lowercase().contains("battery")).map(|r| r.value)
}

// ───────────────────────────── 팬·전력 (AppleSMC 읽기) ─────────────────────────────

/// AppleSMC 사용자 클라이언트의 요청·응답 (80바이트).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SmcData {
    key: u32,
    vers: [u8; 6],
    limits: [u32; 4],
    size: u32,
    ty: u32,
    attributes: u8,
    /// C 쪽 keyInfo 구조체의 끝 채움.
    _pad: [u8; 3],
    result: u8,
    status: u8,
    command: u8,
    data32: u32,
    bytes: [u8; 32],
}

/// 쓰는 명령은 읽기 둘뿐이다. 쓰기 명령 번호는 일부러 두지 않는다.
#[derive(Clone, Copy)]
#[repr(u8)]
enum SmcRead {
    Bytes = 5,
    KeyInfo = 9,
}

/// 읽을 수 있는 키의 목록. 임의의 키를 받는 통로를 두지 않는다 (specs/05 §8.3).
#[derive(Clone, Copy)]
enum SmcKey {
    FanCount,
    FanSpeed(u8),
    SystemPower,
}

impl SmcKey {
    fn code(self) -> u32 {
        let b = match self {
            SmcKey::FanCount => *b"FNum",
            SmcKey::FanSpeed(i) => [b'F', b'0' + i.min(9), b'A', b'c'],
            SmcKey::SystemPower => *b"PSTR",
        };
        u32::from_be_bytes(b)
    }
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceOpen(service: IoObject, task: u32, ty: u32, connect: *mut u32) -> i32;
    fn IOConnectCallStructMethod(
        connect: u32,
        selector: u32,
        input: *const c_void,
        input_size: usize,
        output: *mut c_void,
        output_size: *mut usize,
    ) -> i32;
    fn IORegistryEntryFromPath(main_port: u32, path: *const c_char) -> IoObject;
    fn IORegistryEntryGetChildIterator(entry: IoObject, plane: *const c_char, iter: *mut IoObject) -> i32;
}

struct Smc(u32);

impl Smc {
    fn open() -> Option<Smc> {
        let mut conn = 0u32;
        // SAFETY: 매칭 사전은 소비되고 서비스는 연 뒤 해제한다. 연결은 프로세스 수명 동안 둔다.
        let r = unsafe {
            let svc = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching(c"AppleSMC".as_ptr()));
            if svc == 0 {
                return None;
            }
            let r = IOServiceOpen(svc, mach_task_self_, 0, &mut conn);
            IOObjectRelease(svc);
            r
        };
        (r == 0).then_some(Smc(conn))
    }

    fn call(&self, input: SmcData) -> Option<SmcData> {
        let mut out = SmcData::default();
        let mut len = size_of::<SmcData>();
        // SAFETY: 입출력 구조체의 크기를 정확히 넘긴다.
        let r = unsafe {
            IOConnectCallStructMethod(
                self.0,
                2,
                &input as *const _ as *const c_void,
                size_of::<SmcData>(),
                &mut out as *mut _ as *mut c_void,
                &mut len,
            )
        };
        (r == 0 && out.result == 0).then_some(out)
    }

    fn read(&self, key: SmcKey) -> Option<f32> {
        let info = self.call(SmcData { key: key.code(), command: SmcRead::KeyInfo as u8, ..Default::default() })?;
        let out = self.call(SmcData {
            key: key.code(),
            size: info.size,
            command: SmcRead::Bytes as u8,
            ..Default::default()
        })?;
        decode(info.ty, info.size as usize, &out.bytes)
    }
}

/// SMC 값 형식. 모르는 형식은 값 없음이다.
fn decode(ty: u32, size: usize, b: &[u8; 32]) -> Option<f32> {
    match (&ty.to_be_bytes(), size) {
        (b"flt ", 4) => Some(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        (b"fpe2", 2) => Some(f32::from(u16::from_be_bytes([b[0], b[1]])) / 4.0),
        (b"ui8 ", 1) => Some(f32::from(b[0])),
        _ => None,
    }
    .filter(|v| v.is_finite())
}

static SMC: OnceLock<Option<Smc>> = OnceLock::new();

fn smc() -> Option<&'static Smc> {
    SMC.get_or_init(Smc::open).as_ref()
}

fn fans_and_power() -> Vec<SensorReading> {
    let Some(s) = smc() else { return Vec::new() };
    let mut out = Vec::new();
    let n = s.read(SmcKey::FanCount).unwrap_or(0.0).clamp(0.0, 10.0) as u8;
    for i in 0..n {
        if let Some(v) = s.read(SmcKey::FanSpeed(i)).filter(|v| plausible("fan", *v, -1.0, 20_000.0)) {
            out.push(SensorReading { id: format!("fan.{}", i + 1), kind: SensorKind::Fan, value: v });
        }
    }
    if let Some(v) = s.read(SmcKey::SystemPower).filter(|v| plausible("system power", *v, 0.0, 1_000.0)) {
        out.push(SensorReading { id: "system".into(), kind: SensorKind::Power, value: v });
    }
    out
}

/// 어댑터에서 들어오는 전력 (mW 단위 원격 측정값).
fn adapter_input() -> Option<SensorReading> {
    let t = crate::power::registry_property("AppleSmartBattery", "PowerTelemetryData")?;
    let mw = cf::dict_i64(cf::as_dict_ref(&t)?, "SystemPowerIn")?;
    (mw > 0 && mw < 1_000_000).then(|| SensorReading {
        id: "adapter".into(),
        kind: SensorKind::Power,
        value: mw as f32 / 1000.0,
    })
}

pub fn thermal() -> PalResult<Vec<SensorReading>> {
    require_verified()?;
    let mut v = temperatures();
    v.extend(fans_and_power());
    v.extend(adapter_input());
    if v.is_empty() { Err(PalError::unsupported("pal.sensors.unsupported")) } else { Ok(v) }
}

// ───────────────────────────── 능력 ─────────────────────────────

fn unverified() -> Capability {
    Capability::unsupported("pal.sensors.unverified_os")
}

fn require_verified() -> PalResult<()> {
    if verified(os_version()) { Ok(()) } else { unverified().require() }
}

/// 비공개 방법으로 읽어 호환 표가 있어야 하는 묶음.
fn needs_table(group: SensorGroup) -> bool {
    matches!(group, SensorGroup::Temperature | SensorGroup::Fan | SensorGroup::Power)
}

/// 이 기기가 무엇을 가졌는지는 처음 한 번만 확인한다.
pub fn capability(group: SensorGroup) -> Capability {
    if needs_table(group) && !verified(os_version()) {
        return unverified();
    }
    static GPU: OnceLock<bool> = OnceLock::new();
    static HAS: OnceLock<[bool; 3]> = OnceLock::new();
    let has = || {
        HAS.get_or_init(|| {
            let t = thermal().unwrap_or_default();
            let any = |k| t.iter().any(|r| r.kind == k);
            [any(SensorKind::Temperature), any(SensorKind::Fan), any(SensorKind::Power)]
        })
    };
    let ok = match group {
        SensorGroup::Gpu => *GPU.get_or_init(|| gpu().is_ok()),
        SensorGroup::Temperature => has()[0],
        SensorGroup::Fan => has()[1],
        SensorGroup::Power => has()[2],
        _ => true,
    };
    if ok { Capability::available() } else { Capability::unsupported("pal.sensors.no_hardware") }
}

// ───────────────────────────── 코어 종류 ─────────────────────────────

/// 논리 CPU 번호 → 효율 코어인가. 장치 트리의 `cluster-type`(공개 함수로 읽는다). 구분이 없으면 비어 있다.
pub fn core_kinds() -> &'static [x_pal::CoreKind] {
    static K: OnceLock<Vec<x_pal::CoreKind>> = OnceLock::new();
    K.get_or_init(|| read_core_kinds().unwrap_or_default())
}

fn bytes_of(v: &CFType) -> Option<Vec<u8>> {
    v.downcast::<core_foundation::data::CFData>().map(|d| d.bytes().to_vec())
}

fn read_core_kinds() -> Option<Vec<x_pal::CoreKind>> {
    let mut kinds: Vec<(i64, x_pal::CoreKind)> = Vec::new();
    // SAFETY: 경로와 평면 이름은 NUL로 끝난다. 얻은 객체는 모두 해제하고 속성은 Create 규칙이다.
    unsafe {
        let cpus = IORegistryEntryFromPath(kIOMainPortDefault, c"IODeviceTree:/cpus".as_ptr());
        if cpus == 0 {
            return None;
        }
        let mut iter = 0u32;
        let r = IORegistryEntryGetChildIterator(cpus, c"IODeviceTree".as_ptr(), &mut iter);
        IOObjectRelease(cpus);
        if r != 0 {
            return None;
        }
        loop {
            let e = IOIteratorNext(iter);
            if e == 0 {
                break;
            }
            let prop = |k: &str| {
                let k = CFString::new(k);
                cf::owned(IORegistryEntryCreateCFProperty(e, k.as_concrete_TypeRef(), kCFAllocatorDefault, 0))
            };
            let kind = prop("cluster-type").as_ref().and_then(bytes_of);
            let id = prop("logical-cpu-id").as_ref().and_then(|v| {
                cf::as_i64(v)
                    .or_else(|| bytes_of(v).and_then(|b| Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?) as i64)))
            });
            if let (Some(k), Some(id)) = (kind, id) {
                let kind =
                    if k.first() == Some(&b'E') { x_pal::CoreKind::Efficiency } else { x_pal::CoreKind::Performance };
                kinds.push((id, kind));
            }
            IOObjectRelease(e);
        }
        IOObjectRelease(iter);
    }
    kinds.sort_by_key(|(id, _)| *id);
    let out: Vec<_> = kinds.into_iter().map(|(_, k)| k).collect();
    let mixed = out.iter().any(|k| *k != out[0]);
    mixed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smc_struct_is_80_bytes() {
        assert_eq!(size_of::<SmcData>(), 80);
        assert_eq!(std::mem::offset_of!(SmcData, bytes), 48);
    }

    #[test]
    fn decodes_known_types_only() {
        let mut b = [0u8; 32];
        b[..4].copy_from_slice(&27.5f32.to_le_bytes());
        assert_eq!(decode(u32::from_be_bytes(*b"flt "), 4, &b), Some(27.5));
        b[..2].copy_from_slice(&(1200u16 * 4).to_be_bytes());
        assert_eq!(decode(u32::from_be_bytes(*b"fpe2"), 2, &b), Some(1200.0));
        assert_eq!(decode(u32::from_be_bytes(*b"ch8*"), 4, &b), None);
        b[..4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(decode(u32::from_be_bytes(*b"flt "), 4, &b), None);
    }

    /// §11: 호환 표 밖에서는 온도·팬·전력만 꺼진다. GPU는 공개 함수로 읽으므로 최소 OS(26)에서도 시도한다.
    #[test]
    fn fr_mon_011_gpu_does_not_depend_on_the_compat_table() {
        assert!(!needs_table(SensorGroup::Gpu));
        assert!([SensorGroup::Temperature, SensorGroup::Fan, SensorGroup::Power].into_iter().all(needs_table));
        assert_eq!(capability(SensorGroup::Gpu).is_available(), gpu().is_ok());
    }

    #[test]
    fn implausible_values_are_dropped() {
        assert!(plausible("t", 40.0, 0.0, 130.0));
        assert!(!plausible("t", 0.0, 0.0, 130.0) && !plausible("t", f32::NAN, 0.0, 130.0));
    }

    /// 호환 표 밖의 OS에서는 꺼진다.
    #[test]
    fn compat_range() {
        assert!(verified((27, 2)));
        assert!(!verified((27, 3)));
        assert!(!verified((26, 6)));
        assert!(!verified((28, 0)));
    }

    /// 읽기만 한다. 값이 있으면 그럴듯한 범위여야 한다.
    #[test]
    fn live_sensors_are_plausible() {
        if let Ok(v) = thermal() {
            for r in &v {
                match r.kind {
                    SensorKind::Temperature => assert!((1.0..130.0).contains(&r.value), "{r:?}"),
                    SensorKind::Fan => assert!((0.0..20_000.0).contains(&r.value), "{r:?}"),
                    SensorKind::Power => assert!((0.0..1_000.0).contains(&r.value), "{r:?}"),
                }
            }
            eprintln!("{v:?}");
        }
        eprintln!("{:?} {:?} {:?}", gpu(), core_kinds(), battery_temperature());
        for g in [SensorGroup::Gpu, SensorGroup::Temperature, SensorGroup::Fan, SensorGroup::Power] {
            eprintln!("{g:?} {:?}", capability(g).is_available());
        }
    }
}
