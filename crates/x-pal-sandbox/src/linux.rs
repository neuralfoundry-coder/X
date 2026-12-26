//! Linux: Landlock(파일·네트워크 접근)과 seccomp(쓸 수 있는 시스템 호출의 목록)을 함께 건다.
//!
//! - 어느 하나라도 걸지 못하면 오류다. 워커는 일을 시작하지 않는다. Landlock은 커널 5.13부터 있다.
//! - 이미 열린 핸들의 읽기·쓰기는 다시 검사하지 않는다. 압축 파일은 경로 허용 없이 읽는다.
//! - seccomp은 목록에 없는 호출을 `EPERM`으로 돌려준다. 소켓 만들기, 프로세스 실행, 다른 프로세스 접근,
//!   io_uring은 목록에 없다.
//!
//! 한계: 커널의 취약점은 막지 못한다. 메모리는 형식별 해석기의 한도로 묶는다.

use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use libc::{c_long, c_ulong, sock_filter, sock_fprog};

use crate::{Access, Isolation};

// ───────────────────────────── Landlock (linux/landlock.h) ─────────────────────────────

const FS_EXECUTE: u64 = 1 << 0;
const FS_WRITE_FILE: u64 = 1 << 1;
const FS_READ_FILE: u64 = 1 << 2;
const FS_READ_DIR: u64 = 1 << 3;
const FS_REMOVE_DIR: u64 = 1 << 4;
const FS_REMOVE_FILE: u64 = 1 << 5;
const FS_MAKE_DIR: u64 = 1 << 7;
const FS_MAKE_REG: u64 = 1 << 8;
const FS_MAKE_SYM: u64 = 1 << 12;
const FS_REFER: u64 = 1 << 13;
const FS_TRUNCATE: u64 = 1 << 14;
/// 폴더가 아닌 것에도 줄 수 있는 권한.
const ON_FILES: u64 = FS_EXECUTE | FS_WRITE_FILE | FS_READ_FILE | FS_TRUNCATE;
const READ: u64 = FS_READ_FILE | FS_READ_DIR;
/// 실행, 장치·소켓·FIFO 만들기는 어디에도 주지 않는다.
const WRITE: u64 = READ
    | FS_WRITE_FILE
    | FS_REMOVE_DIR
    | FS_REMOVE_FILE
    | FS_MAKE_DIR
    | FS_MAKE_REG
    | FS_MAKE_SYM
    | FS_REFER
    | FS_TRUNCATE;

#[repr(C)]
struct RulesetAttr {
    access_fs: u64,
    access_net: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct PathBeneath {
    allowed: u64,
    parent: i32,
}

/// 이 버전의 커널이 아는 파일 접근 종류 전부.
fn handled_fs(abi: c_long) -> u64 {
    let bits = match abi {
        1 => 13,
        2 => 14,
        3 | 4 => 15,
        _ => 16,
    };
    (1 << bits) - 1
}

fn os(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
}

fn landlock(a: &Access) -> Result<(), String> {
    // SAFETY: 속성 없이 버전만 묻는 호출이다 (LANDLOCK_CREATE_RULESET_VERSION).
    let abi = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<u8>(), 0usize, 1u32) };
    if abi < 1 {
        return Err(os("landlock"));
    }
    let fs = handled_fs(abi);
    // TCP는 4부터, 추상 유닉스 소켓과 신호는 6부터 막는다. 그 전에도 seccomp이 소켓을 못 만들게 한다.
    let attr = RulesetAttr {
        access_fs: fs,
        access_net: if abi >= 4 { 0b11 } else { 0 },
        scoped: if abi >= 6 { 0b11 } else { 0 },
    };
    let size = match abi {
        1..=3 => 8usize,
        4 | 5 => 16,
        _ => 24,
    };
    // SAFETY: `attr`는 `size` 이상이고 호출 동안 살아 있다. 성공하면 새 파일 번호를 우리가 갖는다.
    let rules = unsafe {
        let fd = libc::syscall(libc::SYS_landlock_create_ruleset, &attr, size, 0u32);
        if fd < 0 {
            return Err(os("landlock ruleset"));
        }
        OwnedFd::from_raw_fd(fd as i32)
    };
    for (paths, rights) in [(&a.write, WRITE), (&a.read, READ)] {
        for p in paths {
            // 고르고 나서 사라진 원본은 허용할 것이 없다. 워커가 "읽을 수 없음"으로 적는다 (FR-ARC-050).
            if rights == READ && std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
                continue;
            }
            allow(&rules, p, rights & fs)?;
        }
    }
    // SAFETY: 살아 있는 규칙 묶음을 이 스레드에 건다. 메모리를 넘기지 않는다.
    if unsafe { libc::syscall(libc::SYS_landlock_restrict_self, rules.as_raw_fd(), 0u32) } != 0 {
        return Err(os("landlock restrict"));
    }
    Ok(())
}

fn allow(rules: &OwnedFd, p: &Path, rights: u64) -> Result<(), String> {
    let c = CString::new(p.as_os_str().as_bytes()).map_err(|_| "path")?;
    // SAFETY: 경로는 널로 끝나고 살아 있다. 성공하면 새 파일 번호를 우리가 갖는다.
    let dir = unsafe {
        let fd = libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
        if fd < 0 {
            return Err(os("path"));
        }
        OwnedFd::from_raw_fd(fd)
    };
    let is_dir = std::fs::metadata(p).map_err(|_| "path")?.is_dir();
    let rule = PathBeneath { allowed: if is_dir { rights } else { rights & ON_FILES }, parent: dir.as_raw_fd() };
    // SAFETY: `rule`은 커널 구조체와 같은 모양이고 호출 동안 살아 있다. 1 = LANDLOCK_RULE_PATH_BENEATH.
    if unsafe { libc::syscall(libc::SYS_landlock_add_rule, rules.as_raw_fd(), 1u32, &rule, 0u32) } != 0 {
        return Err(os("landlock rule"));
    }
    Ok(())
}

// ───────────────────────────── seccomp ─────────────────────────────

/// 인자를 보지 않고 허용하는 호출.
const ALLOWED: &[c_long] = &[
    // 열린 핸들
    libc::SYS_read,
    libc::SYS_write,
    libc::SYS_readv,
    libc::SYS_writev,
    libc::SYS_pread64,
    libc::SYS_pwrite64,
    libc::SYS_preadv,
    libc::SYS_pwritev,
    libc::SYS_lseek,
    libc::SYS_close,
    libc::SYS_dup,
    libc::SYS_dup3,
    libc::SYS_fcntl,
    libc::SYS_fstat,
    libc::SYS_ftruncate,
    libc::SYS_fallocate,
    libc::SYS_fsync,
    libc::SYS_fdatasync,
    libc::SYS_copy_file_range,
    libc::SYS_sendfile,
    libc::SYS_fadvise64,
    libc::SYS_ppoll,
    // 이미 이어진 소켓. 새 소켓은 만들 수 없다.
    libc::SYS_sendmsg,
    libc::SYS_recvmsg,
    libc::SYS_sendto,
    libc::SYS_recvfrom,
    libc::SYS_shutdown,
    libc::SYS_getsockopt,
    // 경로 (어디인지는 Landlock이 정한다)
    libc::SYS_newfstatat,
    libc::SYS_statx,
    libc::SYS_faccessat,
    libc::SYS_faccessat2,
    libc::SYS_readlinkat,
    libc::SYS_getdents64,
    libc::SYS_unlinkat,
    libc::SYS_renameat2,
    libc::SYS_symlinkat,
    libc::SYS_linkat,
    libc::SYS_utimensat,
    libc::SYS_getcwd,
    // 메모리와 스레드
    libc::SYS_brk,
    libc::SYS_munmap,
    libc::SYS_mremap,
    libc::SYS_madvise,
    libc::SYS_futex,
    libc::SYS_set_robust_list,
    libc::SYS_rseq,
    libc::SYS_membarrier,
    libc::SYS_sched_yield,
    libc::SYS_sched_getaffinity,
    libc::SYS_gettid,
    libc::SYS_getpid,
    libc::SYS_exit,
    libc::SYS_exit_group,
    libc::SYS_restart_syscall,
    // 신호 처리 (자기 것만)
    libc::SYS_rt_sigaction,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigreturn,
    libc::SYS_sigaltstack,
    // 시계와 난수
    libc::SYS_clock_gettime,
    libc::SYS_clock_getres,
    libc::SYS_clock_nanosleep,
    libc::SYS_nanosleep,
    libc::SYS_gettimeofday,
    libc::SYS_getrandom,
    libc::SYS_sysinfo,
    libc::SYS_uname,
    // 권한에 따라 갈리는 라이브러리 코드
    libc::SYS_getuid,
    libc::SYS_geteuid,
    libc::SYS_getgid,
    libc::SYS_getegid,
];

/// x86-64에만 있는 옛 이름들.
#[cfg(target_arch = "x86_64")]
const ALLOWED_OLD: &[c_long] = &[
    libc::SYS_stat,
    libc::SYS_lstat,
    libc::SYS_access,
    libc::SYS_poll,
    libc::SYS_readlink,
    libc::SYS_unlink,
    libc::SYS_rmdir,
    libc::SYS_rename,
    libc::SYS_renameat,
    libc::SYS_symlink,
    libc::SYS_link,
    libc::SYS_dup2,
    libc::SYS_time,
];
#[cfg(not(target_arch = "x86_64"))]
const ALLOWED_OLD: &[c_long] = &[libc::SYS_renameat];

/// (호출, 인자 번호, 비트): 그 비트가 하나라도 켜져 있으면 막는다.
const FORBID_BITS: &[(c_long, u32, u32)] = &[
    // 실행할 수 있는 메모리를 만들지 못한다.
    (libc::SYS_mmap, 2, libc::PROT_EXEC as u32),
    (libc::SYS_mprotect, 2, libc::PROT_EXEC as u32),
    // setuid·setgid 파일을 만들지 못한다.
    (libc::SYS_openat, 3, 0o6000),
    (libc::SYS_mkdirat, 2, 0o6000),
    (libc::SYS_fchmod, 1, 0o6000),
    (libc::SYS_fchmodat, 2, 0o6000),
];
#[cfg(target_arch = "x86_64")]
const FORBID_BITS_OLD: &[(c_long, u32, u32)] =
    &[(libc::SYS_open, 2, 0o6000), (libc::SYS_mkdir, 1, 0o6000), (libc::SYS_chmod, 1, 0o6000)];
#[cfg(not(target_arch = "x86_64"))]
const FORBID_BITS_OLD: &[(c_long, u32, u32)] = &[];

/// 새 이름의 호출이 없다고 답해야 라이브러리가 검사할 수 있는 옛 호출로 돌아간다.
/// `clone3`과 `openat2`는 인자가 메모리에 있어 볼 수 없다. 452 = fchmodat2.
const ABSENT: &[c_long] = &[libc::SYS_clone3, libc::SYS_openat2, 452];

#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xC000_00B7;

const fn errno(n: i32) -> u32 {
    libc::SECCOMP_RET_ERRNO | n as u32
}

fn op(code: u32, k: u32) -> sock_filter {
    sock_filter { code: code as u16, jt: 0, jf: 0, k }
}

fn jump(cond: u32, k: u32, jt: u8, jf: u8) -> sock_filter {
    sock_filter { code: (libc::BPF_JMP | cond | libc::BPF_K) as u16, jt, jf, k }
}

/// `struct seccomp_data`의 자리: nr 0, arch 4, args 16부터 8바이트씩 (리틀 엔디언이라 낮은 32비트가 앞).
fn load(at: u32) -> sock_filter {
    op(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, at)
}

fn ret(v: u32) -> sock_filter {
    op(libc::BPF_RET | libc::BPF_K, v)
}

fn filter(pid: u32) -> Vec<sock_filter> {
    const ALLOW: u32 = libc::SECCOMP_RET_ALLOW;
    let (eq, set) = (libc::BPF_JEQ, libc::BPF_JSET);
    let deny = errno(libc::EPERM);
    let mut f = vec![load(4), jump(eq, ARCH, 1, 0), ret(libc::SECCOMP_RET_KILL_PROCESS), load(0)];
    // 호출 하나와 그에 딸린 몇 줄. 번호가 다르면 건너뛴다.
    let mut rule = |nr: c_long, body: &[sock_filter]| {
        f.push(jump(eq, nr as u32, 0, body.len() as u8));
        f.extend_from_slice(body);
    };
    for nr in ALLOWED.iter().chain(ALLOWED_OLD) {
        rule(*nr, &[ret(ALLOW)]);
    }
    for nr in ABSENT {
        rule(*nr, &[ret(errno(libc::ENOSYS))]);
    }
    let arg = |i: u32| load(16 + 8 * i);
    for (nr, i, bits) in FORBID_BITS.iter().chain(FORBID_BITS_OLD) {
        rule(*nr, &[arg(*i), jump(set, *bits, 0, 1), ret(deny), ret(ALLOW)]);
    }
    // 스레드는 만들 수 있고 프로세스는 만들 수 없다.
    rule(libc::SYS_clone, &[arg(0), jump(set, libc::CLONE_THREAD as u32, 1, 0), ret(deny), ret(ALLOW)]);
    // 신호는 자기 자신에게만 (abort).
    rule(libc::SYS_tgkill, &[arg(0), jump(eq, pid, 1, 0), ret(deny), ret(ALLOW)]);
    // 스레드 이름만.
    rule(libc::SYS_prctl, &[arg(0), jump(eq, libc::PR_SET_NAME as u32, 1, 0), ret(deny), ret(ALLOW)]);
    // 한도 읽기만: 새 값(세 번째 인자)의 위아래 32비트가 모두 0이어야 한다.
    rule(
        libc::SYS_prlimit64,
        &[arg(2), jump(eq, 0, 0, 2), load(16 + 8 * 2 + 4), jump(eq, 0, 1, 0), ret(deny), ret(ALLOW)],
    );
    // 터미널인지 묻는 것이 전부다.
    rule(libc::SYS_ioctl, &[ret(errno(libc::ENOTTY))]);
    f.push(ret(deny));
    f
}

fn seccomp() -> Result<(), String> {
    let mut f = filter(std::process::id());
    let prog = sock_fprog { len: f.len() as u16, filter: f.as_mut_ptr() };
    // SAFETY: `prog`와 그 안의 배열은 호출 동안 살아 있고 길이가 맞다. 커널이 내용을 복사해 간다.
    let r = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER as c_ulong,
            libc::SECCOMP_FILTER_FLAG_TSYNC as c_ulong,
            &prog,
        )
    };
    if r == 0 { Ok(()) } else { Err(os("seccomp")) }
}

pub fn enter(a: &Access) -> Result<Isolation, String> {
    // Landlock은 부른 스레드와 그 뒤에 만든 스레드에만 걸린다. 이미 다른 스레드가 있으면 구멍이 남는다.
    let threads = std::fs::read_dir("/proc/self/task").map_err(|_| "proc")?.count();
    if threads != 1 {
        return Err(format!("{threads} threads"));
    }
    // SAFETY: 이 프로세스의 표시만 바꾼다. 포인터를 넘기지 않는다.
    let ok = unsafe {
        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0 && libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) == 0
    };
    if !ok {
        return Err(os("prctl"));
    }
    landlock(a)?;
    seccomp()?;
    Ok(Isolation::Isolated("landlock+seccomp"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_arc_071_filter_is_closed_by_default() {
        let f = filter(7);
        assert!(f.len() < 4096);
        // 다른 아키텍처의 호출 번호로 우회하지 못한다.
        assert_eq!((f[0].k, f[1].k, f[2].k), (4, ARCH, libc::SECCOMP_RET_KILL_PROCESS));
        assert_eq!(f.last().unwrap().k, errno(libc::EPERM));
        let named = |nr: c_long| f.iter().any(|s| s.code as u32 == libc::BPF_JMP | libc::BPF_JEQ && s.k == nr as u32);
        assert!(named(libc::SYS_read));
        for nr in [
            libc::SYS_socket,
            libc::SYS_connect,
            libc::SYS_execve,
            libc::SYS_execveat,
            libc::SYS_ptrace,
            libc::SYS_io_uring_setup,
            libc::SYS_mount,
            libc::SYS_unshare,
            libc::SYS_process_vm_readv,
            libc::SYS_kill,
            libc::SYS_mknodat,
        ] {
            assert!(!named(nr), "{nr}");
        }
        assert_eq!([handled_fs(1), handled_fs(3), handled_fs(8)], [0x1fff, 0x7fff, 0xffff]);
    }
}
