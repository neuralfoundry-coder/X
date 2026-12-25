//! 확장 호스트와 같은 방법으로 가둔 프로세스 안에서 파일과 네트워크가 정말 막히는지 본다 (ADR-005, FR-CMD-044).
//!
//! 이 시험 실행 파일이 자기 자신을 확장 호스트처럼 띄운다. 띄운 쪽은 환경 변수를 넘기지 않으므로 `PATH`가 없으면
//! 가둘 쪽이다. Linux는 스레드가 하나일 때만 가두므로 시험 틀 없이(`harness = false`) 돈다.
//!
//! Windows는 띄울 때부터 AppContainer에 가두므로 앞뒤를 견줄 수 없다. 같은 방법으로 띄운 워커를
//! `bins/x-worker/tests/windows.rs`가 본다.

#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
#[path = "../src/isolate.rs"]
mod isolate;

#[cfg(unix)]
fn main() {
    unix::main();
}

#[cfg(unix)]
mod unix {
    use std::net::{TcpListener, TcpStream, UdpSocket};
    use std::path::Path;
    use std::process::Command;
    use std::time::Duration;

    use x_ipc::ext::{FromHost, ToHost};
    use x_ipc::{PROTOCOL_VERSION, WorkerProcess};

    /// 해 볼 일들. 된 것의 이름을 돌려준다.
    fn allowed(exe: &Path, dir: &Path, port: u16) -> Vec<&'static str> {
        let file = dir.join("probe");
        let near = ([127, 0, 0, 1], port).into();
        let tries: [(&str, &dyn Fn() -> bool); 8] = [
            ("read", &|| std::fs::read(exe).is_ok()),
            ("list", &|| std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some())),
            ("write", &|| std::fs::write(&file, b"x").is_ok()),
            ("delete", &|| std::fs::remove_file(&file).is_ok()),
            ("connect", &|| TcpStream::connect_timeout(&near, Duration::from_secs(2)).is_ok()),
            ("listen", &|| TcpListener::bind(("127.0.0.1", 0)).is_ok()),
            ("udp", &|| UdpSocket::bind(("127.0.0.1", 0)).and_then(|s| s.send_to(b"x", near)).is_ok()),
            ("spawn", &|| Command::new(exe).arg("--list").output().is_ok()),
        ];
        tries.iter().filter(|(_, f)| f()).map(|(n, _)| *n).collect()
    }

    /// 가둘 쪽: 진짜 호스트의 진입 절차 안에서 가두기 전과 뒤에 같은 일을 해 보고, 결과를 인사에 실어 보낸다.
    fn child() -> ! {
        let probe = || {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let dir = std::env::temp_dir().join(format!("x-exthost-sandbox-{}", std::process::id()));
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            std::fs::write(dir.join("other"), b"x").map_err(|e| e.to_string())?;
            let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            let before = allowed(&exe, &dir, port);
            let how = super::isolate::isolate()?;
            let after = allowed(&exe, &dir, port);
            Ok(Some(format!("{}|{}|{}|{}", how.unwrap_or_default(), before.join(","), after.join(","), dir.display())))
        };
        let done = x_ipc::stdin_channel().map(|(tx, rx)| x_exthost::serve(tx, rx, &probe));
        std::process::exit(i32::from(!matches!(done, Ok(Ok(())))))
    }

    // #[test] (시험 틀 없이 `main`이 부른다)
    fn fr_cmd_044_the_sandbox_denies_files_and_network() {
        let me = std::env::current_exe().unwrap();
        let (mut p, tx, mut rx) = WorkerProcess::spawn(&me, false, false).unwrap();
        tx.send(&ToHost::Hello { version: PROTOCOL_VERSION }).unwrap();
        let FromHost::Hello { sandbox: Some(report), .. } = rx.recv().unwrap() else { panic!("인사가 없다") };
        let [how, before, after, dir] = report.split('|').collect::<Vec<_>>()[..] else { panic!("{report}") };
        let _ = std::fs::remove_dir_all(dir);
        assert!(!how.is_empty(), "격리 수단이 없다");
        assert_eq!(before, "read,list,write,delete,connect,listen,udp,spawn", "가두기 전에는 모두 된다");
        assert_eq!(after, "", "가둔 뒤에는 아무것도 되지 않는다");
        tx.shutdown();
        assert!(p.finish(Duration::from_secs(5)));
    }

    pub fn main() {
        const NAME: &str = "fr_cmd_044_the_sandbox_denies_files_and_network";
        let args: Vec<String> = std::env::args().skip(1).collect();
        // `spawn`을 해 보는 쪽도 이 인자로 부른다. 다시 가두는 쪽이 되면 안 된다.
        if args.iter().any(|a| a == "--list") {
            println!("{NAME}: test");
            return;
        }
        if std::env::var_os("PATH").is_none() {
            child();
        }
        if args.iter().any(|a| !a.starts_with('-') && !NAME.contains(a.as_str())) {
            return;
        }
        fr_cmd_044_the_sandbox_denies_files_and_network();
        println!("test {NAME} ... ok");
    }
}
