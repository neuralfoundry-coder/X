//! 실제 소켓 너머로 에이전트 쪽 허브(`LinuxInput`)와 데몬을 함께 돌린다.
//! 컨테이너에는 입력 장치가 없으므로 장치는 [`x_inputd::Engine`]의 단위 테스트가 맡는다.
#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use x_inputd::linux::{Server, bind};
use x_ipc::inputd::*;
use x_pal::input::EmergencyCombo;

struct Daemon {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Daemon {
    fn start(dir: &Path) -> Self {
        let mut s = Server::new(bind(&dir.join(SOCKET)).unwrap()).unwrap();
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

fn hello(dir: &Path, protocol: u32) -> UnixStream {
    let mut s = UnixStream::connect(dir.join(SOCKET)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    write_frame(&mut s, &ToDaemon::Hello { protocol, combo: EmergencyCombo::BothShiftEsc }).unwrap();
    s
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

    // 새 에이전트가 오면 옛 연결을 끊는다.
    let mut next = hello(dir.path(), PROTOCOL);
    assert!(matches!(read_frame(&mut next).unwrap(), FromDaemon::Ready { .. }));
    assert!(closed(&mut s));

    // 다른 판은 이유를 알리고 끊는다.
    let mut old = hello(dir.path(), 99);
    assert!(matches!(read_frame(&mut old).unwrap(), FromDaemon::Ready { protocol: PROTOCOL, .. }));
    assert!(closed(&mut old));

    // 규약에 없는 덩이도 끊는다.
    let mut junk = UnixStream::connect(dir.path().join(SOCKET)).unwrap();
    junk.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    std::io::Write::write_all(&mut junk, &[5, 0, 0, 0, b'h', b'e', b'l', b'l', b'o']).unwrap();
    assert!(closed(&mut junk));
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
        hub.synthesize_scroll(0.0, 40.0).unwrap();
        until("합성", || log.lock().1.contains(&ev(EV_REL, REL_WHEEL, 1)));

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
