//! 실제 소켓 너머로 에이전트 쪽 허브(`LinuxInput`)와 데몬을 함께 돌린다.
//! 컨테이너에는 입력 장치가 없으므로 장치는 [`x_inputd::Engine`]의 단위 테스트가 맡는다.
#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use x_inputd::linux::{Server, Trust, bind};
use x_ipc::inputd::*;
use x_pal::input::EmergencyCombo;

struct Daemon {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Daemon {
    /// 이 시험 프로그램을 설치된 에이전트로 여긴다.
    fn start(dir: &Path) -> Self {
        Self::trusting(dir, Trust::only(std::env::current_exe().unwrap()))
    }

    fn trusting(dir: &Path, trust: Trust) -> Self {
        let mut s = Server::new(bind(&dir.join(SOCKET)).unwrap(), trust).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::spawn(move || {
            while !stop2.load(Ordering::Acquire) {
                s.step(Some(Duration::from_millis(10))).unwrap();
            }
        });
        Self { stop, thread: Some(thread) }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.thread.take().unwrap().join();
    }
}

fn connect(dir: &Path) -> UnixStream {
    let s = UnixStream::connect(dir.join(SOCKET)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s
}

fn hello(dir: &Path, protocol: u32) -> UnixStream {
    let mut s = connect(dir);
    let FromDaemon::Challenge { nonce } = read_frame(&mut s).unwrap() else { panic!("거절됐다") };
    write_frame(&mut s, &ToDaemon::Hello { protocol, nonce, combo: EmergencyCombo::BothShiftEsc }).unwrap();
    s
}

fn refused(s: &mut UnixStream) -> String {
    let FromDaemon::Refused { reason } = read_frame(s).unwrap() else { panic!("받아들였다") };
    assert!(closed(s));
    reason
}

fn closed(s: &mut UnixStream) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(3) {
        if read_frame::<FromDaemon>(s).is_err() {
            return t.elapsed() < Duration::from_secs(2);
        }
    }
    false
}

#[test]
fn the_socket_is_private_and_checks_every_message() {
    let dir = tempfile::tempdir().unwrap();
    let _d = Daemon::start(dir.path());
    assert_eq!(std::fs::metadata(dir.path().join(SOCKET)).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(bind(&dir.path().join(SOCKET)).is_err(), "떠 있는 데몬의 소켓을 빼앗지 않는다");

    let mut s = hello(dir.path(), PROTOCOL);
    assert!(matches!(read_frame(&mut s).unwrap(), FromDaemon::Ready { protocol: PROTOCOL, .. }));
    let bad = WireTable { generation: 4, passthrough_apps: vec![0; 5000], ..Default::default() };
    write_frame(&mut s, &ToDaemon::Table(bad)).unwrap();
    let rejected = (0..3).any(|_| matches!(read_frame(&mut s), Ok(FromDaemon::Rejected { generation: 4, .. })));
    assert!(rejected);

    // 이미 연결한 에이전트가 있으면 다른 연결은 거절하고, 있던 연결은 그대로다.
    assert_eq!(refused(&mut connect(dir.path())), "busy");
    write_frame(
        &mut s,
        &ToDaemon::Table(WireTable { generation: 5, passthrough_apps: vec![0; 5000], ..Default::default() }),
    )
    .unwrap();
    assert!((0..3).any(|_| matches!(read_frame(&mut s), Ok(FromDaemon::Rejected { generation: 5, .. }))));
    // 에이전트가 끝나면 다음 에이전트를 바로 받는다.
    drop(s);
    let mut next = hello(dir.path(), PROTOCOL);
    assert!(matches!(read_frame(&mut next).unwrap(), FromDaemon::Ready { .. }));
    drop(next);

    // 다른 판은 이유를 알리고 끊는다.
    let mut old = hello(dir.path(), 99);
    assert!(matches!(read_frame(&mut old).unwrap(), FromDaemon::Ready { protocol: PROTOCOL, .. }));
    assert!(closed(&mut old));

    // 받은 값을 되돌리지 못하면(확인받기 전에 써 둔 메시지) 끊는다.
    let mut blind = connect(dir.path());
    write_frame(&mut blind, &ToDaemon::Hello { protocol: PROTOCOL, nonce: 1, combo: EmergencyCombo::BothShiftEsc })
        .unwrap();
    assert!(matches!(read_frame(&mut blind).unwrap(), FromDaemon::Challenge { .. }));
    assert!(closed(&mut blind));

    // 규약에 없는 덩이도 끊는다. 없앤 합성 요청도 마찬가지다.
    let synth = br#"{"Synth":[{"Key":{"code":30,"down":true}}]}"#;
    for body in [&b"hello"[..], synth] {
        let mut junk = connect(dir.path());
        let mut m = (body.len() as u32).to_le_bytes().to_vec();
        m.extend(body);
        std::io::Write::write_all(&mut junk, &m).unwrap();
        assert!(closed(&mut junk));
    }
}

/// 같은 사용자의 다른 프로그램은 연결할 수 없다.
#[test]
fn fr_inp_080_only_the_installed_agent_may_connect() {
    let dir = tempfile::tempdir().unwrap();
    // 내용이 같은 사본도 설치된 파일이 아니다.
    let copy = dir.path().join("x-agent");
    std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
    let d = Daemon::trusting(dir.path(), Trust::only(copy));
    assert_eq!(refused(&mut connect(dir.path())), "not the installed agent");
    drop(d);
    let d = Daemon::trusting(dir.path(), Trust::only(dir.path().join("none")));
    assert_eq!(refused(&mut connect(dir.path())), "agent is not installed");
    drop(d);
    // 설치본은 사용자가 바꿀 수 없는 자리에 있어야 한다. 시험 폴더에는 `x-agent`가 없거나 보호되지 않는다.
    let _d = Daemon::trusting(dir.path(), Trust::installed().unwrap());
    let why = refused(&mut connect(dir.path()));
    assert!(
        ["agent is not installed", "agent file is not protected", "not the installed agent"].contains(&&*why),
        "{why}"
    );
}

/// 설치한 모습 그대로: root 소유의 폴더, setgid로 도는 데몬, 권한 없는 사용자.
/// 그룹이 다르면 커널이 상대의 실행 파일을 숨기므로 이 배치에서만 드러나는 문제가 있다.
#[test]
#[ignore = "root가 필요하다: X_LINUX_USER=0 tools/linux/run.sh cargo test -p x-inputd -- --ignored"]
fn fr_inp_080_installed_setgid_daemon_recognizes_the_agent() {
    const VAR: &str = "X_INPUTD_CLIENT";
    if let Some(dir) = std::env::var_os(VAR) {
        let mut s = connect(Path::new(&dir));
        let m = read_frame::<FromDaemon>(&mut s).unwrap();
        // 상위 시험이 결과를 종료 코드로 읽는다.
        std::process::exit(if matches!(m, FromDaemon::Challenge { .. }) { 10 } else { 20 });
    }
    let mode = |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (lib, run) = (dir.path().join("lib"), dir.path().join("run"));
    [&lib, &run].iter().for_each(|d| std::fs::create_dir(d).unwrap());
    mode(dir.path(), 0o755);
    let (daemon, agent, other) = (lib.join("x-inputd"), lib.join("x-agent"), run.join("x-agent"));
    std::fs::copy(env!("CARGO_BIN_EXE_x-inputd"), &daemon).unwrap();
    for a in [&agent, &other] {
        std::fs::copy(std::env::current_exe().unwrap(), a).unwrap();
        mode(a, 0o755);
    }
    std::os::unix::fs::chown(&daemon, Some(0), Some(4321)).unwrap();
    std::os::unix::fs::chown(&run, Some(1000), Some(1000)).unwrap();
    mode(&daemon, 0o2755);
    let user = |exe: &Path| {
        let mut c = std::process::Command::new("setpriv");
        c.args(["--reuid", "1000", "--regid", "1000", "--clear-groups"]).arg(exe).env("XDG_RUNTIME_DIR", &run);
        c
    };
    let mut d = user(&daemon).spawn().unwrap();
    let t = Instant::now();
    while !run.join(SOCKET).exists() {
        assert!(t.elapsed() < Duration::from_secs(5), "데몬이 소켓을 열지 않았다");
        std::thread::sleep(Duration::from_millis(20));
    }
    let gid = std::fs::read_to_string(format!("/proc/{}/status", d.id())).unwrap();
    let gid = gid.lines().find(|l| l.starts_with("Gid:")).unwrap().to_string();
    let ask = |exe: &Path| {
        let name = "fr_inp_080_installed_setgid_daemon_recognizes_the_agent";
        user(exe).args(["--exact", name, "--ignored"]).env(VAR, &run).status().unwrap().code()
    };
    let got = (ask(&agent), ask(&other));
    // 사용자가 에이전트 파일을 바꿀 수 있는 배치면 아무도 믿지 않는다.
    mode(&agent, 0o777);
    let loose = ask(&agent);
    let _ = d.kill();
    let _ = d.wait();
    assert!(gid.contains("4321"), "setgid로 돌지 않았다: {gid}");
    assert_eq!((got, loose), ((Some(10), Some(20)), Some(20)));
}

/// 확인받은 소켓을 넘겨받은 다른 프로세스가 쓴 것은 받지 않는다. 자기 자신을 다시 띄워 확인한다.
#[test]
fn fr_inp_080_an_inherited_socket_is_useless() {
    const VAR: &str = "X_INPUTD_INHERIT";
    let table = ToDaemon::Table(WireTable { passthrough_apps: vec![0; 5000], ..Default::default() });
    if std::env::var_os(VAR).is_some() {
        write_frame(&mut std::io::stderr(), &table).unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let _d = Daemon::start(dir.path());
    let mut s = hello(dir.path(), PROTOCOL);
    assert!(matches!(read_frame(&mut s).unwrap(), FromDaemon::Ready { .. }));
    let fd: std::os::fd::OwnedFd = s.try_clone().unwrap().into();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "fr_inp_080_an_inherited_socket_is_useless", "--nocapture"])
        .env(VAR, "1")
        .stdout(std::process::Stdio::null())
        .stderr(fd)
        .status()
        .unwrap();
    assert!(status.success());
    let mut got = Vec::new();
    while let Ok(m) = read_frame::<FromDaemon>(&mut s) {
        got.push(m);
    }
    assert!(!got.iter().any(|m| matches!(m, FromDaemon::Rejected { .. })), "표를 읽지도 않는다: {got:?}");
    // 그 연결은 끊겼고 자리가 비었다.
    hello(dir.path(), PROTOCOL);
}

/// 이벤트 처리가 멈추면 프로세스가 스스로 끝난다 (FR-INP-079). 자기 자신을 다시 띄워 확인한다.
#[test]
fn fr_inp_079_a_stuck_loop_kills_the_process() {
    const VAR: &str = "X_INPUTD_STUCK";
    if std::env::var_os(VAR).is_some() {
        let _g = x_inputd::linux::Guard::arm();
        std::thread::sleep(Duration::from_secs(20));
        return;
    }
    let t = Instant::now();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "fr_inp_079_a_stuck_loop_kills_the_process"])
        .env(VAR, "1")
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

mod end_to_end {
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    use parking_lot::Mutex;
    use x_inputd::*;
    use x_pal::DeviceClass;
    use x_pal::input::*;
    use x_pal_linux::{Buses, LinuxInput, Roots};

    use super::*;

    type Log = Arc<Mutex<(bool, Vec<Ev>)>>;

    /// 가짜 마우스: 잡혔는지와 가상 장치로 나온 것.
    struct Mouse(Log);

    impl Os for Mouse {
        fn grab(&mut self, _: u32, on: bool) -> std::io::Result<()> {
            self.0.lock().0 = on;
            Ok(())
        }
        fn emit(&mut self, e: &[Ev]) {
            self.0.lock().1.extend(e);
        }
    }

    /// 진짜 엔진과 진짜 소켓, 가짜 장치. `kill`이 오면 연결을 끊고 다시 받는다.
    fn daemon(l: UnixListener, log: Log, input: mpsc::Receiver<Vec<Ev>>, kill: Arc<AtomicBool>) {
        let mut os = Mouse(log);
        let mut engine = Engine::new(true);
        engine.add(1, &DeviceInfo { class: DeviceClass::Mouse, id: "m".into(), synthetic: false }, &mut os);
        for s in l.incoming() {
            let mut s = s.unwrap();
            s.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
            let (mut buf, mut chunk) = (FrameBuf::default(), [0u8; 4096]);
            write_frame(&mut s, &FromDaemon::Challenge { nonce: 7 }).unwrap();
            loop {
                match s.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => buf.push(&chunk[..n]),
                    Err(_) => {}
                }
                while let Some(m) = buf.take().unwrap() {
                    engine.message(m, monotonic_us(), &mut os).unwrap();
                }
                while let Ok(e) = input.try_recv() {
                    engine.frame(1, &e, monotonic_us(), &mut os);
                }
                engine.tick(monotonic_us(), &mut os);
                if engine.take_out().iter().any(|m| write_frame(&mut s, m).is_err())
                    || kill.swap(false, Ordering::AcqRel)
                {
                    break;
                }
            }
            engine.disconnected(&mut os);
        }
    }

    fn until(what: &str, mut f: impl FnMut() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(8), "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn fr_inp_075_agent_and_daemon_transform_together() {
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots { runtime: Some(dir.path().into()), ..Roots::under(dir.path()) };
        let nowhere = Some("unix:path=/nonexistent".to_string());
        let hub = LinuxInput::new(None, Buses::with(nowhere.clone(), nowhere), &roots);
        assert!(!hub.transform_capabilities().is_available(), "데몬이 없으면 설치를 안내한다");

        let (log, kill) = (Log::default(), Arc::new(AtomicBool::new(false)));
        let (tx, rx) = mpsc::channel();
        let l = UnixListener::bind(dir.path().join(SOCKET)).unwrap();
        let (log2, kill2) = (log.clone(), kill.clone());
        std::thread::spawn(move || daemon(l, log2, rx, kill2));

        let shared = HookShared::new(HookTable::default());
        let (producer, mut queue) = hook_queue();
        hub.install(HookCore::new(shared.clone(), producer, EmergencyCombo::BothShiftEsc)).unwrap();
        assert!(hub.transform_capabilities().is_available());
        let mut got = Vec::new();
        let mut drain = |want: &dyn Fn(&HookMsg) -> bool| {
            until("메시지", || {
                while let Ok(m) = queue.pop() {
                    got.push(m);
                }
                shared.mark_drained(monotonic_us());
                got.iter().any(want)
            });
            std::mem::take(&mut got)
        };

        let smooth = Resolved { scroll: ScrollParams { smooth: true, ..ScrollParams::IDENTITY }, ..Default::default() };
        let table = InputTable::by_class(smooth, Resolved::default(), Resolved::default());
        shared.table.store(Arc::new(HookTable { input: Some(table), ..Default::default() }));
        hub.refresh();
        until("그랩", || log.lock().0);

        // 휠 → 데몬 → 에이전트 → 보간한 스크롤 → 가상 장치.
        tx.send(vec![ev(EV_REL, REL_WHEEL, 1)]).unwrap();
        drain(&|m| matches!(m, HookMsg::SmoothScroll { dy: 1.0, .. }));
        assert!(hub.synthesize_scroll(0.0, 40.0).is_err(), "휠과 상관없는 스크롤은 데몬에 시키지 않는다");
        hub.synthesize_scroll_with(0.0, 40.0, Mods::NONE).unwrap();
        until("합성", || log.lock().1.contains(&ev(EV_REL, REL_WHEEL, 1)));

        // 옆 버튼의 조합은 데몬이 물리 버튼을 보고 누른다. 에이전트에는 오지 않는다.
        let mut r = smooth;
        r.buttons[3] = ButtonAction::Act(9);
        let mut t = InputTable::by_class(r, Resolved::default(), Resolved::default());
        t.chords.insert(9, Chord { mods: Mods::CTRL, key: Key::C });
        shared.table.store(Arc::new(HookTable { input: Some(t), ..Default::default() }));
        hub.refresh();
        let side = BTN_LEFT + 3;
        let c = key_to_evdev(Key::C).unwrap();
        until("Ctrl+C", || {
            tx.send(vec![ev(EV_KEY, side, 1)]).unwrap();
            tx.send(vec![ev(EV_KEY, side, 0)]).unwrap();
            log.lock().1.ends_with(&[ev(EV_KEY, c, 0), ev(EV_KEY, key_to_evdev(Key::LeftCtrl).unwrap(), 0)])
        });
        assert!(hub.synthesize_chord(Chord { mods: Mods::CTRL, key: Key::C }, true).is_err());
        assert!(hub.synthesize_click(0).is_err());

        // 비상 해제하면 데몬도 놓고, 풀면 다시 잡는다.
        shared.bypass.store(true, Ordering::Release);
        hub.refresh();
        tx.send(vec![ev(EV_REL, REL_WHEEL, 1)]).unwrap();
        until("원래 휠", || log.lock().1.iter().filter(|e| e.code == REL_WHEEL).count() == 2);
        shared.bypass.store(false, Ordering::Release);
        hub.refresh();
        until("다시 잡기", || log.lock().0);

        // 데몬이 끊겨도 스스로 다시 잇고, 끊긴 횟수를 알린다 (FR-INP-062).
        kill.store(true, Ordering::Release);
        until("놓기", || !log.lock().0);
        drain(&|m| *m == HookMsg::HookReinstalled);
        until("재연결", || log.lock().0);

        hub.uninstall();
        until("놓기", || !log.lock().0);
    }
}
