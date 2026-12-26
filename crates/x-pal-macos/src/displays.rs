//! 디스플레이: CoreGraphics(전역 왼쪽 위 원점, 논리 좌표) + NSScreen.visibleFrame(작업 영역).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Once};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSArray, NSRect, NSString};
use parking_lot::Mutex;
use x_pal::{Capability, Display, DisplayId, Displays, Listener, PalError, PalResult, Rect};

use crate::ffi::*;

fn to_rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect::new(x.round() as i32, y.round() as i32, w.round() as i32, h.round() as i32)
}

/// NSScreen의 작업 영역(visibleFrame)을 디스플레이 ID별로, 왼쪽 위 원점으로 바꿔 돌려준다.
/// AppKit 화면 정보는 메인 스레드 소유지만 읽기는 다른 스레드에서도 동작한다 (확인 필요).
///
/// NSScreen은 메인 스레드 전용이라 그쪽에서 읽는다. 메인이 바쁘면 마지막으로 읽은 값을 쓴다.
fn work_areas() -> HashMap<u32, Rect> {
    static LAST: Mutex<Option<HashMap<u32, Rect>>> = Mutex::new(None);
    match crate::context::on_main_wait(read_work_areas) {
        Some(w) => {
            *LAST.lock() = Some(w.clone());
            w
        }
        None => LAST.lock().clone().unwrap_or_default(),
    }
}

fn read_work_areas() -> HashMap<u32, Rect> {
    autoreleasepool(|_| {
        let mut out = HashMap::new();
        // SAFETY: +[NSScreen screens]는 NSArray<NSScreen>를 돌려준다.
        let screens: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![class!(NSScreen), screens] };
        let Some(screens) = screens else { return out };
        let Some(first) = screens.firstObject() else { return out };
        // SAFETY: NSScreen.frame은 NSRect를 돌려준다.
        let primary: NSRect = unsafe { msg_send![&*first, frame] };
        let primary_h = primary.size.height;
        let key = NSString::from_str("NSScreenNumber");
        for s in screens.iter() {
            // SAFETY: NSScreen 메서드 호출. 반환 타입은 헤더와 같다.
            let (vf, desc): (NSRect, Option<Retained<AnyObject>>) =
                unsafe { (msg_send![&*s, visibleFrame], msg_send![&*s, deviceDescription]) };
            let Some(desc) = desc else { continue };
            // SAFETY: deviceDescription은 NSDictionary, NSScreenNumber 값은 NSNumber다.
            let num: Option<Retained<AnyObject>> = unsafe { msg_send![&*desc, objectForKey: &*key] };
            let Some(num) = num else { continue };
            // SAFETY: NSNumber.unsignedIntValue.
            let id: u32 = unsafe { msg_send![&*num, unsignedIntValue] };
            let top = primary_h - (vf.origin.y + vf.size.height);
            out.insert(id, to_rect(vf.origin.x, top, vf.size.width, vf.size.height));
        }
        out
    })
}

/// 재부팅과 포트 변경에도 같은 식별자. 저장한 배치와 구역 세트가 이 값으로 디스플레이를 찾는다.
/// UUID를 못 얻으면 CGDirectDisplayID를 쓴다.
pub(crate) fn stable_id(id: CGDirectDisplayID) -> String {
    use core_foundation::base::TCFType;
    use core_foundation::uuid::CFUUID;
    // SAFETY: Create 규칙이라 +1을 받거나 NULL이다.
    let u = unsafe { CGDisplayCreateUUIDFromDisplayID(id) };
    if u.is_null() {
        return id.to_string();
    }
    // SAFETY: 방금 받은 CFUUID의 소유권을 넘긴다.
    let u = unsafe { CFUUID::wrap_under_create_rule(u as *const _) };
    // SAFETY: 유효한 CFUUID. 바이트 값 복사다.
    let b = unsafe { core_foundation_sys::uuid::CFUUIDGetUUIDBytes(u.as_concrete_TypeRef()) };
    let b = [
        b.byte0, b.byte1, b.byte2, b.byte3, b.byte4, b.byte5, b.byte6, b.byte7, b.byte8, b.byte9, b.byte10, b.byte11,
        b.byte12, b.byte13, b.byte14, b.byte15,
    ];
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// [`stable_id`]의 반대 방향. 다른 프레임워크에 넘길 CGDirectDisplayID를 찾는다. 빠진 디스플레이면 `None`.
pub(crate) fn direct_id(id: &DisplayId) -> Option<CGDirectDisplayID> {
    let mut ids = [0u32; 32];
    let mut n = 0u32;
    // SAFETY: 버퍼 크기를 정확히 넘긴다.
    let r = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    let n = if r == 0 { n as usize } else { 0 };
    ids[..n].iter().copied().find(|d| stable_id(*d) == id.0)
}

/// 활성 디스플레이 가운데 가장 높은 주사율. 알 수 없으면 60.
fn max_refresh() -> f32 {
    let mut ids = [0u32; 32];
    let mut n = 0u32;
    // SAFETY: 버퍼 크기를 정확히 넘긴다.
    if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) } != 0 {
        return 60.0;
    }
    ids[..(n as usize).min(ids.len())].iter().fold(60.0, |best, &id| {
        // SAFETY: 방금 받은 활성 디스플레이. 모드는 Copy 규칙이라 해제한다.
        let hz = unsafe {
            let mode = CGDisplayCopyDisplayMode(id);
            if mode.is_null() {
                return best;
            }
            let hz = CGDisplayModeGetRefreshRate(mode);
            CGDisplayModeRelease(mode);
            hz
        };
        best.max(hz as f32)
    })
}

pub fn read_displays() -> PalResult<Vec<Display>> {
    let mut ids = [0u32; 32];
    let mut n = 0u32;
    // SAFETY: 버퍼 크기를 정확히 넘긴다.
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    if err != 0 {
        return Err(PalError::Os(format!("CGGetActiveDisplayList {err}")));
    }
    // SAFETY: 인자 없는 조회.
    let main = unsafe { CGMainDisplayID() };
    let work = work_areas();
    let mut out = Vec::new();
    for &id in &ids[..(n as usize).min(ids.len())] {
        // SAFETY: id는 방금 받은 활성 디스플레이. 모드는 Copy 규칙이라 해제한다.
        let (bounds, builtin, mirrors, scale) = unsafe {
            let b = CGDisplayBounds(id);
            let mode = CGDisplayCopyDisplayMode(id);
            let mut scale = 1.0f32;
            if !mode.is_null() {
                let pw = CGDisplayModeGetPixelWidth(mode);
                let w = CGDisplayModeGetWidth(mode);
                if w > 0 {
                    scale = pw as f32 / w as f32;
                }
                CGDisplayModeRelease(mode);
            }
            (b, CGDisplayIsBuiltin(id) != 0, CGDisplayMirrorsDisplay(id), scale)
        };
        if mirrors != 0 {
            continue; // 미러링 중인 보조 화면은 따로 세지 않는다.
        }
        let frame = to_rect(bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height);
        let work_area = work.get(&id).copied().filter(|w| frame.contains(w)).unwrap_or(frame);
        out.push(Display { id: DisplayId(stable_id(id)), frame, work_area, scale, primary: id == main, builtin });
    }
    out.sort_by_key(|d| !d.primary);
    Ok(out)
}

static LISTENERS: Mutex<Vec<Arc<Listener<()>>>> = Mutex::new(Vec::new());
static REGISTER: Once = Once::new();

unsafe extern "C" fn reconfigured(_display: CGDirectDisplayID, flags: u32, _user: *mut c_void) {
    if flags & kCGDisplayBeginConfigurationFlag != 0 {
        return;
    }
    let ls: Vec<_> = LISTENERS.lock().clone();
    for l in ls {
        l(());
    }
}

pub struct MacDisplays;

impl Displays for MacDisplays {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn displays(&self) -> PalResult<Vec<Display>> {
        read_displays()
    }

    fn identities(&self) -> PalResult<Vec<x_pal::DisplayIdentity>> {
        crate::context::display_identities()
    }

    fn mirrored(&self) -> PalResult<bool> {
        crate::context::mirrored()
    }
    fn refresh_hz(&self) -> f32 {
        max_refresh()
    }

    /// 콜백은 창 서버 연결이 있는 메인 런루프에서 온다 (확인 필요).
    fn watch(&self, listener: Listener<()>) {
        LISTENERS.lock().push(Arc::new(listener));
        REGISTER.call_once(|| {
            // SAFETY: 정적 함수를 콜백으로 등록한다. user-info는 쓰지 않는다.
            unsafe { CGDisplayRegisterReconfigurationCallback(reconfigured, std::ptr::null_mut()) };
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_least_one_sane_display() {
        let ds = MacDisplays.displays().unwrap();
        assert!(!ds.is_empty());
        let p = &ds[0];
        assert!(p.primary);
        assert!((24.0..=1000.0).contains(&MacDisplays.refresh_hz()));
        assert_eq!(ds, MacDisplays.displays().unwrap(), "식별자가 부를 때마다 같다");
        assert_eq!((p.frame.x, p.frame.y), (0, 0), "주 디스플레이는 원점에 있다");
        for d in &ds {
            assert!(d.frame.w > 0 && d.frame.h > 0);
            assert!(d.frame.contains(&d.work_area));
            assert!(d.scale >= 1.0);
            assert_eq!(d.id.0.len(), 32, "UUID 식별자: {}", d.id.0);
            assert_eq!(direct_id(&d.id).map(stable_id).as_deref(), Some(d.id.0.as_str()));
        }
    }
}
