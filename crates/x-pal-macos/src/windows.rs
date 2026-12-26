//! 창: AXUIElement (08 §5.1 창 제어).
//!
//! WindowId = (pid << 32) | CGWindowID. CGWindowID는 비공개 `_AXUIElementGetWindow`를
//! dlsym으로 찾아 쓰고, 없으면 pid별 일련번호(최상위 비트 1)를 쓴다.

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, c_void};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::string::CFString;
use core_foundation_sys::base::{CFEqual, CFRelease, CFRetain};
use core_foundation_sys::preferences::{CFPreferencesAppSynchronize, CFPreferencesCopyAppValue};
use core_foundation_sys::runloop::{
    CFRunLoopAddSource, CFRunLoopSourceInvalidate, CFRunLoopWakeUp, kCFRunLoopCommonModes,
};
use parking_lot::Mutex;
use x_pal::{
    Capability, EdgeTiling, FrameOrder, Listener, PalError, PalResult, Permission, Point, Rect, Remedy, WindowEvent,
    WindowId, WindowInfo, Windows,
};

use crate::cf;
use crate::ffi::*;
use crate::ws;

const AX_ERR_INVALID_ELEMENT: i32 = -25202;
const AX_ERR_CANNOT_COMPLETE: i32 = -25204;
/// 이 대상 앱에 접근성 요청을 보낼 수 없다 (27.3부터 앱마다 다를 수 있다).
const AX_ERR_API_DISABLED: i32 = -25211;

/// 목록을 만들 때 앱 하나를 기다리는 시간(초). 창 모듈의 요청당 시한 500 ms보다 짧아야 한다.
const LIST_TIMEOUT_S: f32 = 0.2;
/// 창 하나에 묻거나 쓰는 시간(초).
const WINDOW_TIMEOUT_S: f32 = 0.5;

/// 항목마다 스레드 하나로 동시에 묻고 순서대로 모은다.
fn ask_each<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> Vec<R> + Sync) -> Vec<Vec<R>> {
    std::thread::scope(|s| {
        let f = &f;
        let all: Vec<_> = items.iter().map(|i| s.spawn(move || f(i))).collect();
        all.into_iter().map(|h| h.join().unwrap_or_default()).collect()
    })
}

/// 실행됐다고 알려졌지만 아직 붙지 못한 앱. 그사이 온 활성화 알림이 먼저 붙어도
/// 이미 열린 창을 새 창으로 알린다 (FR-WIN-065).
#[derive(Default)]
struct Launched(HashSet<i32>);

impl Launched {
    fn note(&mut self, pid: i32, launched: bool) {
        if launched {
            self.0.insert(pid);
        }
    }
    /// 붙었거나 포기했다. 새로 뜬 앱이었으면 참.
    fn take(&mut self, pid: i32) -> bool {
        self.0.remove(&pid)
    }
}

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

    pub(crate) fn app(pid: i32) -> Option<Self> {
        // SAFETY: Create 규칙이라 +1을 받는다.
        let el = unsafe { Self::from_owned(AXUIElementCreateApplication(pid))? };
        // SAFETY: 응답 없는 앱 때문에 오래 막히지 않도록 짧은 제한을 둔다.
        unsafe { AXUIElementSetMessagingTimeout(el.0, 0.5) };
        Some(el)
    }

    /// 이 요소에 묻는 시간 제한(초).
    pub(crate) fn set_timeout(&self, seconds: f32) {
        // SAFETY: 유효한 요소.
        unsafe { AXUIElementSetMessagingTimeout(self.0, seconds) };
    }

    /// 요소 하나를 담은 속성. 다른 타입이면 `None`.
    pub(crate) fn element(&self, name: &str) -> Option<AxElem> {
        let v = self.attr(name).ok()?;
        // SAFETY: 인자 없는 타입 조회.
        (v.type_of() == unsafe { AXUIElementGetTypeID() }).then(|| AxElem::from_borrowed(v.as_CFTypeRef()))?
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

    pub(crate) fn string(&self, name: &str) -> Option<String> {
        self.attr(name).ok().as_ref().and_then(cf::as_string)
    }

    fn bool(&self, name: &str) -> Option<bool> {
        self.attr(name).ok().as_ref().and_then(cf::as_bool)
    }

    pub(crate) fn value<T: Default>(&self, name: &str, ty: u32) -> Result<T, i32> {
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

    pub(crate) fn perform(&self, action: &str) -> Result<(), i32> {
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
    pub(crate) fn elements(&self, name: &str) -> Vec<AxElem> {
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
        AX_ERR_API_DISABLED => PalError::Blocked {
            reason: x_i18n::LocalizedText::new(x_pal::app_control::NOT_ALLOWED),
            remedy: Remedy::GrantPermission(Permission::Accessibility),
        },
        e => PalError::Os(format!("AXError {e}")),
    }
}

/// 창 식별자와 요소의 대응.
#[derive(Default)]
struct Registry {
    map: Mutex<HashMap<u64, AxElem>>,
    next: AtomicU32,
}

#[derive(Default)]
pub struct MacWindows {
    reg: Arc<Registry>,
    observer: OnceLock<Arc<Observer>>,
}

impl MacWindows {
    pub fn new() -> Self {
        Self::default()
    }

    fn register(&self, pid: i32, el: &AxElem) -> WindowId {
        self.reg.register(pid, el)
    }
}

impl Registry {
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
}

impl MacWindows {
    fn lookup(&self, id: WindowId) -> PalResult<AxElem> {
        if let Some(el) = self.reg.map.lock().get(&id.0) {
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
            Err(AX_ERR_API_DISABLED) => return Err(map_ax(AX_ERR_API_DISABLED)),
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
                self.reg.map.lock().remove(&id.0);
                Err(PalError::NotFound)
            }
            r => r,
        }
    }

    fn list(&self) -> PalResult<Vec<WindowInfo>> {
        require_trusted()?;
        let apps: Vec<_> = ws::running_apps().into_iter().filter(|a| a.regular).collect();
        // 앱마다 따로 묻는다. 응답 없는 앱이 있어도 그 앱의 창만 빠진다.
        let found = ask_each(&apps, |app| {
            let Some(ax) = AxElem::app(app.pid) else { return Vec::new() };
            ax.set_timeout(LIST_TIMEOUT_S);
            let mut v = Vec::new();
            for w in ax.elements("AXWindows") {
                w.set_timeout(LIST_TIMEOUT_S);
                let id = self.register(app.pid, &w);
                v.push((id.0, self.info(id, &w, app.pid, app.bundle_id.clone())));
                w.set_timeout(WINDOW_TIMEOUT_S);
                if matches!(v.last(), Some((_, Err(PalError::Timeout)))) {
                    break;
                }
            }
            v
        });
        let mut out = Vec::new();
        let mut seen = Vec::new();
        for (id, info) in found.into_iter().flatten() {
            seen.push(id);
            out.extend(info.ok());
        }
        // 닫힌 창의 요소를 정리한다.
        self.reg.map.lock().retain(|k, _| seen.contains(k));
        Ok(out)
    }

    fn set_frame(&self, id: WindowId, frame: Rect) -> PalResult<()> {
        self.set_frame_ordered(id, frame, FrameOrder::PositionFirst)
    }

    fn set_frame_ordered(&self, id: WindowId, frame: Rect, order: FrameOrder) -> PalResult<()> {
        require_trusted()?;
        let el = self.lookup(id)?;
        // 응답 없는 앱에 보낸 쓰기는 앱이 깨어난 뒤에 적용된다. 실패로 알린 창이 뒤늦게 움직이지 않게 먼저 묻는다.
        el.set_timeout(LIST_TIMEOUT_S);
        let alive = el.attr("AXPosition").map_err(map_ax);
        el.set_timeout(WINDOW_TIMEOUT_S);
        alive?;
        if !el.settable("AXPosition") && !el.settable("AXSize") {
            return Err(PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.windows.not_movable") });
        }
        let size = CGSize { width: frame.w as f64, height: frame.h as f64 };
        let pos = CGPoint { x: frame.x as f64, y: frame.y as f64 };
        // 크기 → 위치 → 크기: 화면 경계 때문에 첫 크기 변경이 잘리는 경우를 보정한다.
        let _ = el.set_value("AXSize", kAXValueCGSizeType, &size);
        el.set_value("AXPosition", kAXValueCGPointType, &pos).map_err(map_ax)?;
        if order == FrameOrder::PositionFirst {
            let _ = el.set_value("AXSize", kAXValueCGSizeType, &size);
        }
        Ok(())
    }

    /// 창 서버의 앞뒤 순서로 찾는다. 대상 앱의 응답을 기다리지 않는다.
    fn window_at(&self, p: Point) -> PalResult<Option<WindowInfo>> {
        require_trusted()?;
        let hit = cg_windows(kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements)
            .into_iter()
            .find(|w| w.layer == 0 && w.frame.contains_point(p));
        let Some(w) = hit else { return Ok(None) };
        match self.get(WindowId(((w.pid as u32 as u64) << 32) | w.number as u64)) {
            Ok(i) => Ok(Some(i)),
            // 접근성으로 내놓지 않는 창(도구 막대 등)은 배치 대상이 아니다.
            Err(PalError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn front_to_back(&self) -> PalResult<Option<Vec<WindowId>>> {
        let on = cg_windows(kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements);
        let id = |pid: i32, number: u32| WindowId(((pid as u32 as u64) << 32) | u64::from(number));
        Ok(Some(on.iter().filter(|w| w.layer == 0).map(|w| id(w.pid, w.number)).collect()))
    }

    fn is_visible(&self, id: WindowId) -> PalResult<bool> {
        let low = id.0 as u32;
        if low & 0x8000_0000 != 0 {
            // 창 번호를 모르는 창은 최소화 여부만 안다.
            require_trusted()?;
            return Ok(!self.lookup(id)?.bool("AXMinimized").unwrap_or(false));
        }
        Ok(cg_windows(kCGWindowListOptionOnScreenOnly).iter().any(|w| w.number == low))
    }

    /// 창 서버에는 있지만 접근성 목록에 없는 창. AX는 현재 Space의 창과 최소화한 창만 내놓는다.
    /// 보이지 않는 보조 창을 세지 않도록 아주 작은 창은 뺀다.
    fn has_windows_elsewhere(&self, app_id: &str) -> PalResult<bool> {
        require_trusted()?;
        let pids: Vec<i32> =
            ws::running_apps().into_iter().filter(|a| a.bundle_id.as_deref() == Some(app_id)).map(|a| a.pid).collect();
        if pids.is_empty() {
            return Ok(false);
        }
        let known: Vec<u32> = pids
            .iter()
            .filter_map(|p| AxElem::app(*p))
            .flat_map(|a| a.elements("AXWindows"))
            .filter_map(|w| cg_window_id(&w))
            .collect();
        Ok(cg_windows(kCGWindowListOptionAll).iter().any(|w| {
            pids.contains(&w.pid)
                && w.layer == 0
                && !w.onscreen
                && w.frame.w >= 200
                && w.frame.h >= 100
                && !known.contains(&w.number)
        }))
    }

    /// "창을 화면 가장자리로 끌어 타일로 정렬"과 위 변의 설정. macOS 15부터 있다.
    /// 값이 없을 때의 기본값은 문서에서 확인하지 못했다. 미리보기가 겹치지 않는 쪽으로 켜진 것으로 본다
    /// (FR-WIN-039). 사용자가 끄면 값이 기록되므로 그때부터는 읽은 값을 쓴다.
    fn edge_tiling(&self) -> PalResult<EdgeTiling> {
        if objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion().majorVersion < 15 {
            return Ok(EdgeTiling { enabled: Some(false), settings_url: None });
        }
        let on = |key: &str| {
            let key = CFString::new(key);
            let app = CFString::new("com.apple.WindowManager");
            // SAFETY: 살아 있는 CFString 둘. 결과는 Copy 규칙(+1)이거나 NULL이다.
            let v = unsafe {
                CFPreferencesAppSynchronize(app.as_concrete_TypeRef());
                CFPreferencesCopyAppValue(key.as_concrete_TypeRef(), app.as_concrete_TypeRef())
            };
            match cf::owned(v) {
                None => Some(true),
                Some(v) => cf::as_bool(&v),
            }
        };
        let enabled = match (on("EnableTilingByEdgeDrag"), on("EnableTopTilingByEdgeDrag")) {
            (Some(a), Some(b)) => Some(a || b),
            _ => None,
        };
        let url = "x-apple.systempreferences:com.apple.Desktop-Settings.extension";
        Ok(EdgeTiling { enabled, settings_url: Some(url.into()) })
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

    fn close(&self, id: WindowId) -> PalResult<()> {
        require_trusted()?;
        let button = self.lookup(id)?.element("AXCloseButton").ok_or(PalError::NotFound)?;
        button.perform("AXPress").map_err(map_ax)
    }

    fn minimize(&self, id: WindowId) -> PalResult<()> {
        require_trusted()?;
        self.lookup(id)?.set_cf("AXMinimized", &CFBoolean::true_value().as_CFType()).map_err(map_ax)
    }

    /// 접근성 권한이 없어도 알 수 있다.
    fn frontmost_app(&self) -> PalResult<Option<String>> {
        Ok(ws::frontmost().and_then(|a| a.bundle_id))
    }

    fn watch(&self, listener: Listener<WindowEvent>) {
        self.observer.get_or_init(|| Observer::start(self.reg.clone())).listeners.lock().push(Arc::from(listener));
    }
}

/// 창 서버가 아는 창 한 줄. 제목은 읽지 않는다.
struct CgWindow {
    number: u32,
    pid: i32,
    layer: i64,
    frame: Rect,
    onscreen: bool,
}

/// 앞에서 뒤 순서.
fn cg_windows(option: u32) -> Vec<CgWindow> {
    // SAFETY: Copy 규칙이라 +1이거나 NULL이다.
    let Some(list) = cf::owned(unsafe { CGWindowListCopyWindowInfo(option, 0) } as *const c_void) else {
        return Vec::new();
    };
    let Some(list) = list.downcast::<CFArray>() else { return Vec::new() };
    list.iter()
        .filter_map(|p| {
            let d = *p as CFDictionaryRef;
            let b = cf::dict_get(d, "kCGWindowBounds")?;
            let b = cf::as_dict_ref(&b)?;
            let v = |k: &str| cf::dict_get(b, k).as_ref().and_then(cf::as_f64).map(|x| x.round() as i32);
            Some(CgWindow {
                number: cf::dict_i64(d, "kCGWindowNumber")? as u32,
                pid: cf::dict_i64(d, "kCGWindowOwnerPID")? as i32,
                layer: cf::dict_i64(d, "kCGWindowLayer")?,
                frame: Rect::new(v("X")?, v("Y")?, v("Width")?, v("Height")?),
                onscreen: cf::dict_bool(d, "kCGWindowIsOnscreen").unwrap_or(false),
            })
        })
        .collect()
}

// ───────────────────────────── 창 이벤트 (AXObserver) ─────────────────────────────

/// 앱 요소에 걸면 그 앱의 모든 창에 대해 온다.
const APP_NOTIFICATIONS: [&str; 4] = ["AXWindowCreated", "AXWindowMoved", "AXWindowResized", "AXFocusedWindowChanged"];
/// 창 요소마다 걸어야 한다.
const DESTROYED: &str = "AXUIElementDestroyed";

enum Task {
    /// 앱을 관찰한다. `launched`면 이미 열린 창도 새 창으로 알린다.
    Attach {
        pid: i32,
        launched: bool,
        tries: u8,
    },
    Detach(i32),
    /// 새 창의 닫힘을 지켜본다.
    Window {
        pid: i32,
        el: AxElem,
        id: WindowId,
    },
}

/// 소유한(+1) AXObserver.
struct ObserverRef(AXObserverRef);
// SAFETY: 만든 뒤에는 AXObserverAddNotification과 해제에만 쓰고, 둘 다 붙이기 스레드에서만 한다.
unsafe impl Send for ObserverRef {}

impl Drop for ObserverRef {
    fn drop(&mut self) {
        // SAFETY: 런루프 소스를 무효화한 뒤 우리 몫의 참조를 놓는다. 그 뒤로 콜백이 오지 않는다.
        unsafe {
            CFRunLoopSourceInvalidate(AXObserverGetRunLoopSource(self.0));
            CFRelease(self.0);
        }
    }
}

/// 앱마다 AXObserver를 하나씩 둔다. 콜백은 전용 런루프 스레드에서 오고, 대상 앱의 응답을 기다릴 수 있는
/// 붙이기는 다른 스레드에서 한다. 프로세스 수명 동안 산다.
struct Observer {
    reg: Arc<Registry>,
    listeners: Mutex<Vec<Arc<Listener<WindowEvent>>>>,
    /// 닫힘을 지켜보는 창. 닫힌 요소는 비교만 할 수 있다.
    open: Mutex<Vec<(WindowId, AxElem)>>,
    tasks: Mutex<mpsc::Sender<Task>>,
}

impl Observer {
    fn start(reg: Arc<Registry>) -> Arc<Self> {
        let (tx, rx) = mpsc::channel();
        let me = Arc::new(Self { reg, listeners: Mutex::default(), open: Mutex::default(), tasks: Mutex::new(tx) });
        let (rl_tx, rl_rx) = mpsc::channel::<usize>();
        crate::runloop::spawn_forever("x-ax-events", move |rl| {
            let _ = rl_tx.send(rl as usize);
            Ok(Box::new(|| {}))
        });
        let o = me.clone();
        let spawned = std::thread::Builder::new().name("x-ax-attach".into()).spawn(move || {
            if let Ok(rl) = rl_rx.recv() {
                o.attach_loop(rl as CFRunLoopRef, rx);
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "창 이벤트 스레드를 띄우지 못함");
        }
        for a in ws::running_apps().into_iter().filter(|a| a.regular) {
            me.task(Task::Attach { pid: a.pid, launched: false, tries: 0 });
        }
        let o = me.clone();
        ws::observe_workspace("NSWorkspaceDidLaunchApplicationNotification", move |n| {
            if let Some(a) = ws::notification_app(n).filter(|a| a.regular) {
                o.task(Task::Attach { pid: a.pid, launched: true, tries: 0 });
            }
        });
        let o = me.clone();
        ws::observe_workspace("NSWorkspaceDidTerminateApplicationNotification", move |n| {
            if let Some(a) = ws::notification_app(n) {
                o.task(Task::Detach(a.pid));
            }
        });
        let o = me.clone();
        ws::observe_workspace("NSWorkspaceDidActivateApplicationNotification", move |n| {
            let Some(a) = ws::notification_app(n) else { return };
            // 권한이 나중에 허용됐거나 앞서 실패한 앱은 여기서 다시 붙는다.
            o.task(Task::Attach { pid: a.pid, launched: false, tries: 0 });
            if let Some(b) = a.bundle_id {
                o.emit(WindowEvent::AppActivated(b));
            }
        });
        // 전체 화면은 공간이 바뀌며 들고 난다. 앱은 그대로여도 활성 창의 상태가 달라졌음을 알린다.
        let o = me.clone();
        ws::observe_workspace("NSWorkspaceActiveSpaceDidChangeNotification", move |_| {
            if let Some(id) = ws::frontmost().and_then(|a| a.bundle_id) {
                o.emit(WindowEvent::AppActivated(id));
            }
        });
        me
    }

    fn task(&self, t: Task) {
        let _ = self.tasks.lock().send(t);
    }

    fn emit(&self, ev: WindowEvent) {
        // 듣는 쪽이 다시 구독할 수 있으므로 락을 놓고 부른다.
        let ls = self.listeners.lock().clone();
        for l in ls {
            l(ev.clone());
        }
    }

    fn attach_loop(self: Arc<Self>, rl: CFRunLoopRef, rx: mpsc::Receiver<Task>) {
        let me = std::process::id() as i32;
        let mut apps: HashMap<i32, ObserverRef> = HashMap::new();
        let mut retrying: HashSet<i32> = HashSet::new();
        let mut fresh = Launched::default();
        while let Ok(t) = rx.recv() {
            match t {
                Task::Attach { pid, .. } if pid == me || apps.contains_key(&pid) => {}
                Task::Attach { pid, launched, tries } => {
                    if tries > 0 {
                        retrying.remove(&pid);
                    }
                    fresh.note(pid, launched);
                    if !trusted() {
                        fresh.take(pid);
                        continue;
                    }
                    if let Some(obs) = self.attach(rl, pid) {
                        apps.insert(pid, obs);
                        self.adopt(pid, fresh.take(pid), &apps);
                    } else if tries < 5 && retrying.insert(pid) {
                        // 막 뜬 앱은 접근성 서버가 준비되기 전일 수 있다. 몇 번만 다시 시도한다.
                        let o = self.clone();
                        let _ = std::thread::Builder::new().name("x-ax-retry".into()).spawn(move || {
                            std::thread::sleep(std::time::Duration::from_millis(300 << tries));
                            o.task(Task::Attach { pid, launched, tries: tries + 1 });
                        });
                    } else if !retrying.contains(&pid) {
                        fresh.take(pid);
                    }
                }
                Task::Detach(pid) => {
                    apps.remove(&pid);
                    fresh.take(pid);
                    let gone: Vec<WindowId> = {
                        let mut open = self.open.lock();
                        let gone =
                            open.iter().filter(|(id, _)| (id.0 >> 32) as i32 == pid).map(|(id, _)| *id).collect();
                        open.retain(|(id, _)| (id.0 >> 32) as i32 != pid);
                        gone
                    };
                    for id in gone {
                        self.emit(WindowEvent::Closed(id));
                    }
                }
                Task::Window { pid, el, id } => {
                    if let Some(obs) = apps.get(&pid) {
                        self.watch_close(obs, &el, id);
                    }
                }
            }
        }
    }

    fn attach(&self, rl: CFRunLoopRef, pid: i32) -> Option<ObserverRef> {
        let app = AxElem::app(pid)?;
        let mut obs: AXObserverRef = std::ptr::null_mut();
        // SAFETY: 정적 콜백과 출력 포인터. 성공하면 +1을 받는다.
        if unsafe { AXObserverCreate(pid, ax_event, &mut obs) } != kAXErrorSuccess || obs.is_null() {
            return None;
        }
        let obs = ObserverRef(obs);
        let mut any = false;
        for n in APP_NOTIFICATIONS {
            any |= self.add(&obs, &app, n);
        }
        // SAFETY: rl은 프로세스 수명 동안 도는 우리 런루프. CFRunLoop 함수는 다른 스레드에서 불러도 된다.
        unsafe {
            CFRunLoopAddSource(rl, AXObserverGetRunLoopSource(obs.0), kCFRunLoopCommonModes);
            CFRunLoopWakeUp(rl);
        }
        any.then_some(obs)
    }

    fn add(&self, obs: &ObserverRef, el: &AxElem, name: &str) -> bool {
        let n = CFString::new(name);
        // SAFETY: refcon은 이 Observer다. `MacWindows`와 스레드가 Arc를 쥐고 있고 붙이기 스레드는 끝나지
        // 않으므로 관찰자가 살아 있는 동안 유효하다.
        let err = unsafe {
            AXObserverAddNotification(obs.0, el.0, n.as_concrete_TypeRef(), self as *const Observer as *mut c_void)
        };
        err == kAXErrorSuccess
    }

    fn watch_close(&self, obs: &ObserverRef, el: &AxElem, id: WindowId) {
        {
            let mut open = self.open.lock();
            if open.iter().any(|(i, _)| *i == id) {
                return;
            }
            open.push((id, el.clone()));
        }
        if !self.add(obs, el, DESTROYED) {
            self.open.lock().retain(|(i, _)| *i != id);
        }
    }

    /// 붙이기 전에 열린 창을 등록한다.
    fn adopt(&self, pid: i32, launched: bool, apps: &HashMap<i32, ObserverRef>) {
        let (Some(app), Some(obs)) = (AxElem::app(pid), apps.get(&pid)) else { return };
        for w in app.elements("AXWindows") {
            let id = self.reg.register(pid, &w);
            let new = !self.open.lock().iter().any(|(i, _)| *i == id);
            self.watch_close(obs, &w, id);
            if launched && new {
                self.emit(WindowEvent::Created(id));
            }
        }
    }

    /// 런루프 스레드에서 불린다.
    fn on_event(&self, el: AxElem, name: &str) {
        if name == DESTROYED {
            let hit = {
                let mut open = self.open.lock();
                open.iter().position(|(_, e)| e.same(&el)).map(|i| open.swap_remove(i).0)
            };
            if let Some(id) = hit {
                self.reg.map.lock().remove(&id.0);
                self.emit(WindowEvent::Closed(id));
            }
            return;
        }
        let Some(pid) = el.pid() else { return };
        // 도구 설명·메뉴 같은 창 아닌 요소와, 창 없이 온 포커스 알림을 거른다.
        if name != "AXWindowMoved" && name != "AXWindowResized" && el.string("AXRole").as_deref() != Some("AXWindow") {
            return;
        }
        let id = self.reg.register(pid, &el);
        match name {
            "AXWindowCreated" => {
                let new = !self.open.lock().iter().any(|(i, _)| *i == id);
                self.task(Task::Window { pid, el, id });
                if new {
                    self.emit(WindowEvent::Created(id));
                }
            }
            "AXFocusedWindowChanged" => self.emit(WindowEvent::Focused(id)),
            _ => self.emit(WindowEvent::Moved(id)),
        }
    }
}

unsafe extern "C" fn ax_event(_obs: AXObserverRef, el: AXUIElementRef, name: CFStringRef, refcon: *mut c_void) {
    if refcon.is_null() || name.is_null() {
        return;
    }
    // SAFETY: refcon은 `add`에서 넘긴, 프로세스 수명 동안 사는 Observer다.
    let me = unsafe { &*(refcon as *const Observer) };
    let Some(el) = AxElem::from_borrowed(el) else { return };
    // SAFETY: 콜백 동안 유효한 알림 이름이다.
    let name = unsafe { CFString::wrap_under_get_rule(name) }.to_string();
    // 패닉이 C 경계를 넘으면 프로세스가 죽는다.
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| me.on_event(el, &name)));
    if r.is_err() {
        tracing::error!("창 이벤트 처리 중 패닉");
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

    #[test]
    fn fr_win_065_launch_survives_an_earlier_activation() {
        let mut l = Launched::default();
        l.note(7, true);
        // 다시 붙기를 기다리는 사이에 활성화 알림이 왔다.
        l.note(7, false);
        assert!(l.take(7), "새 창으로 알린다");
        l.note(8, false);
        assert!(!l.take(7) && !l.take(8));
    }

    /// 한 앱이 늦어도 다른 앱의 답을 잃지 않고, 늦는 앱이 여럿이어도 시간이 더해지지 않는다.
    #[test]
    fn fr_win_071_slow_apps_do_not_add_up() {
        let t = std::time::Instant::now();
        let r = ask_each(&[1, 2, 3, 4, 5], |i| {
            if *i > 1 {
                std::thread::sleep(std::time::Duration::from_millis(200));
                return Vec::new();
            }
            vec![*i]
        });
        assert_eq!(r.concat(), [1]);
        assert!(t.elapsed() < std::time::Duration::from_millis(700));
    }

    /// 읽기만 한다: 창 서버 목록과 OS 타일링 설정.
    #[test]
    fn window_server_list_and_tiling_are_readable() {
        for w in cg_windows(kCGWindowListOptionOnScreenOnly) {
            assert!(w.pid > 0 && w.frame.w >= 0 && w.frame.h >= 0);
        }
        let t = MacWindows::new().edge_tiling().unwrap();
        assert!(t.settings_url.is_some());
    }

    /// 구독해도 창을 건드리지 않고 멈추지 않는다. 권한이 있으면 열린 창이 등록된다.
    #[test]
    fn watch_starts_without_blocking() {
        let w = MacWindows::new();
        let t = std::time::Instant::now();
        w.watch(Box::new(|_| {}));
        w.watch(Box::new(|_| {}));
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(w.observer.get().unwrap().listeners.lock().len(), 2);
    }
}
