//! 진짜 프로세스로 돌리는 시험: 샌드박스 안에서도 확장이 돌고, 문제가 그 확장에서 그친다 (ADR-005, FR-CMD-044).

#![cfg(unix)]

#[path = "../../../crates/x-exthost/tests/example/mod.rs"]
mod example;

use std::io::{Seek, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use x_ipc::ext::*;
use x_ipc::{PROTOCOL_VERSION, Receiver, Sender, WorkerProcess};

const EXE: &str = env!("CARGO_BIN_EXE_x-exthost");

fn start() -> (WorkerProcess, Sender, Receiver) {
    let mine = concat!("x-exthost built from ", env!("CARGO_MANIFEST_DIR"), ";").as_bytes();
    let exe = std::fs::read(EXE).unwrap();
    assert!(exe.windows(mine.len()).any(|w| w == mine), "다른 작업 사본이 만든 x-exthost다. 다시 빌드해야 한다");
    let (p, tx, mut rx) = WorkerProcess::spawn(Path::new(EXE), false, false).unwrap();
    tx.send(&ToHost::Hello { version: PROTOCOL_VERSION }).unwrap();
    let FromHost::Hello { version: PROTOCOL_VERSION, sandbox } = rx.recv().unwrap() else { panic!() };
    // 격리 수단이 있는 OS에서는 격리되지 않은 채로 확장을 받지 않는다. 실제로 막히는지는 `sandbox.rs`가 본다.
    assert_eq!(sandbox.is_some(), cfg!(any(target_os = "macos", target_os = "linux", windows)));
    (p, tx, rx)
}

fn open(tx: &Sender, rx: &mut Receiver, n: u32) {
    let path = std::env::temp_dir().join(format!("x-exthost-proc-{}-{n}.wasm", std::process::id()));
    let mut f = std::fs::File::options().read(true).write(true).create_new(true).open(&path).unwrap();
    let bytes = example::component();
    f.write_all(&bytes).unwrap();
    f.rewind().unwrap();
    std::fs::remove_file(&path).unwrap();
    let limits = Limits { memory: 8 << 20, time_ms: 500 };
    tx.send_with(&ToHost::Open { id: n, ext: n, limits, sha256: Sha256::digest(&bytes).into() }, &[f.as_fd()]).unwrap();
    assert_eq!(rx.recv::<FromHost>().unwrap(), FromHost::Done { id: n, result: Ok(vec![]) });
}

fn run(tx: &Sender, id: u32, ext: u32, command: &str) {
    let call = Call::Run { command: command.into(), args: vec![] };
    tx.send(&ToHost::Call { id, ext, call }).unwrap();
}

#[test]
fn fr_cmd_044_extensions_run_in_a_sandboxed_process() {
    let (mut p, tx, mut rx) = start();
    let t = Instant::now();
    open(&tx, &mut rx, 1);
    run(&tx, 10, 1, "browse");
    assert!(matches!(rx.recv().unwrap(), FromHost::Render { ext: 1, view: View::List { .. } }));
    assert_eq!(rx.recv::<FromHost>().unwrap(), FromHost::Done { id: 10, result: Ok(vec![]) });
    println!("첫 화면까지 {:?}", t.elapsed());

    open(&tx, &mut rx, 2);
    run(&tx, 11, 2, "spin");
    // 하나가 멈춰 있어도 다른 확장은 바로 답한다.
    run(&tx, 12, 1, "browse");
    assert!(matches!(rx.recv().unwrap(), FromHost::Render { ext: 1, .. }));
    assert_eq!(rx.recv::<FromHost>().unwrap(), FromHost::Done { id: 12, result: Ok(vec![]) });
    assert_eq!(rx.recv::<FromHost>().unwrap(), FromHost::Done { id: 11, result: Err(Fault::TimedOut) });

    tx.shutdown();
    assert!(p.finish(Duration::from_secs(5)), "에이전트가 사라지면 스스로 끝난다");
}
