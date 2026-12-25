//! 입력 허브: 전용 스레드의 CFRunLoop 위에 세션 수준 CGEventTap (07 §6.1, specs/07 §8.5–8.7).
//!
//! 콜백 규칙: 할당·락·I/O 없음. [`HookCore`]는 탭 스레드가 소유한 `Box`에 넣어
//! user-info 포인터로 넘기며 콜백만 그것을 만진다.
#![allow(non_upper_case_globals)]

use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use core_foundation::base::TCFType;
use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetValueAtIndex};
use core_foundation_sys::base::{CFRelease, kCFAllocatorDefault};
use core_foundation_sys::mach_port::{CFMachPortCreateRunLoopSource, CFMachPortInvalidate};
use core_foundation_sys::runloop::{CFRunLoopAddSource, kCFRunLoopCommonModes};
use parking_lot::Mutex;
use x_pal::drag::{PointerEvent, PointerPhase};
use x_pal::input::{Chord, Decision, EventMeta, EventOrigin, HookCore, HookShared, InputHub, Key, Mods, RawEvent};
use x_pal::{Capability, DeviceClass, PalError, PalResult, Permission, Point, Remedy};

use crate::cf;
use crate::ffi::*;
use crate::keymap::{key_from_kvk, kvk_from_key};
use crate::runloop::{RunLoopThread, Teardown};

/// X가 합성한 이벤트에 붙이는 표식 (`kCGEventSourceUserData`, FR-INP-067). "XAGT".
pub const SYNTH_MARKER: i64 = 0x5841_4754;

/// 탭 스레드가 소유하는 콜백 상태.
struct TapState {
    core: HookCore,
    tap: CFMachPortRef,
    /// 휠·버튼을 마지막으로 쓴 장치. 장치 조건이 없으면 언제나 0이다.
    device: Arc<AtomicU64>,
}

const fn bit(t: u32) -> u64 {
    1u64 << t
}

/// 드래그 구독이 있을 때만 더하는 이벤트.
const DRAG_MASK: u64 = bit(kCGEventLeftMouseDragged) | bit(kCGEventRightMouseDragged);

/// 관심 이벤트. 포인터 이동은 비용 때문에 디스플레이 조건이 있을 때만 더한다.
const EVENT_MASK: u64 = bit(kCGEventKeyDown)
    | bit(kCGEventKeyUp)
    | bit(kCGEventFlagsChanged)
    | bit(kCGEventScrollWheel)
    | bit(kCGEventLeftMouseDown)
    | bit(kCGEventLeftMouseUp)
    | bit(kCGEventRightMouseDown)
    | bit(kCGEventRightMouseUp)
    | bit(kCGEventOtherMouseDown)
    | bit(kCGEventOtherMouseUp)
    | bit(kCGEventOtherMouseDragged);

/// 수식키마다 (표시, 왼쪽·오른쪽 장치별 비트).
const MOD_FLAGS: [(Mods, u64, u64); 4] = [
    (Mods::SHIFT, kCGEventFlagMaskShift, NX_DEVICELSHIFTKEYMASK | NX_DEVICERSHIFTKEYMASK),
    (Mods::CTRL, kCGEventFlagMaskControl, NX_DEVICELCTLKEYMASK | NX_DEVICERCTLKEYMASK),
    (Mods::ALT, kCGEventFlagMaskAlternate, NX_DEVICELALTKEYMASK | NX_DEVICERALTKEYMASK),
    (Mods::CMD, kCGEventFlagMaskCommand, NX_DEVICELCMDKEYMASK | NX_DEVICERCMDKEYMASK),
];

/// 이벤트에서 `clear`의 수식키 표시를 뺀다 (FR-INP-031).
fn clear_mods(flags: u64, clear: Mods) -> u64 {
    MOD_FLAGS.iter().filter(|(m, ..)| clear.contains(*m)).fold(flags, |f, (_, a, b)| f & !(a | b))
}

fn flags_from_mods(mods: Mods) -> u64 {
    MOD_FLAGS.iter().filter(|(m, ..)| mods.contains(*m)).fold(0, |f, (_, a, _)| f | a)
}

#[inline]
pub(crate) fn mods_from_flags(flags: u64) -> Mods {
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
                // 출처 장치는 이벤트에서 직접 알 수 없다. 연속 스크롤을 트랙패드로 본다.
                // Magic Mouse의 스크롤도 연속이라 트랙패드로 분류된다 (specs/07 §8.7).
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
            kCGEventOtherMouseDragged => {
                let b = CGEventGetIntegerValueField(event, kCGMouseEventButtonNumber).clamp(0, 255) as u8;
                Some(RawEvent::ExtraButtonDrag { button: b })
            }
            kCGEventMouseMoved => Some(RawEvent::MouseMove),
            _ => None,
        }
    }
}

/// 이벤트의 부가 정보. 할당 없음.
///
/// # Safety
/// `event`는 유효한 CGEvent여야 한다.
#[inline]
unsafe fn meta(event: CGEventRef, raw: &RawEvent, device: &AtomicU64) -> EventMeta {
    // SAFETY: 호출자가 event의 유효성을 보장한다.
    unsafe {
        let origin = if CGEventGetIntegerValueField(event, kCGEventSourceUserData) == SYNTH_MARKER {
            EventOrigin::Own
        } else if CGEventGetIntegerValueField(event, kCGEventSourceUnixProcessID) != 0 {
            // 하드웨어 이벤트에는 만든 프로세스가 없다.
            EventOrigin::Foreign
        } else {
            EventOrigin::Hardware
        };
        // 연속 스크롤은 휠 값으로 오지 않아 마지막 장치와 상관없다.
        let known = matches!(raw, RawEvent::Scroll { continuous: false, .. } | RawEvent::MouseButton { .. });
        let at = CGEventGetLocation(event);
        EventMeta {
            origin,
            mods: mods_from_flags(CGEventGetFlags(event)),
            device: if known { device.load(Ordering::Acquire) } else { 0 },
            x: at.x as f32,
            y: at.y as f32,
        }
    }
}

/// 축마다 (줄, 고정소수 줄, 점) 필드.
const AXIS_V: [u32; 3] =
    [kCGScrollWheelEventDeltaAxis1, kCGScrollWheelEventFixedPtDeltaAxis1, kCGScrollWheelEventPointDeltaAxis1];
const AXIS_H: [u32; 3] =
    [kCGScrollWheelEventDeltaAxis2, kCGScrollWheelEventFixedPtDeltaAxis2, kCGScrollWheelEventPointDeltaAxis2];

/// 두 축의 값을 새로 쓴다. 줄과 점의 비율은 원래 이벤트에서 더 크게 움직인 축을 따른다.
///
/// # Safety
/// `event`는 유효한 스크롤 CGEvent여야 한다.
unsafe fn rewrite_scroll(event: CGEventRef, old: (f32, f32), new: (f32, f32)) {
    let (axis, unit) = if old.1.abs() >= old.0.abs() { (AXIS_V, old.1) } else { (AXIS_H, old.0) };
    if unit == 0.0 {
        return;
    }
    // SAFETY: 호출자가 event의 유효성을 보장한다. 줄 필드를 쓰면 OS가 나머지를 다시 계산하므로 먼저 쓴다.
    unsafe {
        let line = CGEventGetDoubleValueField(event, axis[1]) / unit as f64;
        let point = CGEventGetIntegerValueField(event, axis[2]) as f64 / unit as f64;
        for (fields, v) in [(AXIS_V, new.1 as f64), (AXIS_H, new.0 as f64)] {
            let lines = v * line;
            let whole = if lines.abs() < 1.0 && v != 0.0 { v.signum() } else { lines.round() };
            CGEventSetIntegerValueField(event, fields[0], whole as i64);
            CGEventSetDoubleValueField(event, fields[1], lines);
            CGEventSetIntegerValueField(event, fields[2], (v * point).round() as i64);
        }
    }
}

/// 버튼 번호와 동작에 맞는 이벤트 종류.
fn button_type(button: u8, kind: ButtonKind) -> u32 {
    let row = match button {
        0 => [kCGEventLeftMouseDown, kCGEventLeftMouseUp, kCGEventLeftMouseDragged],
        1 => [kCGEventRightMouseDown, kCGEventRightMouseUp, kCGEventRightMouseDragged],
        _ => [kCGEventOtherMouseDown, kCGEventOtherMouseUp, kCGEventOtherMouseDragged],
    };
    row[kind as usize]
}

#[derive(Clone, Copy)]
enum ButtonKind {
    Down,
    Up,
    Drag,
}

/// 판정을 이벤트에 적용한다. 차단이면 NULL. 할당 없음.
///
/// # Safety
/// `event`는 `raw`로 변환했던 유효한 CGEvent여야 한다.
unsafe fn apply(event: CGEventRef, raw: &RawEvent, decision: Decision) -> CGEventRef {
    // SAFETY: 호출자가 event의 유효성을 보장하고, 종류마다 맞는 필드만 쓴다.
    unsafe {
        match (decision, *raw) {
            (Decision::Block, _) => return ptr::null_mut(),
            (Decision::ReplaceScroll { dx, dy }, RawEvent::Scroll { dx: ox, dy: oy, .. }) => {
                scale_axis(event, oy, dy, AXIS_V[0], AXIS_V[1], AXIS_V[2]);
                scale_axis(event, ox, dx, AXIS_H[0], AXIS_H[1], AXIS_H[2]);
            }
            (Decision::RewriteScroll { dx, dy, clear }, RawEvent::Scroll { dx: ox, dy: oy, .. }) => {
                rewrite_scroll(event, (ox, oy), (dx, dy));
                CGEventSetFlags(event, clear_mods(CGEventGetFlags(event), clear));
            }
            (Decision::ReplaceButton { button }, _) => {
                let kind = match raw {
                    RawEvent::MouseButton { down: true, .. } => ButtonKind::Down,
                    RawEvent::MouseButton { .. } => ButtonKind::Up,
                    _ => ButtonKind::Drag,
                };
                CGEventSetType(event, button_type(button, kind));
                CGEventSetIntegerValueField(event, kCGMouseEventButtonNumber, button as i64);
            }
            _ => {}
        }
    }
    event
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
    let meta = unsafe { meta(event, &raw, &st.device) };
    let decision = st.core.on_event_with(&raw, &meta, now_us);
    // SAFETY: 위와 같다. raw는 이 이벤트에서 만들었다.
    let out = unsafe { apply(event, &raw, decision) };
    st.core.shared().record_callback(start.elapsed().as_nanos() as u64);
    out
}

/// macOS 입력 허브.
#[derive(Default)]
pub struct MacInput {
    thread: Mutex<Option<RunLoopThread>>,
    /// 픽셀 스크롤 합성의 소수부 누적 (FR-INP-030).
    remainder: Mutex<(f64, f64)>,
    /// 살아 있는 탭의 포인터. `thread` 잠금을 쥔 동안만 유효하다.
    tap: Arc<AtomicUsize>,
    /// 출처 장치 판별 스레드 (FR-INP-003).
    source: Mutex<Option<RunLoopThread>>,
    device: Arc<AtomicU64>,
    /// 트랙패드 쓸기 듣기.
    swipes: Mutex<Option<RunLoopThread>>,
    shared: Mutex<Option<Arc<HookShared>>>,
    /// 누른 채로 합성한 키 조합.
    pressed: Mutex<Vec<Chord>>,
    /// 마지막으로 본 (포인터 위치, 그 아래 창).
    under: Mutex<Option<Under>>,
}

/// (포인터 위치, 그 아래 창).
type Under = ((f64, f64), Option<u64>);

/// 지금 포인터 위치.
fn pointer_location() -> Option<CGPoint> {
    // SAFETY: 빈 이벤트를 만들어 좌표를 읽고 해제한다.
    unsafe {
        let ev = CGEventCreate(ptr::null_mut());
        if ev.is_null() {
            return None;
        }
        let p = CGEventGetLocation(ev);
        CFRelease(ev as *const c_void);
        Some(p)
    }
}

/// 표식을 붙여 보내고 해제한다.
///
/// # Safety
/// `ev`는 이 호출에 소유권을 넘기는 CGEvent이거나 NULL이어야 한다.
unsafe fn post(ev: CGEventRef, at: u32) -> PalResult<()> {
    if ev.is_null() {
        return Err(PalError::Os("CGEventCreate".into()));
    }
    // SAFETY: 호출자가 ev의 소유권을 넘겼다.
    unsafe {
        CGEventSetIntegerValueField(ev, kCGEventSourceUserData, SYNTH_MARKER);
        CGEventPost(at, ev);
        CFRelease(ev as *const c_void);
    }
    Ok(())
}

fn post_button(button: u8, kind: ButtonKind) -> PalResult<()> {
    let at = pointer_location().ok_or_else(|| PalError::Os("CGEventCreate".into()))?;
    // SAFETY: 원본 없는 마우스 이벤트를 만들어 소유권을 넘긴다.
    unsafe {
        let ev = CGEventCreateMouseEvent(ptr::null_mut(), button_type(button, kind), at, button as u32);
        post(ev, kCGSessionEventTap)
    }
}

/// 조합을 누르거나 뗄 때의 (키 코드, 누름, 수식키 표시) 순서. 수식키도 실제 키로 누르고 떼야
/// 앱 전환기처럼 수식키를 뗄 때 끝나는 동작이 맞게 끝난다.
fn chord_steps(chord: Chord, down: bool) -> Option<Vec<(u16, bool, u64)>> {
    let key = kvk_from_key(chord.key)?;
    let held: Vec<(Mods, u16)> = [
        (Mods::CTRL, Key::LeftCtrl),
        (Mods::ALT, Key::LeftAlt),
        (Mods::SHIFT, Key::LeftShift),
        (Mods::CMD, Key::LeftCmd),
    ]
    .into_iter()
    .filter(|(m, _)| chord.mods.contains(*m))
    .filter_map(|(m, k)| Some((m, kvk_from_key(k)?)))
    .collect();
    let mut mods = Mods::NONE;
    let mut steps: Vec<(u16, bool, u64)> = Vec::new();
    for (m, k) in &held {
        mods = mods | *m;
        steps.push((*k, down, flags_from_mods(if down { mods } else { Mods(mods.0 & !m.0) })));
    }
    steps.push((key, down, flags_from_mods(chord.mods)));
    if !down {
        steps.reverse();
    }
    Some(steps)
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
        let shared = core.shared().clone();
        self.device.store(0, Ordering::Release);
        let source = shared.track_device.load(Ordering::Acquire).then(|| crate::hid_source::spawn(self.device.clone()));
        *self.source.lock() =
            source.and_then(|s| s.inspect_err(|e| tracing::warn!(error = %e, "출처 장치를 판별하지 못함")).ok());
        let mut mask = if shared.track_display.load(Ordering::Acquire) {
            EVENT_MASK | bit(kCGEventMouseMoved)
        } else {
            EVENT_MASK
        };
        if core.wants_drag() {
            mask |= DRAG_MASK;
        }
        *self.shared.lock() = Some(shared);
        let (device, live) = (self.device.clone(), self.tap.clone());
        let t = RunLoopThread::spawn("x-input-tap", move |rl| {
            let state = Box::into_raw(Box::new(TapState { core, tap: ptr::null_mut(), device }));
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
                (*state).core.prepare();
                live.store(tap as usize, Ordering::Release);
                CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, true);
            }
            let teardown: Teardown = Box::new(move || {
                live.store(0, Ordering::Release);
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
        drop(self.source.lock().take());
    }

    fn watch_swipes(&self, sink: Option<x_pal::touch::SwipeSink>) -> PalResult<()> {
        let mut guard = self.swipes.lock();
        if let Some(mut old) = guard.take() {
            old.stop();
        }
        if let Some(sink) = sink {
            *guard = Some(crate::swipe::spawn(sink).map_err(|_| blocked_input())?);
        }
        Ok(())
    }

    fn installed(&self) -> bool {
        self.thread.lock().is_some()
    }

    fn alive(&self) -> bool {
        let guard = self.thread.lock();
        let tap = self.tap.load(Ordering::Acquire) as CFMachPortRef;
        // SAFETY: guard를 쥔 동안 탭 스레드를 멈출 수 없으므로 탭은 살아 있다.
        guard.is_some() && !tap.is_null() && unsafe { CGEventTapIsEnabled(tap) }
    }

    fn synthesize_scroll(&self, dx_px: f64, dy_px: f64) -> PalResult<()> {
        self.synthesize_scroll_with(dx_px, dy_px, Mods::NONE)
    }

    fn synthesize_scroll_with(&self, dx_px: f64, dy_px: f64, mods: Mods) -> PalResult<()> {
        let (ix, iy) = {
            let mut r = self.remainder.lock();
            r.0 += dx_px;
            r.1 += dy_px;
            let (ix, iy) = (r.0.trunc(), r.1.trunc());
            r.0 -= ix;
            r.1 -= iy;
            (ix as i32, iy as i32)
        };
        if ix == 0 && iy == 0 {
            return Ok(());
        }
        // SAFETY: 원본 없는 픽셀 스크롤 이벤트를 만들고 수식키 표시를 정한 뒤 소유권을 넘긴다.
        unsafe {
            let ev = CGEventCreateScrollWheelEvent2(ptr::null_mut(), kCGScrollEventUnitPixel, 2, iy, ix, 0);
            if !ev.is_null() {
                CGEventSetFlags(ev, flags_from_mods(mods));
            }
            post(ev, kCGHIDEventTap)
        }
    }

    fn synthesize_chord(&self, chord: Chord, down: bool) -> PalResult<()> {
        let steps = chord_steps(chord, down).ok_or_else(|| PalError::unsupported("pal.common.unsupported"))?;
        {
            let mut p = self.pressed.lock();
            p.retain(|c| *c != chord);
            if down {
                p.push(chord);
            }
        }
        for (kvk, press, flags) in steps {
            // SAFETY: 원본 없는 키 이벤트를 만들고 표시를 정한 뒤 소유권을 넘긴다.
            unsafe {
                let ev = CGEventCreateKeyboardEvent(ptr::null_mut(), kvk, press);
                if !ev.is_null() {
                    CGEventSetFlags(ev, flags);
                }
                post(ev, kCGSessionEventTap)?;
            }
        }
        Ok(())
    }

    fn synthesize_click(&self, button: u8) -> PalResult<()> {
        post_button(button, ButtonKind::Down)?;
        post_button(button, ButtonKind::Up)
    }

    fn release_synthesized(&self) {
        *self.remainder.lock() = (0.0, 0.0);
        let chords = std::mem::take(&mut *self.pressed.lock());
        for c in chords {
            let _ = self.synthesize_chord(c, false);
        }
        // 바꿔 누른 버튼. 비트를 먼저 지워 훅이 나중에 온 뗌을 한 번 더 내지 않게 한다.
        let held = self.shared.lock().as_ref().map_or(0, |s| s.held_buttons.swap(0, Ordering::AcqRel));
        for b in (0..32u8).filter(|b| held & (1 << b) != 0) {
            let _ = post_button(b, ButtonKind::Up);
        }
    }

    fn frame_interval_us(&self) -> Option<u64> {
        let at = pointer_location()?;
        // SAFETY: 디스플레이 하나를 받을 자리를 넘기고, 모드는 읽은 뒤 해제한다.
        let hz = unsafe {
            let (mut id, mut n) = (0, 0);
            if CGGetDisplaysWithPoint(at, 1, &mut id, &mut n) != 0 || n == 0 {
                return None;
            }
            let mode = CGDisplayCopyDisplayMode(id);
            if mode.is_null() {
                return None;
            }
            let hz = CGDisplayModeGetRefreshRate(mode);
            CGDisplayModeRelease(mode);
            hz
        };
        // 0이면 OS가 주사율을 모른다.
        (hz >= 1.0).then(|| (1_000_000.0 / hz) as u64)
    }

    /// 창 목록은 비싸므로 포인터가 움직였을 때만 다시 본다.
    fn window_under_pointer(&self) -> Option<u64> {
        let at = pointer_location()?;
        let mut cache = self.under.lock();
        if let Some((p, w)) = *cache
            && p == (at.x, at.y)
        {
            return w;
        }
        let w = window_at(at);
        *cache = Some(((at.x, at.y), w));
        w
    }
}

/// 그 점을 덮는 맨 앞의 일반 창 번호. 이름은 읽지 않는다.
fn window_at(at: CGPoint) -> Option<u64> {
    let option = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    // SAFETY: Copy 규칙의 배열. owned가 해제한다.
    let list = cf::owned(unsafe { CGWindowListCopyWindowInfo(option, 0) } as *const c_void)?;
    let arr = list.as_CFTypeRef() as CFArrayRef;
    // SAFETY: 살아 있는 배열의 범위 안 색인만 읽는다. 원소는 CFDictionary이고 배열이 쥔다. 앞에 있는 창부터다.
    unsafe {
        for i in 0..CFArrayGetCount(arr) {
            let d = CFArrayGetValueAtIndex(arr, i) as CFDictionaryRef;
            if d.is_null() || cf::dict_i64(d, "kCGWindowLayer") != Some(0) {
                continue;
            }
            let Some(bounds) = cf::dict_get(d, "kCGWindowBounds") else { continue };
            let mut r = CGRect::default();
            if !CGRectMakeWithDictionaryRepresentation(bounds.as_CFTypeRef() as CFDictionaryRef, &mut r) {
                continue;
            }
            let inside = (r.origin.x..r.origin.x + r.size.width).contains(&at.x)
                && (r.origin.y..r.origin.y + r.size.height).contains(&at.y);
            if inside {
                return cf::dict_i64(d, "kCGWindowNumber").map(|n| n as u64);
            }
        }
    }
    None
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

    /// 시험용 이벤트. 만들기만 하고 보내지 않는다.
    struct Ev(CGEventRef);
    impl Drop for Ev {
        fn drop(&mut self) {
            // SAFETY: 시험이 만든 이벤트를 한 번 해제한다.
            unsafe { CFRelease(self.0 as *const c_void) }
        }
    }

    fn wheel(dy: i32, dx: i32, unit: u32) -> Ev {
        // SAFETY: 원본 없는 이벤트를 만든다.
        Ev(unsafe { CGEventCreateScrollWheelEvent2(ptr::null_mut(), unit, 2, dy, dx, 0) })
    }

    fn mouse(button: u8, kind: ButtonKind) -> Ev {
        let at = CGPoint { x: 12.0, y: 34.0 };
        // SAFETY: 원본 없는 이벤트를 만든다.
        Ev(unsafe { CGEventCreateMouseEvent(ptr::null_mut(), button_type(button, kind), at, button as u32) })
    }

    fn raw(e: &Ev) -> Option<RawEvent> {
        // SAFETY: 살아 있는 이벤트.
        unsafe { convert(CGEventGetType(e.0), e.0) }
    }

    /// FR-INP-031: 세로 스크롤이 가로로 옮겨지고 그 수식키 표시만 빠진다.
    #[test]
    fn fr_inp_031_rewrite_moves_axis_and_clears_modifier() {
        for unit in [kCGScrollEventUnitLine, kCGScrollEventUnitPixel] {
            let e = wheel(3, 0, unit);
            let flags = kCGEventFlagMaskShift | NX_DEVICELSHIFTKEYMASK | kCGEventFlagMaskCommand | NX_DEVICELCMDKEYMASK;
            // SAFETY: 살아 있는 스크롤 이벤트.
            unsafe { CGEventSetFlags(e.0, flags) };
            let r = raw(&e).unwrap();
            let RawEvent::Scroll { dy, .. } = r else { panic!("{r:?}") };
            assert_ne!(dy, 0.0);
            let d = Decision::RewriteScroll { dx: dy * 2.0, dy: 0.0, clear: Mods::SHIFT };
            // SAFETY: r은 이 이벤트에서 만들었다.
            assert!(!unsafe { apply(e.0, &r, d) }.is_null());
            let Some(RawEvent::Scroll { dx, dy: left, .. }) = raw(&e) else { panic!() };
            assert_eq!((dx, left), (dy * 2.0, 0.0), "{unit}");
            // SAFETY: 살아 있는 이벤트.
            let now = unsafe { CGEventGetFlags(e.0) };
            assert_eq!(mods_from_flags(now), Mods::CMD);
            assert_eq!(now & NX_DEVICELSHIFTKEYMASK, 0);
        }
    }

    /// FR-INP-020, 032: 부호와 배율이 세 필드에 같은 비율로 들어간다.
    #[test]
    fn fr_inp_032_scale_and_invert() {
        let e = wheel(2, 0, kCGScrollEventUnitLine);
        let r = raw(&e).unwrap();
        let RawEvent::Scroll { dy, .. } = r else { panic!() };
        // SAFETY: r은 이 이벤트에서 만들었다.
        unsafe { apply(e.0, &r, Decision::ReplaceScroll { dx: 0.0, dy: -dy * 3.0 }) };
        let Some(RawEvent::Scroll { dy: got, .. }) = raw(&e) else { panic!() };
        assert_eq!(got, -dy * 3.0);
    }

    /// FR-INP-053: 버튼을 바꾸면 이벤트 종류와 번호가 함께 바뀐다.
    #[test]
    fn fr_inp_053_button_event_is_rewritten() {
        for (kind, to) in [(ButtonKind::Down, 0u8), (ButtonKind::Up, 1), (ButtonKind::Drag, 2), (ButtonKind::Down, 5)] {
            let e = mouse(4, kind);
            let r = raw(&e).unwrap();
            // SAFETY: r은 이 이벤트에서 만들었다.
            unsafe {
                apply(e.0, &r, Decision::ReplaceButton { button: to });
                assert_eq!(CGEventGetType(e.0), button_type(to, kind));
                assert_eq!(CGEventGetIntegerValueField(e.0, kCGMouseEventButtonNumber), to as i64);
                assert!(apply(e.0, &r, Decision::Block).is_null());
            }
        }
    }

    /// FR-INP-067, 068: 표식이 있으면 자기 것, 만든 프로세스가 있으면 다른 프로그램의 것이다.
    #[test]
    fn fr_inp_067_068_event_origin() {
        let device = AtomicU64::new(9);
        // 이벤트마다 필드를 한 번씩만 쓴다.
        let read = |marker: i64, pid: i64| {
            let e = mouse(3, ButtonKind::Down);
            let r = raw(&e).unwrap();
            // SAFETY: 살아 있는 이벤트의 필드를 쓰고 읽는다.
            unsafe {
                CGEventSetIntegerValueField(e.0, kCGEventSourceUserData, marker);
                CGEventSetIntegerValueField(e.0, kCGEventSourceUnixProcessID, pid);
                meta(e.0, &r, &device)
            }
        };
        assert_eq!(read(SYNTH_MARKER, 77).origin, EventOrigin::Own);
        assert_eq!(read(0, 77).origin, EventOrigin::Foreign);
        let m = read(0, 0);
        assert_eq!((m.origin, m.device, m.x, m.y), (EventOrigin::Hardware, 9, 12.0, 34.0));
    }

    /// FR-INP-051: 수식키를 먼저 누르고 나중에 뗀다. 마지막에는 남은 표시가 없다.
    #[test]
    fn fr_inp_051_chord_presses_modifiers_around_key() {
        let c = Chord { mods: Mods::CMD | Mods::SHIFT, key: Key::Tab };
        let down = chord_steps(c, true).unwrap();
        let up = chord_steps(c, false).unwrap();
        assert_eq!(down.len(), 3);
        assert_eq!(down.last().unwrap(), &(0x30, true, kCGEventFlagMaskCommand | kCGEventFlagMaskShift));
        assert_eq!((up[0].0, up.last().unwrap().2), (0x30, 0));
        let keys = |s: &[(u16, bool, u64)]| s.iter().map(|x| x.0).collect::<Vec<_>>();
        assert_eq!(keys(&down), keys(&up).into_iter().rev().collect::<Vec<_>>());
    }

    /// FR-INP-028, 029: 읽기 전용 조회. 화면이 없는 환경에서는 None이어도 된다.
    #[test]
    fn frame_interval_and_window_queries() {
        let hub = MacInput::new();
        assert!(hub.frame_interval_us().is_none_or(|us| (2_000..=1_000_000).contains(&us)));
        assert_eq!(hub.window_under_pointer(), hub.window_under_pointer());
        assert!(!hub.alive());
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
            assert!(hub.installed() && hub.alive());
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
