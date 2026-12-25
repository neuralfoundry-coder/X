//! Windows의 진짜 프로세스로 돌리는 종단 시험과 격리 시험 (FR-ARC-070, 071).
#![cfg(windows)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use x_ipc::archive::*;
use x_ipc::launch::{Launcher, Link};
use x_ipc::{WorkerProcess, borrow, open_source};

const EXE: &str = env!("CARGO_BIN_EXE_x-worker");

struct Real;

impl Launcher for Real {
    fn launch(&self, background: bool) -> std::io::Result<Link> {
        let (p, tx, rx) = WorkerProcess::spawn(Path::new(EXE), background, false)?;
        Ok(Link { tx, rx, worker: Box::new(p) })
    }
    fn launch_for(&self, kind: &JobKind, background: bool) -> std::io::Result<Link> {
        let walks = matches!(kind, JobKind::Create(_));
        let (p, tx, rx) = WorkerProcess::spawn(Path::new(EXE), background, walks)?;
        Ok(Link { tx, rx, worker: Box::new(p) })
    }
}

/// AppContainer는 Program Files처럼 "모든 응용 프로그램 패키지"가 읽을 수 있는 곳의 실행 파일만 띄운다.
/// 시험용 산출물 폴더에도 같은 권한을 준다.
fn readable_by_containers() {
    let ok = std::process::Command::new("icacls").args([EXE, "/grant", "*S-1-15-2-1:(RX)", "/Q"]).output().unwrap();
    assert!(ok.status.success());
}

fn run(kind: JobKind, sources: &[PathBuf], staging: &Path, how: &str) -> Result<Report, Failure> {
    let files: Vec<File> =
        sources.iter().map(PathBuf::as_path).chain([staging]).map(|p| open_source(p).unwrap()).collect();
    let names = sources.iter().map(|p| p.file_name().unwrap().to_str().unwrap().to_string()).collect();
    let mut link = Real.launch_for(&kind, false).unwrap();
    let fds: Vec<_> = files.iter().map(borrow).collect();
    link.begin(Job { kind, sources: names, staging: true }, &fds).unwrap();
    let r = loop {
        match link.rx.recv().unwrap() {
            FromWorker::Ready { sandbox } => assert_eq!(sandbox.as_deref(), Some(how)),
            FromWorker::Done(r) => break Ok(*r),
            FromWorker::Failed(f) => break Err(f),
            FromWorker::Opened(_) => link.tx.send(&ToWorker::Proceed { skip: vec![] }).unwrap(),
            _ => {}
        }
    };
    link.worker.kill();
    r
}

#[test]
fn fr_arc_070_jobs_run_isolated_and_leave_no_access_behind() {
    readable_by_containers();
    let t = tempfile::tempdir().unwrap();
    let d = t.path().join("자료");
    std::fs::create_dir_all(d.join("하위")).unwrap();
    std::fs::write(d.join("하위/글.txt"), "내용".repeat(100_000)).unwrap();
    for f in CreateFormat::ALL {
        let packed = t.path().join(format!("p-{}", f.id()));
        let out = t.path().join(format!("o-{}", f.id()));
        std::fs::create_dir(&packed).unwrap();
        std::fs::create_dir(&out).unwrap();
        let name = format!("a.{}", f.id());
        let o = CreateOpts {
            format: f,
            preset: Preset::Fast,
            file_name: name.clone(),
            password: f.supports_password().then(|| Secret::new("pw")),
            encrypt_names: true,
            split_bytes: 0,
            threads: 2,
            normalize: Normalize::Nfc,
            exclude: vec![],
            store_compressed: true,
            solid: true,
            follow_symlinks: false,
            utc_offset: 0,
        };
        let r = run(JobKind::Create(o), std::slice::from_ref(&d), &packed, "write-restricted token").unwrap();
        assert_eq!((r.files, r.rejected), (vec![name.clone()], vec![]));
        let read = ReadOpts { passwords: vec![Secret::new("pw")], ..ReadOpts::default() };
        let job = JobKind::Extract(ExtractOpts { read, ..Default::default() });
        let r = run(job, &[packed.join(&name)], &out, "AppContainer").unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((r.entries, r.rejected), (3, vec![]), "{name}");
        let got = out.join("자료/하위/글.txt");
        assert_eq!(std::fs::read(&got).unwrap(), std::fs::read(d.join("하위/글.txt")).unwrap());
        // 거둔 권한이 파일에 남지 않는다.
        for p in [&packed, &out, &got] {
            let o = std::process::Command::new("icacls").arg(p).output().unwrap();
            let s = String::from_utf8_lossy(&o.stdout).into_owned();
            assert!(!s.contains("S-1-15-2-") && !s.contains("S-1-5-21-") && !s.contains("X.Worker"), "{s}");
        }
    }
}

#[test]
fn fr_arc_070_a_worker_that_is_not_isolated_refuses_to_work() {
    // 격리 없이 띄우면 인사도 하지 않고 실패로 끝난다.
    let s = std::process::Command::new(EXE).stdin(std::process::Stdio::piped()).status().unwrap();
    assert!(!s.success());
}

#[test]
fn fr_arc_071_sealed_worker_cannot_walk_folders() {
    readable_by_containers();
    let t = tempfile::tempdir().unwrap();
    let (src, out) = (t.path().join("src"), t.path().join("out"));
    std::fs::create_dir(&src).unwrap();
    std::fs::create_dir(&out).unwrap();
    std::fs::write(src.join("secret.txt"), "x").unwrap();
    // 핸들은 있지만 그 아래의 파일을 새로 열 수는 없다.
    let mut p = WorkerProcess::spawn(Path::new(EXE), false, false).unwrap();
    let files = [open_source(&src).unwrap(), open_source(&out).unwrap()];
    let fds: Vec<_> = files.iter().map(borrow).collect();
    let o = CreateOpts {
        format: CreateFormat::Tar,
        preset: Preset::Fast,
        file_name: "a.tar".into(),
        password: None,
        encrypt_names: false,
        split_bytes: 0,
        threads: 1,
        normalize: Normalize::Nfc,
        exclude: vec![],
        store_compressed: true,
        solid: false,
        follow_symlinks: false,
        utc_offset: 0,
    };
    p.1.send(&ToWorker::Hello { version: x_ipc::PROTOCOL_VERSION }).unwrap();
    assert!(matches!(p.2.recv().unwrap(), FromWorker::Hello { .. }));
    let job = Job { kind: JobKind::Create(o), sources: vec!["src".into()], staging: true };
    p.1.send_with(&ToWorker::Start(Box::new(job)), &fds).unwrap();
    loop {
        match p.2.recv() {
            Ok(FromWorker::Done(_)) => panic!("폴더를 읽었다"),
            Ok(FromWorker::Failed(_)) | Err(_) => break,
            _ => {}
        }
    }
    assert!(p.0.finish(Duration::from_secs(5)) || std::fs::read_dir(&out).unwrap().next().is_none());
}
