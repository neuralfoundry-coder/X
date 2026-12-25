//! 진짜 프로세스로 돌리는 종단 시험과 샌드박스 시험 (FR-ARC-070, 071). Windows는 `windows.rs`.
#![cfg(unix)]

use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use x_ipc::archive::*;
use x_ipc::sources::{SourceError, Sources, name_of};
use x_ipc::{PROTOCOL_VERSION, WorkerProcess, channel};

const EXE: &str = env!("CARGO_BIN_EXE_x-worker");

/// 다른 작업 사본이 같은 자리에 덮어쓴 실행 파일이면 시험 결과를 믿을 수 없다.
fn assert_own_build() {
    let mine = concat!("x-worker built from ", env!("CARGO_MANIFEST_DIR"), ";").as_bytes();
    let exe = std::fs::read(EXE).unwrap();
    assert!(exe.windows(mine.len()).any(|w| w == mine), "다른 작업 사본이 만든 x-worker다. 다시 빌드해야 한다");
}

fn start(kind: JobKind, sources: &[PathBuf], staging: Option<&Path>) -> (WorkerProcess, x_ipc::Sender, Rx) {
    assert_own_build();
    let (p, tx, mut rx) = WorkerProcess::spawn(Path::new(EXE), false, false).unwrap();
    tx.send(&ToWorker::Hello { version: PROTOCOL_VERSION }).unwrap();
    assert!(matches!(rx.recv().unwrap(), FromWorker::Hello { version: PROTOCOL_VERSION }));
    let give = match &kind {
        JobKind::Create(o) => Sources::packing(sources.to_vec(), o.follow_symlinks),
        _ => Sources::reading(sources.to_vec()),
    };
    let job = Job {
        kind,
        name: name_of(&sources[0]),
        sources: sources.len() as u32,
        held: false,
        staging: staging.is_some(),
        reach: give.reach(),
    };
    let staging = staging.map(|p| File::open(p).unwrap());
    let fds: Vec<_> = staging.iter().map(|f| f.as_fd()).collect();
    tx.send_with(&ToWorker::Start(Box::new(job)), &fds).unwrap();
    let FromWorker::Ready { sandbox } = rx.recv().unwrap() else { panic!() };
    // 격리되지 않은 채로 일을 시작하지 않는다.
    assert_eq!(sandbox.is_some(), cfg!(any(target_os = "macos", target_os = "linux")));
    let rx = Rx { tx: tx.clone(), rx, give };
    (p, tx, rx)
}

/// 원본 요청에는 스스로 답하는 받는 쪽. 핸들은 워커가 격리된 뒤에 넘어간다.
struct Rx {
    tx: x_ipc::Sender,
    rx: x_ipc::Receiver,
    give: Sources,
}

impl Rx {
    fn recv(&mut self) -> Result<FromWorker, x_ipc::FrameError> {
        loop {
            match self.rx.recv()? {
                FromWorker::Need { first, count } => match self.give.give(&self.tx, first, count) {
                    Ok(()) => {}
                    // 워커가 이미 죽었다.
                    Err(SourceError::Frame(e)) => return Err(e),
                    Err(e) => panic!("{e:?}"),
                },
                m => return Ok(m),
            }
        }
    }
}

fn finish(tx: &x_ipc::Sender, rx: &mut Rx) -> Result<Report, Failure> {
    loop {
        match rx.recv().unwrap() {
            FromWorker::Done(r) => return Ok(*r),
            FromWorker::Failed(f) => return Err(f),
            FromWorker::Opened(_) => tx.send(&ToWorker::Proceed { skip: vec![] }).unwrap(),
            FromWorker::Question(q) => panic!("{q:?}"),
            _ => {}
        }
    }
}

fn create(src: &Path, out: &Path, format: CreateFormat) -> String {
    let name = format!("a.{}", format.id());
    let o = CreateOpts {
        format,
        preset: Preset::Fast,
        file_name: name.clone(),
        password: format.supports_password().then(|| Secret::new("pw")),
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
    let (mut p, tx, mut rx) = start(JobKind::Create(o), &[src.into()], Some(out));
    let r = finish(&tx, &mut rx).unwrap();
    assert_eq!((r.files, r.rejected), (vec![name.clone()], vec![]));
    assert!(p.finish(Duration::from_secs(5)));
    name
}

#[test]
fn fr_arc_070_jobs_run_inside_the_sandbox() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path().join("자료");
    std::fs::create_dir_all(d.join("하위")).unwrap();
    std::fs::write(d.join("하위/글.txt"), "내용".repeat(100_000)).unwrap();
    std::os::unix::fs::symlink("하위/글.txt", d.join("링크")).unwrap();
    for f in CreateFormat::ALL {
        let name = create(&d, t.path(), f);
        let out = tempfile::tempdir_in(t.path()).unwrap();
        let read = ReadOpts { passwords: vec![Secret::new("pw")], ..ReadOpts::default() };
        let job = JobKind::Extract(ExtractOpts { read, ..Default::default() });
        let (mut p, tx, mut rx) = start(job, &[t.path().join(&name)], Some(out.path()));
        let r = finish(&tx, &mut rx).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((r.entries, r.rejected), (4, vec![]), "{name}");
        let got = std::fs::read(out.path().join("자료/링크")).unwrap();
        assert_eq!(got, std::fs::read(d.join("하위/글.txt")).unwrap());
        assert!(p.finish(Duration::from_secs(5)), "{name}");
    }
}

fn options(format: CreateFormat, follow_symlinks: bool) -> CreateOpts {
    CreateOpts {
        format,
        preset: Preset::Fast,
        file_name: format!("a.{}", format.id()),
        password: None,
        encrypt_names: false,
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

/// 압축 파일의 (이름, 종류) 목록.
fn listing(p: &Path) -> Vec<(String, EntryKind)> {
    let (_p, _tx, mut rx) = start(JobKind::Browse(ReadOpts::default()), &[p.into()], None);
    let mut v = Vec::new();
    loop {
        match rx.recv().unwrap() {
            FromWorker::Entries { items, last } => {
                v.extend(items.into_iter().map(|e| (e.path, e.kind)));
                if last {
                    v.sort_by(|a, b| a.0.cmp(&b.0));
                    return v;
                }
            }
            FromWorker::Opened(_) | FromWorker::Progress(_) => {}
            m => panic!("{m:?}"),
        }
    }
}

/// 링크를 따라가는 옵션이 격리된 워커에서도 폴더 밖의 대상을 읽는다. 따라가지 않으면 링크 그대로다.
#[test]
fn fr_arc_049_links_out_of_the_folder_inside_the_sandbox() {
    use std::os::unix::fs::symlink;
    let t = tempfile::tempdir().unwrap();
    let at = |n: &str| t.path().join(n);
    for d in ["src", "far/deep", "farther", "out1", "out2"] {
        std::fs::create_dir_all(at(d)).unwrap();
    }
    std::fs::write(at("far/deep/f"), "far").unwrap();
    std::fs::write(at("farther/g"), "farther").unwrap();
    std::fs::write(at("secret"), "secret").unwrap();
    std::fs::write(at("lone"), "lone").unwrap();
    symlink(at("far"), at("src/dir")).unwrap();
    symlink("../lone", at("src/file")).unwrap();
    symlink("../../farther", at("far/deep/more")).unwrap();
    symlink("..", at("far/deep/up")).unwrap();
    symlink("nowhere", at("src/broken")).unwrap();
    symlink("src", at("chosen")).unwrap();

    let run = |src: &str, out: &str, follow| {
        let o = options(CreateFormat::Tar, follow);
        let (_p, tx, mut rx) = start(JobKind::Create(o), &[at(src)], Some(&at(out)));
        (finish(&tx, &mut rx).unwrap(), listing(&at(out).join("a.tar")))
    };
    let (r, l) = run("src", "out1", false);
    assert_eq!(r.rejected, []);
    let links = l.iter().filter(|e| e.1 == EntryKind::Symlink).count();
    assert_eq!((l.len(), links), (4, 3), "{l:?}");

    let (r, l) = run("chosen", "out2", true);
    let names: Vec<_> = l.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(
        names,
        [
            "chosen",
            "chosen/dir",
            "chosen/dir/deep",
            "chosen/dir/deep/f",
            "chosen/dir/deep/more",
            "chosen/dir/deep/more/g",
            "chosen/file"
        ],
        "{r:?}"
    );
    let mut bad: Vec<_> = r.rejected.iter().map(|p| (p.name.as_str(), p.reason)).collect();
    bad.sort();
    assert_eq!(bad, [("chosen/broken", Reason::Unreadable), ("chosen/dir/deep/up", Reason::LinkLoop)]);
}

/// 폴더와 파일을 아주 많이 골라도 격리된 채로 모두 넣는다.
#[test]
fn fr_arc_040_071_many_folders_inside_the_sandbox() {
    let t = tempfile::tempdir().unwrap();
    let mut src = Vec::new();
    for i in 0..700 {
        let d = t.path().join(format!("p{}/d{i}", i % 3));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("f"), "x").unwrap();
        std::fs::write(d.with_extension("txt"), "y").unwrap();
        src.extend([d.clone(), d.with_extension("txt")]);
    }
    let out = tempfile::tempdir().unwrap();
    let (_p, tx, mut rx) = start(JobKind::Create(options(CreateFormat::Zip, false)), &src, Some(out.path()));
    let r = finish(&tx, &mut rx).unwrap();
    assert_eq!((r.entries, r.rejected), (2100, vec![]));
}

#[test]
fn fr_arc_058_nothing_shows_in_the_process_list() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("비밀파일.txt");
    std::fs::write(&src, "x").unwrap();
    let name = create(&src, t.path(), CreateFormat::Zip);
    let read = ReadOpts { passwords: vec![Secret::new("top-secret")], ..ReadOpts::default() };
    let (p, _tx, _rx) = start(JobKind::Browse(read), &[t.path().join(name)], None);
    if cfg!(target_os = "linux") {
        let proc = PathBuf::from(format!("/proc/{}", p.id()));
        assert_eq!(std::fs::read(proc.join("cmdline")).unwrap(), format!("{EXE}\0").as_bytes());
        // 환경은 비었거나, 격리가 읽기를 막는다.
        match std::fs::read(proc.join("environ")) {
            Ok(env) => assert_eq!(String::from_utf8_lossy(&env), ""),
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied),
        }
        return;
    }
    let o = Command::new("/bin/ps").args(["-Ewwo", "command=", "-p", &p.id().to_string()]).output();
    let o = o.expect("ps를 띄우지 못했다");
    let s = String::from_utf8_lossy(&o.stdout).into_owned();
    // 아무것도 보지 못했으면 확인한 것이 아니다.
    assert_eq!(s.trim(), EXE, "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn killing_the_worker_closes_the_channel() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("a.txt");
    std::fs::write(&src, "x").unwrap();
    let name = create(&src, t.path(), CreateFormat::Tar);
    let (mut p, _tx, mut rx) = start(JobKind::Browse(ReadOpts::default()), &[t.path().join(name)], None);
    p.kill();
    while let Ok(m) = rx.recv() {
        assert!(!matches!(m, FromWorker::Done(_)));
    }
}

#[test]
fn bad_hello_is_refused() {
    let (mut p, tx, mut rx) = WorkerProcess::spawn(Path::new(EXE), true, false).unwrap();
    tx.send(&ToWorker::Hello { version: 999 }).unwrap();
    assert!(rx.recv::<FromWorker>().is_err());
    assert!(!p.finish(Duration::from_secs(5)));
}

/// 격리된 프로세스에서 금지된 일을 직접 해 본다. 시험 실행 파일을 다시 띄워 그 안에서 격리에 들어간다.
/// Linux에서 같은 것은 `x-pal-sandbox/tests/linux.rs`가 본다.
#[cfg(target_os = "macos")]
#[test]
fn fr_arc_071_sandbox_denies_everything_else() {
    use std::io::Read;
    use std::os::fd::OwnedFd;
    use std::process::Stdio;
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    std::fs::create_dir_all(root.join("staging")).unwrap();
    std::fs::write(root.join("outside.txt"), "secret").unwrap();
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port().to_string();
    let (a, b) = UnixStream::pair().unwrap();
    let _keep = b;
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "sandbox_probe", "--ignored", "--nocapture"])
        .env("X_PROBE_ROOT", &root)
        .env("X_PROBE_PORT", port)
        .stdin(Stdio::from(OwnedFd::from(a)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    assert!(child.wait().unwrap().success(), "{out}");
    assert!(out.contains("probe ok"), "{out}");
    assert_eq!(std::fs::read(root.join("staging/in.txt")).unwrap(), b"in");
    assert_eq!(std::fs::read(root.join("outside.txt")).unwrap(), b"secret");
    assert!(!root.join("new.txt").exists());
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "위 시험이 자식 프로세스로 띄운다"]
fn sandbox_probe() {
    use std::io::Read;
    use x_pal_sandbox::{Access, Isolation, enter};
    let Ok(root) = std::env::var("X_PROBE_ROOT") else { return };
    let root = PathBuf::from(root);
    let port = std::env::var("X_PROBE_PORT").unwrap();
    // 격리 전에 연 핸들은 계속 쓸 수 있다.
    let mut held = File::open(root.join("outside.txt")).unwrap();
    let r = enter(&Access { write: vec![root.join("staging")], ..Access::default() }).unwrap();
    assert_eq!(r, Isolation::Isolated("sandbox_init"));

    let mut s = String::new();
    held.read_to_string(&mut s).unwrap();
    assert_eq!(s, "secret");
    File::create(root.join("staging/in.txt")).unwrap().write_all(b"in").unwrap();

    assert!(File::open(root.join("outside.txt")).is_err(), "밖의 파일 읽기");
    assert!(File::create(root.join("new.txt")).is_err(), "밖에 쓰기");
    assert!(std::fs::write(root.join("outside.txt"), "x").is_err(), "밖의 파일 고치기");
    assert!(std::fs::read_dir("/Users").is_err(), "폴더 읽기");
    assert!(File::open("/etc/hosts").is_err(), "시스템 파일 읽기");
    assert!(std::fs::rename(root.join("staging/in.txt"), root.join("moved")).is_err(), "밖으로 옮기기");
    assert!(std::fs::hard_link(root.join("outside.txt"), root.join("staging/h")).is_err(), "밖의 파일에 링크");
    // 스테이징 안에 만든 링크를 지나도 밖은 열리지 않는다.
    let _ = std::os::unix::fs::symlink(root.join("outside.txt"), root.join("staging/l"));
    assert!(File::open(root.join("staging/l")).is_err(), "링크를 지나 읽기");
    assert!(std::net::TcpStream::connect(format!("127.0.0.1:{port}")).is_err(), "네트워크");
    assert!(std::net::UdpSocket::bind("127.0.0.1:0").and_then(|u| u.send_to(b"x", "127.0.0.1:9")).is_err(), "UDP");
    assert!(Command::new("/usr/bin/true").status().is_err(), "프로세스 실행");
    // 다시 넓힐 수 없다.
    assert!(enter(&Access { write: vec!["/".into()], ..Access::default() }).is_err(), "격리 풀기");
    println!("probe ok");
}

#[test]
fn channel_survives_a_noisy_peer() {
    // 워커가 보낸 쓰레기는 오류일 뿐이다.
    let (a, b) = UnixStream::pair().unwrap();
    let (_tx, mut rx) = channel(a).unwrap();
    (&b).write_all(&[3, 0, 0, 0, 250, 250, 250]).unwrap();
    assert!(rx.recv::<FromWorker>().is_err());
}

/// 진짜 워커를 띄우는 방법.
struct Real;

impl x_ipc::launch::Launcher for Real {
    fn launch(&self, background: bool) -> std::io::Result<x_ipc::launch::Link> {
        assert_own_build();
        let (p, tx, rx) = WorkerProcess::spawn(Path::new(EXE), background, false)?;
        Ok(x_ipc::launch::Link { tx, rx, worker: Box::new(p) })
    }
}

/// FR-CAP-038: 사용자가 연 이미지는 격리된 프로세스에서 해독한다. 깨진 이미지는 오류일 뿐이다.
#[cfg(target_os = "macos")]
#[test]
fn fr_cap_038_images_are_decoded_in_the_worker() {
    use x_ipc::media::{MediaError, decode_bytes, decode_image};
    let png = include_bytes!("../../../crates/x-pal-macos/src/capture/testdata/qr.png");
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("a.png");
    std::fs::write(&src, png).unwrap();
    let want = decode_bytes(&Real, png).unwrap();
    assert_eq!((want.w, want.h), (222, 222));
    let heic = t.path().join("a.heic");
    let o = Command::new("/usr/bin/sips").args(["-s", "format", "heic"]).arg(&src).arg("--out").arg(&heic).output();
    assert!(o.unwrap().status.success());
    let got = decode_image(&Real, &File::open(&heic).unwrap()).unwrap();
    assert_eq!((got.w, got.h), (222, 222));
    let far = got.rgba.iter().zip(&want.rgba).filter(|(a, b)| a.abs_diff(**b) > 60).count();
    assert!(far < want.rgba.len() / 50, "HEIC가 원본과 다르다: {far}");

    let bad = |b: &[u8]| matches!(decode_bytes(&Real, b), Err(MediaError::Failed(Failure::UnknownFormat)));
    assert!(bad(b"not an image") && bad(&[]));
    // 폭이 거대하다고 적힌 PNG.
    let mut huge = png.to_vec();
    huge[16..24].copy_from_slice(&[0x7f, 0xff, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff]);
    assert!(decode_bytes(&Real, &huge).is_err());
    for n in [20, 60, png.len() / 3] {
        let _ = decode_bytes(&Real, &png[..n]);
    }
    assert!(decode_image(&Real, &File::open(t.path()).unwrap()).is_err(), "폴더");
}

/// FR-CAP-038: Linux와 Windows는 순수 Rust 해독기를 쓴다. HEIC는 풀지 못한다.
#[cfg(not(target_os = "macos"))]
#[test]
fn fr_cap_038_portable_images_are_decoded_in_the_worker() {
    use x_ipc::media::{MediaError, decode_bytes, decode_image};
    let png = include_bytes!("../../../crates/x-pal-macos/src/capture/testdata/qr.png");
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("a.png");
    std::fs::write(&src, png).unwrap();
    let want = decode_bytes(&Real, png).unwrap();
    assert_eq!((want.w, want.h), (222, 222));
    assert!(want.rgba.as_chunks::<4>().0.iter().any(|c| c[0] < 40));
    assert!(want.rgba.as_chunks::<4>().0.iter().any(|c| c[0] > 215));
    assert_eq!(decode_image(&Real, &File::open(&src).unwrap()).unwrap(), want);
    let bad = |b: &[u8]| matches!(decode_bytes(&Real, b), Err(MediaError::Failed(Failure::UnknownFormat)));
    assert!(bad(b"not an image") && bad(&[]));
    // 폭이 거대하다고 적힌 PNG.
    let mut huge = png.to_vec();
    huge[16..24].copy_from_slice(&[0x7f, 0xff, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff]);
    assert!(decode_bytes(&Real, &huge).is_err());
    for n in [20, 60] {
        assert!(decode_bytes(&Real, &png[..n]).is_err());
    }
    assert!(decode_image(&Real, &File::open(t.path()).unwrap()).is_err(), "폴더");
}

#[test]
fn fr_cap_052_gif_is_written_by_the_worker() {
    use x_ipc::media::GifJob;
    let t = tempfile::tempdir().unwrap();
    let new = |n: &str| File::create_new(t.path().join(n)).unwrap();
    let mut g = GifJob::start(&Real, &new("a.gif"), 15).unwrap();
    for i in 0..5u8 {
        g.push(320, 200, &[i * 40, 0, 0, 255].repeat(320 * 200)).unwrap();
    }
    g.finish().unwrap();
    let b = std::fs::read(t.path().join("a.gif")).unwrap();
    assert!(b.starts_with(b"GIF89a") && b.ends_with(&[0x3b]));
    assert_eq!(b[6..10], [64, 1, 200, 0]);
    // 프레임이 없거나 크기가 바뀌거나 픽셀이 모자라면 실패한다.
    assert!(GifJob::start(&Real, &new("b.gif"), 15).unwrap().finish().is_err());
    let mut g = GifJob::start(&Real, &new("c.gif"), 15).unwrap();
    let _ = g.push(4, 4, &[1; 64]);
    let _ = g.push(5, 4, &[2; 80]);
    assert!(g.finish().is_err());
    let mut g = GifJob::start(&Real, &new("d.gif"), 15).unwrap();
    let _ = g.push(4, 4, &[1; 10]);
    assert!(g.finish().is_err());
}

/// 신뢰할 수 없는 파일은 격리된 이 프로세스에서만 해석한다 (FR-SET-016, FR-SET-070).
#[test]
fn fr_set_016_import_parser_runs_in_its_own_process() {
    use std::io::Write;
    assert_own_build();
    let t = tempfile::tempdir().unwrap();
    let ask = |input: &[u8]| {
        let mut c = std::process::Command::new(EXE);
        c.arg("import").env_clear().stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped());
        let mut c = c.spawn().unwrap();
        c.stdin.take().unwrap().write_all(input).unwrap();
        c.wait_with_output().unwrap()
    };
    let f = t.path().join("rules.toml");
    std::fs::write(&f, "[[snippet]]\nname = \"a\"\ntext = \"b\"\n").unwrap();
    let req = serde_json::to_vec(&x_import::Request::Bundle { path: f.clone() }).unwrap();
    let r: x_import::Response = serde_json::from_slice(&ask(&req).stdout).unwrap();
    assert!(matches!(&r, x_import::Response::Ok(i) if !i.files.is_empty()), "{r:?}");
    std::fs::write(&f, "not = [toml").unwrap();
    let r: x_import::Response = serde_json::from_slice(&ask(&req).stdout).unwrap();
    assert!(matches!(r, x_import::Response::Err(_)));
    assert!(!ask(b"garbage").status.success() || !ask(b"garbage").stdout.is_empty());
    // 요청한 경로 밖은 읽지 못한다. 폴더 안의 링크가 밖을 가리켜도 같다.
    let snippet = |n: &str| format!("{{\"alfredsnippet\":{{\"name\":\"{n}\",\"snippet\":\"본문\"}}}}");
    let prefs = t.path().join("A.alfredpreferences");
    std::fs::create_dir_all(prefs.join("snippets/x")).unwrap();
    std::fs::write(prefs.join("snippets/x/a.json"), snippet("안")).unwrap();
    std::fs::write(t.path().join("out.json"), snippet("밖")).unwrap();
    std::os::unix::fs::symlink(t.path().join("out.json"), prefs.join("snippets/x/b.json")).unwrap();
    let req = x_import::Request::App { app: "alfred".into(), path: prefs, os_natural: true };
    let r = ask(&serde_json::to_vec(&req).unwrap());
    let x_import::Response::Ok(i) = serde_json::from_slice(&r.stdout).unwrap() else { panic!() };
    let names = i.files["snippets.toml"]["snippet"].as_array().unwrap().len();
    assert_eq!(names, if cfg!(any(target_os = "macos", target_os = "linux")) { 1 } else { 2 });
}
