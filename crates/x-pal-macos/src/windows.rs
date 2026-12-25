//! 창: AXUIElement (08 §5.1 창 제어).
//!
//! WindowId = (pid << 32) | CGWindowID. CGWindowID는 비공개 `_AXUIElementGetWindow`를
//! dlsym으로 찾아 쓰고, 없으면 pid별 일련번호(최상위 비트 1)를 쓴다.

use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::string::CFString;
use core_foundation_sys::base::{CFEqual, CFRelease, CFRetain};
use parking_lot::Mutex;
use x_pal::{
    Capability, Listener, PalError, PalResult, Permission, Rect, Remedy, WindowEvent, WindowId, WindowInfo, Windows,
};

use crate::cf;
use crate::ffi::*;
use crate::ws;

const AX_ERR_INVALID_ELEMENT: i32 = -25202;
const AX_ERR_CANNOT_COMPLETE: i32 = -25204;

/// 소유한(+1) AXUIElement.
pub struct AxElem(AXUIElementRef);

// SAFETY: AXUIElement는 CF 객체이며 AX API는 어느 스레드에서 불러도 된다.
unsafe impl Send for AxElem {}
// SAFETY: 위와 같다. 내부 가변 상태를 노출하지 않는다.
unsafe impl Sync for AxElem {}

impl AxElem {
    /// # Safety
    /// `r`은 유효한 AXUIElement이고 호출자가 +1 소유권을 넘긴다.
    unsafe fn from_owned(r: AXUIElementRef) -> Option<Self> {
        if r.is_null() { None } else { Some(Self(r)) }
    }

    /// 빌린 참조를 retain해서 감싼다.
    fn from_borrowed(r: AXUIElementRef) -> Option<Self> {
        if r.is_null() {
            return None;
        }
        // SAFETY: r은 유효한 CF 객체다. retain으로 소유권 하나를 얻는다.
        unsafe { CFRetain(r) };
        Some(Self(r))
    }

    fn app(pid: i32) -> Option<Self> {
        // SAFETY: Create 규칙이라 +1을 받는다.
        let el = unsafe { Self::from_owned(AXUIElementCreateApplication(pid))? };
        // SAFETY: 응답 없는 앱 때문에 오래 막히지 않도록 짧은 제한을 둔다.
        unsafe { AXUIElementSetMessagingTimeout(el.0, 0.5) };
        Some(el)
    }

    fn attr(&self, name: &str) -> Result<CFType, i32> {
        let key = CFString::new(name);
        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: 유효한 요소와 키, 출력 포인터. 결과는 Copy 규칙(+1).
        let err = unsafe { AXUIElementCopyAttributeValue(self.0, key.as_concrete_TypeRef(), &mut out) };
        if err != kAXErrorSuccess {
            return Err(err);
        }
        cf::owned(out).ok_or(AX_ERR_CANNOT_COMPLETE)
    }

    fn string(&self, name: &str) -> Option<String> {
        self.attr(name).ok().as_ref().and_then(cf::as_string)
    }

    fn bool(&self, name: &str) -> Option<bool> {
        self.attr(name).ok().as_ref().and_then(cf::as_bool)
    }

    fn value<T: Default>(&self, name: &str, ty: u32) -> Result<T, i32> {
        let v = self.attr(name)?;
        let mut out = T::default();
        // SAFETY: v는 AXValue여야 하며, 타입이 맞지 않으면 AXValueGetValue가 false를 돌려준다.
        let ok = unsafe { AXValueGetValue(v.as_CFTypeRef(), ty, &mut out as *mut T as *mut c_void) };
        if ok == 0 { Err(AX_ERR_CANNOT_COMPLETE) } else { Ok(out) }
    }

    fn settable(&self, name: &str) -> bool {
        let key = CFString::new(name);
        let mut s = 0u8;
        // SAFETY: 유효한 요소와 키, 출력 포인터.
        let err = unsafe { AXUIElementIsAttributeSettable(self.0, key.as_concrete_TypeRef(), &mut s) };
        err == kAXErrorSuccess && s != 0
    }

    fn set_value<T>(&self, name: &str, ty: u32, v: &T) -> Result<(), i32> {
        let key = CFString::new(name);
        // SAFETY: v는 ty에 맞는 C 구조체(CGPoint/CGSize). AXValueCreate는 +1을 돌려준다.
        unsafe {
            let val = AXValueCreate(ty, v as *const T as *const c_void);
            if val.is_null() {
                return Err(AX_ERR_CANNOT_COMPLETE);
            }
            let err = AXUIElementSetAttributeValue(self.0, key.as_concrete_TypeRef(), val);
            CFRelease(val);
            if err == kAXErrorSuccess { Ok(()) } else { Err(err) }
        }
    }

    fn set_cf(&self, name: &str, v: &CFType) -> Result<(), i32> {
        let key = CFString::new(name);
        // SAFETY: 유효한 요소, 키, 값.
        let err = unsafe { AXUIElementSetAttributeValue(self.0, key.as_concrete_TypeRef(), v.as_CFTypeRef()) };
        if err == kAXErrorSuccess { Ok(()) } else { Err(err) }
    }

    fn perform(&self, action: &str) -> Result<(), i32> {
        let key = CFString::new(action);
        // SAFETY: 유효한 요소와 동작 이름.
        let err = unsafe { AXUIElementPerformAction(self.0, key.as_concrete_TypeRef()) };
        if err == kAXErrorSuccess { Ok(()) } else { Err(err) }
    }

    fn pid(&self) -> Option<i32> {
        let mut pid = 0;
        // SAFETY: 유효한 요소와 출력 포인터.
        let err = unsafe { AXUIElementGetPid(self.0, &mut pid) };
        (err == kAXErrorSuccess).then_some(pid)
    }

    fn same(&self, o: &AxElem) -> bool {
        // SAFETY: 둘 다 유효한 CF 객체.
        unsafe { CFEqual(self.0, o.0) != 0 }
    }

    /// 창 배열 속성(AXWindows 등)을 요소 목록으로.
    fn elements(&self, name: &str) -> Vec<AxElem> {
        let Ok(v) = self.attr(name) else { return Vec::new() };
        let Some(arr) = v.downcast::<CFArray>() else { return Vec::new() };
        arr.iter().filter_map(|p| AxElem::from_borrowed(*p as AXUIElementRef)).collect()
    }
}

impl Clone for AxElem {
    fn clone(&self) -> Self {
        // SAFETY: 유효한 CF 객체를 retain한다.
        unsafe { CFRetain(self.0) };
        Self(self.0)
    }
}

impl Drop for AxElem {
    fn drop(&mut self) {
        // SAFETY: 우리가 가진 +1을 해제한다.
        unsafe { CFRelease(self.0) };
    }
}

type GetWindowFn = unsafe extern "C" fn(AXUIElementRef, *mut u32) -> i32;

fn get_window_fn() -> Option<GetWindowFn> {
    static F: OnceLock<Option<usize>> = OnceLock::new();
    let addr = *F.get_or_init(|| {
        let name = CString::new("_AXUIElementGetWindow").ok()?;
        // SAFETY: 전역 심볼 조회. 결과는 함수 주소 또는 NULL.
        let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        (!p.is_null()).then_some(p as usize)
    });
    // SAFETY: 주소는 `AXError _AXUIElementGetWindow(AXUIElementRef, CGWindowID*)` 심볼이다.
    addr.map(|a| unsafe { std::mem::transmute::<usize, GetWindowFn>(a) })
}

fn cg_window_id(el: &AxElem) -> Option<u32> {
    let f = get_window_fn()?;
    let mut wid = 0u32;
    // SAFETY: 유효한 요소와 출력 포인터.
    let err = unsafe { f(el.0, &mut wid) };
    (err == kAXErrorSuccess && wid != 0).then_some(wid)
}

fn trusted() -> bool {
    // SAFETY: 인자 없는 조회.
    unsafe { AXIsProcessTrusted() != 0 }
}

fn require_trusted() -> PalResult<()> {
    if trusted() {
        Ok(())
    } else {
        Err(PalError::Blocked {
            reason: x_i18n::LocalizedText::new("pal.windows.accessibility"),
            remedy: Remedy::GrantPermission(Permission::Accessibility),
        })
    }
}

fn map_ax(err: i32) -> PalError {
    match err {
        AX_ERR_INVALID_ELEMENT => PalError::NotFound,
        -25200 /* kAXErrorFailure */ | AX_ERR_CANNOT_COMPLETE => PalError::Timeout,
        e => PalError::Os(format!("AXError {e}")),
    }
}

#[derive(Default)]
pub struct MacWindows {
    map: Mutex<HashMap<u64, AxElem>>,
    next: AtomicU32,
    watching: std::sync::atomic::AtomicBool,
    listeners: std::sync::Arc<Mutex<Vec<Listener<WindowEvent>>>>,
}

impl MacWindows {
    pub fn new() -> Self {
        Self::default()
    }

    fn register(&self, pid: i32, el: &AxElem) -> WindowId {
        let hi = (pid as u32 as u64) << 32;
        let mut map = self.map.lock();
        let id = match cg_window_id(el) {
            Some(wid) => hi | wid as u64,
            None => {
                let existing = map.iter().find(|(k, v)| (*k >> 32) == hi >> 32 && v.same(el)).map(|(k, _)| *k);
                existing.unwrap_or_else(|| {
                    hi | 0x8000_0000 | (self.next.fetch_add(1, Ordering::Relaxed) & 0x7FFF_FFFF) as u64
                })
            }
        };
        map.insert(id, el.clone());
        WindowId(id)
    }

    fn lookup(&self, id: WindowId) -> PalResult<AxElem> {
        if let Some(el) = self.map.lock().get(&id.0) {
            return Ok(el.clone());
        }
        // 맵에 없으면 그 pid의 창을 다시 훑어 찾는다.
        let pid = (id.0 >> 32) as i32;
        let app = AxElem::app(pid).ok_or(PalError::NotFound)?;
        for w in app.elements("AXWindows") {
            if self.register(pid, &w) == id {
                return Ok(w);
            }
        }
        Err(PalError::NotFound)
    }

    fn info(&self, id: WindowId, el: &AxElem, pid: i32, app_id: Option<String>) -> PalResult<WindowInfo> {
        let pos: CGPoint = el.value("AXPosition", kAXValueCGPointType).map_err(map_ax)?;
        let size: CGSize = el.value("AXSize", kAXValueCGSizeType).map_err(map_ax)?;
        let role = el.string("AXRole").unwrap_or_default();
        let subrole = el.string("AXSubrole").unwrap_or_default();
        let is_dialog =
            role == "AXSheet" || matches!(subrole.as_str(), "AXDialog" | "AXSystemDialog" | "AXSystemFloatingWindow");
        Ok(WindowInfo {
            id,
            app_id: app_id.or_else(|| ws::bundle_id_for_pid(pid)).unwrap_or_else(|| pid.to_string()),
            pid,
            frame: Rect::new(
                pos.x.round() as i32,
                pos.y.round() as i32,
                size.width.round() as i32,
                size.height.round() as i32,
            ),
            fullscreen: el.bool("AXFullScreen").unwrap_or(false),
            movable: el.settable("AXPosition"),
            resizable: el.settable("AXSize"),
            is_dialog,
            title: el.string("AXTitle"),
        })
    }
}

impl Windows for MacWindows {
    fn capabilities(&self) -> Capability {
        if trusted() {
            Capability::available()
        } else {
            Capability::blocked("pal.windows.accessibility", Remedy::GrantPermission(Permission::Accessibility))
        }
    }

    fn focused(&self) -> PalResult<Option<WindowInfo>> {
        require_trusted()?;
        let Some(front) = ws::frontmost() else { return Ok(None) };
        let Some(app) = AxElem::app(front.pid) else { return Ok(None) };
        let win = match app.attr("AXFocusedWindow") {
            Ok(v) => AxElem::from_borrowed(v.as_CFTypeRef()),
            Err(_) => None,
        };
        let Some(win) = win else { return Ok(None) };
        let id = self.register(front.pid, &win);
        self.info(id, &win, front.pid, front.bundle_id).map(Some)
    }

    fn get(&self, id: WindowId) -> PalResult<WindowInfo> {
        require_trusted()?;
        let el = self.lookup(id)?;
        let pid = el.pid().unwrap_or((id.0 >> 32) as i32);
        match self.info(id, &el, pid, None) {
            Err(PalError::NotFound) => {
                self.map.lock().remove(&id.0);
                Err(PalError::NotFound)
            }
            r => r,
        }
    }

    fn list(&self) -> PalResult<Vec<WindowInfo>> {
        require_trusted()?;
        let mut out = Vec::new();
        let mut seen = Vec::new();
        for app in ws::running_apps().into_iter().filter(|a| a.regular) {
            let Some(ax) = AxElem::app(app.pid) else { continue };
            for w in ax.elements("AXWindows") {
                let id = self.register(app.pid, &w);
                seen.push(id.0);
                if let Ok(info) = self.info(id, &w, app.pid, app.bundle_id.clone()) {
                    out.push(info);
                }
            }
        }
        // 닫힌 창의 요소를 정리한다.
        self.map.lock().retain(|k, _| seen.contains(k));
        Ok(out)
    }

    fn set_frame(&self, id: WindowId, frame: Rect) -> PalResult<()> {
        require_trusted()?;
        let el = self.lookup(id)?;
        if !el.settable("AXPosition") && !el.settable("AXSize") {
            return Err(PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.windows.not_movable") });
        }
        let size = CGSize { width: frame.w as f64, height: frame.h as f64 };
        let pos = CGPoint { x: frame.x as f64, y: frame.y as f64 };
        // 크기 → 위치 → 크기: 화면 경계 때문에 첫 크기 변경이 잘리는 경우를 보정한다.
        let _ = el.set_value("AXSize", kAXValueCGSizeType, &size);
        el.set_value("AXPosition", kAXValueCGPointType, &pos).map_err(map_ax)?;
        let _ = el.set_value("AXSize", kAXValueCGSizeType, &size);
        Ok(())
    }

    fn focus(&self, id: WindowId) -> PalResult<()> {
        require_trusted()?;
        let el = self.lookup(id)?;
        let _ = el.set_cf("AXMain", &CFBoolean::true_value().as_CFType());
        el.perform("AXRaise").map_err(map_ax)?;
        let pid = el.pid().unwrap_or((id.0 >> 32) as i32);
        ws::activate_pid(pid);
        Ok(())
    }

    fn watch(&self, listener: Listener<WindowEvent>) {
        self.listeners.lock().push(listener);
        if self.watching.swap(true, Ordering::AcqRel) {
            return;
        }
        let ls = self.listeners.clone();
        // AXObserver 기반 창 단위 알림은 아직 없다(TODO). 활성 앱 변화만 알린다.
        ws::observe_workspace("NSWorkspaceDidActivateApplicationNotification", move |n| {
            if let Some(bid) = ws::notification_bundle_id(n) {
                for l in ls.lock().iter() {
                    l(WindowEvent::AppActivated(bid.clone()));
                }
            }
        });
    }
}

/// 창 안 UI 요소의 사각형 (FR-CAP-012). 응답이 늦은 앱에서는 읽은 데까지만 돌려준다.
pub fn ax_element_frames(pid: i32, window: Rect) -> PalResult<Vec<Rect>> {
    const MAX: usize = 400;
    const BUDGET: std::time::Duration = std::time::Duration::from_millis(400);
    require_trusted()?;
    let frame = |e: &AxElem| -> Option<Rect> {
        let p: CGPoint = e.value("AXPosition", kAXValueCGPointType).ok()?;
        let s: CGSize = e.value("AXSize", kAXValueCGSizeType).ok()?;
        Some(Rect::new(p.x.round() as i32, p.y.round() as i32, s.width.round() as i32, s.height.round() as i32))
    };
    let app = AxElem::app(pid).ok_or(PalError::NotFound)?;
    let win = app.elements("AXWindows").into_iter().find(|w| frame(w) == Some(window)).ok_or(PalError::NotFound)?;
    let start = std::time::Instant::now();
    let mut queue = std::collections::VecDeque::from([win]);
    let mut out: Vec<Rect> = Vec::new();
    while let Some(e) = queue.pop_front() {
        if out.len() >= MAX || start.elapsed() > BUDGET {
            break;
        }
        for c in e.elements("AXChildren") {
            if let Some(r) = frame(&c).filter(|r| r.w >= 8 && r.h >= 8 && *r != window && !out.contains(r)) {
                out.push(r);
            }
            queue.push_back(c);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_without_permission_do_not_crash() {
        let w = MacWindows::new();
        let cap = w.capabilities();
        if !trusted() {
            assert!(matches!(cap, Capability::Blocked { .. }));
            assert!(w.focused().is_err());
        }
    }
}
