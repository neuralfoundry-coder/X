//! 악성·손상 입력 (FR-ARC-070–079). 표본은 모두 여기서 만들고, 임시 폴더 안에서만 푼다.
// 워커를 유닉스 소켓과 스레드로 흉내 낸다. Windows의 종단 시험은 `bins/x-worker/tests/windows.rs`.
#![cfg(unix)]
#![allow(clippy::cloned_ref_to_slice_refs)]

mod common;

use std::fs::File;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use common::*;
use proptest::prelude::*;
use x_ipc::archive::*;

/// 추출 폴더 옆에 아무것도 생기지 않았는지 보려고, 풀 곳을 한 단계 안에 둔다.
struct Jail(Tmp);

impl Jail {
    fn new() -> Self {
        let t = Tmp::new();
        t.write("밖.txt", b"original");
        t.dir("a/b/out");
        Self(t)
    }
    fn out(&self) -> std::path::PathBuf {
        self.0.path("a/b/out")
    }
    fn check(&self) {
        let outside: Vec<_> = paths(self.0.0.path()).into_iter().filter(|p| !p.starts_with("a/b/out/")).collect();
        assert_eq!(outside, ["a", "a/b", "a/b/out", "밖.txt"]);
        assert_eq!(std::fs::read(self.0.path("밖.txt")).unwrap(), b"original");
    }
    fn extract(&self, name: &str, bytes: &[u8]) -> Result<Report, Failure> {
        let t = Tmp::new();
        let r = extract(&t.write(name, bytes), &self.out());
        self.check();
        r
    }
}

fn reasons(r: &Report) -> Vec<(&str, Reason)> {
    r.rejected.iter().map(|p| (p.name.as_str(), p.reason)).collect()
}

/// 시험용 tar. 라이브러리의 이름 검사를 피해 머리에 직접 적는다.
fn tar(entries: &[(&str, u8, &str, u32, &[u8])]) -> Vec<u8> {
    let mut v = Vec::new();
    for (name, ty, link, mode, body) in entries {
        let mut h = tar::Header::new_gnu();
        let g = h.as_gnu_mut().unwrap();
        g.name[..name.len()].copy_from_slice(name.as_bytes());
        g.linkname[..link.len()].copy_from_slice(link.as_bytes());
        g.typeflag = [*ty];
        h.set_mode(*mode);
        h.set_size(body.len() as u64);
        h.set_mtime(1_700_000_000);
        h.set_cksum();
        v.extend(h.as_bytes());
        v.extend(*body);
        v.resize(v.len().next_multiple_of(512), 0);
    }
    v.extend([0; 1024]);
    v
}

#[test]
fn fr_arc_072_path_traversal_never_leaves_the_root() {
    let evil: &[&str] = &[
        "../밖.txt",
        "../../../밖.txt",
        "ok/../../../../밖.txt",
        "/tmp/x-evil",
        "..\\..\\..\\밖.txt",
        "C:\\x-evil",
        "\\\\server\\share\\x",
    ];
    let mut z = RawZip::new().file(b"ok/good.txt", b"good");
    for e in evil {
        z = z.file(e.as_bytes(), b"evil");
    }
    let j = Jail::new();
    let r = j.extract("a.zip", &z.build()).unwrap();
    assert_eq!(r.rejected.len(), evil.len());
    assert!(r.rejected.iter().all(|p| p.reason == Reason::PathTraversal));
    assert_eq!(r.rejected[0].name, evil[0]);
    assert_eq!(paths(&j.out()), ["ok", "ok/good.txt"]);

    let j = Jail::new();
    let list: Vec<_> = evil.iter().map(|e| (*e, b'0', "", 0o644, &b"evil"[..])).collect();
    let r = j.extract("a.tar", &tar(&list)).unwrap();
    assert_eq!(r.rejected.len(), evil.len());
    assert!(paths(&j.out()).is_empty());
}

#[test]
fn fr_arc_073_links_cannot_escape() {
    let j = Jail::new();
    let r = j
        .extract(
            "a.tar",
            &tar(&[
                // 링크를 만든 뒤 그 링크를 지나 밖에 쓰려는 고전적인 공격
                ("d", b'2', "../../..", 0o777, b""),
                ("d/밖.txt", b'0', "", 0o644, b"evil"),
                ("abs", b'2', "/etc/passwd", 0o777, b""),
                ("in/ok", b'2', "../in/file", 0o777, b""),
                ("in/file", b'0', "", 0o644, b"x"),
                ("hard", b'1', "in/file", 0o644, b""),
                ("hard-out", b'1', "../../../밖.txt", 0o644, b""),
                ("hard-abs", b'1', "/etc/passwd", 0o644, b""),
                // 이름 뒤의 `..`: `in/ok`가 폴더 링크라면 밖으로 이어질 수 있다.
                ("sneaky", b'2', "in/../..", 0o777, b""),
                ("hard-missing", b'1', "nothing", 0o644, b""),
            ]),
        )
        .unwrap();
    let got = reasons(&r);
    // 폴더와 겹친 링크 `d`는 이름이 바뀐 뒤 대상 검사에서 걸린다.
    for n in ["d", "abs", "hard-out", "hard-abs", "sneaky"] {
        assert!(got.contains(&(n, Reason::LinkEscape)), "{n}: {got:?}");
    }
    assert!(got.contains(&("hard-missing", Reason::Unreadable)));
    assert_eq!(got.len(), 6);
    assert_eq!(paths(&j.out()), ["d", "d/밖.txt", "hard", "in", "in/file", "in/ok"]);
    assert_eq!(std::fs::read(j.out().join("hard")).unwrap(), b"x");
}

#[test]
fn fr_arc_073_zip_symlink_targets_are_checked() {
    let link = |name: &'static [u8], body: &'static [u8]| ZipEntry { mode: 0o120777, ..ZipEntry::new(name, body) };
    let huge = vec![b'a'; 10_000];
    let z = RawZip::new()
        .add(link(b"evil", b"../../../"))
        .add(link(b"good", b"file"))
        .add(ZipEntry { mode: 0o120777, ..ZipEntry::new(b"huge", &huge) })
        .file(b"file", b"x");
    let j = Jail::new();
    let r = j.extract("a.zip", &z.build()).unwrap();
    assert_eq!(reasons(&r), [("huge", Reason::Unreadable), ("evil", Reason::LinkEscape)]);
    assert_eq!(tree(&j.out()), [("file".into(), 'f', b"x".to_vec()), ("good".into(), 'l', b"file".to_vec())]);
}

#[test]
fn fr_arc_076_special_files_and_mode_bits() {
    let j = Jail::new();
    let r = j
        .extract(
            "a.tar",
            &tar(&[
                ("dev", b'3', "", 0o666, b""),
                ("blk", b'4', "", 0o666, b""),
                ("fifo", b'6', "", 0o666, b""),
                ("suid", b'0', "", 0o6755, b"x"),
                ("sticky", b'5', "", 0o1777, b""),
                ("zero", b'0', "", 0, b"x"),
            ]),
        )
        .unwrap();
    assert_eq!(
        reasons(&r),
        [("dev", Reason::SpecialFile), ("blk", Reason::SpecialFile), ("fifo", Reason::SpecialFile)]
    );
    let mode = |n: &str| std::fs::metadata(j.out().join(n)).unwrap().permissions().mode() & 0o7777;
    assert_eq!((mode("suid"), mode("sticky"), mode("zero")), (0o755, 0o755, 0o644));
    // ZIP의 특수 파일 표시
    let z = RawZip::new().add(ZipEntry { mode: 0o010666, ..ZipEntry::new(b"fifo", b"") }).file(b"a", b"");
    let r = Jail::new().extract("a.zip", &z.build()).unwrap();
    assert_eq!(reasons(&r), [("fifo", Reason::SpecialFile)]);
}

#[test]
fn fr_arc_079_strict_fails_on_any_rejection() {
    let t = Tmp::new();
    let src = t.write("a.zip", &RawZip::new().file(b"../x", b"").file(b"ok", b"").build());
    let o = ExtractOpts { read: read_opts(), strict: true, ..Default::default() };
    let r = extract_with(&[src], &t.dir("o"), o.clone(), no_answer);
    let want = Problem { name: "../x".into(), reason: Reason::PathTraversal };
    assert_eq!(r.unwrap_err(), Failure::Strict { items: vec![want], total: 1 });
    assert!(paths(&t.path("o")).is_empty());
    // 풀어 봐야 아는 거부도 전체를 실패로 만든다.
    let src = t.write("b.zip", &RawZip::new().add(ZipEntry { crc: Some(1), ..ZipEntry::new(b"bad", b"x") }).build());
    assert!(matches!(extract_with(&[src], &t.dir("p"), o, no_answer), Err(Failure::Strict { .. })));
}

/// 0으로 채운 내용을 압축한 ZIP 항목.
fn zeros(n: usize) -> Vec<u8> {
    let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
    let chunk = vec![0u8; 1 << 20];
    for _ in 0..n >> 20 {
        e.write_all(&chunk).unwrap();
    }
    e.finish().unwrap()
}

fn bomb_limits() -> Limits {
    Limits { ratio: 100, ratio_min_bytes: 4 << 20, size_bytes: 1 << 30, entries: 1000 }
}

#[test]
fn fr_arc_074_bombs_stop_at_the_limit() {
    let t = Tmp::new();
    let body = zeros(64 << 20);
    let crc = {
        let mut h = crc32fast::Hasher::new();
        (0..64).for_each(|_| h.update(&vec![0; 1 << 20]));
        h.finalize()
    };
    // 헤더가 크기를 정직하게 적은 폭탄
    let e = ZipEntry { method: 8, size: Some(64 << 20), crc: Some(crc), ..ZipEntry::new(b"bomb", &body) };
    let src = t.write("a.zip", &RawZip::new().add(e).build());
    let mut o = ExtractOpts { read: read_opts(), ..Default::default() };
    o.read.limits = bomb_limits();
    let mut asked = 0;
    let r = extract_with(&[src.clone()], &t.dir("o"), o.clone(), |q| {
        let Question::Limit { archive_bytes, written, .. } = q else { panic!() };
        assert!(written > 4 << 20 && written < 16 << 20 && written / archive_bytes >= 100);
        asked += 1;
        Answer::Stop
    });
    assert_eq!((r.unwrap_err(), asked), (Failure::Limit, 1));
    // 계속하라고 하면 다시 묻지 않고 끝까지 푼다.
    let mut asked = 0;
    let r = extract_with(&[src], &t.dir("p"), o.clone(), |_| {
        asked += 1;
        Answer::Continue
    })
    .unwrap();
    assert_eq!((r.bytes, asked), (64 << 20, 1));
    // 절대 한도
    o.read.limits = Limits { size_bytes: 1000, ..Limits::default() };
    let src = t.write("b.zip", &RawZip::new().file(b"a", &[1; 600]).file(b"b", &[1; 600]).build());
    let r = extract_with(&[src], &t.dir("q"), o, |_| Answer::Stop);
    assert_eq!(r.unwrap_err(), Failure::Limit);
}

#[test]
fn fr_arc_074_lying_sizes_are_caught() {
    // 작다고 적고 크게 풀리는 항목은 선언한 크기에서 멈춘다.
    let body = zeros(64 << 20);
    let e = ZipEntry { method: 8, size: Some(10), ..ZipEntry::new(b"liar", &body) };
    let r = Jail::new().extract("a.zip", &RawZip::new().add(e).file(b"ok", b"1").build()).unwrap();
    assert_eq!(reasons(&r), [("liar", Reason::Checksum)]);
    assert_eq!((r.entries, r.bytes), (1, 1));
}

#[test]
fn fr_arc_074_listing_a_compressed_tar_is_limited_too() {
    let t = Tmp::new();
    let mut h = tar::Header::new_gnu();
    h.set_size(64 << 20);
    h.set_path("bomb").unwrap();
    h.set_cksum();
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    e.write_all(h.as_bytes()).unwrap();
    (0..64).for_each(|_| e.write_all(&vec![0; 1 << 20]).unwrap());
    e.write_all(&[0; 1024]).unwrap();
    let src = t.write("a.tar.gz", &e.finish().unwrap());
    let read = ReadOpts { limits: bomb_limits(), ..read_opts() };
    let r = extract_with(&[src.clone()], &t.dir("o"), ExtractOpts { read, ..Default::default() }, |q| {
        assert!(matches!(q, Question::Limit { .. }));
        Answer::Stop
    });
    assert_eq!(r.unwrap_err(), Failure::Limit);
    let read = ReadOpts { limits: bomb_limits(), ..read_opts() };
    let r = extract_with(&[src], &t.path("o"), ExtractOpts { read, ..Default::default() }, |_| Answer::Continue);
    assert_eq!(r.unwrap().bytes, 64 << 20);
}

#[test]
fn fr_arc_074_entry_count_limit() {
    let t = Tmp::new();
    let z = (0..1500).fold(RawZip::new(), |z, i| z.file(format!("{i}").as_bytes(), b""));
    let src = t.write("a.zip", &z.build());
    let read = ReadOpts { limits: bomb_limits(), ..read_opts() };
    let o = ExtractOpts { read, ..Default::default() };
    let r = extract_with(&[src], &t.dir("o"), o, |q| {
        assert!(matches!(q, Question::Limit { entries: 1500, .. }));
        Answer::Stop
    });
    assert_eq!(r.unwrap_err(), Failure::Limit);
}

/// 모든 형식의 정상 표본. 자르거나 뒤집어 손상시키는 데 쓴다.
fn samples() -> Vec<(String, Vec<u8>)> {
    let t = Tmp::new();
    t.write("d/a.txt", "가나다라 ".repeat(3000).as_bytes());
    t.write(
        "d/b.bin",
        &(0..40_000u32).flat_map(|i| (i.wrapping_mul(2654435761) >> 13).to_le_bytes()).collect::<Vec<_>>(),
    );
    t.write("d/c", b"1");
    CreateFormat::ALL
        .into_iter()
        .map(|f| {
            let n = format!("s.{}", f.id());
            create(&[t.path("d")], t.0.path(), create_opts(f, &n)).unwrap();
            (n.clone(), std::fs::read(t.path(&n)).unwrap())
        })
        .collect()
}

#[test]
fn truncated_archives_fail_cleanly() {
    for (name, bytes) in samples() {
        for cut in [1, 4, 20, 600, bytes.len() / 3, bytes.len() * 2 / 3, bytes.len() - 30, bytes.len() - 1] {
            let j = Jail::new();
            // 실패하거나, 일부만 풀고 빠진 것을 결과에 적는다. 조용히 성공하지 않는다.
            if let Ok(r) = j.extract(&name, &bytes[..cut.min(bytes.len() - 1)]) {
                let end_marker_only = name.contains("tar") && r.entries == 4;
                assert!(!r.rejected.is_empty() || end_marker_only, "{name} {cut}: {r:?}");
            }
        }
    }
}

#[test]
fn fr_arc_018_checksum_errors_are_reported_per_entry() {
    let t = Tmp::new();
    let bad = ZipEntry { crc: Some(1), ..ZipEntry::new(b"bad.txt", b"abc") };
    let src = t.write("a.zip", &RawZip::new().file(b"1.txt", b"1").add(bad).file(b"2.txt", b"2").build());
    let r = Host::start(JobKind::Verify(read_opts()), &[src.clone()], None).finish(no_answer).unwrap();
    assert_eq!((r.entries, reasons(&r)), (2, vec![("bad.txt", Reason::Checksum)]));
    let r = extract(&src, &t.dir("o")).unwrap();
    assert_eq!(reasons(&r), [("bad.txt", Reason::Checksum)]);
    assert_eq!(paths(&t.path("o")), ["1.txt", "2.txt"]);
}

#[test]
fn unsupported_methods_are_named() {
    let e = ZipEntry { method: 98, ..ZipEntry::new(b"ppmd", b"abc") };
    let r = Jail::new().extract("a.zip", &RawZip::new().add(e).file(b"a", b"").build()).unwrap();
    assert_eq!(reasons(&r), [("ppmd", Reason::Unsupported)]);
    assert_eq!(
        Jail::new().extract("a.egg", b"EGGA\0\x01............").unwrap_err(),
        Failure::Unsupported("egg".into())
    );
    assert_eq!(Jail::new().extract("a.zip", b"hello world").unwrap_err(), Failure::UnknownFormat);
    assert_eq!(Jail::new().extract("a.zip", b"").unwrap_err(), Failure::UnknownFormat);
}

#[test]
fn fr_arc_061_pause_stops_writes_and_cancel_ends_the_job() {
    let t = Tmp::new();
    let body = zeros(512 << 20);
    let src = t.write("a.zip", &{
        let e = ZipEntry { method: 8, size: Some(512 << 20), crc: Some(0), ..ZipEntry::new(b"big", &body) };
        RawZip::new().add(e).build()
    });
    let out = t.dir("o");
    let mut read = read_opts();
    read.limits.ratio = 1_000_000;
    let mut h = Host::start(JobKind::Extract(ExtractOpts { read, ..Default::default() }), &[src], Some(&out));
    h.listing().unwrap();
    h.tx.send(&ToWorker::Proceed { skip: vec![] }).unwrap();
    let len = |p: &Path| std::fs::metadata(p.join("big")).map(|m| m.len()).unwrap_or(0);
    // 파일이 생길 때까지 기다린다. 끝내 생기지 않으면 메시지가 이유를 말해 준다.
    let started = std::time::Instant::now();
    while len(&out) == 0 {
        if started.elapsed().as_secs() > 10 {
            panic!("시작하지 않았다: {:?}", h.recv());
        }
        std::thread::yield_now();
    }
    h.tx.send(&ToWorker::Pause(true)).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    let at = len(&out);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(at > 0 && at < 512 << 20);
    assert_eq!(len(&out), at);
    h.tx.send(&ToWorker::Cancel).unwrap();
    assert_eq!(h.finish(no_answer).unwrap_err(), Failure::Cancelled);
}

#[test]
fn fr_arc_070_malformed_requests_end_the_worker() {
    use std::os::unix::net::UnixStream;
    for bytes in [&[0xff; 8][..], &[1, 0, 0, 0, 99], &[5, 0, 0, 0, 0]] {
        let (mut a, b) = UnixStream::pair().unwrap();
        a.write_all(bytes).unwrap();
        let (tx, rx) = x_ipc::channel(b).unwrap();
        drop(a);
        assert!(x_archive::worker::run(tx, rx, &|_| Ok(None), &x_archive::media::decode_portable).is_err());
    }
}

#[test]
fn fr_arc_071_no_sandbox_no_work() {
    use std::os::unix::net::UnixStream;
    let (a, b) = UnixStream::pair().unwrap();
    let w = std::thread::spawn(move || {
        let (tx, rx) = x_ipc::channel(b).unwrap();
        x_archive::worker::run(tx, rx, &|_| Err("denied".into()), &x_archive::media::decode_portable)
    });
    let (tx, mut rx) = x_ipc::channel(a).unwrap();
    tx.send(&ToWorker::Hello { version: x_ipc::PROTOCOL_VERSION }).unwrap();
    let _: FromWorker = rx.recv().unwrap();
    let job = Job::held(JobKind::Browse(read_opts()), "", 0);
    tx.send(&ToWorker::Start(Box::new(job))).unwrap();
    assert!(matches!(rx.recv().unwrap(), FromWorker::Failed(Failure::Sandbox)));
    w.join().unwrap().unwrap();
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 200, ..ProptestConfig::default() })]

    /// 정상 표본의 바이트를 아무렇게나 바꿔도 패닉하지 않고 밖에 쓰지 않는다.
    #[test]
    fn corrupted_archives_never_escape_or_panic(
        which in 0usize..8,
        edits in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..12),
        header: bool,
    ) {
        use std::sync::LazyLock;
        static SAMPLES: LazyLock<Vec<(String, Vec<u8>)>> = LazyLock::new(samples);
        let (name, mut bytes) = SAMPLES[which].clone();
        for (at, b) in edits {
            // 절반은 머리와 꼬리에 몰아 준다. 구조가 거기 있다.
            let n = bytes.len();
            let i = if header { let i = at.index(600.min(n)); if i % 2 == 0 { i } else { n - 1 - i } } else { at.index(n) };
            bytes[i] = b;
        }
        let j = Jail::new();
        let _ = j.extract(&name, &bytes);
    }

    /// 어떤 이름이 와도 루트 밖에 아무것도 생기지 않는다.
    #[test]
    fn fr_arc_072_hostile_names_never_escape(
        names in proptest::collection::vec("[a.\\\\/:\u{0}~ ]{1,12}", 1..8),
        links in proptest::collection::vec("[a./]{1,10}", 0..4),
    ) {
        let mut z = RawZip::new();
        for (i, l) in links.iter().enumerate() {
            z = z.add(ZipEntry { mode: 0o120777, ..ZipEntry::new(if i == 0 { b"a" } else { b"a/a" }, l.as_bytes()) });
        }
        for n in &names {
            z = z.file(n.as_bytes(), b"evil");
        }
        let _ = Jail::new().extract("a.zip", &z.build());
    }
}

/// B8. 파일 시스템이 같은 이름으로 보는 두 항목. 비교 규칙을 다 알 수 없으므로 만들 때 겹치면 번호를 붙인다.
#[test]
fn fr_arc_015_names_only_the_file_system_considers_equal() {
    let b = RawZip::new()
        .file("straße.txt".as_bytes(), b"1")
        .file("strasse.txt".as_bytes(), b"2")
        .file("maße/a".as_bytes(), b"3")
        .file("masse/a".as_bytes(), b"4")
        .file("ſ".as_bytes(), b"5")
        .file(b"s/x", b"6")
        .file(b"last", b"7")
        .build();
    let j = Jail::new();
    let r = j.extract("a.zip", &b).unwrap();
    assert_eq!((r.entries, r.rejected), (7, vec![]));
    let mut got: Vec<Vec<u8>> = tree(&j.out()).into_iter().filter(|e| e.1 == 'f').map(|e| e.2).collect();
    got.sort();
    assert_eq!(got, (1..=7).map(|i| i.to_string().into_bytes()).collect::<Vec<_>>());
}

/// B10. 결과와 목록이 한 메시지에 들어가지 않을 만큼 커도 끝까지 간다.
#[test]
fn fr_arc_079_huge_reports_and_listings_arrive_in_pieces() {
    let long = "n".repeat(600);
    let mut z = RawZip::new();
    for i in 0..60_000 {
        z = z.file(format!("../{long}{i}").as_bytes(), b"");
    }
    let j = Jail::new();
    let r = j.extract("a.zip", &z.build()).unwrap();
    assert_eq!(r.rejected.len(), 60_000);
    let long = "n".repeat(60_000);
    let z = (0..400).fold(RawZip::new(), |z, i| z.file(format!("../{long}{i}").as_bytes(), b""));
    let t = Tmp::new();
    let (_, all) = list(&t.write("b.zip", &z.build()), read_opts()).unwrap();
    assert_eq!(all.len(), 400);
}

#[test]
fn fr_arc_032_078_scripts_without_a_shebang_are_not_previewed() {
    use x_archive::preview::is_executable_name;
    for n in ["a.py", "b.JS", "c.rb", "d.pl", "e.php", "f.mjs", "g.lua", "h.sh"] {
        assert!(is_executable_name(n), "{n}");
    }
    assert!(!is_executable_name("a.txt") && !is_executable_name("a.md") && !is_executable_name("a.json"));
}

/// 압축하는 동안 원본이 사라지거나 줄어든다. 잘린 내용이나 0으로 채운 내용이 정상 항목으로 남지 않는다.
#[test]
fn fr_arc_050_sources_that_change_midway_leave_no_partial_entry() {
    use x_archive::create::create;
    use x_archive::feed::{Feed, Source};
    use x_archive::input::Control;
    let noise: Vec<u8> = (0..1u32 << 20).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    for format in [CreateFormat::Tar, CreateFormat::TarZst, CreateFormat::SevenZ, CreateFormat::Zip] {
        let t = Tmp::new();
        t.write("d/0.bin", &noise);
        t.write("d/1.txt", b"later");
        t.write("d/2.txt", b"kept");
        t.dir("out");
        let d = t.path("d");
        File::options().write(true).open(d.join("0.bin")).unwrap().set_len(96 << 20).unwrap();
        // 첫 파일을 읽기 시작하면 멈추고, 바꾼 뒤에 다시 잇는다.
        let ctl = Control::quiet();
        let (c, at) = (ctl.clone(), d.clone());
        let change = std::thread::spawn(move || {
            while c.bytes.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                std::hint::spin_loop();
            }
            c.pause(true);
            std::thread::sleep(std::time::Duration::from_millis(50));
            std::fs::remove_file(at.join("1.txt")).unwrap();
            File::options().write(true).open(at.join("0.bin")).unwrap().set_len(1000).unwrap();
            c.pause(false);
        });
        let kind = SourceKind::Handle;
        let root = Source { name: "d".into(), kind, fd: Some(File::open(&d).unwrap().into()) };
        let feed = Feed::held(&root.name, vec![root.fd.unwrap()]);
        let name = format!("a.{}", format.id());
        let o = CreateOpts { preset: Preset::Fast, store_compressed: false, ..create_opts(format, &name) };
        let r = create(feed, std::sync::Arc::new(File::open(t.path("out")).unwrap().into()), &o, &ctl).unwrap();
        change.join().unwrap();
        assert!(r.rejected.iter().any(|p| p.name == "d/1.txt" && p.reason == Reason::Unreadable), "{format:?} {r:?}");
        assert_eq!(paths(&t.path("out")), std::slice::from_ref(&name));
        extract(&t.path("out").join(&name), &t.dir("back")).unwrap();
        assert!(!t.path("back/d/1.txt").exists(), "{format:?}: 빈 항목이 남았다");
        assert_eq!(std::fs::read(t.path("back/d/2.txt")).unwrap(), b"kept");
        // tar는 적어 둔 크기를 채울 수 없으므로 뺀다. 0으로 채운 꼬리를 남기지 않는다.
        if format == CreateFormat::Tar {
            assert!(!t.path("back/d/0.bin").exists());
        }
    }
}

/// B7. 링크를 따라갈 때 자기 상위나 서로를 가리키는 폴더가 끝없이 늘지 않는다.
#[test]
fn fr_arc_049_followed_links_stop_at_loops() {
    use std::os::unix::fs::symlink;
    let t = Tmp::new();
    t.write("d/a.txt", b"1");
    symlink(".", t.dir("d").join("self")).unwrap();
    // 갈래마다 둘씩 가리키는 사슬: 막지 않으면 2^20개가 된다.
    for i in 0..20 {
        let at = t.dir(&format!("d/n{i:02}"));
        std::fs::write(at.join("f"), b"x").unwrap();
        for l in ["x", "y"] {
            symlink(format!("../n{:02}", i + 1), at.join(l)).unwrap();
        }
    }
    let o = CreateOpts { follow_symlinks: true, preset: Preset::Store, ..create_opts(CreateFormat::Tar, "a.tar") };
    let r = create(&[t.path("d")], &t.dir("out"), o).unwrap();
    assert!(r.entries < 3000, "{}", r.entries);
    assert!(r.rejected.contains(&Problem { name: "d/self".into(), reason: Reason::LinkLoop }));
}

/// B12. 솔리드가 아닌 암호화 7z에서 암호를 항목마다 다시 풀어 보지 않는다.
#[test]
fn fr_arc_055_a_proven_7z_password_is_not_derived_again() {
    use x_archive::formats::{Guard, open};
    use x_archive::input::{Control, Input};
    let t = Tmp::new();
    let src: Vec<_> = (0..200).map(|i| t.write(&format!("s/{i}.txt"), b"0123456789")).collect();
    let pw = Secret::new("맞음");
    let o = CreateOpts {
        password: Some(pw.clone()),
        solid: false,
        preset: Preset::Fast,
        ..create_opts(CreateFormat::SevenZ, "a.7z")
    };
    create(&src, &t.dir("out"), o).unwrap();
    let input = Input::new(vec![File::open(t.path("out/a.7z")).unwrap()], Control::quiet()).unwrap();
    let mut b = open(&input, "a.7z", None, 0, Guard::off()).unwrap();
    let began = std::time::Instant::now();
    assert!(b.try_password(0, &pw).unwrap());
    let first = began.elapsed();
    let began = std::time::Instant::now();
    for i in 1..200 {
        assert!(b.try_password(i, &pw).unwrap());
    }
    assert!(began.elapsed() < first, "{:?} {first:?}", began.elapsed());
    assert!(!b.try_password(0, &Secret::new("틀림")).unwrap());
}

/// B14. 복구에도 풀 때와 같은 한도가 있다.
#[test]
fn fr_arc_074_086_repair_has_the_same_limits() {
    let t = Tmp::new();
    let z = t.write("a.zip", &RawZip::new().file(b"a", &[7; 5000]).file(b"b", &[8; 5000]).build());
    let limits = Limits { size_bytes: 6000, ..Limits::default() };
    let run = |a: Answer| {
        let read = ReadOpts { limits, ..read_opts() };
        let mut asked = 0;
        let out = t.dir(&format!("out-{a:?}"));
        let r = Host::start(JobKind::Repair(read, "b.zip".into()), std::slice::from_ref(&z), Some(&out)).finish(|q| {
            assert!(matches!(q, Question::Limit { .. }));
            asked += 1;
            a.clone()
        });
        (r, asked)
    };
    assert_eq!(run(Answer::Stop), (Err(Failure::Limit), 1));
    let (r, asked) = run(Answer::Continue);
    assert_eq!((r.unwrap().entries, asked), (2, 1));
}
