//! 시스템 설정의 "충전 한도"가 쓰는 PowerUI.framework의 클라이언트 (ADR-012 개정, FR-PWR-070).
//!
//! 비공개 프레임워크라 ADR-011의 조건을 따른다. 이 파일 밖에서는 존재를 모르고, 호환 표가 허용한 OS에서만 쓰며,
//! 클래스나 메서드가 없으면 조용히 물러난다. 관리자 권한도 SMC도 쓰지 않는다. OS가 스스로 내놓은 값만 받는다.

use std::sync::OnceLock;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{ClassType, msg_send, sel};
use objc2_foundation::{NSArray, NSError, NSNumber, NSObject, NSString};
use x_pal::{PalError, PalResult};

const PATH: &std::ffi::CStr = c"/System/Library/PrivateFrameworks/PowerUI.framework/PowerUI";
const CLIENT: &str = "dev.x.agent";

fn class() -> Option<&'static AnyClass> {
    static C: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    *C.get_or_init(|| {
        // SAFETY: 시스템 프레임워크를 이름으로 연다. 없으면 NULL이고 그대로 물러난다. 닫지 않는다.
        if unsafe { libc::dlopen(PATH.as_ptr(), libc::RTLD_LAZY) }.is_null() {
            return None;
        }
        let c = AnyClass::get(c"PowerUISmartChargeClient")?;
        // 쓰는 메서드가 하나라도 없으면 쓰지 않는다.
        let all = [
            sel!(initWithClientName:),
            sel!(isMCLSupported),
            sel!(availableChargeLimitsWithError:),
            sel!(isMCLCurrentlyEnabled:),
            sel!(getMCLLimitWithError:),
            sel!(setMCLLimit:error:),
            sel!(enableMCL:),
            sel!(disableMCL:),
        ];
        all.into_iter().all(|s| c.instance_method(s).is_some()).then_some(c)
    })
}

/// 부를 때마다 새로 만든다. 연결은 객체와 함께 끊긴다.
fn with<R>(f: impl FnOnce(&AnyObject) -> PalResult<R>) -> PalResult<R> {
    let c = class().ok_or_else(|| PalError::unsupported("pal.charge.unavailable"))?;
    debug_assert!(!std::ptr::eq(c, NSObject::class()));
    autoreleasepool(|_| {
        // SAFETY: 위에서 확인한 클래스의 지정 초기화 메서드다.
        let o: Option<Retained<AnyObject>> = unsafe {
            let a: objc2::rc::Allocated<AnyObject> = msg_send![c, alloc];
            msg_send![a, initWithClientName: &*NSString::from_str(CLIENT)]
        };
        f(&*o.ok_or_else(|| PalError::Os("PowerUI".into()))?)
    })
}

fn failed(e: *mut NSError) -> PalError {
    // SAFETY: 메서드가 채운 NSError이거나 NULL이다.
    PalError::Os(format!("PowerUI {}", unsafe { e.as_ref() }.map_or(0, |e| e.code())))
}

/// 이 기기에서 고를 수 있는 상한. 지원하지 않으면 빈 목록이다.
pub fn limits() -> Vec<u8> {
    with(|o| {
        // SAFETY: 시그니처는 `B@:`와 `@@:^@`이다 (런타임의 메서드 인코딩으로 확인했다).
        unsafe {
            let on: Bool = msg_send![o, isMCLSupported];
            if !on.as_bool() {
                return Ok(Vec::new());
            }
            let mut e: *mut NSError = std::ptr::null_mut();
            let v: Option<Retained<NSArray<NSNumber>>> = msg_send![o, availableChargeLimitsWithError: &mut e];
            let v = v.ok_or_else(|| failed(e))?;
            Ok(v.iter().filter_map(|n| u8::try_from(n.as_i64()).ok()).filter(|n| (50..=100).contains(n)).collect())
        }
    })
    .unwrap_or_default()
}

/// 지금 걸린 상한. 꺼져 있으면 100이다.
pub fn limit() -> PalResult<u8> {
    with(|o| {
        let mut e: *mut NSError = std::ptr::null_mut();
        // SAFETY: 시그니처는 `Q@:^@`와 `C@:^@`이다.
        unsafe {
            let on: usize = msg_send![o, isMCLCurrentlyEnabled: &mut e];
            if !e.is_null() {
                return Err(failed(e));
            }
            if on != 1 {
                return Ok(100);
            }
            let v: u8 = msg_send![o, getMCLLimitWithError: &mut e];
            if e.is_null() && (1..=100).contains(&v) { Ok(v) } else { Err(failed(e)) }
        }
    })
}

/// 상한을 바꾼다. 100은 상한을 끄는 것이다. OS가 내놓은 값만 받는다.
pub fn set(percent: u8) -> PalResult<()> {
    if !limits().contains(&percent) {
        return Err(PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.charge.value_not_supported") });
    }
    with(|o| {
        let mut e: *mut NSError = std::ptr::null_mut();
        // SAFETY: 시그니처는 `B@:^@`와 `B@:C^@`이다.
        unsafe {
            let ok: Bool = if percent == 100 {
                msg_send![o, disableMCL: &mut e]
            } else {
                let on: Bool = msg_send![o, enableMCL: &mut e];
                if on.as_bool() { msg_send![o, setMCLLimit: percent, error: &mut e] } else { on }
            };
            if ok.as_bool() { Ok(()) } else { Err(failed(e)) }
        }
    })
}

#[cfg(test)]
mod tests {
    /// 읽기만 한다. `set`은 어떤 시험에서도 부르지 않는다.
    #[test]
    fn fr_pwr_070_native_limit_reads_are_sane() {
        let l = super::limits();
        assert!(l.is_empty() || l.contains(&100), "{l:?}");
        if !l.is_empty() {
            assert!((1..=100).contains(&super::limit().unwrap()));
        }
    }
}
