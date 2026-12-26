//! 메뉴바 항목: 공개 접근성 API (specs/03 §8, ADR-011).
//!
//! 읽기와 누르기는 모든 버전에서 같다. macOS 26에서는 구분선으로 숨긴다([`crate::menubar_divider`]). macOS 27에서 다른 앱의 항목은 앱 창이 아니라 Window Server가 그리는
//! 창 하나에 모여 있어, 숨기거나 옮기는 공개 방법이 없다. 그래서 27에서는 메뉴바를 바꾸지 않고
//! 복원할 상태도 만들지 않는다.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSArray, NSEdgeInsets, NSProcessInfo, NSRect, NSString};
use parking_lot::Mutex;
use x_pal::menubar::*;
use x_pal::{Capability, DisplayId, Displays as _, Listener, PalError, PalResult, Permission, Rect, Remedy};

use crate::ffi::*;
use crate::menubar_divider;
use crate::windows::AxElem;
use crate::ws;

const ID: &str = "macos-ax";
const HIDE: &str = "pal.macos.menubar_hide";
const REORDER: &str = "pal.macos.menubar_reorder";
const SPACING: &str = "pal.macos.menubar_spacing";
const IMAGE: &str = "pal.macos.menubar_image";
const POINTER: &str = "pal.macos.menubar_pointer";
const POINTER_26: &str = "pal.macos.menubar_pointer_divider";
const ACCESSIBILITY: &str = "pal.macos.menubar_accessibility";
const SETTINGS_URL: &str = "x-apple.systempreferences:com.apple.ControlCenter-Settings.extension";

/// 누른 앱이 메뉴를 띄우고 추적하는 동안 응답하지 않으면 나오는 오류. 누르기 자체는 전달됐다.
const AX_CANNOT_COMPLETE: i32 = -25204;
/// 응답 없는 앱 하나가 전체를 막지 않도록 앱마다 이만큼만 기다린다.
const APP_TIMEOUT: f32 = 0.25;
const WORKERS: usize = 16;

const MOUSE_MOVED: u32 = 5;
const BUTTON_LEFT: u32 = 0;
const BUTTON_RIGHT: u32 = 1;
const FLAG_ALTERNATE: u64 = 0x0008_0000;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventCreateMouseEvent(source: CGEventSourceRef, ty: u32, at: CGPoint, button: u32) -> CGEventRef;
    fn CGWarpMouseCursorPosition(at: CGPoint) -> i32;
}

fn trusted() -> bool {
    // SAFETY: 인자 없는 조회. 권한 요청 창을 띄우지 않는다.
    unsafe { AXIsProcessTrusted() != 0 }
}

fn need_ax<T>() -> Capability<T> {
    Capability::blocked(ACCESSIBILITY, Remedy::GrantPermission(Permission::Accessibility))
}

pub(crate) fn os_version() -> ([u32; 3], String) {
    static V: OnceLock<([u32; 3], String)> = OnceLock::new();
    V.get_or_init(|| {
        let v = NSProcessInfo::processInfo().operatingSystemVersion();
        let mut buf = [0u8; 64];
        let mut len = buf.len() - 1;
        // SAFETY: NUL로 끝나는 이름, 크기를 정확히 넘긴 버퍼. 마지막 바이트는 0으로 남는다.
        let ok = unsafe {
            libc::sysctlbyname(
                c"kern.osversion".as_ptr(),
                buf.as_mut_ptr() as *mut c_void,
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        } == 0;
        let build = CStr::from_bytes_until_nul(&buf).ok().and_then(|s| s.to_str().ok()).unwrap_or("");
        let part = |n: isize| u32::try_from(n).unwrap_or(0);
        (
            [part(v.majorVersion), part(v.minorVersion), part(v.patchVersion)],
            if ok { build.to_string() } else { String::new() },
        )
    })
    .clone()
}

// ───────────── 읽기 ─────────────

struct App {
    pid: i32,
    bundle: String,
    name: String,
}

fn apps() -> Vec<App> {
    let me = std::process::id() as i32; // 자기 자신에게 접근성으로 물으면 메인 스레드와 서로 기다린다.
    autoreleasepool(|_| {
        NSWorkspace::sharedWorkspace()
            .runningApplications()
            .iter()
            .filter(|a| a.processIdentifier() > 0 && a.processIdentifier() != me)
            .filter_map(|a| {
                let bundle = a.bundleIdentifier()?.to_string();
                let name = a.localizedName().map(|s| s.to_string()).unwrap_or_else(|| bundle.clone());
                Some(App { pid: a.processIdentifier(), bundle, name })
            })
            .collect()
    })
}

struct Raw {
    ident: Option<String>,
    title: Option<String>,
    frame: Rect,
    pressable: bool,
    el: AxElem,
}

fn rect_of(e: &AxElem) -> Option<Rect> {
    let p: CGPoint = e.value("AXPosition", kAXValueCGPointType).ok()?;
    let s: CGSize = e.value("AXSize", kAXValueCGSizeType).ok()?;
    Some(Rect::new(p.x.round() as i32, p.y.round() as i32, s.width.round() as i32, s.height.round() as i32))
}

/// 앱 하나의 항목. 항목이 없는 앱이 대부분이라 첫 조회에서 끝난다.
fn items_of(pid: i32) -> Vec<Raw> {
    let Some(app) = AxElem::app(pid) else { return Vec::new() };
    app.set_timeout(APP_TIMEOUT);
    let Some(bar) = app.element("AXExtrasMenuBar") else { return Vec::new() };
    let text = |e: &AxElem, k: &str| e.string(k).filter(|s| !s.trim().is_empty());
    bar.elements("AXChildren")
        .into_iter()
        .filter_map(|el| {
            let frame = rect_of(&el)?;
            Some(Raw {
                ident: text(&el, "AXIdentifier"),
                title: text(&el, "AXTitle").or_else(|| text(&el, "AXDescription")),
                frame,
                // 시계·제어 센터 묶음은 메뉴바 항목 역할이 아니고 누를 수도 없다.
                pressable: el.string("AXRole").as_deref() == Some("AXMenuBarItem"),
                el,
            })
        })
        .collect()
}

/// 항목 이름: 앱 안에서 하나뿐인 접근성 식별자, 없으면 순번. 두 번째 값은 재실행 뒤에도 같은가.
fn names(idents: &[Option<String>]) -> Vec<(String, bool)> {
    let mut n: HashMap<&str, usize> = HashMap::new();
    for i in idents.iter().flatten() {
        *n.entry(i).or_default() += 1;
    }
    idents
        .iter()
        .enumerate()
        .map(|(ix, id)| match id {
            // 숫자뿐인 식별자는 순번과 헷갈린다.
            Some(s) if n[s.as_str()] == 1 && s.parse::<usize>().is_err() => (s.clone(), true),
            _ => (ix.to_string(), false),
        })
        .collect()
}

fn on_bar(frame: &Rect, areas: &[BarArea]) -> bool {
    frame.w > 0
        && areas.iter().any(|a| {
            let inside = |o: &Rect| frame.x < o.x + o.w && o.x < frame.x + frame.w;
            a.frame.x <= frame.x
                && frame.x + frame.w <= a.frame.x + a.frame.w
                && (a.frame.y..a.frame.y + a.frame.h.max(1)).contains(&(frame.y + frame.h / 2))
                && !a.notch.as_ref().is_some_and(inside)
        })
}

/// 실행 중인 앱에 나눠서 묻는다. 순차로 하면 응답 없는 앱 몇 개로 수 초가 걸린다.
fn collect(apps: &[App]) -> Vec<Vec<Raw>> {
    let next = AtomicUsize::new(0);
    let out: Vec<Mutex<Vec<Raw>>> = apps.iter().map(|_| Mutex::default()).collect();
    std::thread::scope(|s| {
        for _ in 0..WORKERS.min(apps.len()) {
            s.spawn(|| {
                while let Some(ix) = Some(next.fetch_add(1, Ordering::Relaxed)).filter(|i| *i < apps.len()) {
                    *out[ix].lock() = autoreleasepool(|_| items_of(apps[ix].pid));
                }
            });
        }
    });
    out.into_iter().map(Mutex::into_inner).collect()
}

/// NSScreen에서 읽은 화면 하나. AppKit 좌표다.
#[derive(Clone, Copy)]
struct Screen {
    id: u32,
    frame: NSRect,
    visible: NSRect,
    safe_top: f64,
    left: NSRect,
    right: NSRect,
}

/// 메인 스레드에서만 부른다. 첫 번째가 주 화면이다.
fn read_screens() -> Vec<Screen> {
    autoreleasepool(|_| {
        // SAFETY: +[NSScreen screens]는 NSArray<NSScreen>를 돌려준다.
        let screens: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![class!(NSScreen), screens] };
        let key = NSString::from_str("NSScreenNumber");
        let one = |s: Retained<AnyObject>| {
            // SAFETY: NSScreen 메서드. 반환 타입은 헤더와 같다 (노치 관련은 macOS 12부터).
            let (frame, visible, inset, left, right, desc): (
                NSRect,
                NSRect,
                NSEdgeInsets,
                NSRect,
                NSRect,
                Retained<AnyObject>,
            ) = unsafe {
                (
                    msg_send![&*s, frame],
                    msg_send![&*s, visibleFrame],
                    msg_send![&*s, safeAreaInsets],
                    msg_send![&*s, auxiliaryTopLeftArea],
                    msg_send![&*s, auxiliaryTopRightArea],
                    msg_send![&*s, deviceDescription],
                )
            };
            // SAFETY: deviceDescription은 NSDictionary, 값은 NSNumber다.
            let num: Option<Retained<AnyObject>> = unsafe { msg_send![&*desc, objectForKey: &*key] };
            // SAFETY: NSNumber.unsignedIntValue.
            let id: u32 = unsafe { msg_send![&*num?, unsignedIntValue] };
            Some(Screen { id, frame, visible, safe_top: inset.top, left, right })
        };
        screens.map(|a| a.iter().filter_map(one).collect()).unwrap_or_default()
    })
}

/// 메인이 바쁘면 마지막으로 읽은 값을 쓴다.
fn screens() -> Vec<Screen> {
    static LAST: Mutex<Vec<Screen>> = Mutex::new(Vec::new());
    match crate::context::on_main_wait(read_screens) {
        Some(s) => {
            *LAST.lock() = s.clone();
            s
        }
        None => LAST.lock().clone(),
    }
}

/// 포인터 위치 (전역 왼쪽 위 원점). 어느 스레드에서나 부를 수 있다.
fn pointer() -> Option<CGPoint> {
    // SAFETY: NULL 소스는 허용된다. Create 규칙이라 해제한다.
    unsafe {
        let e = CGEventCreate(std::ptr::null_mut());
        if e.is_null() {
            return None;
        }
        let at = CGEventGetLocation(e);
        core_foundation_sys::base::CFRelease(e);
        Some(at)
    }
}

fn read_areas() -> Vec<BarArea> {
    let screens = screens();
    let Some(primary_h) = screens.first().map(|s| s.frame.size.height) else { return Vec::new() };
    let menu_end = ws::frontmost().and_then(|a| menu_end(a.pid));
    let mouse = pointer();
    screens
        .iter()
        .map(|s| {
            let f = s.frame;
            let mut a = area(primary_h, f, s.visible, s.safe_top, s.left, s.right);
            a.display = DisplayId(crate::displays::stable_id(s.id));
            a.menu_end = menu_end.filter(|x| (a.frame.x..a.frame.x + a.frame.w).contains(x));
            let top = primary_h - (f.origin.y + f.size.height);
            a.pointer = mouse.is_some_and(|m| {
                (f.origin.x..f.origin.x + f.size.width).contains(&m.x) && (top..top + f.size.height).contains(&m.y)
            });
            a
        })
        .collect()
}

/// 화면 하나의 메뉴바 영역. AppKit 좌표(왼쪽 아래 원점)를 전역 왼쪽 위 원점으로 바꾼다.
fn area(primary_h: f64, f: NSRect, vf: NSRect, safe_top: f64, left: NSRect, right: NSRect) -> BarArea {
    let top = primary_h - (f.origin.y + f.size.height);
    let used = (f.origin.y + f.size.height) - (vf.origin.y + vf.size.height);
    // 자동 숨김이면 작업 영역이 화면 끝(노치 화면은 노치 아래)까지 올라온다.
    let visible = used > safe_top + 0.5;
    let h = if visible { used } else { safe_top.max(24.0) };
    let rect =
        |x: f64, w: f64, h: f64| Rect::new(x.round() as i32, top.round() as i32, w.round() as i32, h.round() as i32);
    let (a, b) = (left.origin.x + left.size.width, right.origin.x);
    let notch = (safe_top > 0.0 && left.size.width > 0.0 && b > a).then(|| rect(a, b - a, safe_top));
    BarArea {
        display: DisplayId(String::new()),
        frame: rect(f.origin.x, f.size.width, h),
        notch,
        menu_end: None,
        free_width: None,
        visible,
        pointer: false,
    }
}

fn menu_end(pid: i32) -> Option<i32> {
    if !trusted() || pid == std::process::id() as i32 {
        return None;
    }
    let app = AxElem::app(pid)?;
    app.set_timeout(APP_TIMEOUT);
    let last = app.element("AXMenuBar")?.elements("AXChildren").pop()?;
    rect_of(&last).map(|r| r.x + r.w)
}

// ───────────── 클릭 ─────────────

/// 오른쪽·⌥ 클릭을 합성한다. 공개 API로는 포인터를 옮겨야 하므로 곧바로 제자리로 돌린다 (FR-MNB-053).
fn synth_click(at: &Rect, button: ClickButton) -> PalResult<()> {
    let p = CGPoint { x: f64::from(at.x) + f64::from(at.w) / 2.0, y: f64::from(at.y) + f64::from(at.h) / 2.0 };
    let (down, up, b) = match button {
        ClickButton::Right => (kCGEventRightMouseDown, kCGEventRightMouseUp, BUTTON_RIGHT),
        _ => (kCGEventLeftMouseDown, kCGEventLeftMouseUp, BUTTON_LEFT),
    };
    // SAFETY: NULL 소스는 허용된다. Create 규칙으로 받은 이벤트는 쓰고 나서 해제한다.
    unsafe {
        let now = CGEventCreate(std::ptr::null_mut());
        if now.is_null() {
            return Err(PalError::Os("CGEventCreate".into()));
        }
        let origin = CGEventGetLocation(now);
        core_foundation_sys::base::CFRelease(now);
        let mut sent = true;
        for ty in [MOUSE_MOVED, down, up] {
            let e = CGEventCreateMouseEvent(std::ptr::null_mut(), ty, p, b);
            if e.is_null() {
                sent = false;
                continue; // 누른 채로 남지 않도록 떼는 이벤트까지 시도한다.
            }
            if button == ClickButton::AltLeft {
                CGEventSetFlags(e, FLAG_ALTERNATE);
            }
            // X의 입력 훅이 합성 이벤트를 사용자 입력으로 보지 않게 한다.
            CGEventSetIntegerValueField(e, kCGEventSourceUserData, crate::input::SYNTH_MARKER);
            CGEventPost(kCGHIDEventTap, e);
            core_foundation_sys::base::CFRelease(e);
        }
        std::thread::sleep(Duration::from_millis(40));
        CGWarpMouseCursorPosition(origin);
        if sent { Ok(()) } else { Err(PalError::Os("CGEventCreateMouseEvent".into())) }
    }
}

// ───────────── 트레이트 ─────────────

#[derive(Default)]
pub struct MacMenuBar;

fn divides() -> bool {
    menubar_divider::supported(os_version().0)
}

impl MacMenuBar {
    fn items(&self) -> PalResult<Vec<BarItem>> {
        Ok(self.read()?.into_iter().map(|(i, _)| i).collect())
    }

    fn read(&self) -> PalResult<Vec<(BarItem, AxElem)>> {
        if !trusted() {
            return Err(PalError::Blocked {
                reason: ACCESSIBILITY.into(),
                remedy: Remedy::GrantPermission(Permission::Accessibility),
            });
        }
        let areas = read_areas();
        let apps = apps();
        let mut out = Vec::new();
        for (app, raws) in apps.iter().zip(collect(&apps)) {
            let ids: Vec<_> = raws.iter().map(|r| r.ident.clone()).collect();
            for (raw, (item, stable)) in raws.into_iter().zip(names(&ids)) {
                let bar_item = BarItem {
                    key: ItemKey::new(&app.bundle, &item),
                    app_name: app.name.clone(),
                    title: raw.title,
                    visible: on_bar(&raw.frame, &areas),
                    frame: raw.frame,
                    zone: Zone::Shown,
                    locked: !raw.pressable,
                    stable,
                };
                out.push((bar_item, raw.el));
            }
        }
        // 같은 번들이 두 번 실행되면 키가 겹친다. 먼저 나온 것만 쓴다.
        let mut seen = std::collections::HashSet::new();
        out.retain(|(i, _)| seen.insert(i.key.clone()));
        out.sort_by_key(|(i, _)| (i.frame.y, i.frame.x));
        Ok(out)
    }
}

impl MenuBarItems for MacMenuBar {
    fn capabilities(&self) -> Capability {
        if trusted() { Capability::available() } else { need_ax() }
    }

    fn backend(&self) -> Backend {
        let (os_version, os_build) = os_version();
        let ok = trusted();
        let clicks = vec![ClickButton::Left, ClickButton::Right, ClickButton::AltLeft];
        let divides = divides();
        Backend {
            id: if divides { menubar_divider::ID } else { ID }.into(),
            os_version,
            os_build,
            caps: BarCaps {
                hide: match (divides, ok) {
                    (true, true) => Capability::available(),
                    (true, false) => need_ax(),
                    _ => Capability::unsupported(HIDE),
                },
                enumerate: if ok { Capability::available() } else { need_ax() },
                reorder: Capability::unsupported(REORDER),
                activate: if ok { Capability::Available(clicks) } else { need_ax() },
                image: Capability::unsupported(IMAGE),
                decorate: Capability::available(),
                spacing: Capability::unsupported(SPACING),
                pointer: Capability::unsupported(if divides { POINTER_26 } else { POINTER }),
            },
            volatile: true,
            private_api: false,
            per_item: false,
            moves_pointer: true,
        }
    }

    fn areas(&self) -> PalResult<Vec<BarArea>> {
        Ok(read_areas())
    }

    fn snapshot(&self) -> PalResult<BarSnapshot> {
        let mut items = self.items()?;
        if !divides() {
            return Ok(BarSnapshot { items, divider: false, always_divider: false });
        }
        let m = menubar_divider::marks()?;
        for i in &mut items {
            i.zone = m.zone(&i.frame);
        }
        Ok(BarSnapshot { items, divider: m.divider.is_some(), always_divider: m.always.is_some() })
    }

    fn apply(&self, plan: &BarPlan) -> PalResult<()> {
        if !divides() {
            return Err(PalError::unsupported(HIDE));
        }
        if plan.layout.is_some() {
            return Err(PalError::unsupported(REORDER));
        }
        menubar_divider::apply(plan, || self.items())
    }

    /// 27에서는 메뉴바를 바꾸지 않으므로 되돌릴 것이 없다.
    fn restore(&self, _: &BarOriginal) -> PalResult<()> {
        if divides() { menubar_divider::restore() } else { Ok(()) }
    }

    fn activate(&self, key: &ItemKey, button: ClickButton) -> PalResult<()> {
        let (item, el) = self.read()?.into_iter().find(|(i, _)| i.key == *key).ok_or(PalError::NotFound)?;
        if item.locked {
            return Err(PalError::unsupported("pal.macos.menubar_locked"));
        }
        if button == ClickButton::Left {
            return match el.perform("AXPress") {
                Ok(()) | Err(AX_CANNOT_COMPLETE) => Ok(()),
                Err(e) => Err(PalError::Os(format!("AXPress {e}"))),
            };
        }
        // 화면에 없는 항목은 클릭할 자리가 없다. 다른 것을 누르지 않는다.
        if !item.visible {
            return Err(PalError::unsupported("pal.macos.menubar_offscreen_click"));
        }
        synth_click(&item.frame, button)
    }

    fn image(&self, _: &ItemKey) -> PalResult<Vec<u8>> {
        Err(PalError::unsupported(IMAGE))
    }

    fn spacing(&self) -> PalResult<Option<i32>> {
        Err(PalError::unsupported(SPACING))
    }

    fn set_spacing(&self, _: Option<i32>) -> PalResult<()> {
        Err(PalError::unsupported(SPACING))
    }

    fn open_os_settings(&self) -> PalResult<()> {
        let s = Command::new("/usr/bin/open").arg(SETTINGS_URL).status().map_err(|e| PalError::Os(e.to_string()))?;
        if s.success() { Ok(()) } else { Err(PalError::Os(format!("open {s}"))) }
    }

    /// 앱 실행·종료와 공간·화면 변경만 듣는다. 이미 떠 있는 앱이 항목을 더하면 다음 조회 때 보인다
    /// (알려 주는 공개 알림이 없고, 주기 조회는 하지 않는다).
    ///
    /// 듣는 쪽은 메뉴바 모듈 하나다. OS 관찰자는 한 번만 붙이고 받는 쪽을 바꿔 끼워, 모듈을 껐다 켜도 쌓이지 않는다.
    fn watch(&self, f: Listener<BarEvent>) {
        static CURRENT: Mutex<Option<menubar_divider::Emit>> = Mutex::new(None);
        static ONCE: std::sync::Once = std::sync::Once::new();
        *CURRENT.lock() = Some(Arc::from(f));
        let mut first = false;
        ONCE.call_once(|| first = true);
        if !first {
            return;
        }
        let f: menubar_divider::Emit = Arc::new(|e| {
            let to = CURRENT.lock().clone();
            if let Some(to) = to {
                to(e);
            }
        });
        menubar_divider::listen(f.clone());
        for (name, late) in [
            ("NSWorkspaceDidLaunchApplicationNotification", true),
            ("NSWorkspaceDidTerminateApplicationNotification", false),
        ] {
            let f = f.clone();
            ws::observe_workspace(name, move |_| {
                f(BarEvent::ItemsChanged);
                if late {
                    // 실행 알림은 앱이 항목을 만들기 전에 온다. 한 번만 더 본다.
                    let f = f.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(2));
                        f(BarEvent::ItemsChanged);
                    });
                }
            });
        }
        let g = f.clone();
        ws::observe_workspace("NSWorkspaceActiveSpaceDidChangeNotification", move |_| g(BarEvent::AreasChanged));
        let g = f.clone();
        crate::displays::MacDisplays.watch(Box::new(move |()| g(BarEvent::AreasChanged)));
        // 손쉬운 사용 목록이 바뀌면 오는 분산 알림. 오지 않아도 다음 조회가 권한 오류로 알아챈다.
        ws::observe_distributed("com.apple.accessibility.api", move |_| f(BarEvent::CapabilityChanged));
    }
}

#[cfg(test)]
mod tests {
    use objc2_foundation::{NSPoint, NSSize};

    use super::*;

    fn r(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    #[test]
    fn fr_mnb_025_names_prefer_unique_identifier() {
        let s = |v: &str| Some(v.to_string());
        let got = names(&[s("vpn"), None, s("dup"), s("dup"), s("7")]);
        let want = [("vpn", true), ("1", false), ("2", false), ("3", false), ("4", false)];
        assert_eq!(got, want.map(|(a, b)| (a.to_string(), b)));
    }

    #[test]
    fn notch_and_hidden_bar_geometry() {
        let f = r(0.0, 0.0, 1728.0, 1117.0);
        let (l, rt) = (r(0.0, 1085.0, 771.5, 32.0), r(956.5, 1085.0, 771.5, 32.0));
        let a = area(1117.0, f, r(0.0, 0.0, 1728.0, 1084.0), 32.0, l, rt);
        assert!(a.visible);
        assert_eq!(a.frame, Rect::new(0, 0, 1728, 33));
        assert_eq!(a.notch, Some(Rect::new(772, 0, 185, 32)));
        let areas = [a];
        assert!(on_bar(&Rect::new(1200, 0, 30, 33), &areas));
        assert!(!on_bar(&Rect::new(940, 0, 30, 33), &areas), "노치에 걸린다");
        assert!(!on_bar(&Rect::new(-400, 0, 30, 33), &areas) && !on_bar(&Rect::new(1200, 500, 30, 33), &areas));
        let a = area(1117.0, f, r(0.0, 0.0, 1728.0, 1085.0), 32.0, l, rt);
        assert!(!a.visible, "자동 숨김");
        // 위에 놓인 보조 화면: 노치가 없고 y가 음수다.
        let zero = r(0.0, 0.0, 0.0, 0.0);
        let a = area(1117.0, r(0.0, 1117.0, 1920.0, 1080.0), r(0.0, 1117.0, 1920.0, 1055.0), 0.0, zero, zero);
        assert_eq!((a.frame, a.notch), (Rect::new(0, -1080, 1920, 25), None));
    }

    /// 읽기만 한다. 권한이 없으면 묻지 않고 이유를 돌려준다.
    #[test]
    fn read_only_backend_is_honest() {
        let m = MacMenuBar;
        let b = m.backend();
        assert!(b.os_version[0] >= 12 && !b.os_build.is_empty() && !b.private_api);
        assert!(!b.caps.reorder.is_available());
        if !divides() {
            assert!(!b.caps.hide.is_available());
            assert!(m.apply(&BarPlan::default()).is_err());
        }
        let t = std::time::Instant::now();
        match m.snapshot() {
            Ok(s) => {
                assert!(trusted());
                let mut keys: Vec<_> = s.items.iter().map(|i| i.key.clone()).collect();
                let n = keys.len();
                keys.sort_by_key(|k| k.to_string());
                keys.dedup();
                assert_eq!(keys.len(), n);
                // 개수와 걸린 시간만 남긴다. 제목과 앱 이름은 출력하지 않는다.
                let count = |f: fn(&BarItem) -> bool| s.items.iter().filter(|i| f(i)).count();
                eprintln!(
                    "항목 {n}, 보임 {}, 잠김 {}, 고정 이름 {}, {:?}",
                    count(|i| i.visible),
                    count(|i| i.locked),
                    count(|i| i.stable),
                    t.elapsed()
                );
            }
            Err(e) => assert!(matches!(e, PalError::Blocked { .. }) && !trusted()),
        }
    }

    #[test]
    fn reasons_have_strings() {
        let c = x_i18n::Catalog::builtin();
        for k in [
            HIDE,
            REORDER,
            SPACING,
            IMAGE,
            POINTER,
            POINTER_26,
            ACCESSIBILITY,
            "pal.macos.menubar_locked",
            "pal.macos.menubar_offscreen_click",
        ] {
            assert!(c.has(x_i18n::Lang::Ko, k) && c.has(x_i18n::Lang::En, k), "{k}");
        }
    }
}
