//! 작업 프로세스(`x-worker`)의 격리 (07 §3.3, 11 §5).
//!
//! macOS: `sandbox_init`에 프로파일 문자열을 넘긴다. 모두 막고 다음만 연다.
//! - 넘겨받은 스테이징 폴더 아래의 읽기·쓰기
//! - 넘겨받은 원본 아래의 읽기 (압축할 폴더를 훑을 때만)
//! - 이미지 작업일 때만, HEIC를 해독하는 시스템 서비스 하나로의 연결 ([`Access::images`])
//!
//! 이미 열린 핸들의 읽기·쓰기는 샌드박스가 다시 검사하지 않는다. 그래서 압축 파일은 경로 허용 없이 읽는다.
//!
//! Linux: Landlock과 seccomp ([`linux`] 모듈).
//!
//! 한계:
//! - `sandbox_init`은 문서에서 폐기 예정으로 표시된 API다. 프로파일 언어도 공개 문서가 없다.
//!   동작이 바뀌면 초기화가 실패하고, 워커는 일을 시작하지 않는다(열린 채로 돌지 않는다).
//! - macOS는 프로세스 메모리 상한(`RLIMIT_AS`)을 강제하지 않는다. 메모리는 형식별 해석기의 한도로 묶는다.
//! - 커널과 `libSystem`의 취약점은 막지 못한다.
//!
//! Windows: 스스로 들어갈 수 없으므로 에이전트가 격리된 채로 띄운다([`win::spawn`]). [`enter`]는 그 안에 있는지 확인만
//! 하고, 아니면 오류를 돌려줘 워커가 일을 시작하지 않게 한다.
//! - 푸는 작업과 이미지: 권한이 하나도 없는 AppContainer. 네트워크와 사용자 파일을 열 수 없다.
//! - 압축하는 작업: 원본 폴더를 읽어야 해서 쓰기만 막은 제한 토큰. 스테이징과 Everyone이 쓸 수 있는 곳에만 쓸 수 있다.
//!   네트워크와 읽기는 막지 못한다. 이 작업은 사용자가 고른 파일을 압축할 뿐 형식을 해석하지 않는다.
//! - 둘 다 Job 객체(프로세스 하나, 메모리 상한, 에이전트가 끝나면 함께 종료)와 완화 정책을 받는다.
//!
//! `unsafe`는 이 크레이트에서만 쓴다. 워커 본체와 압축 엔진은 `forbid(unsafe_code)`다.
#![allow(unsafe_code)]

#[cfg(any(windows, test))]
mod parse;
#[cfg(windows)]
pub mod win;

use std::path::PathBuf;

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod linux;

/// 워커에 남길 파일 접근.
#[derive(Clone, Debug, Default)]
pub struct Access {
    /// 이 폴더 아래는 읽고 쓸 수 있다.
    pub write: Vec<PathBuf>,
    /// 이 경로와 그 아래는 읽을 수 있다.
    pub read: Vec<PathBuf>,
    /// 이미지를 해독한다. HEIC의 HEVC 해독을 맡는 시스템 서비스 하나에만 연결할 수 있다.
    /// 그 서비스는 따로 격리된 시스템 프로세스다.
    pub images: bool,
    /// 원본 폴더를 훑어야 하는 작업(압축)이다. Windows는 이때만 읽기를 막지 않은 격리를 받아들인다.
    pub walks: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Isolation {
    /// 격리됐다. 값은 수단의 이름.
    Isolated(&'static str),
    /// 이 OS에는 아직 구현이 없다.
    Unavailable,
}

/// 프로파일 문자열 안에 넣을 경로. 넣을 수 없는 글자가 있으면 `None`.
#[cfg(any(target_os = "macos", test))]
fn quote(p: &std::path::Path) -> Option<String> {
    let s = p.to_str()?;
    if s.is_empty() || s.contains('\0') {
        return None;
    }
    Some(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

#[cfg(any(target_os = "macos", test))]
fn profile(a: &Access) -> Option<String> {
    // 메타데이터는 이름만으로 존재를 알 수 있으므로 허용한 경로 밖에서는 막힌다.
    // `sysctl-read`는 코어 수 조회(스레드 수 결정)에 필요하다.
    let mut s = String::from("(version 1)\n(deny default)\n(allow sysctl-read)\n");
    for p in &a.write {
        s.push_str(&format!("(allow file-read* file-write* (subpath {}))\n", quote(p)?));
    }
    // 실행 권한은 허용할 수 있지만 setuid·setgid는 어떤 경로에서도 만들 수 없다.
    s.push_str("(deny file-write-setugid)\n");
    for p in &a.read {
        s.push_str(&format!("(allow file-read* (subpath {}))\n", quote(p)?));
    }
    if a.images {
        s.push_str("(allow mach-lookup (global-name \"com.apple.coremedia.videodecoder\"))\n");
    }
    Some(s)
}

/// 이 프로세스를 격리한다. 되돌릴 수 없다. 실패하면 호출한 쪽은 일을 시작하지 말아야 한다.
#[cfg(target_os = "macos")]
pub fn enter(access: &Access) -> Result<Isolation, String> {
    use std::ffi::{CStr, CString, c_char, c_int};

    unsafe extern "C" {
        fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
        fn sandbox_free_error(errorbuf: *mut c_char);
    }

    limit_resources();
    let text = profile(access).ok_or("path")?;
    let text = CString::new(text).map_err(|_| "path")?;
    let mut err: *mut c_char = std::ptr::null_mut();
    // SAFETY: `text`는 널로 끝나고 호출 동안 살아 있다. `err`는 이 함수가 채우는 출력 포인터다.
    let r = unsafe { sandbox_init(text.as_ptr(), 0, &mut err) };
    if r == 0 {
        return Ok(Isolation::Isolated("sandbox_init"));
    }
    let msg = if err.is_null() {
        "sandbox_init".to_string()
    } else {
        // SAFETY: 실패하면 `err`는 널로 끝나는 문자열을 가리킨다. 복사한 뒤 짝이 되는 함수로 놓는다.
        unsafe {
            let m = CStr::from_ptr(err).to_string_lossy().into_owned();
            sandbox_free_error(err);
            m
        }
    };
    Err(msg)
}

/// 격리하지 못하면 오류다. 커널이 Landlock을 모르면 워커는 일을 시작하지 않는다.
#[cfg(target_os = "linux")]
pub fn enter(access: &Access) -> Result<Isolation, String> {
    limit_resources();
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    return linux::enter(access);
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = access;
        Err("arch".into())
    }
}

#[cfg(windows)]
pub fn enter(access: &Access) -> Result<Isolation, String> {
    win::check(access.walks).map(Isolation::Isolated)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub fn enter(_access: &Access) -> Result<Isolation, String> {
    #[cfg(unix)]
    limit_resources();
    Ok(Isolation::Unavailable)
}

/// 코어 덤프(암호가 남을 수 있다)를 막고 파일 핸들 수를 묶는다.
#[cfg(unix)]
fn limit_resources() {
    for (what, value) in [(libc::RLIMIT_CORE, 0), (libc::RLIMIT_NOFILE, 8192)] {
        let lim = libc::rlimit { rlim_cur: value, rlim_max: value };
        // SAFETY: `lim`은 초기화된 구조체고 호출 동안 살아 있다. 실패해도 상태는 그대로다.
        unsafe { libc::setrlimit(what, &lim) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_arc_071_profile_denies_by_default_and_escapes_paths() {
        let a = Access { write: vec![PathBuf::from("/tmp/a\")(allow default)(\"")], ..Access::default() };
        let p = profile(&a).unwrap();
        assert!(p.starts_with("(version 1)\n(deny default)"));
        assert!(p.contains("\"/tmp/a\\\")(allow default)(\\\"\""));
        assert!(!p.contains("network") && !p.contains("process") && !p.contains("mach"));
        let p = profile(&Access { images: true, ..Access::default() }).unwrap();
        assert_eq!(p.matches("mach-lookup").count(), 1, "여는 서비스는 하나다: {p}");
        assert!(profile(&Access { write: vec![PathBuf::from("a\0b")], ..Access::default() }).is_none());
    }
}
