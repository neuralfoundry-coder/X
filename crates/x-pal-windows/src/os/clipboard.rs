//! 클립보드와 붙여넣기 (specs/04 §8.5).

use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, DestroyWindow, HWND_MESSAGE};
use windows::core::{HSTRING, w};
use x_pal::input::Key;
use x_pal::{
    Capability, ClipContent, ClipFormats, ClipSnapshot, Clipboard, InputState, PalError, PalResult, TextInjection,
};

use super::{from_wide, hub, os_err, process, wide};
use crate::clip::*;

/// 한 항목에서 읽는 크기의 상한.
const MAX_BYTES: usize = 256 << 20;

/// 되돌리려고 떠 두는 사본의 상한.
const SNAPSHOT_MAX: usize = 64 << 20;

/// 열린 클립보드. 버리면 닫는다.
struct Open;

impl Open {
    /// 다른 프로그램이 잠깐 열고 있을 수 있어 몇 번 다시 해 본다.
    fn new(owner: Option<HWND>) -> PalResult<Self> {
        for i in 0..10 {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(10));
            }
            // SAFETY: owner는 이 스레드가 만든 창이거나 없다.
            if unsafe { OpenClipboard(owner) }.is_ok() {
                return Ok(Self);
            }
        }
        Err(PalError::Timeout)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: 이 스레드가 연 클립보드를 닫는다.
        let _ = unsafe { CloseClipboard() };
    }
}

fn format(name: &str) -> u32 {
    // SAFETY: 살아 있는 널 종료 문자열.
    unsafe { RegisterClipboardFormatW(&HSTRING::from(name)) }
}

fn has(f: u32) -> bool {
    // SAFETY: 값 인자 하나의 조회.
    f != 0 && unsafe { IsClipboardFormatAvailable(f) }.is_ok()
}

/// 형식 하나의 바이트. 클립보드가 열려 있어야 한다.
fn get(_: &Open, f: u32) -> Option<Vec<u8>> {
    if !has(f) {
        return None;
    }
    // SAFETY: 핸들은 클립보드가 닫힐 때까지 유효하다. 잠근 동안 크기만큼 복사하고 푼다.
    unsafe {
        let h = HGLOBAL(GetClipboardData(f).ok()?.0);
        let n = GlobalSize(h);
        if n > MAX_BYTES {
            return None;
        }
        let p = GlobalLock(h) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, n).to_vec();
        let _ = GlobalUnlock(h);
        Some(v)
    }
}

fn put(_: &Open, f: u32, bytes: &[u8]) -> PalResult<()> {
    // SAFETY: 새로 잡은 메모리에 그 크기만큼 쓴다. 넘겨주는 데 성공하면 OS가 소유하고, 실패하면 우리가 푼다.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).map_err(os_err("GlobalAlloc"))?;
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return Err(PalError::Os("GlobalLock".into()));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        if let Err(e) = SetClipboardData(f, Some(HANDLE(h.0))) {
            let _ = GlobalFree(Some(h));
            return Err(os_err("SetClipboardData")(e));
        }
    }
    Ok(())
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: OS가 넘긴 인자를 그대로 돌려준다.
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn utf16(b: &[u8]) -> String {
    from_wide(&b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>())
}

/// 형식과 표식만 본다. 내용은 읽지 않는다.
fn marks(open: &Open) -> ClipFormats {
    let history =
        get(open, format(F_IN_HISTORY)).and_then(|b| Some(u32::from_le_bytes(b.first_chunk::<4>().copied()?)));
    ClipFormats {
        concealed: concealed(has(format(F_EXCLUDE)), has(format(F_VIEWER_IGNORE)), history),
        transient: has(format(F_TRANSIENT)),
        from_self: has(format(F_SELF)),
        source_app: None,
    }
}

fn source_app() -> Option<String> {
    // SAFETY: 인자 없는 조회.
    let owner = unsafe { GetClipboardOwner() }.ok()?;
    process::exe_name(super::windows::pid_of(owner))
}

/// 형식 번호를 다른 프로세스에서도 통하는 이름으로. 표준 형식은 `#번호`다.
fn format_name(f: u32) -> String {
    let mut b = [0u16; 256];
    // SAFETY: 버퍼의 길이를 알고 있다. 표준 형식이면 0을 돌려준다.
    let n = unsafe { GetClipboardFormatNameW(f, &mut b) };
    if n > 0 { String::from_utf16_lossy(&b[..n as usize]) } else { format!("#{f}") }
}

fn format_number(name: &str) -> u32 {
    name.strip_prefix('#').and_then(|n| n.parse().ok()).unwrap_or_else(|| format(name))
}

/// 클립보드를 비우고 채운다. 주인 창이 없으면 비운 뒤 넣기가 실패한다. 즉시 넣으므로 창은 곧 없애도 된다.
fn replace(fill: impl FnOnce(&Open) -> PalResult<()>) -> PalResult<()> {
    let owner = hub::create_window(w!("XAgentClip"), Some(proc), Some(HWND_MESSAGE))
        .ok_or_else(|| PalError::Os("CreateWindow".into()))?;
    let r = (|| {
        let open = Open::new(Some(owner))?;
        // SAFETY: 이 스레드가 연 클립보드.
        unsafe { EmptyClipboard() }.map_err(os_err("EmptyClipboard"))?;
        fill(&open)
    })();
    // SAFETY: 이 스레드가 만든 창.
    let _ = unsafe { DestroyWindow(owner) };
    r
}

pub struct WinClipboard;

impl Clipboard for WinClipboard {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn change_count(&self) -> PalResult<u64> {
        // SAFETY: 인자 없는 조회.
        Ok(unsafe { GetClipboardSequenceNumber() } as u64)
    }

    fn read(&self) -> PalResult<ClipContent> {
        let open = Open::new(None)?;
        let m = marks(&open);
        let mut c = ClipContent {
            concealed: m.concealed,
            transient: m.transient,
            from_self: m.from_self,
            ..Default::default()
        };
        // 숨김 항목은 내용을 읽지 않는다 (FR-LAU-074).
        let mut dib = None;
        if !c.concealed {
            c.text = get(&open, CF_UNICODETEXT.0 as u32).map(|b| utf16(&b));
            c.files = get(&open, CF_HDROP.0 as u32).map(|b| decode_dropfiles(&b)).unwrap_or_default();
            c.rtf = get(&open, format(F_RTF));
            c.html = get(&open, format(F_HTML)).and_then(|b| decode_html(&b));
            c.image_png = get(&open, format(F_PNG));
            if c.image_png.is_none() {
                dib = get(&open, CF_DIB.0 as u32);
            }
        }
        let source = source_app();
        drop(open);
        // 변환은 오래 걸릴 수 있어 클립보드를 닫은 뒤 한다.
        if let Some(d) = dib {
            c.image_png = decode_dib(&d).and_then(|i| encode_png(&i));
        }
        c.source_app = source;
        Ok(c)
    }

    fn write(&self, content: &ClipContent) -> PalResult<()> {
        let dib = content.image_png.as_deref().and_then(decode_png).map(|i| encode_dib(&i));
        replace(|open| {
            if content.concealed {
                put(open, format(F_EXCLUDE), &[0])?;
                put(open, format(F_IN_HISTORY), &0u32.to_le_bytes())?;
                put(open, format(F_IN_CLOUD), &0u32.to_le_bytes())?;
            }
            if content.transient {
                put(open, format(F_TRANSIENT), &[0])?;
            }
            put(open, format(F_SELF), &[0])?;
            if !content.files.is_empty() {
                put(open, CF_HDROP.0 as u32, &encode_dropfiles(&content.files))?;
            }
            if let Some(t) = &content.text {
                let b: Vec<u8> = wide(t).into_iter().flat_map(u16::to_le_bytes).collect();
                put(open, CF_UNICODETEXT.0 as u32, &b)?;
            }
            if let Some(r) = &content.rtf {
                put(open, format(F_RTF), r)?;
            }
            if let Some(h) = &content.html {
                put(open, format(F_HTML), &encode_html(h))?;
            }
            if let Some(p) = &content.image_png {
                put(open, format(F_PNG), p)?;
            }
            if let Some(d) = &dib {
                put(open, CF_DIB.0 as u32, d)?;
            }
            Ok(())
        })
    }

    fn formats(&self) -> PalResult<ClipFormats> {
        let open = Open::new(None)?;
        Ok(ClipFormats { source_app: source_app(), ..marks(&open) })
    }

    fn take_snapshot(&self) -> PalResult<ClipSnapshot> {
        let open = Open::new(None)?;
        let (mut f, mut total, mut one) = (0, 0, Vec::new());
        loop {
            // SAFETY: 이 스레드가 연 클립보드. 0이면 처음부터, 끝나면 0을 준다.
            f = unsafe { EnumClipboardFormats(f) };
            if f == 0 {
                break;
            }
            if let Some(b) = copyable(f).then(|| get(&open, f)).flatten() {
                total += b.len();
                if total > SNAPSHOT_MAX {
                    return Err(PalError::Rejected { reason: "pal.common.unsupported".into() });
                }
                one.push((format_name(f), b));
            }
        }
        // Windows의 클립보드는 항목이 하나다.
        Ok(ClipSnapshot(if one.is_empty() { Vec::new() } else { vec![one] }))
    }

    fn restore(&self, snapshot: &ClipSnapshot) -> PalResult<()> {
        replace(|open| snapshot.0.iter().flatten().try_for_each(|(f, b)| put(open, format_number(f), b)))
    }
}

pub struct WinText;

impl TextInjection for WinText {
    /// 관리자 권한 창이 앞에 있을 때만 막힌다. 그때그때 달라 능력이 아니라 오류로 알린다.
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn paste(&self) -> PalResult<()> {
        super::input::ctrl(b'V')
    }

    fn copy(&self) -> PalResult<()> {
        super::input::ctrl(b'C')
    }

    fn tap(&self, key: Key, count: usize) -> PalResult<()> {
        super::input::tap(key, count)
    }

    fn type_text(&self, text: &str) -> PalResult<()> {
        super::input::type_text(text)
    }

    fn input_state(&self) -> PalResult<InputState> {
        Ok(InputState { secure: super::selection::password_focused(), layout: super::host::input_layout() })
    }
}
