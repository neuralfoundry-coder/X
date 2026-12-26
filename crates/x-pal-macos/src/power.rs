//! 전원: IOPM 단언, IOPS 배터리, 시스템 상태.

use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use core_foundation::base::TCFType;
use core_foundation::string::CFString;
use core_foundation_sys::base::kCFAllocatorDefault;
use core_foundation_sys::runloop::{CFRunLoopAddSource, kCFRunLoopDefaultMode};
use parking_lot::Mutex;
use x_pal::{
    AssertionId, AwakeKind, Battery, BatteryCondition, BatteryState, Capability, Listener, PalError, PalResult,
    PowerAssertions, SystemEvent, SystemState,
};

use crate::cf;
use crate::ffi::*;
use crate::runloop::{Teardown, spawn_forever};
use crate::ws;

// ───────────────────────────── 단언 ─────────────────────────────

#[derive(Default)]
pub struct MacPower {
    next: AtomicU64,
    held: Mutex<HashMap<u64, Vec<u32>>>,
}

fn create_assertion(kind: &str, reason: &str) -> PalResult<u32> {
    let ty = CFString::new(kind);
    let name = CFString::new(reason);
    let mut id = 0u32;
    // SAFETY: 유효한 CFString 두 개와 출력 포인터.
    let r = unsafe {
        IOPMAssertionCreateWithName(
            ty.as_concrete_TypeRef(),
            kIOPMAssertionLevelOn,
            name.as_concrete_TypeRef(),
            &mut id,
        )
    };
    if r == 0 { Ok(id) } else { Err(PalError::Os(format!("IOPMAssertionCreateWithName {r:#x}"))) }
}

impl PowerAssertions for MacPower {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn acquire(&self, kind: AwakeKind, reason: &str) -> PalResult<AssertionId> {
        let mut ids = Vec::new();
        let mut kinds = Vec::new();
        if kind.system {
            kinds.push("PreventUserIdleSystemSleep");
        }
        // 디스플레이 단언은 화면 보호기도 막는다. macOS에는 화면 보호기만 따로 허용하는 단언이 없다 (FR-PWR-010).
        if kind.display || kind.screensaver {
            kinds.push("PreventUserIdleDisplaySleep");
        }
        for k in kinds {
            match create_assertion(k, reason) {
                Ok(id) => ids.push(id),
                Err(e) => {
                    for id in ids {
                        // SAFETY: 방금 만든 단언을 해제한다.
                        unsafe { IOPMAssertionRelease(id) };
                    }
                    return Err(e);
                }
            }
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.held.lock().insert(id, ids);
        Ok(AssertionId(id))
    }

    fn release(&self, id: AssertionId) -> PalResult<()> {
        let ids = self.held.lock().remove(&id.0).ok_or(PalError::NotFound)?;
        for a in ids {
            // SAFETY: acquire에서 만든 단언 ID.
            unsafe { IOPMAssertionRelease(a) };
        }
        Ok(())
    }
}

impl Drop for MacPower {
    fn drop(&mut self) {
        for (_, ids) in self.held.lock().drain() {
            for a in ids {
                // SAFETY: 아직 해제하지 않은 단언 ID.
                unsafe { IOPMAssertionRelease(a) };
            }
        }
    }
}

// ───────────────────────────── IORegistry ─────────────────────────────

/// 서비스 하나의 속성 하나를 읽는다.
pub fn registry_property(class: &str, key: &str) -> Option<core_foundation::base::CFType> {
    let cname = CString::new(class).ok()?;
    // SAFETY: IOServiceMatching은 +1 사전을 돌려주고 IOServiceGetMatchingService가 소비한다.
    let service = unsafe { IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching(cname.as_ptr())) };
    if service == 0 {
        return None;
    }
    let k = CFString::new(key);
    // SAFETY: 유효한 서비스와 키. 결과는 Create 규칙. 서비스는 다 쓰고 해제한다.
    let v = unsafe {
        let v = IORegistryEntryCreateCFProperty(service, k.as_concrete_TypeRef(), kCFAllocatorDefault, 0);
        IOObjectRelease(service);
        v
    };
    cf::owned(v)
}

// ───────────────────────────── 배터리 ─────────────────────────────

pub struct MacBattery;

/// 내장 배터리 설명 사전에서 읽은 값들.
fn ps_state() -> (BatteryState, Option<bool>) {
    let mut st = BatteryState::default();
    // SAFETY: Copy 규칙의 스냅숏과 목록. 설명 사전은 Get 규칙(스냅숏에 묶임).
    unsafe {
        let Some(blob) = cf::owned(IOPSCopyPowerSourcesInfo()) else { return (st, None) };
        let on_ac = {
            let t = IOPSGetProvidingPowerSourceType(blob.as_CFTypeRef());
            cf::borrowed(t as *const c_void).as_ref().and_then(cf::as_string).map(|s| s == "AC Power")
        };
        let Some(list) = cf::owned(IOPSCopyPowerSourcesList(blob.as_CFTypeRef()) as *const c_void) else {
            return (st, on_ac);
        };
        let Some(arr) = list.downcast::<core_foundation::array::CFArray>() else { return (st, on_ac) };
        for ps in arr.iter() {
            let d = IOPSGetPowerSourceDescription(blob.as_CFTypeRef(), *ps);
            if d.is_null() {
                continue;
            }
            if cf::dict_string(d, "Type").as_deref() != Some("InternalBattery") {
                continue;
            }
            if cf::dict_bool(d, "Is Present") == Some(false) {
                continue;
            }
            st.present = true;
            let cur = cf::dict_i64(d, "Current Capacity");
            let max = cf::dict_i64(d, "Max Capacity");
            if let (Some(c), Some(m)) = (cur, max)
                && m > 0
            {
                st.percent = Some((c as f32 / m as f32 * 100.0).clamp(0.0, 100.0));
            }
            st.charging = cf::dict_bool(d, "Is Charging");
            st.on_ac = cf::dict_string(d, "Power Source State").map(|s| s == "AC Power");
            st.time_to_empty_min = cf::dict_i64(d, "Time to Empty").filter(|v| *v > 0).map(|v| v as u32);
            st.condition = match (cf::dict_string(d, "BatteryHealthCondition"), cf::dict_string(d, "BatteryHealth")) {
                (Some(c), _) if !c.is_empty() => Some(BatteryCondition::ServiceRecommended),
                (_, Some(h)) if h == "Good" => Some(BatteryCondition::Normal),
                (_, Some(h)) if !h.is_empty() => Some(BatteryCondition::ServiceRecommended),
                _ => None,
            };
            st.time_to_full_min = cf::dict_i64(d, "Time to Full Charge").filter(|v| *v > 0).map(|v| v as u32);
            break;
        }
        (st, on_ac)
    }
}

pub fn read_battery() -> BatteryState {
    let (mut st, on_ac) = ps_state();
    if st.on_ac.is_none() {
        st.on_ac = on_ac;
    }
    if !st.present {
        return st;
    }
    // AppleSmartBattery (최선 노력). 기종에 따라 용량 값이 `BatteryData` 안에만 있다. 일련번호는 읽지 않는다.
    let data = registry_property("AppleSmartBattery", "BatteryData");
    let nested = |k: &str| data.as_ref().and_then(cf::as_dict_ref).and_then(|d| cf::dict_i64(d, k));
    let num = |k: &str| registry_property("AppleSmartBattery", k).as_ref().and_then(cf::as_i64);
    st.cycle_count = num("CycleCount").or_else(|| nested("CycleCount")).filter(|v| *v >= 0).map(|v| v as u32);
    let either = |k: &str| num(k).or_else(|| nested(k)).filter(|v| *v > 0);
    if let (Some(d), Some(m)) =
        (either("DesignCapacity"), either("AppleRawMaxCapacity").or_else(|| either("NominalChargeCapacity")))
    {
        st.health_percent = Some((m as f32 / d as f32 * 100.0).clamp(0.0, 150.0));
    }
    // OS가 다듬기 전의 잔량. 충전기가 보고한 용량으로 계산한다.
    if let (Some(c), Some(m)) = (either("AppleRawCurrentCapacity"), either("AppleRawMaxCapacity")) {
        st.raw_percent = Some((c as f32 / m as f32 * 100.0).clamp(0.0, 100.0));
    }
    st.temperature_c = crate::thermal::battery_temperature();
    if st.on_ac == Some(true) {
        st.adapter_watts = adapter_watts();
    }
    if let (Some(mv), Some(ma)) = (num("Voltage"), num("InstantAmperage").or_else(|| num("Amperage"))) {
        // 전류는 부호 있는 값이 u64로 저장될 수 있다.
        let ma = ma as i32 as f32;
        st.power_watts = Some((mv as f32 * ma / 1_000_000.0).abs());
    }
    st
}

/// 어댑터 정격 (공개 API).
fn adapter_watts() -> Option<f32> {
    // SAFETY: Copy 규칙의 사전. 어댑터가 없으면 NULL이다.
    let d = cf::owned(unsafe { IOPSCopyExternalPowerAdapterDetails() } as *const c_void)?;
    cf::dict_i64(cf::as_dict_ref(&d)?, "Watts").filter(|w| *w > 0).map(|w| w as f32)
}

static BATTERY: Mutex<Vec<Listener<()>>> = Mutex::new(Vec::new());

unsafe extern "C" fn battery_changed(_: *mut c_void) {
    for l in BATTERY.lock().iter() {
        l(());
    }
}

impl Battery for MacBattery {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn read(&self) -> PalResult<BatteryState> {
        Ok(read_battery())
    }

    fn watch(&self, listener: Listener<()>) {
        BATTERY.lock().push(listener);
        static START: std::sync::Once = std::sync::Once::new();
        START.call_once(|| {
            spawn_forever("x-battery-watch", |rl| {
                // SAFETY: 정적 콜백이고 문맥은 쓰지 않는다. 소스는 런루프에 붙인 채 둔다.
                unsafe {
                    let src = IOPSNotificationCreateRunLoopSource(battery_changed, std::ptr::null_mut());
                    if src.is_null() {
                        return Err("IOPSNotificationCreateRunLoopSource".into());
                    }
                    CFRunLoopAddSource(rl, src, kCFRunLoopDefaultMode);
                }
                let t: Teardown = Box::new(|| {});
                Ok(t)
            });
        });
    }
}

// ───────────────────────────── 시스템 상태 ─────────────────────────────

#[derive(Default)]
pub struct MacSystemState {
    listeners: Arc<Mutex<Vec<Listener<SystemEvent>>>>,
    watching: AtomicBool,
}

impl MacSystemState {
    pub fn new() -> Self {
        Self::default()
    }
}

fn emit(ls: &Mutex<Vec<Listener<SystemEvent>>>, ev: SystemEvent) {
    for l in ls.lock().iter() {
        l(ev.clone());
    }
}

unsafe extern "C" fn power_source_changed(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: ctx는 spawn 때 넘긴 Arc를 into_raw한 포인터이며 해제하지 않는다(프로세스 수명).
    let ls = unsafe { &*(ctx as *const Mutex<Vec<Listener<SystemEvent>>>) };
    if let Some(on_ac) = ps_state().1 {
        emit(ls, SystemEvent::PowerSourceChanged { on_ac });
    }
}

const MSG_CLAMSHELL: u32 = (0x38 << 26) | (13 << 14) | 0x100;

unsafe extern "C" fn root_domain_message(ctx: *mut c_void, _service: u32, msg: u32, arg: *mut c_void) {
    if msg != MSG_CLAMSHELL || ctx.is_null() {
        return;
    }
    // SAFETY: ctx는 해제하지 않는 Arc 포인터다(프로세스 수명).
    let ls = unsafe { &*(ctx as *const Mutex<Vec<Listener<SystemEvent>>>) };
    // 인자는 비트 필드다. 0번 비트가 덮개 닫힘 (IOPM.h kClamshellStateBit).
    emit(ls, SystemEvent::LidChanged { closed: arg as usize & 1 != 0 });
}

fn low_power() -> bool {
    objc2_foundation::NSProcessInfo::processInfo().isLowPowerModeEnabled()
}

pub(crate) fn move_pointer(p: CGPoint) {
    // SAFETY: 이벤트를 만들고 표식을 달아 게시한 뒤 해제한다. 표식 덕분에 우리 훅은 이 이벤트를 무시한다.
    unsafe {
        let e = CGEventCreateMouseEvent(std::ptr::null_mut(), kCGEventMouseMoved, p, 0);
        if !e.is_null() {
            CGEventSetIntegerValueField(e, kCGEventSourceUserData, crate::input::SYNTH_MARKER);
            CGEventPost(kCGHIDEventTap, e);
            core_foundation_sys::base::CFRelease(e as *const c_void);
        }
    }
}

impl SystemState for MacSystemState {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn idle_seconds(&self) -> PalResult<f64> {
        // SAFETY: 상수 인자의 조회 함수.
        Ok(unsafe {
            CGEventSourceSecondsSinceLastEventType(kCGEventSourceStateCombinedSessionState, kCGAnyInputEventType)
        })
    }

    fn lid_closed(&self) -> PalResult<Option<bool>> {
        Ok(registry_property("IOPMrootDomain", "AppleClamshellState").as_ref().and_then(cf::as_bool))
    }

    fn on_ac_power(&self) -> PalResult<Option<bool>> {
        Ok(ps_state().1)
    }

    fn low_power_mode(&self) -> PalResult<Option<bool>> {
        Ok(Some(low_power()))
    }

    fn reduce_motion(&self) -> PalResult<Option<bool>> {
        Ok(Some(objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()))
    }

    fn nudge_pointer(&self) -> PalResult<()> {
        // SAFETY: 인자 없는 조회.
        if unsafe { AXIsProcessTrusted() } == 0 {
            return Err(PalError::Blocked {
                reason: x_i18n::LocalizedText::new("pal.power.nudge_accessibility"),
                remedy: x_pal::Remedy::GrantPermission(x_pal::Permission::Accessibility),
            });
        }
        // SAFETY: 빈 이벤트를 만들어 현재 위치만 읽고 해제한다.
        let at = unsafe {
            let e = CGEventCreate(std::ptr::null_mut());
            if e.is_null() {
                return Err(PalError::Os("CGEventCreate".into()));
            }
            let at = CGEventGetLocation(e);
            core_foundation_sys::base::CFRelease(e as *const c_void);
            at
        };
        move_pointer(CGPoint { x: if at.x >= 1.0 { at.x - 1.0 } else { at.x + 1.0 }, y: at.y });
        move_pointer(at);
        Ok(())
    }

    fn screen_locked(&self) -> PalResult<Option<bool>> {
        Ok(crate::context::screen_locked())
    }

    fn on_next_activity(&self, listener: Box<dyn FnOnce() + Send>) -> PalResult<()> {
        crate::context::on_next_activity(listener);
        Ok(())
    }

    fn watch_clock(&self, listener: Listener<()>) {
        let l = Arc::new(listener);
        let on = l.clone();
        ws::observe_default("NSSystemClockDidChangeNotification", move |_| on(()));
        ws::observe_distributed("NSSystemTimeZoneDidChangeDistributedNotification", move |_| l(()));
    }

    fn watch(&self, listener: Listener<SystemEvent>) {
        self.listeners.lock().push(listener);
        if self.watching.swap(true, Ordering::AcqRel) {
            return;
        }
        // 전원 공급원 변화: 전용 런루프 스레드.
        let ctx = Arc::into_raw(self.listeners.clone()) as usize;
        spawn_forever("x-power-watch", move |rl| {
            // SAFETY: ctx는 해제하지 않는 Arc 포인터. 소스는 Create 규칙이며 런루프에 붙인 채 둔다.
            unsafe {
                let src = IOPSNotificationCreateRunLoopSource(power_source_changed, ctx as *mut c_void);
                if src.is_null() {
                    return Err("IOPSNotificationCreateRunLoopSource".into());
                }
                CFRunLoopAddSource(rl, src, kCFRunLoopDefaultMode);
                // 덮개 (공개 상수 kIOPMMessageClamshellStateChange). 덮개가 없는 기기에서는 오지 않는다.
                let port = IONotificationPortCreate(kIOMainPortDefault);
                let root =
                    IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching(c"IOPMrootDomain".as_ptr()));
                if !port.is_null() && root != 0 {
                    let mut note = 0u32;
                    let r = IOServiceAddInterestNotification(
                        port,
                        root,
                        c"IOGeneralInterest".as_ptr(),
                        root_domain_message,
                        ctx as *mut c_void,
                        &mut note,
                    );
                    if r == 0 {
                        CFRunLoopAddSource(rl, IONotificationPortGetRunLoopSource(port), kCFRunLoopDefaultMode);
                    } else {
                        tracing::warn!(code = r, "덮개 알림을 구독하지 못함");
                    }
                    IOObjectRelease(root);
                }
            }
            let t: Teardown = Box::new(|| {});
            Ok(t)
        });
        let ls = self.listeners.clone();
        crate::context::watch_lid(Box::new(move |closed| emit(&ls, SystemEvent::LidChanged { closed })));
        // 잠자기·깨어남·화면 잠금 (메인 런루프가 돌아야 온다, 확인 필요).
        let pairs: [(&str, SystemEvent, bool); 6] = [
            ("NSWorkspaceWillSleepNotification", SystemEvent::WillSleep, false),
            ("NSWorkspaceDidWakeNotification", SystemEvent::DidWake, false),
            ("NSWorkspaceScreensDidSleepNotification", SystemEvent::DisplaysAsleep(true), false),
            ("NSWorkspaceScreensDidWakeNotification", SystemEvent::DisplaysAsleep(false), false),
            ("com.apple.screenIsLocked", SystemEvent::ScreenLocked(true), true),
            ("com.apple.screenIsUnlocked", SystemEvent::ScreenLocked(false), true),
        ];
        let ls = self.listeners.clone();
        ws::observe_default("NSProcessInfoPowerStateDidChangeNotification", move |_| {
            emit(&ls, SystemEvent::LowPowerMode(low_power()))
        });
        for (name, ev, distributed) in pairs {
            let ls = self.listeners.clone();
            let f = move |_: &objc2_foundation::NSNotification| emit(&ls, ev.clone());
            if distributed {
                ws::observe_distributed(name, f);
            } else {
                ws::observe_workspace(name, f);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_read_does_not_crash() {
        let b = MacBattery.read().unwrap();
        if let Some(p) = b.percent {
            assert!((0.0..=100.0).contains(&p));
        }
        let s = MacSystemState::new();
        assert!(s.idle_seconds().unwrap() >= 0.0);
        let _ = s.lid_closed().unwrap();
        let _ = s.on_ac_power().unwrap();
        assert!(s.low_power_mode().unwrap().is_some());
        assert!(s.reduce_motion().unwrap().is_some());
    }

    #[test]
    fn clamshell_message_code() {
        // iokit_family_msg(sub_iokit_powermanagement, 0x100)
        assert_eq!(MSG_CLAMSHELL, 0xe003_4100);
    }

    #[test]
    fn assertion_roundtrip() {
        let p = MacPower::default();
        let id = p.acquire(AwakeKind { system: true, display: false, screensaver: false }, "x-pal-macos test").unwrap();
        p.release(id).unwrap();
        assert!(p.release(id).is_err());
    }
}
