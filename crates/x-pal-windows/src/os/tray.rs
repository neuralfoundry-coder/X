//! 작업 표시줄 트레이 아이콘의 숨김 (specs/03, Windows 11).
//!
//! 탐색기가 `NotifyIconSettings`에 아이콘마다 적어 두는 `IsPromoted`를 바꾼다. 설정 앱의 스위치와 같은 값이지만
//! 문서화되지 않았으므로 비공개 방식으로 보고한다. 탐색기를 건드리거나 다시 시작하지 않는다.

use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use windows::Win32::Foundation::{ERROR_SUCCESS, FILETIME};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetCursorPos, GetWindowRect};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};
use x_i18n::LocalizedText;
use x_pal::menubar::*;
use x_pal::{Capability, Displays, Listener, PalError, PalResult};

use super::{displays, from_wide, shell_open, win32};
use crate::text::{TrayEntry, tray_item};
use crate::values::file_name;

const ROOT: PCWSTR = w!("Control Panel\\NotifyIconSettings");
const BUILD: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
const REASON: &str = "pal.win.tray_limited";

struct Key(HKEY);

// SAFETY: 레지스트리 핸들은 어느 스레드에서나 쓸 수 있다.
unsafe impl Send for Key {}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: 우리가 연 키를 한 번만 닫는다.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn open(access: REG_SAM_FLAGS) -> Option<Key> {
    let mut k = HKEY::default();
    // SAFETY: 정적 문자열과 출력 핸들.
    let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, ROOT, None, access, &mut k) };
    (r == ERROR_SUCCESS).then_some(Key(k))
}

pub fn string(root: HKEY, sub: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut b = [0u16; 1024];
    let mut n = size_of_val(&b) as u32;
    // SAFETY: 버퍼와 그 바이트 크기. RegGetValue는 널 종료를 보장한다.
    let r = unsafe { RegGetValueW(root, sub, name, RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as *mut _), Some(&mut n)) };
    (r == ERROR_SUCCESS).then(|| from_wide(&b))
}

pub fn dword(root: HKEY, sub: PCWSTR, name: PCWSTR) -> Option<u32> {
    let (mut v, mut n) = (0u32, 4u32);
    // SAFETY: 4바이트 값과 그 크기.
    let r = unsafe {
        RegGetValueW(root, sub, name, RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut n))
    };
    (r == ERROR_SUCCESS).then_some(v)
}

fn entries() -> PalResult<Vec<TrayEntry>> {
    let k = open(KEY_READ).ok_or_else(|| PalError::unsupported("pal.win.tray_old"))?;
    let mut out = Vec::new();
    for i in 0.. {
        let mut b = [0u16; 256];
        let mut n = b.len() as u32;
        // SAFETY: 버퍼와 글자 수. 필요 없는 출력은 비운다.
        let r = unsafe {
            RegEnumKeyExW(k.0, i, Some(PWSTR(b.as_mut_ptr())), &mut n, None, None, None, None::<*mut FILETIME>)
        };
        if r != ERROR_SUCCESS {
            break;
        }
        let subkey = from_wide(&b);
        let h = HSTRING::from(&subkey);
        let s = |name| string(k.0, PCWSTR(h.as_ptr()), name).unwrap_or_default();
        out.push(TrayEntry {
            executable: s(w!("ExecutablePath")),
            tooltip: s(w!("InitialTooltip")),
            promoted: dword(k.0, PCWSTR(h.as_ptr()), w!("IsPromoted")),
            subkey,
        });
    }
    Ok(out)
}

fn own_exe() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        std::env::current_exe().map(|p| file_name(&p.to_string_lossy()).to_string()).unwrap_or_default()
    })
}

fn items() -> PalResult<Vec<BarItem>> {
    Ok(entries()?.iter().filter_map(|e| tray_item(e, own_exe())).collect())
}

fn promote(k: &Key, subkey: &str, on: bool) -> PalResult<()> {
    let v = on as u32;
    // SAFETY: 4바이트 값과 그 크기.
    let r = unsafe {
        RegSetKeyValueW(
            k.0,
            &HSTRING::from(subkey),
            w!("IsPromoted"),
            REG_DWORD.0,
            Some(&v as *const u32 as *const _),
            4,
        )
    };
    win32("RegSetKeyValue", r.0)
}

/// 항목마다 보일지 정한다. 이미 그 상태인 값은 쓰지 않는다.
fn set_all(shown: impl Fn(&BarItem) -> bool) -> PalResult<()> {
    let k = open(KEY_READ | KEY_SET_VALUE).ok_or_else(|| PalError::unsupported("pal.win.tray_old"))?;
    for i in items()?.iter().filter(|i| !i.locked) {
        let want = shown(i);
        if want != i.visible {
            promote(&k, &i.key.item, want)?;
        }
    }
    Ok(())
}

fn os_version() -> ([u32; 3], String) {
    let d = |n| dword(HKEY_LOCAL_MACHINE, BUILD, n).unwrap_or(0);
    let build = string(HKEY_LOCAL_MACHINE, BUILD, w!("CurrentBuildNumber")).unwrap_or_default();
    let number = build.parse().unwrap_or(0);
    ([d(w!("CurrentMajorVersionNumber")), number, d(w!("UBR"))], format!("{build}.{}", d(w!("UBR"))))
}

type Subs = Mutex<Vec<Arc<Listener<BarEvent>>>>;
static SUBS: Subs = Mutex::new(Vec::new());

fn watch_thread() {
    let Some(k) = open(KEY_NOTIFY) else { return };
    loop {
        // SAFETY: 살아 있는 키. 바뀔 때까지 이 스레드가 기다린다.
        let r = unsafe {
            RegNotifyChangeKeyValue(k.0, true, REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET, None, false)
        };
        if r != ERROR_SUCCESS {
            return;
        }
        let subs = SUBS.lock().clone();
        for s in subs {
            s(BarEvent::ItemsChanged);
        }
    }
}

pub struct WinTray;

impl MenuBarItems for WinTray {
    fn capabilities(&self) -> Capability {
        if open(KEY_READ).is_some() { Capability::available() } else { Capability::unsupported("pal.win.tray_old") }
    }

    fn backend(&self) -> Backend {
        let (os_version, os_build) = os_version();
        let on = MenuBarItems::capabilities(self);
        if !on.is_available() {
            return Backend { os_version, os_build, ..Backend::none("pal.win.tray_old") };
        }
        Backend {
            id: "windows-tray".into(),
            os_version,
            os_build,
            caps: BarCaps { hide: on.clone(), enumerate: on, ..BarCaps::none(REASON) },
            // 레지스트리에 남으므로 X가 죽어도 되돌아가지 않는다. 복구 장부로 되돌린다.
            volatile: false,
            private_api: true,
            per_item: true,
            moves_pointer: false,
        }
    }

    /// 작업 표시줄이 있는 주 디스플레이 하나.
    fn areas(&self) -> PalResult<Vec<BarArea>> {
        let mut r = Default::default();
        let mut p = Default::default();
        // SAFETY: 정적 클래스 이름과 출력 구조체들.
        unsafe {
            let h = FindWindowW(w!("Shell_TrayWnd"), None).map_err(|_| PalError::NotFound)?;
            GetWindowRect(h, &mut r).map_err(|_| PalError::NotFound)?;
            let _ = GetCursorPos(&mut p);
        }
        let map = displays::map();
        let frame = map.rect_to_logical(displays::rect(&r));
        let at = map.point_to_logical(x_pal::Point { x: p.x, y: p.y });
        let all = displays::WinDisplays.displays()?;
        let d = all.iter().find(|d| d.primary).or(all.first()).ok_or(PalError::NotFound)?;
        Ok(vec![BarArea {
            display: d.id.clone(),
            frame,
            notch: None,
            menu_end: None,
            free_width: None,
            // 자동 숨김이면 화면 밖으로 밀려나 몇 픽셀만 걸친다.
            visible: d.frame.contains_point(x_pal::Point { x: frame.x + frame.w / 2, y: frame.y + frame.h / 2 }),
            pointer: d.frame.contains_point(at),
        }])
    }

    fn snapshot(&self) -> PalResult<BarSnapshot> {
        Ok(BarSnapshot { items: items()?, divider: false, always_divider: false })
    }

    fn apply(&self, plan: &BarPlan) -> PalResult<()> {
        if plan.layout.is_some() {
            return Err(PalError::unsupported(REASON));
        }
        set_all(|i| !plan.hide.contains(&i.key))
    }

    fn restore(&self, original: &BarOriginal) -> PalResult<()> {
        set_all(|i| !original.hidden.contains(&i.key))
    }

    fn activate(&self, _: &ItemKey, _: ClickButton) -> PalResult<()> {
        Err(PalError::Unsupported { reason: LocalizedText::new(REASON) })
    }

    fn image(&self, _: &ItemKey) -> PalResult<Vec<u8>> {
        Err(PalError::unsupported(REASON))
    }

    fn spacing(&self) -> PalResult<Option<i32>> {
        Err(PalError::unsupported(REASON))
    }

    fn set_spacing(&self, _: Option<i32>) -> PalResult<()> {
        Err(PalError::unsupported(REASON))
    }

    fn open_os_settings(&self) -> PalResult<()> {
        shell_open("ms-settings:taskbar")
    }

    fn watch(&self, f: Listener<BarEvent>) {
        static STARTED: OnceLock<()> = OnceLock::new();
        SUBS.lock().push(Arc::new(f));
        STARTED.get_or_init(|| {
            if let Err(e) = std::thread::Builder::new().name("x-tray-watch".into()).spawn(watch_thread) {
                tracing::warn!(error = %e, "트레이 감시 스레드를 띄우지 못함");
            }
        });
    }
}
