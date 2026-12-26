//! 휠·버튼 이벤트의 출처 장치 (FR-INP-003).
//!
//! CGEvent에는 장치 정보가 없다. 공개 API인 IOHIDManager로 휠과 버튼 값만 따로 받아 마지막으로 쓴
//! 장치를 원자 값에 적고, 훅 콜백은 그 값만 읽는다. 장치 조건이 있는 스킴이 있을 때만 돈다.
//! 트랙패드와 Magic Mouse의 스크롤은 휠 값으로 오지 않으므로 판별할 수 없다.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_foundation_sys::runloop::kCFRunLoopDefaultMode;
use x_pal::input::device_key;

use crate::ffi::*;
use crate::pointer::{device_info, new_manager};
use crate::runloop::{RunLoopThread, Teardown};

struct Source {
    last: Arc<AtomicU64>,
    /// 장치 → 식별 번호. 이 스레드만 쓴다.
    keys: HashMap<usize, u64>,
}

/// 마지막으로 휠이나 버튼을 쓴 장치의 번호를 `last`에 적는 스레드.
pub fn spawn(last: Arc<AtomicU64>) -> Result<RunLoopThread, String> {
    RunLoopThread::spawn("x-hid-source", move |rl| {
        let mgr = new_manager().ok_or("IOHIDManagerCreate")?;
        let m = mgr.as_CFTypeRef() as IOHIDManagerRef;
        let element = |page: i64, usage: Option<i64>| -> CFDictionary<CFString, CFType> {
            let mut v = vec![(CFString::new("UsagePage"), CFNumber::from(page).as_CFType())];
            v.extend(usage.map(|u| (CFString::new("Usage"), CFNumber::from(u).as_CFType())));
            CFDictionary::from_CFType_pairs(&v)
        };
        // 휠, 가로 휠(AC Pan), 버튼 페이지 전체. 포인터 이동은 받지 않는다.
        let wanted = CFArray::from_CFTypes(&[element(1, Some(0x38)), element(0x0C, Some(0x238)), element(9, None)]);
        let state = Box::into_raw(Box::new(Source { last, keys: HashMap::new() }));
        // SAFETY: 관리자는 살아 있고 state는 정리 함수가 관리자를 닫은 뒤에 해제한다.
        // 콜백은 이 런루프 스레드에서만 불린다.
        let opened = unsafe {
            IOHIDManagerSetInputValueMatchingMultiple(m, wanted.as_concrete_TypeRef());
            IOHIDManagerRegisterInputValueCallback(m, on_value, state as *mut c_void);
            IOHIDManagerRegisterDeviceRemovalCallback(m, on_removed, state as *mut c_void);
            IOHIDManagerScheduleWithRunLoop(m, rl, kCFRunLoopDefaultMode);
            IOHIDManagerOpen(m, 0)
        };
        // 일부 장치를 열지 못해도(다른 앱이 독점) 나머지는 받는다.
        if opened != 0 {
            tracing::debug!(code = opened, "일부 입력 장치를 열지 못함");
        }
        let rl = rl as usize;
        let t: Teardown = Box::new(move || {
            let m = mgr.as_CFTypeRef() as IOHIDManagerRef;
            // SAFETY: 같은 스레드에서 런루프를 떼고 닫은 뒤이므로 콜백이 더 불리지 않는다.
            unsafe {
                IOHIDManagerUnscheduleFromRunLoop(m, rl as CFRunLoopRef, kCFRunLoopDefaultMode);
                IOHIDManagerClose(m, 0);
                drop(mgr);
                drop(Box::from_raw(state));
            }
        });
        Ok(t)
    })
}

unsafe extern "C" fn on_value(ctx: *mut c_void, _r: i32, _s: *mut c_void, value: IOHIDValueRef) {
    if ctx.is_null() || value.is_null() {
        return;
    }
    // SAFETY: ctx는 spawn이 만든 Source이고 이 스레드만 쓴다. 값·요소·장치는 콜백 동안 유효하다.
    unsafe {
        let st = &mut *(ctx as *mut Source);
        let dev = IOHIDElementGetDevice(IOHIDValueGetElement(value));
        if dev.is_null() {
            return;
        }
        let key = *st.keys.entry(dev as usize).or_insert_with(|| device_key(&device_info(dev).id));
        st.last.store(key, Ordering::Release);
    }
}

unsafe extern "C" fn on_removed(ctx: *mut c_void, _r: i32, _s: *mut c_void, dev: IOHIDDeviceRef) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: on_value와 같다. 주소가 다시 쓰일 수 있으므로 지운다.
    let st = unsafe { &mut *(ctx as *mut Source) };
    if let Some(key) = st.keys.remove(&(dev as usize)) {
        let _ = st.last.compare_exchange(key, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
}
