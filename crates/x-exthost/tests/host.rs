//! 호스트를 스레드로 돌려 약속대로 답하는지 본다. 프로세스 격리는 `bins/x-exthost`의 시험이 본다.

#![cfg(unix)]

mod example;

use std::fs::File;
use std::io::{Seek, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use x_ipc::ext::*;
use x_ipc::{PROTOCOL_VERSION, Receiver, Sender};

static N: AtomicU32 = AtomicU32::new(0);

fn file(bytes: &[u8]) -> OwnedFd {
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("x-exthost-{}-{n}.wasm", std::process::id()));
    let mut f = File::options().read(true).write(true).create_new(true).open(&p).unwrap();
    f.write_all(bytes).unwrap();
    f.rewind().unwrap();
    std::fs::remove_file(&p).unwrap();
    f.into()
}

struct Host {
    tx: Sender,
    rx: Receiver,
    next: u32,
}

impl Host {
    fn start() -> Self {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let (tx, rx) = x_ipc::channel(theirs).unwrap();
        std::thread::spawn(move || x_exthost::serve(tx, rx, &|| Ok(None)));
        let (tx, mut rx) = x_ipc::channel(ours).unwrap();
        tx.send(&ToHost::Hello { version: PROTOCOL_VERSION }).unwrap();
        assert_eq!(rx.recv::<FromHost>().unwrap(), FromHost::Hello { version: PROTOCOL_VERSION, sandbox: None });
        Self { tx, rx, next: 1 }
    }

    fn open(&mut self, ext: u32, bytes: &[u8], limits: Limits) -> Result<Vec<Item>, Fault> {
        self.open_as(ext, bytes, limits, Sha256::digest(bytes).into())
    }

    fn open_as(&mut self, ext: u32, bytes: &[u8], limits: Limits, sha256: [u8; 32]) -> Result<Vec<Item>, Fault> {
        let id = self.next;
        self.next += 1;
        self.tx.send_with(&ToHost::Open { id, ext, limits, sha256 }, &[file(bytes).as_fd()]).unwrap();
        self.wait(id, |_| panic!("여는 동안 부탁하지 않는다")).0
    }

    fn call(
        &mut self,
        ext: u32,
        call: Call,
        answer: impl FnMut(Ask) -> Result<Answer, String>,
    ) -> (Result<Vec<Item>, Fault>, Vec<FromHost>) {
        let id = self.next;
        self.next += 1;
        self.tx.send(&ToHost::Call { id, ext, call }).unwrap();
        self.wait(id, answer)
    }

    fn wait(
        &mut self,
        want: u32,
        mut answer: impl FnMut(Ask) -> Result<Answer, String>,
    ) -> (Result<Vec<Item>, Fault>, Vec<FromHost>) {
        let mut seen = Vec::new();
        loop {
            match self.rx.recv::<FromHost>().unwrap() {
                FromHost::Done { id, result } if id == want => return (result, seen),
                FromHost::Ask { id, ask, .. } => {
                    self.tx.send(&ToHost::Answer { id, answer: answer(ask) }).unwrap();
                }
                other => seen.push(other),
            }
        }
    }
}

fn run(command: &str) -> Call {
    Call::Run { command: command.into(), args: vec![("key".into(), "값".into())] }
}

fn never(_: Ask) -> Result<Answer, String> {
    panic!("부탁하지 않아야 한다")
}

fn hud(m: &str) -> Vec<FromHost> {
    vec![FromHost::Hud { ext: 1, message: m.into() }]
}

#[test]
fn fr_lau_048_extension_renders_a_list_and_gets_events() {
    let mut h = Host::start();
    h.open(1, &example::component(), Limits::default()).unwrap();
    let (r, seen) = h.call(1, run("browse"), never);
    r.unwrap();
    let [FromHost::Render { ext: 1, view: View::List { title, placeholder, items, live } }] = &seen[..] else {
        panic!("{seen:?}")
    };
    assert_eq!((title.as_str(), placeholder.as_str(), *live), ("Fruits", "Search fruits", false));
    let rows: Vec<_> = items.iter().map(|i| (i.id.as_str(), i.title.as_str())).collect();
    assert_eq!(rows, [("apple", "Apple"), ("pear", "Pear")]);
    let (_, seen) = h.call(1, Call::Event(Event::Select("pear".into())), never);
    assert_eq!(seen, [hud("pear").remove(0), FromHost::CloseView { ext: 1 }]);
}

#[test]
fn fr_cmd_044_extension_asks_the_agent_for_everything() {
    let mut h = Host::start();
    h.open(1, &example::component(), Limits::default()).unwrap();
    let (_, seen) = h.call(1, run("open"), |a| {
        assert_eq!(a, Ask::Command { id: "power.awake.toggle".into(), args: vec![] });
        Err("아니요".into())
    });
    assert_eq!(seen, hud("아니요"));
    let (_, seen) = h.call(1, run("peek"), |a| {
        assert_eq!(a, Ask::Signal("power.awake.active".into()));
        Ok(Answer::Text("80".into()))
    });
    assert_eq!(seen, hud("80"));
    let mut asked = Vec::new();
    let (_, seen) = h.call(1, run("keep"), |a| {
        asked.push(a);
        Ok(Answer::None)
    });
    assert_eq!(seen, hud("empty"));
    assert_eq!(asked, [Ask::StorageGet("count".into()), Ask::StorageSet("count".into(), b"saved".into())]);
    let (r, _) = h.call(1, Call::Search { query: "사과 pie".into(), limit: 5 }, never);
    assert_eq!(r.unwrap(), [Item { id: "apple".into(), title: "사과 pie".into(), subtitle: String::new() }]);
}

#[test]
fn fr_cmd_044_time_and_memory_limits_end_only_that_extension() {
    let mut h = Host::start();
    let bytes = example::component();
    let limits = Limits { memory: 8 << 20, time_ms: 300 };
    for ext in 1..=4 {
        h.open(ext, &bytes, limits).unwrap();
    }
    let t = Instant::now();
    assert_eq!(h.call(1, run("spin"), never).0, Err(Fault::TimedOut));
    assert!(t.elapsed() >= Duration::from_millis(250), "{:?}", t.elapsed());
    assert_eq!(h.call(2, run("grow"), never).0, Err(Fault::OutOfMemory));
    assert_eq!(h.call(3, run("trap"), never).0, Err(Fault::Crashed));
    for ext in 1..=3 {
        assert_eq!(h.call(ext, run("browse"), never).0, Err(Fault::Crashed), "멈춘 인스턴스는 다시 쓰지 않는다");
    }
    assert_eq!(h.call(4, run("browse"), never).0, Ok(vec![]), "다른 확장은 그대로다");
}

#[test]
fn fr_cmd_044_waiting_for_the_agent_does_not_count_as_run_time() {
    let mut h = Host::start();
    h.open(1, &example::component(), Limits { memory: 8 << 20, time_ms: 200 }).unwrap();
    let (r, _) = h.call(1, run("open"), |_| {
        std::thread::sleep(Duration::from_millis(600));
        Ok(Answer::Text("ok".into()))
    });
    assert_eq!(r, Ok(vec![]));
}

#[test]
fn fr_cmd_044_other_files_and_unknown_imports_are_refused() {
    let mut h = Host::start();
    let l = Limits::default();
    assert_eq!(h.open(1, b"not wasm", l), Err(Fault::BadComponent));
    assert_eq!(h.open(2, b"(component)", l), Err(Fault::BadComponent), "텍스트 형식은 받지 않는다");
    assert_eq!(h.open(3, &example::wants_more(), l), Err(Fault::MissingImport));
}

/// 동의한 바이트가 아니면 실행하지 않는다.
#[test]
fn fr_cmd_044_only_the_agreed_bytes_run() {
    let mut h = Host::start();
    let bytes = example::component();
    let other = Sha256::digest(example::calling("power.awake.stop")).into();
    assert_eq!(h.open_as(1, &bytes, Limits::default(), other), Err(Fault::Changed));
    assert_eq!(h.call(1, run("browse"), never).0, Err(Fault::Crashed), "인스턴스가 없다");
    h.open(2, &bytes, Limits::default()).unwrap();
}

/// 메모리 여럿으로 나눠도 합계로 견주고, 개수에도 한도가 있다.
#[test]
fn fr_cmd_044_memory_limit_covers_every_memory() {
    let mut h = Host::start();
    let limits = Limits { memory: 8 << 20, time_ms: 1000 };
    h.open(1, &example::component(), limits).unwrap();
    assert_eq!(h.call(1, run("many"), never), (Ok(vec![]), hud("done")), "하나는 한도 안이다");
    h.open(2, &example::memories(1), limits).unwrap();
    assert_eq!(h.call(2, run("many"), never).0, Err(Fault::OutOfMemory));
    assert!(h.open(3, &example::memories(20), limits).is_err());
    h.open(4, &example::memories(3), limits).unwrap();
}

/// 한 프레임에 들어가지 않는 부탁은 확장에게 오류로 돌아간다. 답을 기다리며 멈추지 않는다.
#[test]
fn fr_cmd_044_a_request_too_large_to_send_fails_at_once() {
    let mut h = Host::start();
    h.open(1, &example::component(), Limits::default()).unwrap();
    assert_eq!(h.call(1, run("huge"), never), (Ok(vec![]), hud("too-large")));
    assert_eq!(h.call(1, run("many"), never).0, Ok(vec![]), "인스턴스는 그대로다");
}

/// 부탁의 수에 한도가 있고, 넘은 뒤에는 기다린 시간을 빼 주지 않으므로 시한에 걸린다.
#[test]
fn fr_cmd_044_endless_requests_are_cut_off() {
    let mut h = Host::start();
    h.open(1, &example::component(), Limits { memory: 8 << 20, time_ms: 300 }).unwrap();
    let mut asked = 0;
    let (r, _) = h.call(1, run("flood"), |_| {
        asked += 1;
        Ok(Answer::None)
    });
    assert_eq!((r, asked), (Err(Fault::TimedOut), MAX_ASKS));
}

/// 닫으면 답을 기다리던 것도, 계산 중이던 것도 끝난다. 끝난 인스턴스는 자리를 차지하지 않는다.
#[test]
fn fr_cmd_044_closed_and_failed_instances_free_their_slots() {
    let mut h = Host::start();
    let limits = Limits { memory: 8 << 20, time_ms: 60_000 };
    h.open(1, &example::component(), limits).unwrap();
    for command in ["open", "spin"] {
        let ext = if command == "open" { 1 } else { 2 };
        if ext == 2 {
            h.open(2, &example::component(), limits).unwrap();
        }
        let id = h.next;
        h.next += 1;
        h.tx.send(&ToHost::Call { id, ext, call: run(command) }).unwrap();
        if command == "open" {
            assert!(matches!(h.rx.recv().unwrap(), FromHost::Ask { .. }));
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
        let t = Instant::now();
        h.tx.send(&ToHost::Close { ext }).unwrap();
        let r = h.wait(id, never).0;
        assert!(command == "open" || r == Err(Fault::TimedOut), "{r:?}");
        assert!(t.elapsed() < Duration::from_secs(5), "{command}");
    }
    // 한도(64)보다 많이 실패해도 새 확장을 연다.
    for ext in 10..90 {
        assert_eq!(h.open(ext, b"not wasm", limits), Err(Fault::BadComponent));
    }
    h.open(100, &example::component(), limits).unwrap();
}
