//! 시스템 동작, 시스템 상태, 비밀 저장소.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

use windows::UI::Shell::FocusSessionManager;
use windows::Win32::Foundation::{HLOCAL, LUID, LocalFree};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::Win32::Security::*;
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::RemoteDesktop::*;
use windows::Win32::System::Shutdown::*;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
use windows::core::{BOOL, PCWSTR, PWSTR};
use x_pal::*;

use super::{Handle, com, context, hub, os_err, power, rawinput};
use crate::text::secret_file;

/// `%LOCALAPPDATA%\X\<name>`. 이 PC의 이 사용자에게만 뜻이 있는 값을 둔다. 없으면 만든다.
pub fn data_dir(name: &str) -> PalResult<PathBuf> {
    // SAFETY: OS가 잡은 문자열을 복사한 뒤 푼다.
    let base = unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None)
            .map_err(os_err("SHGetKnownFolderPath"))?;
        let s = p.to_string();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const c_void));
        s.map_err(|_| PalError::Os("SHGetKnownFolderPath utf16".into()))?
    };
    let d = PathBuf::from(base).join("X").join(name);
    std::fs::create_dir_all(&d).map_err(|e| PalError::Os(format!("create data dir {}", e.kind())))?;
    Ok(d)
}

// ───────────────────────────── 시스템 동작 ─────────────────────────────

pub struct WinSystemActions;

/// 종료·재시작·잠자기에 필요한 권한을 이 프로세스에서 켠다.
fn enable_shutdown() -> PalResult<()> {
    let mut t = Default::default();
    let mut luid = LUID::default();
    // SAFETY: 닫을 필요가 없는 의사 핸들, 출력 포인터들. 토큰은 Handle이 닫는다.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut t)
            .map_err(os_err("OpenProcessToken"))?;
        let t = Handle(t);
        LookupPrivilegeValueW(PCWSTR::null(), SE_SHUTDOWN_NAME, &mut luid).map_err(os_err("LookupPrivilegeValue"))?;
        let p = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
        };
        AdjustTokenPrivileges(t.0, false, Some(&p), 0, None, None).map_err(os_err("AdjustTokenPrivileges"))
    }
}

/// 정상 종료 요청. 저장하지 않은 앱은 사용자에게 물을 수 있다(강제로 끝내지 않는다).
fn exit(flags: EXIT_WINDOWS_FLAGS) -> PalResult<()> {
    enable_shutdown()?;
    // SAFETY: 값 인자뿐이다.
    unsafe { ExitWindowsEx(flags, SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_FLAG_PLANNED) }
        .map_err(os_err("ExitWindowsEx"))
}

fn toggle_mute() -> PalResult<()> {
    com();
    let e = os_err("IAudioEndpointVolume");
    // SAFETY: 이 스레드에서 COM을 초기화했다.
    unsafe {
        let v: IAudioEndpointVolume = context::default_output().map_err(&e)?.Activate(CLSCTX_ALL, None).map_err(&e)?;
        let muted = v.GetMute().map_err(&e)?.as_bool();
        v.SetMute(!muted, std::ptr::null()).map_err(&e)
    }
}

impl SystemActions for WinSystemActions {
    fn capabilities(&self, _: SystemAction) -> Capability {
        Capability::available()
    }

    fn perform(&self, action: SystemAction) -> PalResult<()> {
        match action {
            // SAFETY: 인자 없는 요청.
            SystemAction::Lock => unsafe { LockWorkStation() }.map_err(os_err("LockWorkStation")),
            SystemAction::Sleep => {
                enable_shutdown()?;
                // SAFETY: 값 인자뿐이다. 최대 절전이 아니라 잠자기이고 깨우기 타이머는 그대로 둔다.
                if unsafe { SetSuspendState(false, false, false) } {
                    Ok(())
                } else {
                    Err(os_err("SetSuspendState")(windows::core::Error::from_thread()))
                }
            }
            SystemAction::Mute => toggle_mute(),
            SystemAction::Restart => exit(EWX_REBOOT | EWX_RESTARTAPPS),
            SystemAction::Shutdown => exit(EWX_POWEROFF),
            SystemAction::Logout => exit(EWX_LOGOFF),
            SystemAction::EmptyTrash => {
                com();
                let mut i = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
                // 확인은 코어가 이미 받았다.
                let f = SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND;
                // SAFETY: 크기를 적은 출력 구조체. 빈 휴지통을 비우면 오류가 나므로 먼저 확인한다.
                unsafe {
                    if SHQueryRecycleBinW(PCWSTR::null(), &mut i).is_ok() && i.i64NumItems == 0 {
                        return Ok(());
                    }
                    SHEmptyRecycleBinW(None, PCWSTR::null(), f).map_err(os_err("SHEmptyRecycleBin"))
                }
            }
        }
    }
}

// ───────────────────────────── 시스템 상태 ─────────────────────────────

pub struct WinSystemState;

fn locked() -> Option<bool> {
    let (mut p, mut n) = (PWSTR::null(), 0);
    // SAFETY: 성공하면 WTSINFOEXW를 담은 버퍼를 받는다. 크기를 확인하고 읽은 뒤 푼다.
    unsafe {
        WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut p, &mut n).ok()?;
        let flags = (n as usize >= size_of::<WTSINFOEXW>())
            .then(|| (p.0 as *const WTSINFOEXW).read_unaligned())
            .filter(|i| i.Level == 1)
            .map(|i| i.Data.WTSInfoExLevel1.SessionFlags);
        WTSFreeMemory(p.0 as *mut c_void);
        match flags? as u32 {
            WTS_SESSIONSTATE_LOCK => Some(true),
            WTS_SESSIONSTATE_UNLOCK => Some(false),
            _ => None,
        }
    }
}

/// 집중 세션(Windows 11 22H2 이상). 없는 버전이면 `None`.
fn focus() -> Option<&'static FocusSessionManager> {
    static M: OnceLock<Option<FocusSessionManager>> = OnceLock::new();
    M.get_or_init(|| {
        com();
        if !FocusSessionManager::IsSupported().unwrap_or(false) {
            return None;
        }
        FocusSessionManager::GetDefault().ok()
    })
    .as_ref()
}

impl SystemState for WinSystemState {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn idle_seconds(&self) -> PalResult<f64> {
        let mut i = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: 크기를 적은 출력 구조체와 인자 없는 조회. 49일마다 도는 32비트 시각이라 넘침을 허용해 뺀다.
        let now = unsafe {
            GetLastInputInfo(&mut i).ok().map_err(os_err("GetLastInputInfo"))?;
            GetTickCount()
        };
        Ok(now.wrapping_sub(i.dwTime) as f64 / 1000.0)
    }

    fn lid_closed(&self) -> PalResult<Option<bool>> {
        Ok(hub::lid_closed())
    }

    fn on_ac_power(&self) -> PalResult<Option<bool>> {
        Ok(power::status()?.on_ac())
    }

    fn low_power_mode(&self) -> PalResult<Option<bool>> {
        Ok(Some(power::status()?.saver))
    }

    fn nudge_pointer(&self) -> PalResult<()> {
        super::input::nudge()
    }

    fn reduce_motion(&self) -> PalResult<Option<bool>> {
        let mut on = BOOL(1);
        // SAFETY: 이 조회는 BOOL 하나를 쓴다.
        unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some(&mut on as *mut _ as *mut c_void),
                Default::default(),
            )
        }
        .map_err(os_err("SystemParametersInfo"))?;
        Ok(Some(!on.as_bool()))
    }

    fn watch(&self, listener: Listener<SystemEvent>) {
        hub::subscribe(move |e| {
            listener(match e {
                hub::Event::PowerSource(on_ac) => SystemEvent::PowerSourceChanged { on_ac },
                hub::Event::Lid(closed) => SystemEvent::LidChanged { closed },
                hub::Event::Suspend => SystemEvent::WillSleep,
                hub::Event::Resume => SystemEvent::DidWake,
                hub::Event::Locked(on) => SystemEvent::ScreenLocked(on),
                hub::Event::DisplayOff(off) => SystemEvent::DisplaysAsleep(off),
                hub::Event::Saver(on) => SystemEvent::LowPowerMode(on),
                _ => return,
            });
        });
    }

    fn screen_locked(&self) -> PalResult<Option<bool>> {
        Ok(locked())
    }

    fn focus_active(&self) -> PalResult<bool> {
        focus()
            .ok_or_else(|| PalError::unsupported("pal.focus.unsupported"))?
            .IsFocusActive()
            .map_err(os_err("IsFocusActive"))
    }

    fn watch_focus(&self, listener: Listener<()>) {
        let Some(m) = focus() else { return };
        let h = windows::Foundation::TypedEventHandler::new(move |_, _| {
            listener(());
            Ok(())
        });
        if let Err(e) = m.IsFocusActiveChanged(&h) {
            tracing::warn!(code = e.code().0, "집중 세션 변화를 구독하지 못함");
        }
    }

    fn on_next_activity(&self, listener: Box<dyn FnOnce() + Send>) -> PalResult<()> {
        if rawinput::on_next_activity(listener) { Ok(()) } else { Err(PalError::Os("RegisterRawInputDevices".into())) }
    }

    fn watch_clock(&self, listener: Listener<()>) {
        hub::subscribe(move |e| {
            if e == hub::Event::Clock {
                listener(());
            }
        });
    }
}

// ───────────────────────────── 비밀 ─────────────────────────────

/// DPAPI로 사용자 계정에 묶어 암호화한 파일. 다른 계정이나 다른 PC에서는 풀 수 없다.
pub struct WinSecrets;

fn crypt(data: &[u8], protect: bool) -> PalResult<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: 입력은 읽기만 한다. 출력 버퍼는 복사하고 지운 뒤 푼다.
    unsafe {
        if protect {
            CryptProtectData(&input, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
                .map_err(os_err("CryptProtectData"))?;
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
                .map_err(os_err("CryptUnprotectData"))?;
        }
        let v = if out.cbData == 0 {
            Vec::new()
        } else {
            let s = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
            let v = s.to_vec();
            s.fill(0);
            v
        };
        LocalFree(Some(HLOCAL(out.pbData as *mut c_void)));
        Ok(v)
    }
}

fn io(call: &'static str) -> impl Fn(std::io::Error) -> PalError {
    move |e| PalError::Os(format!("{call} {}", e.kind()))
}

impl Secrets for WinSecrets {
    fn get(&self, key: &str) -> PalResult<Option<Vec<u8>>> {
        match std::fs::read(data_dir("secrets")?.join(secret_file(key))) {
            Ok(b) => crypt(&b, false).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io("secret read")(e)),
        }
    }

    fn set(&self, key: &str, value: &[u8]) -> PalResult<()> {
        let path = data_dir("secrets")?.join(secret_file(key));
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, crypt(value, true)?).map_err(io("secret write"))?;
        // Windows의 rename은 있던 파일을 바꾼다. 쓰다 만 파일이 남지 않는다.
        std::fs::rename(&tmp, &path).map_err(io("secret rename"))
    }

    fn delete(&self, key: &str) -> PalResult<()> {
        match std::fs::remove_file(data_dir("secrets")?.join(secret_file(key))) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io("secret remove")(e)),
            _ => Ok(()),
        }
    }
}
