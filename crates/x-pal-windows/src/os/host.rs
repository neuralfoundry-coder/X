//! `Host`: 연결한 프로세스 확인, 시스템 단축키, 자판 배열, 버전, 시작할 때 실행.

use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Input::Ime::{IME_CMODE_NATIVE, ImmGetDefaultIMEWnd};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};
use x_i18n::LocalizedText;
use x_pal::{Capability, Host, InputLayout, KeyLayout, PalError, PalResult, ProcessIdentity, Remedy, SystemShortcut};

use super::{process, tray, win32};
use crate::keys;

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const ADVANCED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced");
const VERSION: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
const URL: PCWSTR = w!("Software\\Classes\\x");
const VALUE: PCWSTR = w!("X");
const CLI: &str = "xctl.exe";
const APP: &str = "X.exe";

// ───────────────────────────── 자판 ─────────────────────────────

/// 앞 창과 그 자판 배열.
fn foreground_layout() -> (HWND, HKL) {
    // SAFETY: 값 인자뿐인 조회. 창이 없으면 이 스레드의 배열을 준다.
    unsafe {
        let h = GetForegroundWindow();
        (h, GetKeyboardLayout(GetWindowThreadProcessId(h, None)))
    }
}

fn probe(l: HKL) -> KeyLayout {
    // SAFETY: 값 인자뿐인 조회.
    keys::layout(keys::PROBE.map(|s| unsafe { MapVirtualKeyExW(s.into(), MAPVK_VSC_TO_VK, Some(l)) as u16 }))
}

/// 이 배열에서 A 키가 로마자 a를 내는가. 러시아어처럼 가상 키만 US와 같은 배열을 가른다.
fn types_latin(l: HKL) -> bool {
    let mut b = [0u16; 8];
    // SAFETY: 256바이트 상태와 길이를 아는 버퍼. 플래그 4는 죽은 키 상태를 바꾸지 않게 한다.
    let n = unsafe { ToUnicodeEx(0x41, 0x1E, &[0; 256], &mut b, 4, Some(l)) };
    n == 1 && b[0] == b'a' as u16
}

/// 한국어 입력기가 한글 상태인가. 입력기 창에 묻되 멈춘 앱은 기다리지 않는다.
fn hangul_mode(h: HWND) -> Option<bool> {
    const WM_IME_CONTROL: u32 = 0x0283;
    const IMC_GETCONVERSIONMODE: usize = 1;
    let mut mode = 0usize;
    // SAFETY: 값만 넘기는 메시지와 출력 정수 하나.
    unsafe {
        let ime = ImmGetDefaultIMEWnd(h);
        if ime.is_invalid() {
            return None;
        }
        let r = SendMessageTimeoutW(
            ime,
            WM_IME_CONTROL,
            WPARAM(IMC_GETCONVERSIONMODE),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            50,
            Some(&mut mode),
        );
        (r.0 != 0).then_some(mode as u32 & IME_CMODE_NATIVE.0 != 0)
    }
}

/// 한글 자판의 종류(두벌식·세벌식)는 공개 API로 알 수 없어 기본값인 두벌식으로 본다.
pub fn input_layout() -> InputLayout {
    const KOREAN: usize = 0x12;
    let (h, l) = foreground_layout();
    if l.0 as usize & 0x3FF == KOREAN {
        return match hangul_mode(h) {
            Some(true) => InputLayout::Dubeolsik,
            Some(false) => InputLayout::Latin,
            None => InputLayout::Unknown,
        };
    }
    if probe(l) == KeyLayout::Us && types_latin(l) { InputLayout::Latin } else { InputLayout::Other }
}

// ───────────────────────────── 레지스트리·버전 ─────────────────────────────

fn binary(sub: PCWSTR, name: PCWSTR) -> Vec<u8> {
    let mut b = [0u8; 64];
    let mut n = b.len() as u32;
    // SAFETY: 버퍼와 그 바이트 크기.
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, sub, name, RRF_RT_REG_BINARY, None, Some(b.as_mut_ptr().cast()), Some(&mut n))
    };
    if r == ERROR_SUCCESS { b[..n as usize].to_vec() } else { Vec::new() }
}

/// 없는 값을 지우는 것은 성공이다.
fn gone(call: &'static str, code: u32) -> PalResult<()> {
    if code == ERROR_FILE_NOT_FOUND.0 { Ok(()) } else { win32(call, code) }
}

/// 기기 전체 등록에 이 키가 있는가. 읽기만 한다.
fn machine_key(path: PCWSTR) -> bool {
    let mut key = HKEY::default();
    // SAFETY: 정적 문자열과 출력 핸들. 열었으면 바로 닫는다.
    unsafe {
        let open = RegOpenKeyExW(HKEY_LOCAL_MACHINE, path, None, KEY_READ, &mut key) == ERROR_SUCCESS;
        if open {
            let _ = RegCloseKey(key);
        }
        open
    }
}

fn own_exe() -> PalResult<String> {
    let p = std::env::current_exe().map_err(|e| PalError::Os(e.kind().to_string()))?;
    // 개발 실행이나 시험이 자기를 등록하지 않게 한다.
    if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(APP)) {
        Ok(p.to_string_lossy().into_owned())
    } else {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
}

fn file_version(path: &str) -> Option<String> {
    let p = HSTRING::from(path);
    // SAFETY: 크기를 물은 뒤 그 크기의 버퍼를 넘긴다. 돌아온 포인터는 버퍼 안을 가리키며 버퍼보다 먼저 버려진다.
    unsafe {
        let n = GetFileVersionInfoSizeW(&p, None);
        if n == 0 {
            return None;
        }
        // 구조체가 4바이트 정렬을 요구한다.
        let mut b = vec![0u32; n.div_ceil(4) as usize];
        GetFileVersionInfoW(&p, None, n, b.as_mut_ptr().cast()).ok()?;
        let (mut out, mut len) = (std::ptr::null_mut::<c_void>(), 0);
        if !VerQueryValueW(b.as_ptr().cast(), w!("\\"), &mut out, &mut len).as_bool()
            || (len as usize) < size_of::<VS_FIXEDFILEINFO>()
        {
            return None;
        }
        let i = &*(out as *const VS_FIXEDFILEINFO);
        let (a, b) = (i.dwFileVersionMS, i.dwFileVersionLS);
        Some(format!("{}.{}.{}", a >> 16, a & 0xFFFF, b >> 16))
    }
}

pub struct WinHost;

impl Host for WinHost {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    /// 우리 명령줄 도구는 우리와 같은 폴더의 `xctl.exe`다. 설치 폴더(사용자별 `Programs`)에 쓸 수 있는 것은
    /// 이 사용자와 관리자뿐이다. 서명은 확인하지 않는다(서명된 빌드가 아직 없다).
    fn identify(&self, pid: i32) -> PalResult<ProcessIdentity> {
        let path = u32::try_from(pid).ok().and_then(process::exe_path).ok_or(PalError::NotFound)?;
        let full = |p: &Path| std::fs::canonicalize(p).ok();
        let cli = std::env::current_exe().ok().and_then(|e| full(&e.with_file_name(CLI)));
        Ok(ProcessIdentity { own_cli: cli.is_some() && cli == full(Path::new(&path)), path })
    }

    fn system_shortcuts(&self) -> PalResult<Vec<SystemShortcut>> {
        let off = tray::string(HKEY_CURRENT_USER, ADVANCED, w!("DisabledHotkeys")).unwrap_or_default();
        Ok(keys::system_shortcuts(&off))
    }

    fn key_layout(&self) -> KeyLayout {
        probe(foreground_layout().1)
    }

    fn secure_input(&self) -> bool {
        super::selection::password_focused()
    }

    fn app_version(&self, app_path: &str) -> Option<String> {
        file_version(app_path)
    }

    fn os_version(&self) -> Option<String> {
        let build = tray::string(HKEY_LOCAL_MACHINE, VERSION, w!("CurrentBuildNumber"))?;
        let major = tray::dword(HKEY_LOCAL_MACHINE, VERSION, w!("CurrentMajorVersionNumber")).unwrap_or(10);
        let patch = tray::dword(HKEY_LOCAL_MACHINE, VERSION, w!("UBR")).unwrap_or(0);
        Some(format!("{major}.0.{build}.{patch}"))
    }

    fn autostart(&self) -> PalResult<bool> {
        let own = keys::run_command(&own_exe()?);
        let set = tray::string(HKEY_CURRENT_USER, RUN, VALUE).is_some_and(|v| v.eq_ignore_ascii_case(&own));
        Ok(set && !keys::startup_disabled(&binary(APPROVED, VALUE)))
    }

    fn set_autostart(&self, on: bool) -> PalResult<()> {
        let exe = own_exe()?;
        if !on {
            // SAFETY: 정적 문자열. 우리가 만든 값만 지운다.
            return gone("RegDeleteKeyValue", unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, VALUE) }.0);
        }
        // 사용자가 작업 관리자에서 끈 것을 앱이 되돌리지 않는다.
        if keys::startup_disabled(&binary(APPROVED, VALUE)) {
            return Err(PalError::Blocked {
                reason: LocalizedText::new("pal.win.startup_off"),
                remedy: Remedy::ChangeSystemSetting("ms-settings:startupapps".into()),
            });
        }
        let v = super::wide(&keys::run_command(&exe));
        // SAFETY: 널로 끝나는 UTF-16과 그 바이트 크기.
        let r = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN, VALUE, REG_SZ.0, Some(v.as_ptr().cast()), (v.len() * 2) as u32)
        };
        win32("RegSetKeyValue", r.0)
    }

    /// 설치 프로그램(MSI)이 파일을 관리한다. 실행 중인 파일을 앱이 직접 바꾸지 않는다.
    fn install_update(&self, _: &Path, _: &Path) -> PalResult<()> {
        Err(PalError::unsupported("pal.win.update_installer"))
    }

    fn restore_previous(&self, _: &Path) -> PalResult<()> {
        Err(PalError::unsupported("pal.win.update_installer"))
    }

    fn unregister_components(&self) -> Vec<(LocalizedText, PalResult<()>)> {
        let url = own_exe().and_then(|_| {
            // SAFETY: 정적 문자열. 우리 URL 스킴의 키만 지운다.
            gone("RegDeleteTree", unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, URL) }.0)?;
            // 설치 프로그램은 기기 전체에 등록한다. 관리자 권한이 필요하므로 설치 프로그램이 지운다.
            if machine_key(URL) { Err(PalError::unsupported("pal.win.installed")) } else { Ok(()) }
        });
        vec![
            ("settings.uninstall.part.autostart".into(), self.set_autostart(false)),
            ("settings.uninstall.part.url".into(), url),
            (
                "pal.win.worker_profile".into(),
                x_pal_sandbox::win::forget_profile()
                    .map_err(|e| PalError::Os(format!("AppContainer {}", e.raw_os_error().unwrap_or(0)))),
            ),
        ]
    }
}
