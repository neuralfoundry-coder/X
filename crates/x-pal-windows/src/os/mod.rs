//! Windows API 호출. 이 폴더 밖에는 OS 호출이 없다.

use std::sync::Arc;

use ::windows::Win32::Foundation::{CloseHandle, HANDLE};
use ::windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
use ::windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use ::windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use ::windows::Win32::UI::Shell::ShellExecuteW;
use ::windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use ::windows::core::{HSTRING, PWSTR};
use x_pal::{PalError, PalResult};

mod apps;
mod capture;
mod clipboard;
mod context;
mod devices;
mod displays;
mod file_ops;
mod files;
mod host;
mod hub;
mod input;
mod notifications;
pub mod pipe;
mod power;
mod process;
mod rawinput;
mod selection;
mod sensors;
mod shell;
mod system;
mod tray;
mod windows;

/// 실제 Windows 구현 묶음.
pub fn platform() -> x_pal::Platform {
    // SAFETY: 인자가 상수인 프로세스 전역 설정. 매니페스트가 이미 정했으면 실패하고, 그때는 그 값을 쓴다.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    x_pal::Platform {
        os: x_pal::OsKind::Windows,
        displays: Arc::new(displays::WinDisplays),
        windows: Arc::new(windows::WinWindows),
        input: Arc::new(input::WinInput::default()),
        power: Arc::new(power::WinPower::default()),
        battery: Arc::new(power::WinBattery),
        sensors: Arc::new(sensors::WinSensors::default()),
        processes: Arc::new(process::WinProcesses::default()),
        pointer: Arc::new(devices::WinPointer),
        devices: Arc::new(devices::WinDevices),
        apps: Arc::new(apps::WinApps::default()),
        files: Arc::new(files::WinFiles),
        clipboard: Arc::new(clipboard::WinClipboard),
        text: Arc::new(clipboard::WinText),
        system_actions: Arc::new(system::WinSystemActions),
        system_state: Arc::new(system::WinSystemState),
        secrets: Arc::new(system::WinSecrets),
        capture: Arc::new(capture::WinCapture::default()),
        menubar: Arc::new(tray::WinTray),
        notifications: Arc::new(notifications::WinNotifications::default()),
        charge: Arc::new(power::WinCharge),
        network: Arc::new(context::WinNetwork),
        peripherals: Arc::new(context::WinPeripherals),
        selection: Arc::new(selection::WinSelection),
        file_ops: Arc::new(file_ops::WinFileOps),
        host: Arc::new(host::WinHost),
    }
}

/// 사용자가 고른 표시 언어 (`ko-KR`). 환경 변수가 없는 Windows에서 명령줄 도구가 쓴다.
pub fn ui_language() -> Option<String> {
    let (mut n, mut len) = (0, 0);
    // SAFETY: 크기를 물은 뒤 그 크기의 버퍼를 넘긴다. 이름들은 널로 갈린다.
    unsafe {
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut n, None, &mut len).ok()?;
        let mut b = vec![0u16; len as usize];
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut n, Some(PWSTR(b.as_mut_ptr())), &mut len).ok()?;
        Some(from_wide(&b)).filter(|s| !s.is_empty())
    }
}

/// 널로 끝나는 UTF-16.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().filter(|c| *c != 0).chain([0]).collect()
}

/// 첫 널까지.
fn from_wide(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|c| *c == 0).unwrap_or(w.len())])
}

/// 실패한 호출의 이름과 코드만 남긴다. 시스템 메시지에는 경로가 들어 있을 수 있다.
fn os_err(call: &'static str) -> impl Fn(::windows::core::Error) -> PalError {
    move |e| PalError::Os(format!("{call} 0x{:08X}", e.code().0))
}

fn win32(call: &'static str, code: u32) -> PalResult<()> {
    if code == 0 { Ok(()) } else { Err(PalError::Os(format!("{call} {code}"))) }
}

/// 이 스레드에서 COM을 쓸 수 있게 한다. 이미 다른 방식(STA)으로 초기화된 스레드면 그대로 쓴다.
fn com() {
    thread_local! {
        // SAFETY: 스레드마다 한 번. 블로킹 풀의 스레드가 끝날 때 OS가 정리한다.
        static INIT: () = { let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }; };
    }
    INIT.with(|_| {});
}

/// 닫아야 하는 핸들.
struct Handle(HANDLE);

// SAFETY: 커널 핸들은 프로세스 전역이며 어느 스레드에서나 쓸 수 있다.
unsafe impl Send for Handle {}
// SAFETY: 위와 같다.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: 우리가 연 핸들을 한 번만 닫는다.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// 파일, URL, 설정 화면을 기본 방법으로 연다.
fn shell_open(target: &str) -> PalResult<()> {
    com();
    // SAFETY: 살아 있는 널 종료 문자열만 넘긴다.
    let r = unsafe { ShellExecuteW(None, None, &HSTRING::from(target), None, None, SW_SHOWNORMAL) };
    match r.0 as usize {
        33.. => Ok(()),
        2 | 3 => Err(PalError::NotFound),
        c => Err(PalError::Os(format!("ShellExecute {c}"))),
    }
}
