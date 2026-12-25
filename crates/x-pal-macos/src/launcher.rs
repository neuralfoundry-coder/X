//! 런처: 선택 읽기, 글자 합성, 입력 소스 조회 (specs/01 §8.4, §8.6).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Once, mpsc};
use std::time::Duration;

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::string::CFString;
use core_foundation::url::CFURL;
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

fn refresh(tx: mpsc::Sender<()>) {
    OBSERVE.call_once(|| {
        ws::observe_distributed("com.apple.Carbon.TISNotifySelectedKeyboardInputSourceChanged", |_| {
            read_layout_on_main();
        });
    });
    read_layout_on_main();
    let _ = tx.send(());
}

/// 메인 큐에서 자판을 읽게 하고 잠깐 기다린다. 메인 루프가 돌지 않으면(시험 등) 모르는 채로 둔다.
pub fn input_state() -> InputState {
    let (tx, rx) = mpsc::channel::<()>();
    crate::context::on_main(Box::new(move || refresh(tx)));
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

/// 고른 항목의 상한. 항목마다 상대 앱에 묻는다.
const MAX_FILES: usize = 1000;
/// 목록 보기는 행 안쪽의 칸에 URL이 있다.
const URL_DEPTH: usize = 3;

fn elements(el: &CFType, name: &str) -> Vec<CFType> {
    ax_attr(el.as_CFTypeRef(), name)
        .and_then(|v| v.downcast::<CFArray>())
        .map(|a| a.iter().take(MAX_FILES).filter_map(|p| cf::borrowed(*p)).collect())
        .unwrap_or_default()
}

fn file_of(el: &CFType, depth: usize) -> Option<String> {
    let url = ax_attr(el.as_CFTypeRef(), "AXURL").and_then(|v| v.downcast::<CFURL>());
    if let Some(u) = url {
        // 웹 링크를 고른 것은 파일이 아니다.
        return u
            .get_string()
            .to_string()
            .starts_with("file:")
            .then(|| u.to_path())
            .flatten()?
            .to_str()
            .map(Into::into);
    }
    if depth == 0 {
        return None;
    }
    elements(el, "AXChildren").iter().take(8).find_map(|c| file_of(c, depth - 1))
}

fn selected_files(el: &CFType) -> Vec<String> {
    let items = ["AXSelectedChildren", "AXSelectedRows"].iter().map(|n| elements(el, n)).find(|v| !v.is_empty());
    items.unwrap_or_default().iter().filter_map(|i| file_of(i, URL_DEPTH)).collect()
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

    /// 초점 있는 요소의 `AXSelectedText`. 글이 없으면 고른 항목의 파일 URL을 찾는다(Finder).
    /// 둘 다 없으면 호출 쪽이 복사 합성으로 넘어간다.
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
        let focused = el.and_then(|e| ax_attr(e.as_CFTypeRef(), "AXFocusedUIElement")).filter(|f| {
            // 비밀번호 입력란의 선택은 읽지 않는다.
            ax_attr(f.as_CFTypeRef(), "AXSubrole").as_ref().and_then(cf::as_string).as_deref()
                != Some("AXSecureTextField")
        });
        let Some(f) = focused else { return Ok(Selected::default()) };
        let text = ax_attr(f.as_CFTypeRef(), "AXSelectedText").as_ref().and_then(cf::as_string);
        let files = if text.as_deref().is_none_or(str::is_empty) { selected_files(&f) } else { Vec::new() };
        Ok(Selected { text, files })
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

    /// 고른 항목에서 파일 경로를 찾는다. 권한이 없으면 이유와 함께 실패한다. 읽기만 한다.
    #[test]
    fn fr_arc_085_selection_read_is_harmless() {
        match MacSelection.read() {
            Ok(s) => assert!(s.files.iter().all(|f| f.starts_with('/'))),
            Err(e) => assert!(matches!(MacSelection.capabilities(), Capability::Blocked { .. }), "{e}"),
        }
    }

    /// 메인 루프가 없는 시험 프로세스에서도 막히지 않고 돌아온다. 읽기만 한다.
    #[test]
    fn input_state_does_not_block() {
        let t = std::time::Instant::now();
        let _ = input_state();
        assert!(t.elapsed() < Duration::from_secs(1));
    }
}
