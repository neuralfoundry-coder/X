//! Windows: 격리된 워커 띄우기, 핸들을 넘기는 파이프, 폴더 핸들 아래만 다루는 파일 접근.

pub mod fs;
mod pipe;
mod spawn;

pub use pipe::{Inbox, Pipe, from_stdin, pair, send_to};
pub use spawn::{Child, Level, check, forget_profile, spawn};

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::{HANDLE, WIN32_ERROR};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};

/// OS 오류 번호를 살려 `ErrorKind`가 맞게 나오게 한다.
fn io_err(e: windows::core::Error) -> io::Error {
    match WIN32_ERROR::from_error(&e) {
        Some(c) => io::Error::from_raw_os_error(c.0 as i32),
        None => io::Error::other(format!("0x{:08X}", e.code().0)),
    }
}

fn win32(c: WIN32_ERROR) -> io::Result<()> {
    if c.0 == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(c.0 as i32)) }
}

fn raw(h: &impl AsRawHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

/// 방금 만든 핸들의 소유권을 받는다.
///
/// # Safety
/// 다른 곳에서 닫지 않는 유효한 핸들이어야 한다.
unsafe fn own(h: HANDLE) -> OwnedHandle {
    // SAFETY: 호출자가 보장한다.
    unsafe { OwnedHandle::from_raw_handle(h.0) }
}

fn random() -> io::Result<[u32; 4]> {
    let mut b = [0u8; 16];
    // SAFETY: 알고리즘 핸들 없이 시스템 난수를 쓴다. 버퍼의 길이는 슬라이스가 정한다.
    let st = unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    st.ok().map_err(io_err)?;
    let mut n = [0u32; 4];
    for (n, c) in n.iter_mut().zip(b.as_chunks().0) {
        *n = u32::from_le_bytes(*c);
    }
    Ok(n)
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    std::os::windows::ffi::OsStrExt::encode_wide(s).chain([0]).collect()
}
