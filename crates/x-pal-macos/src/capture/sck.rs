//! ScreenCaptureKit: 대상 고르기와 정지 화면 (FR-CAP-001–004, 090–094).

use std::ffi::c_void;
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use core_foundation::base::{CFType, TCFType};
use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetValueAtIndex};
use core_foundation_sys::dictionary::CFDictionaryRef;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::CGRect;
use objc2_core_graphics::CGEvent;
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::*;
use parking_lot::Mutex;
use x_i18n::LocalizedText;
use x_pal::*;

use super::image::{from_cg, os, rect};
use crate::cf;

/// 창 서버가 답하지 않을 때의 한도.
const WAIT: Duration = Duration::from_secs(10);

/// 스레드 사이로 넘기는 Objective-C 객체.
pub struct Moved<T>(pub T);
// SAFETY: SCK의 필터·콘텐츠·이미지는 만든 뒤 바뀌지 않고, 한 번에 한 스레드만 쥔다.
unsafe impl<T> Send for Moved<T> {}

pub fn sck_error(e: Option<&NSError>) -> PalError {
    match e.map(|e| e.code()) {
        // SCStreamErrorUserDeclined
        Some(-3801) => PalError::Blocked {
            reason: LocalizedText::new("pal.macos.screen_recording"),
            remedy: Remedy::GrantPermission(Permission::ScreenRecording),
        },
        code => os(&format!("ScreenCaptureKit {}", code.unwrap_or(0))),
    }
}

fn content() -> PalResult<Retained<SCShareableContent>> {
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |c: *mut SCShareableContent, e: *mut NSError| {
        // SAFETY: 콜백 동안 유효한 객체다. retain해서 넘긴다.
        let r = unsafe {
            match Retained::retain(c) {
                Some(c) => Ok(Moved(c)),
                None => Err(sck_error(e.as_ref())),
            }
        };
        let _ = tx.send(r);
    });
    // SAFETY: 블록은 'static 값만 쥔다.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            false, true, &done,
        );
    }
    rx.recv_timeout(WAIT).map_err(|_| PalError::Timeout)?.map(|c| c.0)
}

/// 캡처 대상을 SCK 필터로 옮긴 것.
pub struct Source {
    pub filter: Retained<SCContentFilter>,
    /// 디스플레이 안에서 잘라낼 부분 (그 디스플레이의 논리 좌표).
    pub crop: Option<CGRect>,
    /// 찍히는 부분의 전역 논리 좌표.
    pub frame: RectF,
    pub scale: f64,
}

pub fn source(picks: &Picks, target: &CaptureTarget, o: &CaptureOptions) -> PalResult<Source> {
    // SAFETY: SCK 객체의 조회와 생성. 배열과 필터는 retain된다.
    unsafe {
        let (filter, crop, frame) = match target {
            CaptureTarget::Picked(id) => {
                let f = picks.get(*id).ok_or(PalError::NotFound)?;
                let r = f.contentRect();
                (f, None, r)
            }
            CaptureTarget::Window(id) => {
                let c = content()?;
                let w = c.windows().iter().find(|w| w.windowID() == *id).ok_or(PalError::NotFound)?;
                let f = SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), &w);
                (f, None, w.frame())
            }
            CaptureTarget::Display { id, rect: part } => {
                let c = content()?;
                let want = crate::displays::direct_id(id).ok_or(PalError::NotFound)?;
                let d = c.displays().iter().find(|d| d.displayID() == want).ok_or(PalError::NotFound)?;
                let me = std::process::id() as i32;
                let own: Vec<_> = c.applications().iter().filter(|a| a.processID() == me).collect();
                // 제외한 앱의 창이면 남고, 다른 앱의 창이면 빠진다 (SCStream.h).
                let except: Vec<_> = c
                    .windows()
                    .iter()
                    .filter(|w| {
                        let mine = w.owningApplication().is_some_and(|a| a.processID() == me);
                        if mine {
                            o.keep_own.contains(&w.windowID())
                        } else {
                            o.hide_desktop_icons && is_desktop_icon(w)
                        }
                    })
                    .collect();
                let f = SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                    SCContentFilter::alloc(),
                    &d,
                    &NSArray::from_retained_slice(&own),
                    &NSArray::from_retained_slice(&except),
                );
                let whole = d.frame();
                match part {
                    Some(p) => {
                        let local = rect(p.x - whole.origin.x, p.y - whole.origin.y, p.w, p.h);
                        (f, Some(local), rect(p.x, p.y, p.w, p.h))
                    }
                    None => (f, None, whole),
                }
            }
        };
        let scale = f64::from(filter.pointPixelScale()).max(1.0);
        let frame = RectF::new(frame.origin.x, frame.origin.y, frame.size.width, frame.size.height);
        if frame.w <= 0.0 || frame.h <= 0.0 {
            return Err(PalError::NotFound);
        }
        Ok(Source { filter, crop, frame, scale })
    }
}

/// 바탕화면 아이콘은 Finder가 데스크톱 아이콘 층에 띄운 창이다. 배경 그림은 다른 층이라 남는다.
///
/// # Safety
/// `w`는 유효한 SCWindow다.
unsafe fn is_desktop_icon(w: &SCWindow) -> bool {
    // SAFETY: 호출자가 유효한 창을 넘긴다. CGWindowLevelForKey는 순수 조회다.
    unsafe {
        w.windowLayer() == CGWindowLevelForKey(DESKTOP_ICON_LEVEL_KEY) as isize
            && w.owningApplication().is_some_and(|a| a.bundleIdentifier().to_string() == "com.apple.finder")
    }
}

pub fn still(picks: &Picks, target: &CaptureTarget, o: &CaptureOptions) -> PalResult<PixelImage> {
    let s = source(picks, target, o)?;
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |out: *mut SCScreenshotOutput, e: *mut NSError| {
        // SAFETY: 콜백 동안 유효한 객체다. 이미지는 retain된 채로 넘어온다.
        let r = unsafe { out.as_ref().and_then(|o| o.sdrImage()).map(Moved).ok_or_else(|| sck_error(e.as_ref())) };
        let _ = tx.send(r);
    });
    // SAFETY: 설정을 마친 뒤 한 번 부른다. 블록은 'static 값만 쥔다.
    unsafe {
        let c = SCScreenshotConfiguration::new();
        c.setShowsCursor(o.cursor);
        c.setIgnoreShadows(!o.shadow);
        c.setDynamicRange(SCScreenshotDynamicRange::SDR);
        if matches!(target, CaptureTarget::Display { .. }) {
            // 물리 픽셀 그대로. 창은 그림자까지 담도록 시스템이 크기를 정한다.
            c.setWidth((s.frame.w * s.scale).round() as isize);
            c.setHeight((s.frame.h * s.scale).round() as isize);
            if let Some(r) = s.crop {
                c.setSourceRect(r);
            }
        }
        SCScreenshotManager::captureScreenshotWithFilter_configuration_completionHandler(&s.filter, &c, Some(&done));
    }
    let img = rx.recv_timeout(WAIT).map_err(|_| PalError::Timeout)??;
    from_cg(&img.0, s.scale as f32)
}

// ───────────────────────────── 창 목록·포인터 ─────────────────────────────

const DESKTOP_ICON_LEVEL_KEY: i32 = 18;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowLevelForKey(key: i32) -> i32;
}

fn window_dicts(option: u32, relative: u32) -> Vec<CFType> {
    // SAFETY: Copy 규칙으로 CFArray<CFDictionary>를 돌려준다. 원소는 retain해서 감싼다.
    unsafe {
        let Some(list) = cf::owned(crate::ffi::CGWindowListCopyWindowInfo(option, relative) as *const c_void) else {
            return Vec::new();
        };
        let arr = list.as_CFTypeRef() as core_foundation_sys::array::CFArrayRef;
        (0..CFArrayGetCount(arr)).filter_map(|i| cf::borrowed(CFArrayGetValueAtIndex(arr, i))).collect()
    }
}

fn bounds(d: CFDictionaryRef) -> Option<Rect> {
    let b = cf::dict_get(d, "kCGWindowBounds")?;
    let b = cf::as_dict_ref(&b)?;
    let n = |k| cf::dict_get(b, k).as_ref().and_then(cf::as_f64).map(|v| v.round() as i32);
    Some(Rect::new(n("X")?, n("Y")?, n("Width")?, n("Height")?))
}

/// 화면에 보이는 보통 창, 앞에서 뒤 순서. 제목은 화면 기록 권한이 있을 때만 채워진다.
pub fn windows() -> PalResult<Vec<CaptureWindow>> {
    let me = std::process::id() as i64;
    // OnScreenOnly | ExcludeDesktopElements
    let list = window_dicts(1 | 16, 0);
    Ok(list
        .iter()
        .filter_map(|v| {
            let d = cf::as_dict_ref(v)?;
            let pid = cf::dict_i64(d, "kCGWindowOwnerPID")?;
            let alpha = cf::dict_get(d, "kCGWindowAlpha").as_ref().and_then(cf::as_f64).unwrap_or(1.0);
            // 층 0이 보통 창이다. 메뉴바, Dock, 알림은 뺀다.
            if pid == me || cf::dict_i64(d, "kCGWindowLayer")? != 0 || alpha < 0.01 {
                return None;
            }
            let frame = bounds(d).filter(|r| r.w >= 20 && r.h >= 20)?;
            Some(CaptureWindow {
                id: u32::try_from(cf::dict_i64(d, "kCGWindowNumber")?).ok()?,
                pid: pid as i32,
                app_id: bundle_id(pid as i32).unwrap_or_default(),
                app_name: cf::dict_string(d, "kCGWindowOwnerName").unwrap_or_default(),
                title: cf::dict_string(d, "kCGWindowName").unwrap_or_default(),
                frame,
            })
        })
        .collect())
}

fn bundle_id(pid: i32) -> Option<String> {
    use objc2::class;
    use objc2::runtime::AnyObject;
    // SAFETY: NSRunningApplication은 스레드에 안전하다고 문서에 적혀 있다.
    unsafe {
        let app: Option<Retained<AnyObject>> =
            msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid];
        let id: Option<Retained<objc2_foundation::NSString>> = msg_send![&*app?, bundleIdentifier];
        id.map(|s| s.to_string())
    }
}

/// 창의 지금 위치. 닫혔으면 `None`.
pub fn window_frame(id: u32) -> Option<Rect> {
    // IncludingWindow
    window_dicts(8, id).first().and_then(cf::as_dict_ref).and_then(bounds)
}

pub fn pointer() -> PalResult<Point> {
    // 빈 이벤트에는 지금 포인터 위치가 담긴다.
    let e = CGEvent::new(None).ok_or_else(|| os("CGEvent"))?;
    let p = CGEvent::location(Some(&e));
    Ok(Point { x: p.x.floor() as i32, y: p.y.floor() as i32 })
}

// ───────────────────────────── 시스템 선택기 (FR-CAP-094) ─────────────────────────────

type Picked = Option<Moved<Retained<SCContentFilter>>>;

struct ObserverIvars {
    tx: Mutex<mpsc::Sender<Result<Picked, PalError>>>,
}

define_class!(
    // SAFETY: NSObject는 상속 조건이 없고 Drop을 구현하지 않는다.
    #[unsafe(super(NSObject))]
    #[name = "XCapturePickerObserver"]
    #[ivars = ObserverIvars]
    struct Observer;

    // SAFETY: 요구 사항이 없다.
    unsafe impl NSObjectProtocol for Observer {}

    // SAFETY: 메서드 시그니처가 헤더와 같다.
    unsafe impl SCContentSharingPickerObserver for Observer {
        #[unsafe(method(contentSharingPicker:didCancelForStream:))]
        fn did_cancel(&self, _picker: &SCContentSharingPicker, _stream: Option<&SCStream>) {
            let _ = self.ivars().tx.lock().send(Ok(None));
        }
        #[unsafe(method(contentSharingPicker:didUpdateWithFilter:forStream:))]
        fn did_update(&self, _picker: &SCContentSharingPicker, filter: &SCContentFilter, _stream: Option<&SCStream>) {
            // SAFETY: 살아 있는 객체를 retain한다.
            let f = unsafe { Retained::retain(filter as *const _ as *mut SCContentFilter) };
            let _ = self.ivars().tx.lock().send(Ok(f.map(Moved)));
        }
        #[unsafe(method(contentSharingPickerStartDidFailWithError:))]
        fn did_fail(&self, error: &NSError) {
            let _ = self.ivars().tx.lock().send(Err(sck_error(Some(error))));
        }
    }
);

/// 고른 대상. 마지막 하나만 쥔다.
#[derive(Default)]
pub struct Picks(Mutex<(u64, Option<Moved<Retained<SCContentFilter>>>)>);

impl Picks {
    fn get(&self, id: u64) -> Option<Retained<SCContentFilter>> {
        let g = self.0.lock();
        g.1.as_ref().filter(|_| g.0 == id).map(|m| m.0.clone())
    }

    /// 사용자가 고를 때까지 기다린다. 선택기는 별도 권한 없이 고른 것만 찍게 해 준다.
    pub fn pick(&self) -> PalResult<CaptureTarget> {
        let (tx, rx) = mpsc::channel();
        let o = Observer::alloc().set_ivars(ObserverIvars { tx: Mutex::new(tx) });
        // SAFETY: NSObject의 init.
        let o: Retained<Observer> = unsafe { msg_send![super(o), init] };
        let shown = Moved(o.clone());
        DispatchQueue::main().exec_async(move || {
            let shown = shown;
            // SAFETY: 선택기는 메인 스레드에서 띄운다.
            unsafe {
                let p = SCContentSharingPicker::sharedPicker();
                p.addObserver(ProtocolObject::from_ref(&*shown.0));
                p.setActive(true);
                p.present();
            }
        });
        let r = rx.recv_timeout(Duration::from_secs(300));
        let gone = Moved(o);
        DispatchQueue::main().exec_async(move || {
            let gone = gone;
            // SAFETY: 위와 같다.
            unsafe {
                let p = SCContentSharingPicker::sharedPicker();
                p.removeObserver(ProtocolObject::from_ref(&*gone.0));
                p.setActive(false);
            }
        });
        let f = r.map_err(|_| PalError::Timeout)??.ok_or(PalError::NotFound)?;
        let mut g = self.0.lock();
        g.0 += 1;
        g.1 = Some(f);
        Ok(CaptureTarget::Picked(g.0))
    }
}
