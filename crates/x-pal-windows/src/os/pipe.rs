//! 제어 API의 명명된 파이프 (07 §9.2). 만든 사용자만 열 수 있고 다른 컴퓨터에서는 열 수 없다.

use std::ffi::c_void;
use std::io;

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES};
use windows::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows::core::{HSTRING, PWSTR};

use super::process;

fn sid_string() -> io::Result<String> {
    let sid = process::own_sid().ok_or_else(|| io::Error::other("token user"))?;
    let mut p = PWSTR::null();
    // SAFETY: sid는 온전한 SID의 복사본이다. 받은 문자열은 복사한 뒤 푼다.
    unsafe {
        ConvertSidToStringSidW(PSID(sid.as_ptr() as *mut c_void), &mut p)?;
        let s = p.to_string();
        LocalFree(Some(HLOCAL(p.0 as *mut c_void)));
        s.map_err(io::Error::other)
    }
}

/// 서버 쪽 파이프 하나. `first`면 같은 이름이 이미 있을 때 실패한다(가로채기 방지).
pub fn create(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    // 상속을 막고 이 사용자에게만 모든 권한을 준다.
    let sddl = HSTRING::from(format!("D:P(A;;GA;;;{})", sid_string()?));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: 보안 설명자는 파이프를 만드는 동안 살아 있고, OS가 복사한 뒤 푼다.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut sd, None)?;
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let r = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, &mut sa as *mut _ as *mut c_void);
        LocalFree(Some(HLOCAL(sd.0)));
        r
    }
}

/// 연결한 상대 프로세스.
pub fn client_pid(pipe: &NamedPipeServer) -> Option<i32> {
    use std::os::windows::io::AsRawHandle;
    let mut pid = 0u32;
    // SAFETY: 파이프는 빌린 동안 열려 있고 출력은 u32 하나다.
    unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) }.ok()?;
    i32::try_from(pid).ok()
}
