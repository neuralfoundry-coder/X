//! Windows의 진짜 프로세스로 돌리는 종단 시험과 격리 시험 (FR-ARC-070, 071).
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use x_ipc::archive::*;
use x_ipc::launch::{Launcher, Link};
use x_ipc::sources::{Sources, name_of};
use x_ipc::{FileId, WorkerProcess, borrow, open_source};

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

fn job(kind: JobKind, sources: &[PathBuf]) -> Job {
    let n = sources.len() as u32;
    Job { staging: true, held: false, ..Job::held(kind, name_of(&sources[0]), n) }
}

fn create(format: CreateFormat, follow_symlinks: bool) -> CreateOpts {
    CreateOpts {
        format,
        preset: Preset::Fast,
        file_name: format!("a.{}", format.id()),
        password: format.supports_password().then(|| Secret::new("pw")),
        encrypt_names: true,
        split_bytes: 0,
        threads: 2,
        normalize: Normalize::Nfc,
        exclude: vec![],
        store_compressed: true,
        solid: true,
        follow_symlinks,
        utc_offset: 0,
    }
}

fn run(kind: JobKind, sources: &[PathBuf], staging: &Path, how: &str) -> Result<Report, Failure> {
    let give = match &kind {
        JobKind::Create(o) => Sources::packing(sources.to_vec(), o.follow_symlinks),
        _ => Sources::reading(sources.to_vec()),
    };
    let staging = open_source(staging).unwrap();
    let mut link = Real.launch_for(&kind, false).unwrap();
    link.begin(job(kind, sources), &[borrow(&staging)]).unwrap();
    let r = loop {
        match link.rx.recv().unwrap() {
            FromWorker::Ready { sandbox } => assert_eq!(sandbox.as_deref(), Some(how)),
            FromWorker::Done(r) => break Ok(*r),
            FromWorker::Failed(f) => break Err(f),
            // 원본은 격리된 뒤에 묶음으로 넘어간다.
            FromWorker::Need { first, count } => give.give(&link.tx, first, count).unwrap(),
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
        let r = run(JobKind::Create(create(f, false)), std::slice::from_ref(&d), &packed, "write-restricted token")
            .unwrap();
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
    let staging = open_source(&out).unwrap();
    // 압축할 원본은 한꺼번에 받지 않으므로, 묶음 요청에 답해 핸들을 넘긴다.
    let give = Sources::packing(vec![src.clone()], false);
    p.1.send(&ToWorker::Hello { version: x_ipc::PROTOCOL_VERSION }).unwrap();
    assert!(matches!(p.2.recv().unwrap(), FromWorker::Hello { .. }));
    let job = job(JobKind::Create(create(CreateFormat::Tar, false)), &[src]);
    p.1.send_with(&ToWorker::Start(Box::new(job)), &[borrow(&staging)]).unwrap();
    loop {
        match p.2.recv() {
            Ok(FromWorker::Done(_)) => panic!("폴더를 읽었다"),
            Ok(FromWorker::Failed(_)) | Err(_) => break,
            Ok(FromWorker::Need { first, count }) => {
                let _ = give.give(&p.1, first, count);
            }
            _ => {}
        }
    }
    assert!(p.0.finish(Duration::from_secs(5)) || std::fs::read_dir(&out).unwrap().next().is_none());
}

/// 원본이 여러 묶음이어도 핸들이 순서대로 짝지어진다 (FR-ARC-040, 050).
#[test]
fn fr_arc_040_050_many_sources_arrive_in_batches() {
    readable_by_containers();
    let t = tempfile::tempdir().unwrap();
    let mut src: Vec<_> = (0..200).map(|i| t.path().join(format!("f{i}"))).collect();
    for (i, p) in src.iter().enumerate() {
        std::fs::write(p, format!("{i}")).unwrap();
    }
    src.insert(77, t.path().join("없는 것"));
    let (packed, out) = (t.path().join("p"), t.path().join("o"));
    std::fs::create_dir(&packed).unwrap();
    std::fs::create_dir(&out).unwrap();
    let kind = JobKind::Create(create(CreateFormat::Tar, false));
    let r = run(kind, &src, &packed, "write-restricted token").unwrap();
    assert_eq!(r.rejected, [Problem { name: "없는 것".into(), reason: Reason::Unreadable }]);
    run(JobKind::Extract(ExtractOpts::default()), &[packed.join("a.tar")], &out, "AppContainer").unwrap();
    for i in 0..200 {
        assert_eq!(std::fs::read_to_string(out.join(format!("f{i}"))).unwrap(), format!("{i}"));
    }
}

/// 이름이 바뀌어도 같은 파일이고, 같은 이름의 새 파일은 다른 파일이다 (FR-ARC-014).
#[test]
fn fr_arc_014_file_identity_follows_the_file() {
    let t = tempfile::tempdir().unwrap();
    let (a, b, c) = (t.path().join("a"), t.path().join("b"), t.path().join("c"));
    std::fs::write(&a, "1").unwrap();
    std::fs::hard_link(&a, &c).unwrap();
    let id = FileId::of(&a).unwrap();
    let s = Sources::reading(vec![a.clone()]);
    std::fs::rename(&a, &b).unwrap();
    std::fs::write(&a, "1").unwrap();
    assert_eq!((FileId::of(&b), FileId::of(&c), FileId::followed(&b)), (Some(id), Some(id), Some(id)));
    assert_ne!(FileId::of(&a), Some(id));
    assert!(!s.unchanged(), "아직 연 적이 없다");
    assert!(FileId::of(t.path()).is_some(), "폴더");
}
