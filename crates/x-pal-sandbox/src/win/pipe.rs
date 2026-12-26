//! 두 방향을 함께 쓰는 파이프.
//!
//! 이름 없는 파이프는 시간 제한과 취소가 없다. 그래서 짐작할 수 없는 이름의 명명된 파이프를 만들고 곧바로 다른 쪽을
//! 연 뒤, 겹친 입출력(overlapped)으로 다룬다. 인스턴스는 하나뿐이라 뒤에 온 상대는 연결할 수 없다.

use std::io::{self, Read, Write};
use std::os::windows::io::{AsHandle, BorrowedHandle, OwnedHandle};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Threading::*;
use windows::core::{HSTRING, w};

use super::{io_err, own, random, raw};

const BUFFER: u32 = 64 << 10;

/// 한 방향. 같은 방향의 호출은 차례로 돈다.
struct Side {
    event: Mutex<OwnedHandle>,
    timeout: AtomicU32,
}

impl Side {
    fn new() -> io::Result<Self> {
        Ok(Self { event: Mutex::new(event()?), timeout: AtomicU32::new(INFINITE) })
    }
}

/// 수동 초기화 이벤트.
fn event() -> io::Result<OwnedHandle> {
    // SAFETY: 이름 없는 이벤트. 핸들은 우리가 닫는다.
    unsafe { Ok(own(CreateEventW(None, true, false, None).map_err(io_err)?)) }
}

/// 겹친 입출력으로 연 파이프의 한쪽 끝.
pub struct Pipe {
    handle: OwnedHandle,
    read: Side,
    write: Side,
    closed: OwnedHandle,
}

impl std::fmt::Debug for Pipe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pipe")
    }
}

impl Pipe {
    /// `handle`은 [`pair`]가 겹친 입출력으로 연 것이어야 한다.
    pub fn new(handle: OwnedHandle) -> io::Result<Self> {
        Ok(Self { handle, read: Side::new()?, write: Side::new()?, closed: event()? })
    }

    /// 이만큼 진전이 없으면 읽기와 쓰기가 `TimedOut`으로 끝난다.
    pub fn set_timeout(&self, t: Option<Duration>) {
        let ms = t.map_or(INFINITE, |t| u32::try_from(t.as_millis()).unwrap_or(INFINITE - 1));
        self.read.timeout.store(ms, Relaxed);
        self.write.timeout.store(ms, Relaxed);
    }

    pub fn timeout(&self) -> Option<Duration> {
        let ms = self.read.timeout.load(Relaxed);
        (ms != INFINITE).then(|| Duration::from_millis(ms.into()))
    }

    /// 이쪽에서 기다리던 호출을 깨우고 앞으로의 호출도 실패하게 한다.
    pub fn shutdown(&self) {
        // SAFETY: 살아 있는 이벤트 핸들.
        let _ = unsafe { SetEvent(raw(&self.closed)) };
    }

    /// `start`는 받은 `OVERLAPPED`로 입출력 하나를 시작한다. 이 함수는 그것이 끝난 뒤에만 돌아온다.
    fn run(&self, side: &Side, start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>) -> io::Result<usize> {
        let ev = side.event.lock().unwrap_or_else(PoisonError::into_inner);
        let wait = [raw(&*ev), raw(&self.closed)];
        let mut ov = OVERLAPPED { hEvent: wait[0], ..Default::default() };
        let h = raw(&self.handle);
        // SAFETY: 살아 있는 이벤트 핸들을 기다리지 않고 본다.
        if unsafe { WaitForSingleObject(wait[1], 0) } == WAIT_OBJECT_0 {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let mut n = 0;
        if let Err(e) = start(&mut ov)
            && e.code() != ERROR_IO_PENDING.to_hresult()
        {
            return Err(io_err(e));
        }
        // SAFETY: 핸들은 모두 살아 있다. `ov`와 호출자의 버퍼는 커널이 다 쓴 뒤(GetOverlappedResult가 끝까지
        // 기다린 뒤)에만 놓인다. 취소한 때에도 그렇다.
        unsafe {
            let r = WaitForMultipleObjects(&wait, false, side.timeout.load(Relaxed));
            if r != WAIT_OBJECT_0 {
                let _ = CancelIoEx(h, Some(&ov));
            }
            match GetOverlappedResult(h, &ov, &mut n, true) {
                Ok(()) => Ok(n as usize),
                Err(_) if r == WAIT_TIMEOUT => Err(io::ErrorKind::TimedOut.into()),
                Err(_) if r != WAIT_OBJECT_0 => Err(io::ErrorKind::BrokenPipe.into()),
                Err(e) => Err(io_err(e)),
            }
        }
    }
}

impl Read for &Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = buf.len().min(1 << 30);
        // SAFETY: `run`은 입출력이 끝난 뒤에만 돌아오므로 버퍼와 `ov`가 그동안 살아 있다.
        let r = self.run(&self.read, |ov| unsafe { ReadFile(raw(&self.handle), Some(&mut buf[..n]), None, Some(ov)) });
        match r {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(0),
            r => r,
        }
    }
}

impl Write for &Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = buf.len().min(1 << 30);
        // SAFETY: 읽기와 같다.
        self.run(&self.write, |ov| unsafe { WriteFile(raw(&self.handle), Some(&buf[..n]), None, Some(ov)) })
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 이어진 두 끝. 첫째는 우리 것이고 둘째는 상대에게 넘길 핸들이다. `overlapped`가 거짓이면 둘째를 보통 파일처럼 읽고
/// 쓸 수 있다(한 번에 한 방향만).
pub fn pair(overlapped: bool) -> io::Result<(Pipe, OwnedHandle)> {
    let r = random()?;
    let name = HSTRING::from(format!(
        r"\\.\pipe\x-worker-{}-{:08x}{:08x}{:08x}{:08x}",
        std::process::id(),
        r[0],
        r[1],
        r[2],
        r[3]
    ));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: 정적 SDDL(만든 사용자만). 받은 서술자는 LocalFree로 놓는다. 만든 핸들은 바로 소유로 바꾼다.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(w!("D:P(A;;GA;;;OW)"), 1, &mut sd, None)
            .map_err(io_err)?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let h = CreateNamedPipeW(
            &name,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            BUFFER,
            BUFFER,
            0,
            Some(&sa),
        );
        let err = windows::core::Error::from_thread();
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        if h.is_invalid() {
            return Err(io_err(err));
        }
        let ours = Pipe::new(own(h))?;
        let flags = if overlapped { FILE_FLAG_OVERLAPPED } else { FILE_FLAGS_AND_ATTRIBUTES(0) };
        let theirs = CreateFileW(
            &name,
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            // 상대가 우리 권한을 흉내 내지 못하게 한다.
            flags | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
            None,
        )
        .map_err(io_err)?;
        Ok((ours, own(theirs)))
    }
}

/// `h`를 `process` 안에 복제하고, 그 프로세스에서의 값을 돌려준다.
pub fn send_to(process: &OwnedHandle, h: BorrowedHandle<'_>) -> io::Result<u64> {
    let mut out = HANDLE::default();
    // SAFETY: 원본과 대상 프로세스의 핸들은 살아 있다. 새 핸들은 상대 프로세스의 것이다.
    unsafe {
        DuplicateHandle(GetCurrentProcess(), raw(&h), raw(process), &mut out, 0, false, DUPLICATE_SAME_ACCESS)
            .map_err(io_err)?;
    }
    Ok(out.0 as usize as u64)
}

/// 에이전트가 이 프로세스에 복제해 넣은 핸들을 받는 자격. 에이전트가 띄우며 표준 입력에 물려준 파이프로 온 값에만 쓴다.
#[derive(Debug)]
pub struct Inbox(());

/// 워커 쪽: 표준 입력으로 받은 파이프와, 그 파이프로 온 핸들을 받는 자격. 격리되지 않은 프로세스에서는 실패한다.
pub fn from_stdin() -> io::Result<(Pipe, Inbox)> {
    // 에이전트는 격리된 워커만 띄운다. 그 밖에서는 상대를 믿을 근거가 없다.
    super::check(true).map_err(|_| io::ErrorKind::PermissionDenied)?;
    Ok((Pipe::new(io::stdin().as_handle().try_clone_to_owned()?)?, Inbox(())))
}

impl Inbox {
    /// [`send_to`]가 돌려준 값을 핸들로 받는다. 파일이나 파이프가 아니면 `None`. 값마다 한 번만 부른다.
    pub fn receive(&self, value: u64) -> Option<OwnedHandle> {
        let h = HANDLE(usize::try_from(value).ok()? as *mut _);
        if h.is_invalid() || h.0.is_null() {
            return None;
        }
        // SAFETY: 종류를 묻기만 한다. 유효하지 않은 값이면 모른다고 답한다.
        let kind = unsafe { GetFileType(h) };
        // SAFETY: 이 값은 우리를 띄운 에이전트가 우리에게 주려고 복제한 것이고(`from_stdin`), 에이전트는 값을 한 번만
        // 보낸다. 다른 곳에서 닫지 않는다.
        (kind == FILE_TYPE_DISK || kind == FILE_TYPE_PIPE).then(|| unsafe { own(h) })
    }
}

impl AsHandle for Pipe {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.handle.as_handle()
    }
}
