//! 입력 허브: 전용 스레드의 CFRunLoop 위에 세션 수준 CGEventTap (07 §6.1, specs/07 §8.5–8.7).
//!
//! 콜백 규칙: 할당·락·I/O 없음. [`HookCore`]는 탭 스레드가 소유한 `Box`에 넣어
//! user-info 포인터로 넘기며 콜백만 그것을 만진다.
#![allow(non_upper_case_globals)]

use std::ffi::c_void;
use std::ptr;
use std::time::Instant;

use core_foundation_sys::base::{CFRelease, kCFAllocatorDefault};
use core_foundation_sys::mach_port::{CFMachPortCreateRunLoopSource, CFMachPortInvalidate};
use core_foundation_sys::runloop::{CFRunLoopAddSource, kCFRunLoopCommonModes};
use parking_lot::Mutex;
use x_pal::drag::{PointerEvent, PointerPhase};
use x_pal::input::{Decision, HookCore, InputHub, Key, Mods, RawEvent};
use x_pal::{Capability, DeviceClass, PalError, PalResult, Permission, Point, Remedy};

use crate::ffi::*;
use crate::keymap::key_from_kvk;
use crate::runloop::{RunLoopThread, Teardown};

/// X가 합성한 이벤트에 붙이는 표식 (`kCGEventSourceUserData`, FR-INP-067). "XAGT".
pub const SYNTH_MARKER: i64 = 0x5841_4754;

/// 탭 스레드가 소유하는 콜백 상태.
struct TapState {
    core: HookCore,
    tap: CFMachPortRef,
}

const fn bit(t: u32) -> u64 {
    1u64 << t
}

/// 드래그 구독이 있을 때만 더하는 이벤트.
const DRAG_MASK: u64 = bit(kCGEventLeftMouseDragged) | bit(kCGEventRightMouseDragged);

/// 관심 이벤트. 포인터 이동은 비용 때문에 구독하지 않는다.
const EVENT_MASK: u64 = bit(kCGEventKeyDown)
    | bit(kCGEventKeyUp)
    | bit(kCGEventFlagsChanged)
    | bit(kCGEventScrollWheel)
    | bit(kCGEventLeftMouseDown)
    | bit(kCGEventLeftMouseUp)
    | bit(kCGEventRightMouseDown)
    | bit(kCGEventRightMouseUp)
    | bit(kCGEventOtherMouseDown)
    | bit(kCGEventOtherMouseUp);

#[inline]
fn mods_from_flags(flags: u64) -> Mods {
    let mut m = 0u8;
    if flags & kCGEventFlagMaskCommand != 0 {
        m |= Mods::CMD.0;
    }
    if flags & kCGEventFlagMaskControl != 0 {
        m |= Mods::CTRL.0;
    }
    if flags & kCGEventFlagMaskAlternate != 0 {
        m |= Mods::ALT.0;
    }
    if flags & kCGEventFlagMaskShift != 0 {
        m |= Mods::SHIFT.0;
    }
    Mods(m)
}

/// 수식키가 지금 눌려 있는가 (좌우 구분은 장치별 비트로).
#[inline]
fn modifier_down(key: Key, flags: u64) -> bool {
    let mask = match key {
        Key::LeftShift => NX_DEVICELSHIFTKEYMASK,
        Key::RightShift => NX_DEVICERSHIFTKEYMASK,
        Key::LeftCtrl => NX_DEVICELCTLKEYMASK,
        Key::RightCtrl => NX_DEVICERCTLKEYMASK,
        Key::LeftAlt => NX_DEVICELALTKEYMASK,
        Key::RightAlt => NX_DEVICERALTKEYMASK,
        Key::LeftCmd => NX_DEVICELCMDKEYMASK,
        Key::RightCmd => NX_DEVICERCMDKEYMASK,
        Key::CapsLock => kCGEventFlagMaskAlphaShift,
        Key::Fn => kCGEventFlagMaskSecondaryFn,
        _ => 0,
    };
    flags & mask != 0
}

/// CGEvent → RawEvent. 할당 없음.
///
/// # Safety
/// `event`는 유효한 CGEvent여야 한다.
#[inline]
unsafe fn convert(ty: u32, event: CGEventRef) -> Option<RawEvent> {
    // SAFETY: 호출자가 event의 유효성을 보장한다. 필드 읽기는 부작용이 없다.
    unsafe {
        match ty {
            kCGEventKeyDown | kCGEventKeyUp => {
                let key = key_from_kvk(CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode))?;
                let mods = mods_from_flags(CGEventGetFlags(event));
                if ty == kCGEventKeyDown {
                    let repeat = CGEventGetIntegerValueField(event, kCGKeyboardEventAutorepeat) != 0;
                    Some(RawEvent::KeyDown { key, mods, repeat })
                } else {
                    Some(RawEvent::KeyUp { key, mods })
                }
            }
            kCGEventFlagsChanged => {
                let key = key_from_kvk(CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode))?;
                if !key.is_modifier() {
                    return None;
                }
                let flags = CGEventGetFlags(event);
                Some(RawEvent::Modifier { key, down: modifier_down(key, flags), mods: mods_from_flags(flags) })
            }
            kCGEventScrollWheel => {
                let continuous = CGEventGetIntegerValueField(event, kCGScrollWheelEventIsContinuous) != 0;
                let (dy, dx) = if continuous {
                    (
                        CGEventGetIntegerValueField(event, kCGScrollWheelEventPointDeltaAxis1) as f32,
                        CGEventGetIntegerValueField(event, kCGScrollWheelEventPointDeltaAxis2) as f32,
                    )
                } else {
                    (
                        CGEventGetDoubleValueField(event, kCGScrollWheelEventFixedPtDeltaAxis1) as f32,
                        CGEventGetDoubleValueField(event, kCGScrollWheelEventFixedPtDeltaAxis2) as f32,
                    )
                };
                // 출처 장치는 이벤트에서 직접 알 수 없다. 연속 스크롤을 트랙패드로 본다
                // (Magic Mouse도 연속이다) (확인 필요, specs/07 §8.7).
                let device = if continuous { DeviceClass::Trackpad } else { DeviceClass::Mouse };
                Some(RawEvent::Scroll { dx, dy, continuous, device })
            }
            kCGEventLeftMouseDown => Some(RawEvent::MouseButton { button: 0, down: true }),
            kCGEventLeftMouseUp => Some(RawEvent::MouseButton { button: 0, down: false }),
            kCGEventRightMouseDown => Some(RawEvent::MouseButton { button: 1, down: true }),
            kCGEventRightMouseUp => Some(RawEvent::MouseButton { button: 1, down: false }),
            kCGEventOtherMouseDown | kCGEventOtherMouseUp => {
                let b = CGEventGetIntegerValueField(event, kCGMouseEventButtonNumber).clamp(0, 255) as u8;
                Some(RawEvent::MouseButton { button: b, down: ty == kCGEventOtherMouseDown })
            }
            _ => None,
        }
    }
}

/// 왼쪽·오른쪽 버튼 이벤트 → 위치가 있는 이벤트. 할당 없음.
///
/// # Safety
/// `event`는 유효한 CGEvent여야 한다.
#[inline]
unsafe fn convert_pointer(ty: u32, event: CGEventRef) -> Option<PointerEvent> {
    let (phase, button) = match ty {
        kCGEventLeftMouseDown => (PointerPhase::Down, 0),
        kCGEventLeftMouseDragged => (PointerPhase::Drag, 0),
        kCGEventLeftMouseUp => (PointerPhase::Up, 0),
        kCGEventRightMouseDown => (PointerPhase::Down, 1),
        kCGEventRightMouseDragged => (PointerPhase::Drag, 1),
        kCGEventRightMouseUp => (PointerPhase::Up, 1),
        _ => return None,
    };
    // SAFETY: 호출자가 event의 유효성을 보장한다. 읽기만 한다.
    let (p, flags) = unsafe { (CGEventGetLocation(event), CGEventGetFlags(event)) };
    let at = Point { x: p.x.round() as i32, y: p.y.round() as i32 };
    Some(PointerEvent { phase, button, at, mods: mods_from_flags(flags) })
}

/// 축 하나의 세 필드(줄, 고정소수 줄, 점)를 같은 비율로 바꾼다.
///
/// # Safety
/// `event`는 유효한 스크롤 CGEvent여야 한다.
#[inline]
unsafe fn scale_axis(event: CGEventRef, old: f32, new: f32, delta: u32, fixed: u32, point: u32) {
    if old == 0.0 || (old - new).abs() < f32::EPSILON {
        return;
    }
    let f = (new / old) as f64;
    // SAFETY: 호출자가 event의 유효성을 보장한다. 줄 필드를 먼저 써야 OS가 나머지를 다시 계산해도
    // 뒤에서 덮어쓴다.
    unsafe {
        let d = CGEventGetIntegerValueField(event, delta) as f64 * f;
        let mut di = d.round() as i64;
        if di == 0 && d != 0.0 {
            di = d.signum() as i64;
        }
        let fx = CGEventGetDoubleValueField(event, fixed) * f;
        let pt = (CGEventGetIntegerValueField(event, point) as f64 * f).round() as i64;
        CGEventSetIntegerValueField(event, delta, di);
        CGEventSetDoubleValueField(event, fixed, fx);
        CGEventSetIntegerValueField(event, point, pt);
    }
}

unsafe extern "C" fn tap_callback(
    _proxy: CGEventTapProxy,
    ty: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef {
    if user_info.is_null() {
        return event;
    }
    // SAFETY: user_info는 탭 스레드가 소유한 Box<TapState>이고 탭이 살아 있는 동안 유효하다.
    // 콜백은 탭 스레드에서만 불리므로 다른 참조가 없다.
    let st = unsafe { &mut *(user_info as *mut TapState) };
    let start = Instant::now();
    let now_us = x_pal::input::monotonic_us();

    if ty == kCGEventTapDisabledByTimeout || ty == kCGEventTapDisabledByUserInput {
        if !st.tap.is_null() {
            // SAFETY: st.tap은 이 스레드가 만든 살아 있는 탭이다.
            unsafe { CGEventTapEnable(st.tap, true) };
        }
        st.core.on_reinstalled(now_us);
        return event;
    }
    if event.is_null() {
        return event;
    }
    // SAFETY: OS가 넘긴 이벤트는 콜백 동안 유효하다.
    if let Some(p) = unsafe { convert_pointer(ty, event) } {
        // SAFETY: 위와 같다.
        let synthetic = unsafe { CGEventGetIntegerValueField(event, kCGEventSourceUserData) } == SYNTH_MARKER;
        if st.core.on_pointer(&p, synthetic, now_us) == Decision::Block {
            st.core.shared().record_callback(start.elapsed().as_nanos() as u64);
            return ptr::null_mut();
        }
    }
    // SAFETY: OS가 넘긴 이벤트는 콜백 동안 유효하다.
    let Some(raw) = (unsafe { convert(ty, event) }) else {
        return event;
    };
    // SAFETY: 위와 같다.
    let synthetic = unsafe { CGEventGetIntegerValueField(event, kCGEventSourceUserData) } == SYNTH_MARKER;
    let decision = st.core.on_event(&raw, synthetic, now_us);
    let out = match decision {
        Decision::Pass => event,
        Decision::Block => ptr::null_mut(),
        Decision::ReplaceScroll { dx, dy } => {
            if let RawEvent::Scroll { dx: ox, dy: oy, .. } = raw {
                // SAFETY: 스크롤 이벤트임을 확인했다.
                unsafe {
                    scale_axis(
                        event,
                        oy,
                        dy,
                        kCGScrollWheelEventDeltaAxis1,
                        kCGScrollWheelEventFixedPtDeltaAxis1,
                        kCGScrollWheelEventPointDeltaAxis1,
                    );
                    scale_axis(
                        event,
                        ox,
                        dx,
                        kCGScrollWheelEventDeltaAxis2,
                        kCGScrollWheelEventFixedPtDeltaAxis2,
                        kCGScrollWheelEventPointDeltaAxis2,
                    );
                }
            }
            event
        }
    };
    st.core.shared().record_callback(start.elapsed().as_nanos() as u64);
    out
}

/// macOS 입력 허브.
#[derive(Default)]
pub struct MacInput {
    thread: Mutex<Option<RunLoopThread>>,
    /// 픽셀 스크롤 합성의 소수부 누적 (FR-INP-030).
    remainder: Mutex<(f64, f64)>,
}

fn blocked_input() -> PalError {
    PalError::Blocked {
        reason: x_i18n::LocalizedText::new("pal.input.permission"),
        remedy: Remedy::GrantPermission(Permission::InputMonitoring),
    }
}

impl MacInput {
    pub fn new() -> Self {
        Self::default()
    }
}

impl InputHub for MacInput {
    fn capabilities(&self) -> Capability {
        // SAFETY: 인자 없는 조회 함수.
        let listen = unsafe { CGPreflightListenEventAccess() };
        if !listen {
            return Capability::blocked("pal.input.permission", Remedy::GrantPermission(Permission::InputMonitoring));
        }
        // 이벤트를 바꾸거나 막는(기본) 탭은 접근성 권한도 요구한다 (확인 필요).
        // SAFETY: 인자 없는 조회 함수.
        if unsafe { AXIsProcessTrusted() } == 0 {
            return Capability::blocked("pal.input.permission", Remedy::GrantPermission(Permission::Accessibility));
        }
        Capability::available()
    }

    fn install(&self, core: HookCore) -> PalResult<()> {
        let mut guard = self.thread.lock();
        // 기존 탭을 먼저 멈춘다(교체).
        if let Some(mut old) = guard.take() {
            old.stop();
        }
        let mask = if core.wants_drag() { EVENT_MASK | DRAG_MASK } else { EVENT_MASK };
        let t = RunLoopThread::spawn("x-input-tap", move |rl| {
            let state = Box::into_raw(Box::new(TapState { core, tap: ptr::null_mut() }));
            // SAFETY: 콜백과 user-info는 탭이 살아 있는 동안 유효하다(teardown에서 탭을 먼저 무효화).
            let tap = unsafe {
                CGEventTapCreate(
                    kCGSessionEventTap,
                    kCGHeadInsertEventTap,
                    kCGEventTapOptionDefault,
                    mask,
                    tap_callback,
                    state as *mut c_void,
                )
            };
            if tap.is_null() {
                // SAFETY: 탭이 없으므로 콜백이 state를 쓸 수 없다. 소유권을 되찾아 해제한다.
                drop(unsafe { Box::from_raw(state) });
                return Err("tap".into());
            }
            // SAFETY: tap은 방금 만든 유효한 CFMachPort.
            let source = unsafe { CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0) };
            if source.is_null() {
                // SAFETY: 탭을 무효화·해제한 뒤 state를 해제한다.
                unsafe {
                    CFMachPortInvalidate(tap);
                    CFRelease(tap as *const c_void);
                    drop(Box::from_raw(state));
                }
                return Err("source".into());
            }
            // SAFETY: 런루프에 붙이기 전이라 콜백이 아직 state를 쓰지 않는다.
            unsafe {
                (*state).tap = tap;
                CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, true);
            }
            let teardown: Teardown = Box::new(move || {
                // SAFETY: 런루프가 끝났으므로 콜백이 더 불리지 않는다. 탭을 끄고 무효화한 뒤
                // CF 객체와 state를 해제한다.
                unsafe {
                    CGEventTapEnable(tap, false);
                    CFMachPortInvalidate(tap);
                    CFRelease(source as *const c_void);
                    CFRelease(tap as *const c_void);
                    drop(Box::from_raw(state));
                }
            });
            Ok(teardown)
        });
        match t {
            Ok(t) => {
                *guard = Some(t);
                Ok(())
            }
            Err(_) => Err(blocked_input()),
        }
    }

    fn uninstall(&self) {
        if let Some(mut t) = self.thread.lock().take() {
            t.stop();
        }
    }

    fn installed(&self) -> bool {
        self.thread.lock().is_some()
    }

    fn synthesize_scroll(&self, dx_px: f64, dy_px: f64) -> PalResult<()> {
        let (ix, iy) = {
            let mut r = self.remainder.lock();
            r.0 += dx_px;
            r.1 += dy_px;
            let ix = r.0.trunc();
            let iy = r.1.trunc();
            r.0 -= ix;
            r.1 -= iy;
            (ix as i32, iy as i32)
        };
        if ix == 0 && iy == 0 {
            return Ok(());
        }
        // SAFETY: 원본 없는 픽셀 스크롤 이벤트를 만들고 표식을 붙여 보낸 뒤 해제한다.
        unsafe {
            let ev = CGEventCreateScrollWheelEvent2(ptr::null_mut(), kCGScrollEventUnitPixel, 2, iy, ix, 0);
            if ev.is_null() {
                return Err(PalError::Os("CGEventCreateScrollWheelEvent2".into()));
            }
            CGEventSetIntegerValueField(ev, kCGEventSourceUserData, SYNTH_MARKER);
            CGEventPost(kCGHIDEventTap, ev);
            CFRelease(ev as *const c_void);
        }
        Ok(())
    }

    fn release_synthesized(&self) {
        // 키 합성(⌘V)은 누름·뗌을 한 번에 보내므로 눌린 채 남는 키가 없다.
        *self.remainder.lock() = (0.0, 0.0);
    }
}

/// 키 하나를 수식키와 함께 누르고 뗀다. 표식을 붙인다.
pub fn post_key_chord(kvk: u16, flags: u64) -> PalResult<()> {
    // SAFETY: 원본 없는 키 이벤트 두 개를 만들고 표식을 붙여 보낸 뒤 해제한다.
    unsafe {
        for down in [true, false] {
            let ev = CGEventCreateKeyboardEvent(ptr::null_mut(), kvk, down);
            if ev.is_null() {
                return Err(PalError::Os("CGEventCreateKeyboardEvent".into()));
            }
            CGEventSetFlags(ev, flags);
            CGEventSetIntegerValueField(ev, kCGEventSourceUserData, SYNTH_MARKER);
            CGEventPost(kCGSessionEventTap, ev);
            CFRelease(ev as *const c_void);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mods_map() {
        let m = mods_from_flags(kCGEventFlagMaskCommand | kCGEventFlagMaskShift);
        assert!(m.contains(Mods::CMD) && m.contains(Mods::SHIFT) && !m.contains(Mods::CTRL));
        assert!(modifier_down(Key::RightShift, NX_DEVICERSHIFTKEYMASK | kCGEventFlagMaskShift));
        assert!(!modifier_down(Key::LeftShift, NX_DEVICERSHIFTKEYMASK | kCGEventFlagMaskShift));
    }

    /// 권한이 있을 때만: 빈 판정 테이블(모두 통과)로 탭을 설치·교체·제거해 본다.
    #[test]
    fn install_replace_uninstall_when_permitted() {
        use x_pal::input::{EmergencyCombo, HookShared, HookTable, hook_queue};
        let hub = MacInput::new();
        if !hub.capabilities().is_available() {
            return;
        }
        let shared = HookShared::new(HookTable::default());
        for _ in 0..2 {
            let (p, _c) = hook_queue();
            hub.install(HookCore::new(shared.clone(), p, EmergencyCombo::BothShiftEsc)).unwrap();
            assert!(hub.installed());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        hub.uninstall();
        assert!(!hub.installed());
    }

    #[test]
    fn capabilities_does_not_crash() {
        let _ = MacInput::new().capabilities();
        assert!(!MacInput::new().installed());
    }
}
