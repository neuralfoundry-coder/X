//! 다른 앱의 창: 목록, 이동, 변화 관찰 (specs/02 §8.6).
//!
//! WindowId = (pid << 32) | HWND의 아래 32비트. HWND는 32비트만 뜻이 있고 다시 쓰일 수 있어
//! 쓸 때마다 pid가 같은지 확인한다.

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, w};
use x_i18n::LocalizedText;
use x_pal::{
    Capability, EdgeTiling, FrameOrder, Listener, PalError, PalResult, Point, Rect, Remedy, WindowEvent, WindowId,
    WindowInfo, Windows,
};

use super::displays::{map, rect};
use super::{from_wide, hub, os_err, process};
use crate::coords::outer_for_visible;

pub fn to_id(h: HWND, pid: u32) -> WindowId {
    WindowId((pid as u64) << 32 | h.0 as usize as u32 as u64)
}

/// 부호 확장: 64비트 HWND는 아래 32비트를 부호 확장한 값이다.
pub fn from_u32(h: u32) -> HWND {
    HWND(h as i32 as isize as *mut c_void)
}

fn from_id(id: WindowId) -> PalResult<(HWND, u32)> {
    let (h, pid) = (from_u32(id.0 as u32), (id.0 >> 32) as u32);
    // SAFETY: 유효하지 않은 핸들도 물어볼 수 있다.
    if unsafe { IsWindow(Some(h)) }.as_bool() && pid_of(h) == pid { Ok((h, pid)) } else { Err(PalError::NotFound) }
}

pub fn pid_of(h: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: 출력 포인터 하나. 없는 창이면 0이 남는다.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

fn dwm<T: Default>(h: HWND, attr: DWMWINDOWATTRIBUTE) -> Option<T> {
    let mut v = T::default();
    // SAFETY: 속성마다 맞는 타입을 부르는 쪽이 고른다. 크기를 함께 넘겨 맞지 않으면 OS가 거부한다.
    unsafe { DwmGetWindowAttribute(h, attr, &mut v as *mut T as *mut c_void, size_of::<T>() as u32) }.ok()?;
    Some(v)
}

pub fn cloaked(h: HWND) -> u32 {
    dwm(h, DWMWA_CLOAKED).unwrap_or(0)
}

fn style(h: HWND) -> (WINDOW_STYLE, WINDOW_EX_STYLE) {
    // SAFETY: 읽기 전용 조회.
    unsafe {
        (
            WINDOW_STYLE(GetWindowLongPtrW(h, GWL_STYLE) as u32),
            WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32),
        )
    }
}

pub fn class_of(h: HWND) -> String {
    let mut b = [0u16; 128];
    // SAFETY: 버퍼의 길이를 알고 있다.
    let n = unsafe { GetClassNameW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

/// 작업 전환기에 나오는 종류의 최상위 창인가. 다른 가상 데스크톱의 창도 포함한다.
fn is_app_window(h: HWND) -> bool {
    // SAFETY: 읽기 전용 조회.
    let visible = unsafe { IsWindowVisible(h).as_bool() && GetAncestor(h, GA_ROOT) == h };
    let (_, ex) = style(h);
    if !visible || (ex.contains(WS_EX_TOOLWINDOW) && !ex.contains(WS_EX_APPWINDOW)) || ex.contains(WS_EX_NOACTIVATE) {
        return false;
    }
    // 앱이 스스로 숨긴 창(잠든 스토어 앱)은 뺀다. 셸이 숨긴 창은 다른 데스크톱에 있다.
    if cloaked(h) & !DWM_CLOAKED_SHELL != 0 {
        return false;
    }
    !matches!(class_of(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

unsafe extern "system" fn on_window(h: HWND, out: LPARAM) -> BOOL {
    // SAFETY: out은 `app_windows`가 넘긴 Vec이고 열거가 끝날 때까지 살아 있다.
    let v = unsafe { &mut *(out.0 as *mut Vec<HWND>) };
    if is_app_window(h) {
        v.push(h);
    }
    true.into()
}

/// 앞에서 뒤 순서의 앱 창과 그 PID.
pub fn app_windows() -> Vec<(HWND, u32)> {
    let mut v: Vec<HWND> = Vec::new();
    // SAFETY: 콜백은 이 호출 안에서만 불리고 v를 가리키는 포인터는 그동안 유효하다.
    let _ = unsafe { EnumWindows(Some(on_window), LPARAM(&mut v as *mut _ as isize)) };
    v.into_iter().map(|h| (h, real_pid(h))).collect()
}

/// 스토어 앱의 창틀은 `ApplicationFrameHost.exe`의 것이다. 안쪽 창의 주인이 실제 앱이다.
fn real_pid(h: HWND) -> u32 {
    let pid = pid_of(h);
    if class_of(h) != "ApplicationFrameWindow" {
        return pid;
    }
    // SAFETY: 읽기 전용 조회. 자식이 없으면 오류다.
    match unsafe { FindWindowExW(Some(h), None, w!("Windows.UI.Core.CoreWindow"), None) } {
        Ok(c) => pid_of(c),
        Err(_) => pid,
    }
}

fn outer_rect(h: HWND) -> PalResult<Rect> {
    let mut r = RECT::default();
    // SAFETY: 출력 구조체 하나.
    unsafe { GetWindowRect(h, &mut r) }.map_err(|_| PalError::NotFound)?;
    Ok(rect(&r))
}

/// 보이지 않는 테두리를 뺀 프레임 (물리 좌표).
pub fn visible_rect(h: HWND) -> PalResult<Rect> {
    match dwm::<RECT>(h, DWMWA_EXTENDED_FRAME_BOUNDS) {
        Some(r) => Ok(rect(&r)),
        None => outer_rect(h),
    }
}

fn monitor_rect(h: HWND) -> Option<Rect> {
    let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: 가장 가까운 모니터를 물으므로 핸들이 유효하다.
    let ok = unsafe { GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut i) };
    ok.as_bool().then(|| rect(&i.rcMonitor))
}

pub fn title(h: HWND) -> Option<String> {
    let mut b = [0u16; 512];
    // SAFETY: 버퍼의 길이를 알고 있다. 다른 프로세스의 창에는 메시지를 보내지 않고 저장된 제목을 준다.
    let n = unsafe { GetWindowTextW(h, &mut b) };
    (n > 0).then(|| from_wide(&b))
}

fn info(h: HWND) -> PalResult<WindowInfo> {
    let (vis, pid, (st, ex)) = (visible_rect(h)?, real_pid(h), style(h));
    let fullscreen = !st.contains(WS_CAPTION) && monitor_rect(h) == Some(vis);
    // SAFETY: 읽기 전용 조회.
    let owned = unsafe { GetWindow(h, GW_OWNER) }.is_ok_and(|o| !o.is_invalid());
    Ok(WindowInfo {
        id: to_id(h, pid_of(h)),
        app_id: process::exe_name(pid).unwrap_or_else(|| pid.to_string()),
        pid: pid as i32,
        frame: map().rect_to_logical(vis),
        fullscreen,
        // 관리자 권한 창도 참이다. 옮기려 할 때 이유가 있는 `Blocked`를 돌려준다.
        movable: !fullscreen,
        resizable: st.contains(WS_THICKFRAME),
        is_dialog: ex.contains(WS_EX_DLGMODALFRAME) || (owned && class_of(h) == "#32770"),
        title: title(h),
    })
}

/// 관리자 권한 창이면 이유와 해결 방법을 돌려준다.
fn elevated() -> PalError {
    PalError::Blocked {
        reason: LocalizedText::new("pal.win.elevated_window"),
        remedy: Remedy::Manual(LocalizedText::new("pal.win.elevated_remedy")),
    }
}

/// 다룰 수 있고 응답하는 창인지 확인한다.
fn target(id: WindowId) -> PalResult<HWND> {
    let (h, pid) = from_id(id)?;
    if !process::controllable(pid) {
        return Err(elevated());
    }
    // SAFETY: 읽기 전용 조회. 멈춘 앱의 창에 `SetWindowPos`를 부르면 우리 스레드가 함께 멈춘다.
    if unsafe { IsHungAppWindow(h) }.as_bool() {
        return Err(PalError::Timeout);
    }
    Ok(h)
}

fn place(h: HWND, r: Rect, extra: SET_WINDOW_POS_FLAGS) -> PalResult<()> {
    let f = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | extra;
    // SAFETY: 앞에서 확인한 창. 그사이 닫혔으면 오류다.
    unsafe { SetWindowPos(h, None, r.x, r.y, r.w, r.h, f) }.map_err(os_err("SetWindowPos"))
}

fn set_frame(id: WindowId, frame: Rect, order: FrameOrder) -> PalResult<()> {
    let h = target(id)?;
    // SAFETY: 읽기 전용 조회와, 최대화·최소화를 푸는 요청. 활성화하지 않는다.
    unsafe {
        if IsZoomed(h).as_bool() || IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        }
    }
    let want = map().rect_to_physical(frame);
    let outer = || Ok::<_, PalError>(outer_for_visible(want, outer_rect(h)?, visible_rect(h)?));
    match order {
        FrameOrder::PositionLast => {
            place(h, outer()?, SWP_NOMOVE)?;
            place(h, outer()?, SWP_NOSIZE)
        }
        FrameOrder::PositionFirst => {
            place(h, outer()?, SET_WINDOW_POS_FLAGS(0))?;
            // 배율이 다른 모니터로 가면 테두리 두께가 바뀌고 앱이 스스로 크기를 바꾼다. 다르면 한 번 더 맞춘다.
            if visible_rect(h)? != want { place(h, outer()?, SET_WINDOW_POS_FLAGS(0)) } else { Ok(()) }
        }
    }
}

pub struct WinWindows;

impl Windows for WinWindows {
    /// 권한이 필요 없다. 관리자 권한 창만 창마다 `Blocked`가 된다.
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn focused(&self) -> PalResult<Option<WindowInfo>> {
        // SAFETY: 인자 없는 조회. 전환 중에는 창이 없을 수 있다.
        let h = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
        if h.is_invalid() || !is_app_window(h) {
            return Ok(None);
        }
        info(h).map(Some)
    }

    fn get(&self, id: WindowId) -> PalResult<WindowInfo> {
        info(from_id(id)?.0)
    }

    fn list(&self) -> PalResult<Vec<WindowInfo>> {
        Ok(app_windows().into_iter().filter(|(h, _)| cloaked(*h) == 0).filter_map(|(h, _)| info(h).ok()).collect())
    }

    fn set_frame(&self, id: WindowId, frame: Rect) -> PalResult<()> {
        set_frame(id, frame, FrameOrder::PositionFirst)
    }

    fn set_frame_ordered(&self, id: WindowId, frame: Rect, order: FrameOrder) -> PalResult<()> {
        set_frame(id, frame, order)
    }

    fn focus(&self, id: WindowId) -> PalResult<()> {
        let h = target(id)?;
        // OS는 마지막 입력을 만든 프로세스에만 전면 전환을 허락한다. 뜻 없는 키를 떼는 것으로 그 자격을 얻는다.
        super::input::send_dummy_key();
        // SAFETY: 앞에서 확인한 창.
        unsafe {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            if !SetForegroundWindow(h).as_bool() {
                return Err(PalError::Os("SetForegroundWindow".into()));
            }
        }
        Ok(())
    }

    fn watch(&self, listener: Listener<WindowEvent>) {
        subscribe(Arc::from(listener));
    }

    fn frontmost_app(&self) -> PalResult<Option<String>> {
        // SAFETY: 인자 없는 조회.
        let h = unsafe { GetForegroundWindow() };
        Ok(if h.is_invalid() { None } else { process::exe_name(real_pid(h)) })
    }

    fn window_at(&self, p: Point) -> PalResult<Option<WindowInfo>> {
        let p = map().point_to_physical(p);
        // SAFETY: 값 인자뿐인 조회.
        let h = unsafe { GetAncestor(WindowFromPoint(POINT { x: p.x, y: p.y }), GA_ROOT) };
        if h.is_invalid() || !is_app_window(h) { Ok(None) } else { info(h).map(Some) }
    }

    fn is_visible(&self, id: WindowId) -> PalResult<bool> {
        let (h, _) = from_id(id)?;
        // SAFETY: 읽기 전용 조회.
        Ok(unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() } && cloaked(h) == 0)
    }

    fn has_windows_elsewhere(&self, app_id: &str) -> PalResult<bool> {
        Ok(app_windows().into_iter().any(|(h, pid)| {
            cloaked(h) & DWM_CLOAKED_SHELL != 0
                && process::exe_name(pid).is_some_and(|n| n.eq_ignore_ascii_case(app_id))
        }))
    }

    /// "창 맞춤"과 가장자리로 끌어 맞추기. 둘 다 켜져 있어야 OS의 미리보기가 뜬다.
    fn edge_tiling(&self) -> PalResult<EdgeTiling> {
        let on = |action: SYSTEM_PARAMETERS_INFO_ACTION| {
            let mut v = BOOL(0);
            // SAFETY: 이 조회들은 BOOL 하나를 쓴다.
            unsafe { SystemParametersInfoW(action, 0, Some(&mut v as *mut _ as *mut c_void), Default::default()) }
                .is_ok()
                .then_some(v.as_bool())
        };
        let enabled = match (on(SPI_GETWINARRANGING), on(SPI_GETDOCKMOVING)) {
            (Some(a), Some(b)) => Some(a && b),
            _ => None,
        };
        Ok(EdgeTiling { enabled, settings_url: Some("ms-settings:multitasking".into()) })
    }
}

/// 이 창이 놓인 모니터를 바깥에서 물을 때 쓴다 (훅의 입력 대상 판정).
pub fn foreground_controllable() -> bool {
    // SAFETY: 인자 없는 조회.
    let h = unsafe { GetForegroundWindow() };
    h.is_invalid() || process::controllable(pid_of(h))
}

pub fn elevated_error() -> PalError {
    elevated()
}

/// 포인터 아래의 최상위 창 번호.
pub fn root_at(p: POINT) -> Option<u64> {
    // SAFETY: 값 인자뿐인 조회.
    let h = unsafe { GetAncestor(WindowFromPoint(p), GA_ROOT) };
    (!h.is_invalid()).then_some(h.0 as usize as u64)
}

// ───────────────────────────── 창 이벤트 ─────────────────────────────

type Sub = Arc<dyn Fn(WindowEvent) + Send + Sync>;

static SUBS: Mutex<Vec<Sub>> = Mutex::new(Vec::new());
/// 새 창과 닫힌 창을 한 번씩만 알리기 위한 목록. 이벤트 스레드만 쓴다.
static KNOWN: Mutex<Option<HashSet<(isize, u32)>>> = Mutex::new(None);

pub fn subscribe(f: Sub) {
    static STARTED: OnceLock<()> = OnceLock::new();
    SUBS.lock().push(f);
    STARTED.get_or_init(|| {
        let t = std::thread::Builder::new().name("x-win-events".into()).spawn(run);
        if let Err(e) = t {
            tracing::warn!(error = %e, "창 이벤트 스레드를 띄우지 못함");
        }
    });
}

fn run() {
    *KNOWN.lock() = Some(app_windows().into_iter().map(|(h, _)| (h.0 as isize, pid_of(h))).collect());
    // 필요한 이벤트만 구간으로 나눠 건다. 위치 변경은 자주 오므로 콜백에서 바로 거른다.
    for (a, b) in [
        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
        (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
    ] {
        // SAFETY: 정적 콜백. 프로세스 밖 모드라 DLL이 필요 없고 이 스레드의 메시지 순환에서만 불린다.
        let h = unsafe {
            SetWinEventHook(a, b, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)
        };
        if h.is_invalid() {
            tracing::warn!("창 이벤트를 구독하지 못함");
        }
    }
    hub::pump(|_| {});
}

fn emit(ev: WindowEvent) {
    let subs = SUBS.lock().clone();
    for s in subs {
        s(ev.clone());
    }
}

unsafe extern "system" fn on_event(
    _: HWINEVENTHOOK,
    event: u32,
    h: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    if object != OBJID_WINDOW.0 || child != 0 || h.is_invalid() {
        return;
    }
    let _ = std::panic::catch_unwind(|| handle(event, h));
}

fn handle(event: u32, h: HWND) {
    let key = h.0 as isize;
    match event {
        EVENT_SYSTEM_FOREGROUND => {
            if let Some(app) = process::exe_name(real_pid(h)) {
                emit(WindowEvent::AppActivated(app));
            }
            if is_app_window(h) {
                emit(WindowEvent::Focused(to_id(h, pid_of(h))));
            }
        }
        EVENT_OBJECT_LOCATIONCHANGE => {
            let known = KNOWN.lock().as_ref().is_some_and(|k| k.iter().any(|(w, _)| *w == key));
            if known {
                emit(WindowEvent::Moved(to_id(h, pid_of(h))));
            }
        }
        EVENT_OBJECT_DESTROY => {
            // 닫힌 창의 PID는 더 물을 수 없다.
            let hit = {
                let mut k = KNOWN.lock();
                let k = k.get_or_insert_default();
                let hit = k.iter().find(|(w, _)| *w == key).copied();
                if let Some(e) = &hit {
                    k.remove(e);
                }
                hit
            };
            if let Some((_, pid)) = hit {
                emit(WindowEvent::Closed(to_id(h, pid)));
            }
        }
        // 창은 만들어진 뒤 보일 때 비로소 앱 창인지 알 수 있다.
        EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED if is_app_window(h) => {
            let pid = pid_of(h);
            if KNOWN.lock().get_or_insert_default().insert((key, pid)) {
                emit(WindowEvent::Created(to_id(h, pid)));
            }
        }
        _ => {}
    }
}
