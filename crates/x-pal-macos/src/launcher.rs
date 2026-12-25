//! 런처: 선택 읽기, 글자 합성, 입력 소스 조회 (specs/01 §8.4, §8.6).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Once, mpsc};
use std::time::Duration;

use core_foundation::base::{CFType, TCFType};
use core_foundation::string::CFString;
use core_foundation_sys::base::CFRelease;
use x_pal::{Capability, InputLayout, InputState, PalError, PalResult, Permission, Remedy, Selected, Selection};

use crate::cf;
use crate::ffi::*;
use crate::input::SYNTH_MARKER;
use crate::ws;

type TISInputSourceRef = *mut c_void;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    static kTISPropertyInputSourceID: CFStringRef;
    fn TISCopyCurrentKeyboardInputSource() -> TISInputSourceRef;
    fn TISGetInputSourceProperty(source: TISInputSourceRef, key: CFStringRef) -> *const c_void;
    fn IsSecureEventInputEnabled() -> u8;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventKeyboardSetUnicodeString(event: CGEventRef, length: usize, string: *const u16);
}

#[repr(C)]
struct DispatchQueue {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    static _dispatch_main_q: DispatchQueue;
    fn dispatch_async_f(queue: *const DispatchQueue, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

// ───────────────────────────── 입력 소스 ─────────────────────────────

const UNKNOWN: u8 = 0;
const LATIN: u8 = 1;
const DUBEOLSIK: u8 = 2;
const OTHER: u8 = 3;

/// 마지막으로 읽은 자판. 바뀔 때마다 알림으로 갱신한다.
static LAYOUT: AtomicU8 = AtomicU8::new(UNKNOWN);
static OBSERVE: Once = Once::new();

/// 입력 소스 ID → 자판. 글자 위치가 US와 같은 것만 `Latin`이다.
fn classify(id: &str) -> u8 {
    const US_LIKE: [&str; 6] = ["ABC", "US", "USExtended", "USInternational-PC", "British", "Australian"];
    if let Some(name) = id.strip_prefix("com.apple.keylayout.") {
        return if US_LIKE.contains(&name) { LATIN } else { OTHER };
    }
    if id == "com.apple.inputmethod.Korean.2SetKorean" || id.ends_with(".han2") {
        return DUBEOLSIK;
    }
    OTHER
}

/// 메인 스레드에서만 부른다. TIS 함수는 다른 스레드에서 부르면 앱을 멈춘다.
fn read_layout_on_main() {
    // SAFETY: 메인 스레드. Copy 규칙으로 받은 소스를 해제하고, 속성은 Get 규칙이라 해제하지 않는다.
    unsafe {
        let src = TISCopyCurrentKeyboardInputSource();
        if src.is_null() {
            return;
        }
        let id = TISGetInputSourceProperty(src, kTISPropertyInputSourceID) as CFStringRef;
        if !id.is_null() {
            let id = CFString::wrap_under_get_rule(id).to_string();
            LAYOUT.store(classify(&id), Ordering::Release);
        }
        CFRelease(src);
    }
}

extern "C" fn refresh(ctx: *mut c_void) {
    OBSERVE.call_once(|| {
        ws::observe_distributed("com.apple.Carbon.TISNotifySelectedKeyboardInputSourceChanged", |_| {
            read_layout_on_main();
        });
    });
    read_layout_on_main();
    // SAFETY: ctx는 아래에서 Box::into_raw로 넘긴 송신단이며 여기서 한 번만 되찾는다.
    let tx = unsafe { Box::from_raw(ctx as *mut mpsc::Sender<()>) };
    let _ = tx.send(());
}

/// 메인 큐에서 자판을 읽게 하고 잠깐 기다린다. 메인 루프가 돌지 않으면(시험 등) 모르는 채로 둔다.
pub fn input_state() -> InputState {
    let (tx, rx) = mpsc::channel::<()>();
    let ctx = Box::into_raw(Box::new(tx)) as *mut c_void;
    // SAFETY: 메인 큐는 프로세스 수명 동안 유효하고, ctx의 소유권은 refresh로 넘어간다.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, ctx, refresh) };
    let _ = rx.recv_timeout(Duration::from_millis(50));
    let layout = match LAYOUT.load(Ordering::Acquire) {
        LATIN => InputLayout::Latin,
        DUBEOLSIK => InputLayout::Dubeolsik,
        OTHER => InputLayout::Other,
        _ => InputLayout::Unknown,
    };
    // SAFETY: 인자 없는 조회.
    let secure = unsafe { IsSecureEventInputEnabled() != 0 };
    InputState { secure, layout }
}

// ───────────────────────────── 글자 합성 ─────────────────────────────

/// 한 이벤트에 실을 수 있는 UTF-16 단위.
const CHUNK: usize = 20;

/// 글자를 자판과 무관하게 넣는다. 서로게이트 쌍을 가르지 않는다.
pub fn type_text(text: &str) -> PalResult<()> {
    let mut buf: Vec<u16> = Vec::with_capacity(CHUNK);
    let mut tmp = [0u16; 2];
    for c in text.chars() {
        let units = c.encode_utf16(&mut tmp);
        if buf.len() + units.len() > CHUNK {
            post_unicode(&buf)?;
            buf.clear();
        }
        buf.extend_from_slice(units);
    }
    if buf.is_empty() { Ok(()) } else { post_unicode(&buf) }
}

fn post_unicode(units: &[u16]) -> PalResult<()> {
    // SAFETY: 원본 없는 키 이벤트에 길이를 맞춘 UTF-16 버퍼를 붙이고 표식을 달아 보낸 뒤 해제한다.
    unsafe {
        for down in [true, false] {
            let ev = CGEventCreateKeyboardEvent(std::ptr::null_mut(), 0, down);
            if ev.is_null() {
                return Err(PalError::Os("CGEventCreateKeyboardEvent".into()));
            }
            CGEventSetFlags(ev, 0);
            CGEventKeyboardSetUnicodeString(ev, units.len(), units.as_ptr());
            CGEventSetIntegerValueField(ev, kCGEventSourceUserData, SYNTH_MARKER);
            CGEventPost(kCGSessionEventTap, ev);
            CFRelease(ev as *const c_void);
        }
    }
    Ok(())
}

// ───────────────────────────── 선택 ─────────────────────────────

pub struct MacSelection;

fn ax_attr(el: AXUIElementRef, name: &str) -> Option<CFType> {
    let key = CFString::new(name);
    let mut out: CFTypeRef = std::ptr::null();
    // SAFETY: 유효한 요소와 키, 출력 포인터. 결과는 Copy 규칙(+1)이라 owned가 해제한다.
    let err = unsafe { AXUIElementCopyAttributeValue(el, key.as_concrete_TypeRef(), &mut out) };
    if err == kAXErrorSuccess { cf::owned(out) } else { None }
}

impl Selection for MacSelection {
    fn capabilities(&self) -> Capability {
        // SAFETY: 인자 없는 조회.
        if unsafe { AXIsProcessTrusted() != 0 } {
            Capability::available()
        } else {
            Capability::blocked("pal.macos.paste_accessibility", Remedy::GrantPermission(Permission::Accessibility))
        }
    }

    /// 초점 있는 요소의 `AXSelectedText`. Finder처럼 파일을 고르는 앱은 비어 있고,
    /// 호출 쪽이 복사 합성으로 파일 목록을 얻는다.
    fn read(&self) -> PalResult<Selected> {
        self.capabilities().require()?;
        let Some(app) = ws::frontmost() else { return Ok(Selected::default()) };
        // SAFETY: Create 규칙이라 +1을 받고 cf::owned가 해제한다. 응답 없는 앱에 오래 막히지 않게 제한을 둔다.
        let el = unsafe {
            let raw = AXUIElementCreateApplication(app.pid);
            if !raw.is_null() {
                AXUIElementSetMessagingTimeout(raw, 0.3);
            }
            cf::owned(raw)
        };
        let text = el
            .and_then(|e| ax_attr(e.as_CFTypeRef(), "AXFocusedUIElement"))
            .filter(|f| {
                // 비밀번호 입력란의 선택은 읽지 않는다.
                ax_attr(f.as_CFTypeRef(), "AXSubrole").as_ref().and_then(cf::as_string).as_deref()
                    != Some("AXSecureTextField")
            })
            .and_then(|f| ax_attr(f.as_CFTypeRef(), "AXSelectedText"))
            .as_ref()
            .and_then(cf::as_string);
        Ok(Selected { text, files: Vec::new() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_ids() {
        assert_eq!(classify("com.apple.keylayout.ABC"), LATIN);
        assert_eq!(classify("com.apple.keylayout.Dvorak"), OTHER);
        assert_eq!(classify("com.apple.inputmethod.Korean.2SetKorean"), DUBEOLSIK);
        assert_eq!(classify("com.apple.inputmethod.Korean.3SetKorean"), OTHER);
        assert_eq!(classify("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese"), OTHER);
    }

    /// 메인 루프가 없는 시험 프로세스에서도 막히지 않고 돌아온다. 읽기만 한다.
    #[test]
    fn input_state_does_not_block() {
        let t = std::time::Instant::now();
        let _ = input_state();
        assert!(t.elapsed() < Duration::from_secs(1));
    }
}
