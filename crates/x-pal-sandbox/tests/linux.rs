//! 격리된 프로세스에서 금지된 일을 직접 해 본다. 격리는 되돌릴 수 없으므로 `fork`한 자식에서만 한다.
#![cfg(target_os = "linux")]
// fork와 막혀야 하는 시스템 호출을 직접 부른다.
#![allow(unsafe_code)]

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use x_pal_sandbox::{Access, Isolation, enter};

/// 자식에서 돌리고 무사히 끝났는지 돌려준다. 자식에는 스레드가 하나뿐이다.
fn in_child(f: impl FnOnce()) -> bool {
    // SAFETY: 자식은 시험 틀로 돌아가지 않고 `_exit`로 끝난다. glibc는 fork 뒤에도 할당기를 쓸 수 있게 한다.
    unsafe {
        let pid = libc::fork();
        assert!(pid >= 0);
        if pid == 0 {
            let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_ok();
            libc::_exit(if ok { 0 } else { 1 });
        }
        let mut status = 0;
        assert_eq!(libc::waitpid(pid, &mut status, 0), pid);
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
    }
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("x-sandbox-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("staging/sub")).unwrap();
    std::fs::write(d.join("outside.txt"), "secret").unwrap();
    std::fs::canonicalize(d).unwrap()
}

fn only(p: &Path) -> Access {
    Access { write: vec![p.join("staging")], ..Default::default() }
}

#[test]
fn fr_arc_071_linux_denies_everything_else() {
    let root = scratch("deny");
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = server.local_addr().unwrap();
    assert!(in_child(|| {
        let mut held = File::open(root.join("outside.txt")).unwrap();
        assert_eq!(enter(&only(&root)), Ok(Isolation::Isolated("landlock+seccomp")));

        // 되는 것: 이미 연 핸들, 스테이징 안의 일, 스레드.
        let mut s = String::new();
        held.read_to_string(&mut s).unwrap();
        assert_eq!(s, "secret");
        let inside = root.join("staging/in.txt");
        File::create(&inside).unwrap().write_all(b"in").unwrap();
        std::fs::create_dir_all(root.join("staging/a/b")).unwrap();
        std::fs::rename(&inside, root.join("staging/a/b/in.txt")).unwrap();
        std::fs::remove_dir(root.join("staging/sub")).unwrap();
        assert_eq!(std::thread::spawn(|| 7).join().unwrap(), 7);

        // 안 되는 것.
        assert!(File::open(root.join("outside.txt")).is_err(), "밖의 파일 읽기");
        assert!(File::create(root.join("new.txt")).is_err(), "밖에 쓰기");
        assert!(std::fs::write(root.join("outside.txt"), "x").is_err(), "밖의 파일 고치기");
        assert!(std::fs::remove_file(root.join("outside.txt")).is_err(), "밖의 파일 지우기");
        assert!(std::fs::read_dir("/").is_err(), "폴더 읽기");
        assert!(File::open("/etc/passwd").is_err(), "시스템 파일 읽기");
        assert!(std::fs::rename(root.join("staging/a/b/in.txt"), root.join("moved")).is_err(), "밖으로 옮기기");
        assert!(std::fs::hard_link(root.join("outside.txt"), root.join("staging/h")).is_err(), "밖의 파일에 링크");
        let _ = symlink(root.join("outside.txt"), root.join("staging/l"));
        assert!(File::open(root.join("staging/l")).is_err(), "링크를 지나 읽기");
        let setuid = File::options().write(true).create_new(true).mode(0o4755).open(root.join("staging/suid"));
        assert!(setuid.is_err(), "setuid 파일 만들기");
        assert!(std::net::TcpStream::connect(addr).is_err(), "TCP");
        assert!(std::net::UdpSocket::bind("127.0.0.1:0").is_err(), "UDP");
        assert!(std::os::unix::net::UnixStream::pair().is_err(), "유닉스 소켓");
        assert!(Command::new("/bin/true").status().is_err(), "프로세스 실행");
        // SAFETY: 막혀 있어야 하는 호출. 성공해도 부모나 메모리에 영향이 없는 인자만 쓴다.
        unsafe {
            assert_eq!(libc::kill(libc::getppid(), 0), -1, "다른 프로세스에 신호");
            assert_eq!(libc::ptrace(libc::PTRACE_TRACEME, 0, 0, 0), -1, "ptrace");
            let (rw, rx) = (libc::PROT_READ | libc::PROT_WRITE, libc::PROT_READ | libc::PROT_EXEC);
            let m = libc::mmap(std::ptr::null_mut(), 4096, rx, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
            assert_eq!(m, libc::MAP_FAILED, "실행 메모리");
            let m = libc::mmap(std::ptr::null_mut(), 4096, rw, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
            assert_ne!(m, libc::MAP_FAILED);
            assert_eq!(libc::mprotect(m, 4096, rx), -1, "실행 메모리로 바꾸기");
        }
        assert!(enter(&Access { write: vec!["/".into()], ..Default::default() }).is_err(), "격리 풀기");
    }));
    assert_eq!(std::fs::read(root.join("outside.txt")).unwrap(), b"secret");
    assert_eq!(std::fs::read(root.join("staging/a/b/in.txt")).unwrap(), b"in");
    std::fs::remove_dir_all(root).unwrap();
}

/// 온전히 걸 수 없으면 격리됐다고 하지 않는다.
#[test]
fn fr_arc_071_linux_refuses_a_partial_sandbox() {
    let root = scratch("partial");
    assert!(in_child(|| {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let t = std::thread::spawn(move || rx.recv());
        assert!(enter(&only(&root)).is_err(), "다른 스레드가 남아 있다");
        drop(tx);
        let _ = t.join();
    }));
    assert!(in_child(|| assert!(enter(&only(&root.join("none"))).is_err(), "없는 폴더")));
    std::fs::remove_dir_all(root).unwrap();
}
