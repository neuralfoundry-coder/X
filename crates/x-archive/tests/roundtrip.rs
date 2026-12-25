//! 만들고 풀기의 왕복, 다른 도구와의 교차 확인, 암호, 분할.
// 워커를 유닉스 소켓과 스레드로 흉내 낸다. Windows의 종단 시험은 `bins/x-worker/tests/windows.rs`.
#![cfg(unix)]
#![allow(clippy::cloned_ref_to_slice_refs)]

mod common;

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use common::*;
use unicode_normalization::UnicodeNormalization;
use x_ipc::archive::*;

/// 여러 종류가 섞인 표본 폴더.
fn sample(t: &Tmp) -> PathBuf {
    t.write("자료/문서.txt", "안녕하세요\n".repeat(5000).as_bytes());
    t.write("자료/빈 파일", b"");
    // 압축되지 않는 큰 내용: 여러 조각에 걸친다.
    let mut x = 1u64;
    let noise: Vec<u8> = (0..3_300_000)
        .map(|_| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 56) as u8
        })
        .collect();
    t.write("자료/하위/잡음.bin", &noise);
    t.write("자료/하위/사진.jpg", &noise[..5000]);
    let tool = t.write("자료/도구", b"#!/bin/sh\n");
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    t.dir("자료/빈 폴더");
    symlink("하위/사진.jpg", t.path("자료/링크")).unwrap();
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_001);
    std::fs::File::open(t.path("자료/문서.txt")).unwrap().set_modified(time).unwrap();
    t.write("자료/.DS_Store", b"x");
    t.path("자료")
}

/// 다르면 이름과 길이만 보인다. 내용은 크다. 시스템 tar는 이름을 NFD로 바꿔 쓰므로 같은 형태로 맞춰 견준다.
fn same(got: &[(String, char, Vec<u8>)], want: &[(String, char, Vec<u8>)], what: &str) {
    let brief = |v: &[(String, char, Vec<u8>)]| {
        v.iter().map(|e| (e.0.nfc().collect::<String>(), e.1, e.2.len(), crc32fast::hash(&e.2))).collect::<Vec<_>>()
    };
    assert_eq!(brief(got), brief(want), "{what}");
}

fn check_same(src: &Path, out: &Path) {
    let want: Vec<_> = tree(src).into_iter().filter(|e| !e.0.ends_with(".DS_Store")).collect();
    same(&tree(&out.join("자료")), &want, "");
    let m = std::fs::metadata(out.join("자료/도구")).unwrap();
    assert_eq!(m.permissions().mode() & 0o777, 0o755);
    let t = std::fs::metadata(out.join("자료/문서.txt")).unwrap().modified().unwrap();
    assert_eq!(t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), 1_700_000_001);
}

#[test]
fn fr_arc_002_every_format_and_preset_round_trips() {
    let t = Tmp::new();
    let src = sample(&t);
    for f in CreateFormat::ALL {
        for p in Preset::ALL {
            let work = Tmp::new();
            let name = format!("자료.{}", f.id());
            let o = CreateOpts { preset: p, ..create_opts(f, &name) };
            let r = create(&[src.clone()], work.0.path(), o).unwrap_or_else(|e| panic!("{name} {p:?}: {e}"));
            assert_eq!(r.files, [name.clone()]);
            assert_eq!(r.rejected, []);
            let out = work.dir("out");
            let r = extract(&work.path(&name), &out).unwrap_or_else(|e| panic!("{name} {p:?}: {e}"));
            assert_eq!((r.rejected, r.renamed), (vec![], vec![]), "{name}");
            assert_eq!(r.entries, 9, "{name}");
            check_same(&src, &out);
            let r = Host::start(JobKind::Verify(read_opts()), &[work.path(&name)], None).finish(no_answer).unwrap();
            assert_eq!((r.entries, r.rejected), (9, vec![]));
        }
    }
}

#[test]
fn fr_arc_042_presets_change_the_ratio() {
    let t = Tmp::new();
    let src = t.write("a.txt", "압축이 잘 되는 글 0123456789 ".repeat(40_000).as_bytes());
    for f in [CreateFormat::Zip, CreateFormat::SevenZ, CreateFormat::TarZst] {
        let size = |p| {
            let w = Tmp::new();
            create(&[src.clone()], w.0.path(), CreateOpts { preset: p, ..create_opts(f, "a") }).unwrap();
            std::fs::metadata(w.path("a")).unwrap().len()
        };
        let [store, fast, max] = [Preset::Store, Preset::Fast, Preset::Max].map(size);
        assert!(store > 1_000_000 && fast < store / 10 && max <= fast, "{f:?} {store} {fast} {max}");
    }
}

/// 시스템의 도구로 확인한다. 없는 도구는 건너뛴다.
fn tool(cmd: &str, args: &[&str], dir: &Path) -> Option<bool> {
    let o = Command::new(cmd).args(args).current_dir(dir).env("LC_ALL", "en_US.UTF-8").output().ok()?;
    if !o.status.success() {
        eprintln!("{cmd}: {}", String::from_utf8_lossy(&o.stderr));
    }
    Some(o.status.success())
}

#[test]
fn fr_arc_002_other_tools_read_what_we_make() {
    let t = Tmp::new();
    let src = sample(&t);
    let w = Tmp::new();
    for f in CreateFormat::ALL {
        create(&[src.clone()], w.0.path(), create_opts(f, &format!("a.{}", f.id()))).unwrap();
    }
    assert_ne!(tool("/usr/bin/unzip", &["-tq", "a.zip"], w.0.path()), Some(false));
    // macOS의 tar는 libarchive라 zip과 7z도 읽는다.
    for f in ["a.zip", "a.7z", "a.tar", "a.tar.gz", "a.tar.bz2", "a.tar.xz", "a.tar.zst", "a.tar.lz4"] {
        let out = w.dir(&format!("out-{f}"));
        if tool("/usr/bin/tar", &["-xf", &format!("../{f}")], &out) == Some(true) {
            check_same(&src, &out);
        } else {
            // lz4는 시스템 tar가 외부 명령에 맡기므로 없을 수 있다.
            assert!(f.ends_with("lz4") || f.ends_with("zst") || cfg!(not(target_os = "macos")), "{f}");
        }
    }
}

#[test]
fn fr_arc_002_reads_what_other_tools_make() {
    let t = Tmp::new();
    let src = sample(&t);
    std::fs::remove_file(src.join(".DS_Store")).unwrap();
    for (cmd, args, name, format) in [
        ("/usr/bin/zip", &["-qry", "a.zip", "자료"][..], "a.zip", "zip"),
        ("/usr/bin/tar", &["-cf", "a.tar", "--format", "ustar", "자료"], "a.tar", "tar"),
        ("/usr/bin/tar", &["-czf", "a.tgz", "자료"], "a.tgz", "tar.gz"),
        ("/usr/bin/tar", &["-cjf", "a.tbz", "자료"], "a.tbz", "tar.bz2"),
        ("/usr/bin/tar", &["-cJf", "a.txz", "자료"], "a.txz", "tar.xz"),
        ("/usr/bin/tar", &["-cf", "a.7z", "--format", "7zip", "자료"], "a.7z", "7z"),
        ("/usr/bin/tar", &["-cf", "a.cpio", "--format", "newc", "자료"], "a.cpio", "cpio"),
        ("/usr/bin/tar", &["-cf", "b.cpio", "--format", "cpio", "자료"], "b.cpio", "cpio"),
        ("/usr/bin/tar", &["-cf", "a.iso", "--format", "iso9660", "자료"], "a.iso", "iso"),
    ] {
        if tool(cmd, args, t.0.path()) != Some(true) {
            eprintln!("건너뜀: {name}");
            continue;
        }
        let (o, _) = list(&t.path(name), read_opts()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((o.format.as_str(), o.mismatch), (format, false), "{name}");
        let w = Tmp::new();
        let r = extract(&t.path(name), w.0.path()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(r.rejected, [], "{name}");
        // bsdtar는 macOS 메타데이터를 `._` 파일로 넣기도 한다.
        let got: Vec<_> = tree(&w.path("자료")).into_iter().filter(|e| !e.0.contains("._")).collect();
        same(&got, &tree(&src), name);
    }
}

#[test]
fn fr_arc_006_single_streams_use_the_original_name() {
    let t = Tmp::new();
    t.write("보고서.txt", b"hello");
    for (cmd, name, want) in
        [("/usr/bin/gzip", "보고서.txt.gz", "보고서.txt"), ("/usr/bin/bzip2", "보고서.txt.bz2", "보고서.txt")]
    {
        if tool(cmd, &["-kf", "보고서.txt"], t.0.path()) != Some(true) {
            continue;
        }
        // 파일 이름을 바꿔도 gzip은 머리에 적힌 이름으로 풀린다.
        let renamed = if name.ends_with("gz") { "x.gz" } else { name };
        std::fs::rename(t.path(name), t.path(renamed)).unwrap();
        let w = Tmp::new();
        extract(&t.path(renamed), w.0.path()).unwrap();
        assert_eq!(tree(w.0.path()), [(want.to_string(), 'f', b"hello".to_vec())]);
    }
}

#[test]
fn fr_arc_046_aes_password_round_trips() {
    let t = Tmp::new();
    let src = sample(&t);
    for (f, names) in [(CreateFormat::Zip, false), (CreateFormat::SevenZ, false), (CreateFormat::SevenZ, true)] {
        let w = Tmp::new();
        let o = CreateOpts { password: Some(Secret::new("비밀 pw")), encrypt_names: names, ..create_opts(f, "a") };
        create(&[src.clone()], w.0.path(), o).unwrap();
        // 이름 암호화
        let raw = std::fs::read(w.path("a")).unwrap();
        let hidden = !raw.windows(6).any(|b| b == "자료".as_bytes());
        assert_eq!(hidden, f == CreateFormat::SevenZ, "7z는 이름을 UTF-16으로 쓴다");
        match list(&w.path("a"), read_opts()) {
            Ok((o, e)) => {
                assert!(!names && o.encrypted);
                assert!(e.iter().any(|e| e.encrypted));
            }
            Err(e) => assert!(names && e == Failure::PasswordRequired, "{e}"),
        }
        // 틀리면 그 자리에서 다시 묻는다 (FR-ARC-055).
        let mut asked = 0;
        let out = w.dir("out");
        let read = ReadOpts { ask_password: true, passwords: vec![Secret::new("a"), Secret::new("b")], ..read_opts() };
        let r = extract_with(&[w.path("a")], &out, ExtractOpts { read, ..Default::default() }, |q| {
            asked += 1;
            assert_eq!(q, Question::Password { wrong: asked > 1, tried: 2 });
            Answer::Password(Secret::new(if asked == 3 { "비밀 pw" } else { "틀림" }))
        })
        .unwrap();
        assert_eq!((asked, r.password_index), (3, None));
        check_same(&src, &out);
    }
}

#[test]
fn fr_arc_057_saved_passwords_are_tried_in_order() {
    let t = Tmp::new();
    let src = sample(&t);
    for f in [CreateFormat::Zip, CreateFormat::SevenZ] {
        let w = Tmp::new();
        create(&[src.clone()], w.0.path(), CreateOpts { password: Some(Secret::new("p7")), ..create_opts(f, "a") })
            .unwrap();
        let passwords = (0..10).map(|i| Secret::new(format!("p{i}"))).collect();
        let read = ReadOpts { passwords, ..read_opts() };
        let r =
            extract_with(&[w.path("a")], &w.dir("o"), ExtractOpts { read, ..Default::default() }, no_answer).unwrap();
        assert_eq!(r.password_index, Some(7));
        // 비대화형에서 모두 틀리면 바로 실패한다.
        let read = ReadOpts { passwords: vec![Secret::new("x")], ..read_opts() };
        let r = extract_with(&[w.path("a")], &w.dir("p"), ExtractOpts { read, ..Default::default() }, no_answer);
        assert_eq!(r.unwrap_err(), Failure::WrongPassword);
        assert_eq!(extract(&w.path("a"), &w.dir("q")).unwrap_err(), Failure::PasswordRequired);
    }
}

#[test]
fn fr_arc_046_zipcrypto_is_read_only() {
    let t = Tmp::new();
    t.write("a.txt", "내용 ".repeat(1000).as_bytes());
    if tool("/usr/bin/zip", &["-q", "-P", "secret", "a.zip", "a.txt"], t.0.path()) != Some(true) {
        return;
    }
    // 확인 값이 1바이트라 틀린 암호 수백 개 중 몇은 통과한다. 그래도 맞는 암호를 골라야 한다.
    let mut passwords: Vec<_> = (0..600).map(|i| Secret::new(i.to_string())).collect();
    passwords.push(Secret::new("secret"));
    let w = Tmp::new();
    let read = ReadOpts { passwords, ..read_opts() };
    let r =
        extract_with(&[t.path("a.zip")], w.0.path(), ExtractOpts { read, ..Default::default() }, no_answer).unwrap();
    assert_eq!((r.password_index, r.rejected), (Some(600), vec![]));
    assert_eq!(std::fs::read(w.path("a.txt")).unwrap(), std::fs::read(t.path("a.txt")).unwrap());
}

#[test]
fn fr_arc_045_split_volumes_round_trip() {
    let t = Tmp::new();
    let src = sample(&t);
    for f in [CreateFormat::Zip, CreateFormat::SevenZ] {
        let w = Tmp::new();
        let r =
            create(&[src.clone()], w.0.path(), CreateOpts { split_bytes: 1_000_000, ..create_opts(f, "a.x") }).unwrap();
        assert!(r.files.len() >= 4 && r.files[0] == "a.x.001", "{:?}", r.files);
        for (i, n) in r.files.iter().enumerate() {
            let len = std::fs::metadata(w.path(n)).unwrap().len();
            assert!(len == 1_000_000 || (i + 1 == r.files.len() && len <= 1_000_000));
        }
        let parts: Vec<_> = r.files.iter().map(|n| w.path(n)).collect();
        let out = w.dir("out");
        extract_with(&parts, &out, ExtractOpts { read: read_opts(), ..Default::default() }, no_answer).unwrap();
        check_same(&src, &out);
        // 한 조각에 들어가면 나누지 않는다.
        let r = create(&[src.clone()], &w.dir("one"), CreateOpts { split_bytes: 1 << 30, ..create_opts(f, "a.x") })
            .unwrap();
        assert_eq!(r.files, ["a.x"]);
    }
}

#[test]
fn fr_arc_007_standard_zip_split_is_read() {
    let t = Tmp::new();
    let src = sample(&t);
    std::fs::remove_file(src.join(".DS_Store")).unwrap();
    if tool("/usr/bin/zip", &["-qry", "-s", "1m", "a.zip", "자료"], t.0.path()) != Some(true) {
        return;
    }
    let mut parts: Vec<_> = (1..100).map(|i| t.path(&format!("a.z{i:02}"))).filter(|p| p.exists()).collect();
    assert!(parts.len() >= 2);
    parts.push(t.path("a.zip"));
    let w = Tmp::new();
    let r =
        extract_with(&parts, w.0.path(), ExtractOpts { read: read_opts(), ..Default::default() }, no_answer).unwrap();
    assert_eq!(r.rejected, []);
    same(&tree(&w.path("자료")), &tree(&src), "");
}

#[test]
fn fr_arc_028_names_are_nfc_with_utf8_flag() {
    let t = Tmp::new();
    let nfd: String = "한글 폴더".nfd().collect();
    t.write(&format!("{nfd}/{}", "파일.txt".nfd().collect::<String>()), b"x");
    let w = Tmp::new();
    create(&[t.path(&nfd)], w.0.path(), create_opts(CreateFormat::Zip, "a.zip")).unwrap();
    let raw = std::fs::read(w.path("a.zip")).unwrap();
    let find = |s: &str| raw.windows(s.len()).any(|b| b == s.as_bytes());
    assert!(find("한글 폴더/파일.txt") && !find(&nfd));
    // 모든 머리의 11번 비트
    for i in 0..raw.len() - 10 {
        if raw[i..].starts_with(b"PK\x01\x02") {
            assert_ne!(raw[i + 9] & 8, 0);
        }
    }
    let (o, _) = list(&w.path("a.zip"), read_opts()).unwrap();
    assert!(!o.encoding.undeclared);
}

#[test]
fn fr_arc_050_unreadable_sources_are_skipped() {
    let t = Tmp::new();
    t.write("d/ok.txt", b"ok");
    let bad = t.write("d/막힘.txt", b"secret");
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&bad).is_ok() {
        return; // root로 돌면 막을 수 없다.
    }
    for f in CreateFormat::ALL {
        let w = Tmp::new();
        let r = create(&[t.path("d")], w.0.path(), create_opts(f, "a")).unwrap();
        assert_eq!(r.rejected, [Problem { name: "d/막힘.txt".into(), reason: Reason::Unreadable }], "{f:?}");
        extract(&w.path("a"), &w.dir("o")).unwrap();
        assert_eq!(paths(&w.path("o")), ["d", "d/ok.txt"], "{f:?}");
    }
}

#[test]
fn fr_arc_049_symlinks_are_kept_or_followed() {
    let t = Tmp::new();
    t.write("d/a.txt", b"data");
    symlink("a.txt", t.path("d/l")).unwrap();
    for f in [CreateFormat::Zip, CreateFormat::SevenZ, CreateFormat::Tar] {
        for follow in [false, true] {
            let w = Tmp::new();
            create(&[t.path("d")], w.0.path(), CreateOpts { follow_symlinks: follow, ..create_opts(f, "a") }).unwrap();
            extract(&w.path("a"), &w.dir("o")).unwrap();
            let l = tree(&w.path("o")).into_iter().find(|e| e.0 == "d/l").unwrap();
            let want = if follow { ('f', b"data".to_vec()) } else { ('l', b"a.txt".to_vec()) };
            assert_eq!((l.1, l.2), want, "{f:?} {follow}");
        }
    }
}

#[test]
fn fr_arc_044_compressed_kinds_are_stored() {
    let t = Tmp::new();
    let body = vec![7u8; 100_000];
    t.write("d/a.jpg", &body);
    t.write("d/a.dat", &body);
    for (store, small) in [(true, false), (false, true)] {
        let w = Tmp::new();
        let o = CreateOpts { store_compressed: store, ..create_opts(CreateFormat::Zip, "a.zip") };
        create(&[t.path("d")], w.0.path(), o).unwrap();
        let (_, e) = list(&w.path("a.zip"), read_opts()).unwrap();
        let packed = |n: &str| e.iter().find(|e| e.path == n).unwrap().packed.unwrap();
        assert!(packed("d/a.dat") < 1000);
        assert_eq!(packed("d/a.jpg") < 1000, small);
    }
}

#[test]
fn fr_arc_043_thread_count_does_not_change_the_contents() {
    let t = Tmp::new();
    let src = sample(&t);
    for threads in [1, 8] {
        let w = Tmp::new();
        create(&[src.clone()], w.0.path(), CreateOpts { threads, ..create_opts(CreateFormat::Zip, "a.zip") }).unwrap();
        extract(&w.path("a.zip"), &w.dir("o")).unwrap();
        check_same(&src, &w.path("o"));
    }
}

#[test]
fn fr_arc_017_times_and_exec_bits_come_back_but_not_owners() {
    let t = Tmp::new();
    let src = sample(&t);
    for f in [CreateFormat::Zip, CreateFormat::SevenZ, CreateFormat::TarZst] {
        let work = Tmp::new();
        let name = format!("a.{}", f.id());
        create(&[src.clone()], work.0.path(), create_opts(f, &name)).unwrap();
        extract(&work.path(&name), &work.dir("out")).unwrap();
        check_same(&src, &work.path("out"));
    }
    // 다른 사용자의 것으로 적힌 항목도 지금 사용자의 것이 된다.
    use std::os::unix::fs::MetadataExt;
    let mut b = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_ustar();
    h.set_size(1);
    h.set_mode(0o640);
    h.set_uid(0);
    h.set_gid(0);
    b.append_data(&mut h, "root.txt", &b"x"[..]).unwrap();
    let z = t.write("owner.tar", &b.into_inner().unwrap());
    extract(&z, &t.dir("owner")).unwrap();
    let (got, mine) = (std::fs::metadata(t.path("owner/root.txt")).unwrap(), std::fs::metadata(t.0.path()).unwrap());
    assert_eq!(got.uid(), mine.uid());
}

#[test]
fn fr_arc_047_solid_can_be_turned_off() {
    let t = Tmp::new();
    // 비슷한 파일 여럿은 솔리드로 묶으면 훨씬 작다.
    let base: Vec<u8> = (0..60_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    for i in 0..8u8 {
        let mut b = base.clone();
        b[0] = i;
        t.write(&format!("묶음/{i}.bin"), &b);
    }
    let size = |solid| {
        let name = format!("{solid}.7z");
        let o = CreateOpts { solid, ..create_opts(CreateFormat::SevenZ, &name) };
        create(&[t.path("묶음")], t.0.path(), o).unwrap();
        let (opened, _) = list(&t.path(&name), read_opts()).unwrap();
        assert_eq!(opened.solid, solid);
        std::fs::metadata(t.path(&name)).unwrap().len()
    };
    assert!(size(true) * 2 < size(false));
}
