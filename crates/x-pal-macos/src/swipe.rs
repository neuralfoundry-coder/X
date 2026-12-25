//! 트랙패드 쓸기 듣기 (FR-CMD-019).
//!
//! 공개 API만 쓴다: 듣기 전용 `CGEventTap`에 `NSEventMaskGesture`를 걸고, `+[NSEvent eventWithCGEvent:]`의
//! `allTouches`로 손가락 자리를 읽는다. 시스템 제스처(Mission Control 등)를 막지는 못하므로 같은 쓸기를
//! 쓰면 둘 다 일어난다. 듣기 전용이라 이 콜백이 늦어도 사용자의 입력은 기다리지 않는다. 입력 변환 훅과
//! 스레드도 탭도 따로 두어 그쪽의 무할당 규칙과 섞이지 않는다.

use std::ffi::c_void;
use std::ptr;

use core_foundation_sys::base::{CFRelease, kCFAllocatorDefault};
use core_foundation_sys::mach_port::{CFMachPortCreateRunLoopSource, CFMachPortInvalidate};
use core_foundation_sys::runloop::{CFRunLoopAddSource, kCFRunLoopCommonModes};
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSArray, NSPoint, NSSize};
use x_pal::touch::{SwipeChord, SwipeRecognizer, SwipeSink, Touch};

use crate::ffi::*;
use crate::input::mods_from_flags;
use crate::runloop::{RunLoopThread, Teardown};

/// `NSEventTypeGesture`.
const GESTURE: u32 = 29;
/// `NSTouchPhaseBegan | Moved | Stationary`.
const TOUCHING: usize = 1 | 1 << 1 | 1 << 2;

struct State {
    tap: CFMachPortRef,
    recognizer: SwipeRecognizer,
    sink: SwipeSink,
}

/// 닿아 있는 손가락. 제스처 이벤트가 아니면 `None`.
fn touches(event: CGEventRef) -> Option<Vec<Touch>> {
    autoreleasepool(|_| {
        let cls = AnyClass::get(c"NSEvent")?;
        // SAFETY: event는 콜백 동안 유효한 CGEvent다. 변환할 수 없으면 nil을 돌려준다.
        let ev: Option<Retained<AnyObject>> =
            unsafe { msg_send![cls, eventWithCGEvent: &*(event as *const objc2_core_graphics::CGEvent)] };
        let ev = ev?;
        // SAFETY: NSEvent의 type은 NSUInteger다.
        let ty: usize = unsafe { msg_send![&*ev, type] };
        if ty != GESTURE as usize {
            return None;
        }
        // SAFETY: allTouches는 제스처 이벤트에서만 부를 수 있고 위에서 확인했다. NSSet<NSTouch>를 돌려준다.
        let set: Option<Retained<AnyObject>> = unsafe { msg_send![&*ev, allTouches] };
        // SAFETY: NSSet의 allObjects는 NSArray다.
        let all: Retained<NSArray<AnyObject>> = unsafe { msg_send![&*set?, allObjects] };
        let read = |t: &AnyObject| {
            // SAFETY: NSTouch의 공개 속성이고 형은 헤더와 같다. identity는 이 배열이 사는 동안 유효하며
            // 가리키는 값이 아니라 해시만 쓴다.
            unsafe {
                let phase: usize = msg_send![t, phase];
                let resting: bool = msg_send![t, isResting];
                if phase & TOUCHING == 0 || resting {
                    return None;
                }
                let id: Option<Retained<AnyObject>> = msg_send![t, identity];
                let hash: usize = msg_send![&*id?, hash];
                let p: NSPoint = msg_send![t, normalizedPosition];
                let size: NSSize = msg_send![t, deviceSize];
                Some(Touch { id: hash as u64, x: p.x * size.width, y: p.y * size.height })
            }
        };
        Some(all.iter().filter_map(|t| read(&t)).collect())
    })
}

unsafe extern "C" fn callback(
    _proxy: CGEventTapProxy,
    ty: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef {
    // SAFETY: user_info는 탭 스레드가 소유한 Box<State>이고 탭이 살아 있는 동안 유효하다. 이 스레드에서만 만진다.
    let st = unsafe { &mut *(user_info as *mut State) };
    if ty == kCGEventTapDisabledByTimeout || ty == kCGEventTapDisabledByUserInput {
        st.recognizer = SwipeRecognizer::default();
        if !st.tap.is_null() {
            // SAFETY: 이 스레드가 만든 살아 있는 탭이다.
            unsafe { CGEventTapEnable(st.tap, true) };
        }
        return event;
    }
    if ty == GESTURE
        && !event.is_null()
        && let Some(t) = touches(event)
        && let Some((fingers, dir)) = st.recognizer.feed(&t)
    {
        // SAFETY: event는 콜백 동안 유효하다.
        let mods = mods_from_flags(unsafe { CGEventGetFlags(event) });
        (st.sink)(SwipeChord { mods, fingers, dir });
    }
    event
}

/// 듣기를 시작한다. 손잡이를 버리면 멈춘다. 입력 모니터링 권한이 없으면 실패한다.
pub fn spawn(sink: SwipeSink) -> Result<RunLoopThread, String> {
    RunLoopThread::spawn("x-swipe-tap", move |rl| {
        let state = Box::into_raw(Box::new(State { tap: ptr::null_mut(), recognizer: Default::default(), sink }));
        // SAFETY: 콜백과 user-info는 탭이 살아 있는 동안 유효하다(teardown에서 탭을 먼저 무효화).
        let tap = unsafe {
            CGEventTapCreate(
                kCGSessionEventTap,
                kCGHeadInsertEventTap,
                kCGEventTapOptionListenOnly,
                1 << GESTURE,
                callback,
                state as *mut c_void,
            )
        };
        if tap.is_null() {
            // SAFETY: 탭이 없어 콜백이 state를 쓸 수 없다.
            drop(unsafe { Box::from_raw(state) });
            return Err("tap".into());
        }
        // SAFETY: tap은 방금 만든 유효한 CFMachPort.
        let source = unsafe { CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0) };
        if source.is_null() {
            // SAFETY: 탭을 무효화한 뒤 해제한다.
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
            // SAFETY: 런루프가 끝나 콜백이 더 불리지 않는다. 탭을 끄고 무효화한 뒤 해제한다.
            unsafe {
                CGEventTapEnable(tap, false);
                CFMachPortInvalidate(tap);
                CFRelease(source as *const c_void);
                CFRelease(tap as *const c_void);
                drop(Box::from_raw(state));
            }
        });
        Ok(teardown)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 이벤트를 만들기만 하고 보내지 않는다. 손가락 정보가 없는 제스처와 다른 이벤트를 구별한다.
    #[test]
    fn fr_cmd_019_reads_touches_from_gesture_events_only() {
        // SAFETY: 원천 없이 빈 이벤트를 만든다. 끝에서 해제한다.
        let ev = unsafe { CGEventCreate(ptr::null_mut()) };
        assert!(!ev.is_null());
        assert_eq!(touches(ev), None);
        // SAFETY: 방금 만든 이벤트다.
        unsafe { CGEventSetType(ev, GESTURE) };
        assert!(touches(ev).is_none_or(|t| t.is_empty()));
        // SAFETY: 이 시험이 소유한 이벤트다.
        unsafe { CFRelease(ev as *const c_void) };
    }
}
