//! 프로세스 목록·종료, 실행 파일 이름, 무결성 수준.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use parking_lot::Mutex;
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, STATUS_INFO_LENGTH_MISMATCH, WPARAM};
use windows::Win32::Security::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
use windows::core::PWSTR;
use x_i18n::LocalizedText;
use x_pal::{Capability, Listener, PalError, PalResult, ProcessOwner, ProcessSample, Processes, WindowEvent};

use super::{Handle, os_err};
use crate::proclist::{self, RawProcess};
use crate::values::{can_control, essential_process, file_name, filetime_to_unix_us};

fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> windows::core::Result<Handle> {
    // SAFETY: 실패하면 오류를 돌려주고, 성공한 핸들은 Handle이 닫는다.
    unsafe { OpenProcess(access, false, pid) }.map(Handle)
}

/// 실행 파일 이름 (`Zoom.exe`). 앱 식별자로 쓴다.
pub fn exe_name(pid: u32) -> Option<String> {
    exe_path(pid).map(|p| file_name(&p).to_string())
}

pub fn exe_path(pid: u32) -> Option<String> {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let mut buf = vec![0u16; 1024];
    let mut n = buf.len() as u32;
    // SAFETY: 버퍼와 그 길이를 함께 넘긴다.
    unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n) }.ok()?;
    Some(String::from_utf16_lossy(&buf[..n as usize]))
}

fn token(process: HANDLE) -> windows::core::Result<Handle> {
    let mut t = HANDLE::default();
    // SAFETY: 유효한 프로세스 핸들과 출력 포인터. 성공한 토큰은 Handle이 닫는다.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut t) }?;
    Ok(Handle(t))
}

/// 토큰 정보를 8바이트로 정렬된 버퍼에 읽는다. 안의 포인터는 버퍼를 가리킨다.
fn token_info(t: &Handle, class: TOKEN_INFORMATION_CLASS) -> Option<Vec<u64>> {
    let mut n = 0;
    // SAFETY: 첫 호출은 크기만 묻고, 둘째 호출은 그 크기의 버퍼를 넘긴다.
    unsafe {
        let _ = GetTokenInformation(t.0, class, None, 0, &mut n);
        let mut b = vec![0u64; (n as usize).div_ceil(8).max(1)];
        let size = (b.len() * 8) as u32;
        GetTokenInformation(t.0, class, Some(b.as_mut_ptr() as *mut _), size, &mut n).ok()?;
        Some(b)
    }
}

fn integrity_of(t: &Handle) -> Option<u32> {
    let b = token_info(t, TokenIntegrityLevel)?;
    // SAFETY: OS가 채운 TOKEN_MANDATORY_LABEL이고 SID는 b 안에 있다. b는 이 함수 동안 살아 있다.
    unsafe {
        let sid = (*(b.as_ptr() as *const TOKEN_MANDATORY_LABEL)).Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        (count > 0).then(|| *GetSidSubAuthority(sid, count as u32 - 1))
    }
}

/// 우리 프로세스의 (무결성 수준, uiAccess).
fn own_level() -> (u32, bool) {
    static OWN: std::sync::OnceLock<(u32, bool)> = std::sync::OnceLock::new();
    *OWN.get_or_init(|| {
        // SAFETY: 닫을 필요가 없는 의사 핸들이다.
        let Ok(t) = token(unsafe { GetCurrentProcess() }) else { return (0, false) };
        let ui = token_info(&t, TokenUIAccess).is_some_and(|b| b[0] as u32 != 0);
        (integrity_of(&t).unwrap_or(0), ui)
    })
}

/// 관리자 권한 창처럼 우리보다 높은 프로세스면 거짓 (08 §5.2 UIPI).
pub fn controllable(pid: u32) -> bool {
    let (own, ui) = own_level();
    if ui || pid == std::process::id() {
        return true;
    }
    let level = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok().and_then(|h| integrity_of(&token(h.0).ok()?));
    can_control(own, ui, level)
}

/// 토큰의 사용자 SID를 바이트로.
fn user_sid(t: &Handle) -> Option<Vec<u8>> {
    let b = token_info(t, TokenUser)?;
    // SAFETY: OS가 채운 TOKEN_USER이고 SID는 b 안에 있다. 길이만큼 복사한다.
    unsafe {
        let sid = (*(b.as_ptr() as *const TOKEN_USER)).User.Sid;
        Some(std::slice::from_raw_parts(sid.0 as *const u8, GetLengthSid(sid) as usize).to_vec())
    }
}

pub fn own_sid() -> Option<&'static Vec<u8>> {
    static SID: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
    // SAFETY: 닫을 필요가 없는 의사 핸들이다.
    SID.get_or_init(|| user_sid(&token(unsafe { GetCurrentProcess() }).ok()?)).as_ref()
}

fn owner(pid: u32) -> ProcessOwner {
    let sid = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok().and_then(|h| user_sid(&token(h.0).ok()?));
    if sid.is_some() && sid.as_ref() == own_sid() { ProcessOwner::Me } else { ProcessOwner::Other }
}

fn snapshot() -> PalResult<Vec<RawProcess>> {
    let mut size = 512 * 1024;
    for _ in 0..6 {
        let mut b = vec![0u64; size / 8];
        let mut need = 0;
        // SAFETY: 8바이트로 정렬된 버퍼와 그 길이. OS는 길이를 넘겨 쓰지 않는다.
        let r = unsafe {
            NtQuerySystemInformation(SystemProcessInformation, b.as_mut_ptr() as *mut _, size as u32, &mut need)
        };
        if r == STATUS_INFO_LENGTH_MISMATCH {
            // 다음 호출 사이에 프로세스가 늘 수 있어 여유를 둔다.
            size = (need as usize + 64 * 1024).next_multiple_of(8);
            continue;
        }
        r.ok().map_err(os_err("NtQuerySystemInformation"))?;
        // SAFETY: b를 바이트로 다시 본다. 초기화돼 있고 b가 살아 있는 동안만 쓴다.
        let bytes = unsafe { std::slice::from_raw_parts(b.as_ptr() as *const u8, size) };
        return Ok(proclist::parse(bytes, b.as_ptr() as u64));
    }
    Err(PalError::Os("NtQuerySystemInformation size".into()))
}

/// (PID, 시작 시각) → 주인.
type Owners = HashMap<(u32, u64), ProcessOwner>;

#[derive(Default)]
pub struct WinProcesses {
    owners: Mutex<Owners>,
}

/// 창이 있는 앱의 (PID, 실행 파일 이름).
pub fn windowed() -> Vec<(u32, String)> {
    let pids: BTreeSet<u32> = super::windows::app_windows().into_iter().map(|(_, pid)| pid).collect();
    pids.into_iter().filter_map(|p| Some((p, exe_name(p)?))).collect()
}

impl Processes for WinProcesses {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn list(&self) -> PalResult<Vec<ProcessSample>> {
        let raw = snapshot()?;
        let mut cache = self.owners.lock();
        let mut next = Owners::with_capacity(raw.len());
        let out = raw
            .into_iter()
            // 유휴 프로세스의 "CPU 시간"은 쉬는 시간이다.
            .filter(|p| p.pid != 0)
            .map(|p| {
                let key = (p.pid, p.created);
                let owner =
                    *next.entry(key).or_insert_with(|| cache.get(&key).copied().unwrap_or_else(|| owner(p.pid)));
                ProcessSample {
                    pid: p.pid as i32,
                    app_id: Some(p.name.clone()),
                    essential: essential_process(p.pid as i32, &p.name),
                    name: p.name,
                    cpu_time_ns: Some((p.user + p.kernel) * 100),
                    resident_bytes: Some(p.working_set),
                    started_us: filetime_to_unix_us(p.created),
                    owner,
                }
            })
            .collect();
        *cache = next;
        Ok(out)
    }

    /// 정상 종료는 창 닫기 요청이다. 창이 없는 프로세스에는 정상 종료를 부탁할 방법이 없다.
    fn terminate(&self, pid: i32, force: bool) -> PalResult<()> {
        let pid = u32::try_from(pid).ok().filter(|p| *p > 4).ok_or(PalError::NotFound)?;
        if !force {
            let mine: Vec<HWND> =
                super::windows::app_windows().into_iter().filter(|(_, p)| *p == pid).map(|(h, _)| h).collect();
            if mine.is_empty() {
                return Err(PalError::Rejected { reason: LocalizedText::new("pal.win.no_window_to_close") });
            }
            if !controllable(pid) {
                return Err(PalError::Rejected { reason: LocalizedText::new("pal.processes.not_permitted") });
            }
            for h in mine {
                // SAFETY: 이미 닫힌 창이면 실패할 뿐이다.
                unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) }.map_err(os_err("PostMessage"))?;
            }
            return Ok(());
        }
        let denied = |e: windows::core::Error| {
            if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                PalError::Rejected { reason: LocalizedText::new("pal.processes.not_permitted") }
            } else {
                os_err("TerminateProcess")(e)
            }
        };
        let h = open(pid, PROCESS_TERMINATE).map_err(denied)?;
        // SAFETY: 종료 권한으로 연 유효한 핸들.
        unsafe { TerminateProcess(h.0, 1) }.map_err(denied)
    }

    fn running_apps(&self) -> PalResult<Vec<String>> {
        let names: BTreeSet<String> = windowed().into_iter().map(|(_, n)| n).collect();
        Ok(names.into_iter().collect())
    }

    /// 프로세스 시작·종료 알림은 관리자 권한이 필요하다. 창이 생기고 없어질 때 앱 목록이 달라졌는지 본다.
    fn watch_apps(&self, listener: Listener<()>) {
        let last = Mutex::new(windowed());
        super::windows::subscribe(Arc::new(move |e| {
            if !matches!(e, WindowEvent::Created(_) | WindowEvent::Closed(_)) {
                return;
            }
            let now = windowed();
            let changed = {
                let mut l = last.lock();
                let c = *l != now;
                *l = now;
                c
            };
            if changed {
                listener(());
            }
        }));
    }
}
