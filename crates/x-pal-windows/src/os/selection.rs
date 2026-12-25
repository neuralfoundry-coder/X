//! UI Automation: 선택한 글, 비밀번호 입력란 판정, 창 안 요소의 경계 (specs/01 §8.4, FR-CAP-012).

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_PASSWORD, GUITHREADINFO, GWL_STYLE, GetGUIThreadInfo, GetWindowLongPtrW,
};
use windows::core::Interface;
use x_pal::{Capability, PalResult, Rect, Selected, Selection};

use super::{com, displays, os_err, windows as win};

/// 응답하지 않는 앱을 기다리는 한도 (ms).
const TIMEOUT_MS: u32 = 300;
/// 한 번에 가져오는 글자 수.
const MAX_TEXT: i32 = 1 << 20;
const MAX_ELEMENTS: i32 = 5_000;

fn automation() -> windows::core::Result<IUIAutomation2> {
    com();
    // SAFETY: 이 스레드에서 COM을 초기화했다. 시간 제한은 이 객체에만 듣는다.
    unsafe {
        let a: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        a.SetConnectionTimeout(TIMEOUT_MS)?;
        a.SetTransactionTimeout(TIMEOUT_MS)?;
        // 초점이 바뀌지 않게 한다.
        a.SetAutoSetFocus(false)?;
        Ok(a)
    }
}

/// 초점이 비밀번호 입력란에 있는가. 물을 수 없으면 아니라고 본다.
pub fn password_focused() -> bool {
    let mut i = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    // SAFETY: 크기를 적은 출력 구조체. 0은 앞에 있는 스레드다. 스타일은 읽기 전용 조회다.
    let edit = unsafe {
        GetGUIThreadInfo(0, &mut i).is_ok()
            && !i.hwndFocus.is_invalid()
            && win::class_of(i.hwndFocus).to_ascii_lowercase().contains("edit")
            && GetWindowLongPtrW(i.hwndFocus, GWL_STYLE) as u32 & ES_PASSWORD as u32 != 0
    };
    // SAFETY: 살아 있는 객체의 조회.
    edit || automation().and_then(|a| unsafe { a.GetFocusedElement()?.CurrentIsPassword() }).is_ok_and(|b| b.as_bool())
}

fn selected_text() -> windows::core::Result<Option<String>> {
    let a = automation()?;
    // SAFETY: 살아 있는 객체의 조회. 패턴이 없으면 빈 포인터라 cast가 실패한다.
    unsafe {
        let e = a.GetFocusedElement()?;
        if e.CurrentIsPassword()?.as_bool() {
            return Ok(None);
        }
        let Ok(p) = e.GetCurrentPattern(UIA_TextPatternId).and_then(|p| p.cast::<IUIAutomationTextPattern>()) else {
            return Ok(None);
        };
        let ranges = p.GetSelection()?;
        let mut out = String::new();
        for i in 0..ranges.Length()? {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&ranges.GetElement(i)?.GetText(MAX_TEXT)?.to_string());
        }
        Ok((!out.is_empty()).then_some(out))
    }
}

/// 창 안에서 화면에 보이는 요소의 경계 (논리 좌표).
pub fn element_frames(h: HWND) -> PalResult<Vec<Rect>> {
    let get = || -> windows::core::Result<Vec<Rect>> {
        let a = automation()?;
        // SAFETY: 살아 있는 객체의 조회. 경계는 한 번에 가져온 사본에서 읽는다.
        unsafe {
            let cache = a.CreateCacheRequest()?;
            cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
            cache.AddProperty(UIA_IsOffscreenPropertyId)?;
            cache.SetAutomationElementMode(AutomationElementMode_None)?;
            let root = a.ElementFromHandle(h)?;
            let all = root.FindAllBuildCache(TreeScope_Descendants, &a.ControlViewCondition()?, &cache)?;
            let map = displays::map();
            let mut out = Vec::new();
            for i in 0..all.Length()?.min(MAX_ELEMENTS) {
                let e = all.GetElement(i)?;
                if e.CachedIsOffscreen()?.as_bool() {
                    continue;
                }
                let r = displays::rect(&e.CachedBoundingRectangle()?);
                if r.w > 0 && r.h > 0 {
                    out.push(map.rect_to_logical(r));
                }
            }
            Ok(out)
        }
    };
    get().map_err(os_err("UIAutomation"))
}

pub struct WinSelection;

impl Selection for WinSelection {
    /// 권한이 필요 없다. 앱이 선택을 알려 주지 않으면 빈 값이고, 부르는 쪽이 복사 합성으로 넘어간다.
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn read(&self) -> PalResult<Selected> {
        if !win::foreground_controllable() {
            return Err(win::elevated_error());
        }
        Ok(Selected { text: selected_text().unwrap_or_default(), files: Vec::new() })
    }
}
