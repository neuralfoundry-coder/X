//! 해제만 하는 형식, 이름 인코딩, 탐색과 미리보기, 복구. 표본은 손으로 만든다.
// 워커를 유닉스 소켓과 스레드로 흉내 낸다. Windows의 종단 시험은 `bins/x-worker/tests/windows.rs`.
#![cfg(unix)]
#![allow(clippy::cloned_ref_to_slice_refs)]

mod common;

use std::io::{Cursor, Write};
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Command;

use common::*;
use x_ipc::archive::*;

fn cp949(s: &str) -> Vec<u8> {
    encoding_rs::EUC_KR.encode(s).0.into_owned()
}

fn unpack(name: &str, bytes: &[u8]) -> (Report, Vec<(String, char, Vec<u8>)>) {
    let t = Tmp::new();
    let r = extract(&t.write(name, bytes), &t.dir("o")).unwrap_or_else(|e| panic!("{name}: {e}"));
    let got = tree(&t.path("o"));
    (r, got)
}

fn file(name: &str, body: &[u8]) -> (String, char, Vec<u8>) {
    (name.into(), 'f', body.to_vec())
}

fn vint(mut n: u64) -> Vec<u8> {
    let mut v = Vec::new();
    while n > 0x7f {
        v.push(n as u8 | 0x80);
        n >>= 7;
    }
    v.push(n as u8);
    v
}

fn rar5(files: &[(&str, &[u8])]) -> Vec<u8> {
    let block = |body: Vec<u8>| {
        let mut b = vint(body.len() as u64);
        b.extend(body);
        let mut v = crc32fast::hash(&b).to_le_bytes().to_vec();
        v.extend(b);
        v
    };
    let mut v = b"Rar!\x1a\x07\x01\x00".to_vec();
    v.extend(block(vec![1, 0, 0]));
    for (name, body) in files {
        let mut h = vec![2, 2];
        h.extend(vint(body.len() as u64));
        h.extend([6]);
        h.extend(vint(body.len() as u64));
        h.extend(vint(0o100755));
        h.extend(1_700_000_000u32.to_le_bytes());
        h.extend(crc32fast::hash(body).to_le_bytes());
        h.extend([0, 1]);
        h.extend(vint(name.len() as u64));
        h.extend(name.as_bytes());
        v.extend(block(h));
        v.extend(*body);
    }
    v.extend(block(vec![5, 0, 0]));
    v
}

fn rar4(files: &[(&[u8], &[u8])]) -> Vec<u8> {
    let block = |ty: u8, flags: u16, rest: &[u8]| {
        let mut b = vec![ty];
        b.extend(flags.to_le_bytes());
        b.extend((7 + rest.len() as u16).to_le_bytes());
        b.extend(rest);
        let mut v = (crc32fast::hash(&b) as u16).to_le_bytes().to_vec();
        v.extend(b);
        v
    };
    let mut v = b"Rar!\x1a\x07\x00".to_vec();
    v.extend(block(0x73, 0, &[0; 6]));
    for (name, body) in files {
        let mut h = Vec::new();
        h.extend((body.len() as u32).to_le_bytes());
        h.extend((body.len() as u32).to_le_bytes());
        h.push(2);
        h.extend(crc32fast::hash(body).to_le_bytes());
        h.extend([0, 0, 0x21, 0x5a, 29, 0x30]);
        h.extend((name.len() as u16).to_le_bytes());
        h.extend(0x20u32.to_le_bytes());
        h.extend(*name);
        v.extend(block(0x74, 0x8000, &h));
        v.extend(*body);
    }
    v.extend(block(0x7b, 0x4000, &[]));
    v
}

#[test]
fn fr_arc_003_rar_stored_files() {
    let (r, got) = unpack("a.rar", &rar5(&[("폴더/글.txt", b"rar5"), ("../evil", b"x")]));
    assert_eq!(got, [("폴더".into(), 'd', vec![]), file("폴더/글.txt", b"rar5")]);
    assert_eq!(r.rejected, [Problem { name: "../evil".into(), reason: Reason::PathTraversal }]);
    // 유니코드 이름이 없는 RAR v4는 인코딩을 추정한다 (FR-ARC-026).
    let names = [cp949("회의록 자료.txt"), cp949("최종 보고서.hwp")];
    let (_, got) = unpack("a.rar", &rar4(&[(&names[0], b"4"), (&names[1], b"44")]));
    assert_eq!(got, [file("최종 보고서.hwp", b"44"), file("회의록 자료.txt", b"4")]);
    // 손상
    let mut bad = rar5(&[("a", b"hello")]);
    let at = bad.windows(5).position(|w| w == b"hello").unwrap();
    bad[at] = b'j';
    let (r, got) = unpack("a.rar", &bad);
    assert_eq!((r.rejected[0].reason, got), (Reason::Checksum, vec![]));
}

fn alz(files: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut v = b"ALZ\x01\x0a\0\0\0".to_vec();
    for (name, body) in files {
        v.extend(b"BLZ\x01");
        v.extend((name.len() as u16).to_le_bytes());
        v.push(0x20);
        v.extend([0, 0, 0x21, 0x5a, 0x40, 0]);
        v.extend([0, 0]);
        v.extend(crc32fast::hash(body).to_le_bytes());
        v.extend((body.len() as u32).to_le_bytes());
        v.extend((body.len() as u32).to_le_bytes());
        v.extend(*name);
        v.extend(*body);
    }
    v.extend(b"CLZ\x01");
    v.extend([0; 12]);
    v.extend(b"CLZ\x02");
    v
}

#[test]
fn fr_arc_003_alz() {
    let n = cp949("자료\\보고서.txt");
    let (r, got) = unpack("a.alz", &alz(&[(&n, b"alz body"), (b"b.txt", b"2")]));
    assert_eq!(r.rejected, []);
    assert_eq!(got, [file("b.txt", b"2"), ("자료".into(), 'd', vec![]), file("자료/보고서.txt", b"alz body")]);
    let (r, got) = unpack("a.alz", &alz(&[(b"..\\..\\evil", b"x")]));
    assert_eq!((r.rejected.len(), got.len()), (1, 0));
}

#[test]
fn fr_arc_004_cab_folders_are_read_once_in_order() {
    let mut b = cab::CabinetBuilder::new();
    let big: Vec<u8> = (0..200_000u32).flat_map(|i| (i / 7).to_le_bytes()).collect();
    {
        let f = b.add_folder(cab::CompressionType::MsZip);
        for i in 0..50 {
            f.add_file(format!("d\\{i:02}.txt"));
        }
        f.add_file("big.bin");
    }
    b.add_folder(cab::CompressionType::None).add_file("plain.txt");
    let mut w = b.build(Cursor::new(Vec::new())).unwrap();
    while let Some(mut f) = w.next_file().unwrap() {
        let name = f.file_name().to_string();
        f.write_all(if name == "big.bin" { &big } else { name.as_bytes() }).unwrap();
    }
    let bytes = w.finish().unwrap().into_inner();
    let (r, got) = unpack("a.cab", &bytes);
    assert_eq!((r.entries, r.rejected), (52, vec![]));
    assert!(got.contains(&file("d/07.txt", b"d\\07.txt")) && got.contains(&file("plain.txt", b"plain.txt")));
    assert!(got.iter().any(|e| e.0 == "big.bin" && e.2 == big));
}

fn crc16(b: &[u8]) -> u16 {
    b.iter().fold(0, |c, b| (0..8).fold(c ^ *b as u16, |c, _| if c & 1 != 0 { c >> 1 ^ 0xa001 } else { c >> 1 }))
}

#[test]
fn fr_arc_004_lzh() {
    let mut v = Vec::new();
    let names = [cp949("사진\\가족 여행.txt"), cp949("새 문서.txt")];
    for n in &names {
        let body = b"lzh";
        let mut h = b"-lh0-".to_vec();
        h.extend([3u32.to_le_bytes(), 3u32.to_le_bytes()].concat());
        h.extend([0, 0, 0x21, 0x5a, 0x20, 0, n.len() as u8]);
        h.extend(n);
        h.extend(crc16(body).to_le_bytes());
        v.push(h.len() as u8);
        v.push(h.iter().fold(0u8, |a, b| a.wrapping_add(*b)));
        v.extend(h);
        v.extend(body);
    }
    v.push(0);
    let (r, got) = unpack("a.lzh", &v);
    assert_eq!(r.rejected, []);
    assert_eq!(got, [("사진".into(), 'd', vec![]), file("사진/가족 여행.txt", b"lzh"), file("새 문서.txt", b"lzh")]);
}

#[test]
fn fr_arc_004_arj() {
    let header = |body: Vec<u8>| {
        let mut v = vec![0x60, 0xea];
        v.extend((body.len() as u16).to_le_bytes());
        v.extend(&body);
        v.extend(crc32fast::hash(&body).to_le_bytes());
        v.extend([0, 0]);
        v
    };
    let entry = |ty: u8, method: u8, name: &[u8], body: &[u8]| {
        let mut h = vec![30, 11, 1, 0, 0, method, ty, 0, 0, 0, 0x21, 0x5a];
        h.extend((body.len() as u32).to_le_bytes());
        h.extend((body.len() as u32).to_le_bytes());
        h.extend(crc32fast::hash(body).to_le_bytes());
        h.extend([0; 6]);
        h.extend(name);
        h.extend([0, 0]);
        header(h)
    };
    let mut v = entry(2, 0, b"a.arj", b"");
    for (m, n) in [(0, &b"d/a.txt"[..]), (4, b"b.txt")] {
        v.extend(entry(0, m, n, b"arj"));
        v.extend(b"arj");
    }
    v.extend([0x60, 0xea, 0, 0]);
    let (r, got) = unpack("a.arj", &v);
    assert_eq!(got, [("d".into(), 'd', vec![]), file("d/a.txt", b"arj")]);
    assert_eq!(r.rejected, [Problem { name: "b.txt".into(), reason: Reason::Unsupported }]);
}

fn newc(files: &[(&str, u32, u32, u32, &[u8])]) -> Vec<u8> {
    let mut v = Vec::new();
    for (name, ino, mode, nlink, body) in files.iter().chain(&[("TRAILER!!!", 0, 0, 1, &b""[..])]) {
        let f = [*ino, *mode, 0, 0, *nlink, 1_700_000_000, body.len() as u32, 0, 0, 0, 0, name.len() as u32 + 1, 0];
        v.extend(b"070701");
        f.iter().for_each(|n| v.extend(format!("{n:08X}").bytes()));
        v.extend(name.bytes());
        v.push(0);
        v.resize(v.len().next_multiple_of(4), 0);
        v.extend(*body);
        v.resize(v.len().next_multiple_of(4), 0);
    }
    v
}

#[test]
fn fr_arc_004_cpio_links_and_rpm() {
    let c = newc(&[
        ("./usr", 1, 0o040755, 2, b""),
        ("./usr/hard", 2, 0o100644, 2, b""),
        ("./usr/file", 2, 0o100644, 2, b"data"),
        ("./usr/link", 3, 0o120777, 1, b"file"),
        ("./dev", 4, 0o020666, 1, b""),
    ]);
    let want = [
        ("usr".into(), 'd', vec![]),
        file("usr/file", b"data"),
        file("usr/hard", b"data"),
        ("usr/link".into(), 'l', b"file".to_vec()),
    ];
    let (r, got) = unpack("a.cpio", &c);
    assert_eq!(got, want);
    assert_eq!(r.rejected, [Problem { name: "./dev".into(), reason: Reason::SpecialFile }]);

    let header = |n: u32| {
        let mut h = b"\x8e\xad\xe8\x01\0\0\0\0".to_vec();
        h.extend(n.to_be_bytes());
        h.extend(5u32.to_be_bytes());
        h.resize(16 + n as usize * 16 + 5, 7);
        h
    };
    let mut v = b"\xed\xab\xee\xdb".to_vec();
    v.resize(96, 0);
    v.extend(header(2));
    v.resize(v.len().next_multiple_of(8), 0);
    v.extend(header(3));
    let mut z = flate2::write::GzEncoder::new(v, flate2::Compression::fast());
    z.write_all(&c).unwrap();
    let (_, got) = unpack("a.rpm", &z.finish().unwrap());
    assert_eq!(got, want);
}

#[test]
fn fr_arc_004_deb_takes_the_data_member() {
    let mut b = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
    let mut h = tar::Header::new_gnu();
    h.set_size(3);
    h.set_mode(0o644);
    b.append_data(&mut h, "./usr/bin/tool", &b"bin"[..]).unwrap();
    let data = b.into_inner().unwrap().finish().unwrap();
    let mut v = b"!<arch>\n".to_vec();
    for (n, body) in [("debian-binary", &b"2.0\n"[..]), ("control.tar.gz", b"odd"), ("data.tar.gz", &data)] {
        v.extend(format!("{n:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 1_700_000_000, 0, 0, "100644", body.len()).bytes());
        v.extend(body);
        v.resize(v.len().next_multiple_of(2), b'\n');
    }
    let t = Tmp::new();
    let p = t.write("a.deb", &v);
    assert_eq!(list(&p, read_opts()).unwrap().0.format, "deb");
    let (_, got) = unpack("a.deb", &v);
    assert_eq!(got.last().unwrap(), &file("usr/bin/tool", b"bin"));
}

/// 마운트하지 않고 이미지를 만드는 명령만 쓴다.
#[cfg(target_os = "macos")]
#[test]
fn fr_arc_004_005_iso_and_dmg_made_by_the_system() {
    let t = Tmp::new();
    t.write("자료/긴 이름의 문서 파일.txt", "본문".repeat(5000).as_bytes());
    t.write("자료/하위/b.txt", b"b");
    let run = |args: &[&str]| Command::new("/usr/bin/hdiutil").args(args).current_dir(t.0.path()).output().unwrap();
    for (args, name, format) in [
        (&["makehybrid", "-quiet", "-iso", "-joliet", "-o", "a.iso", "자료"][..], "a.iso", "iso"),
        (&["makehybrid", "-quiet", "-hfs", "-o", "raw.dmg", "자료"], "raw.dmg", ""),
        (&["convert", "-quiet", "raw.dmg", "-format", "UDZO", "-o", "a.dmg"], "a.dmg", "dmg"),
        (&["convert", "-quiet", "raw.dmg", "-format", "UDBZ", "-o", "b.dmg"], "b.dmg", "dmg"),
    ] {
        let o = run(args);
        assert!(o.status.success(), "{args:?} {}", String::from_utf8_lossy(&o.stderr));
        if format.is_empty() {
            continue;
        }
        assert_eq!(list(&t.path(name), read_opts()).unwrap().0.format, format);
        let w = Tmp::new();
        let r = extract(&t.path(name), w.0.path()).unwrap_or_else(|e| panic!("{name}: {e}"));
        let got = tree(w.0.path());
        let find = |n: &str| got.iter().find(|e| e.0.ends_with(n)).map(|e| e.2.clone());
        assert_eq!(find("하위/b.txt"), Some(b"b".to_vec()), "{name} {:?} {:?}", paths(w.0.path()), r.rejected);
        assert_eq!(find("긴 이름의 문서 파일.txt"), Some("본문".repeat(5000).into_bytes()), "{name}");
    }
}

fn korean_zip() -> Vec<u8> {
    ["회의 자료/발표자료 최종.pptx", "회의 자료/예산안.xlsx", "회의 자료/참석자 명단.txt"]
        .iter()
        .fold(RawZip::new(), |z, n| z.file(&cp949(n), n.as_bytes()))
        .build()
}

#[test]
fn fr_arc_020_022_declared_names_are_kept() {
    let (_, got) = unpack("a.zip", &korean_zip());
    assert_eq!(got.len(), 4);
    assert_eq!(got[1].0, "회의 자료/발표자료 최종.pptx");
    // UTF-8 플래그가 있는 항목과 없는 항목이 섞였다.
    let n = [cp949("회의록 최종본.txt"), cp949("거래처 목록.txt")];
    let z = RawZip::new()
        .file(&n[0], b"1")
        .file(&n[1], b"2")
        .add(ZipEntry { flags: 0x800, ..ZipEntry::new("写真.txt".as_bytes(), b"3") });
    let (_, got) = unpack("a.zip", &z.build());
    let names: Vec<_> = got.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(names, ["写真.txt", "거래처 목록.txt", "회의록 최종본.txt"]);
    // 유니코드 경로 추가 필드: CRC가 맞을 때만 쓴다.
    let field = |crc: u32| {
        let mut x = vec![0x75, 0x70];
        x.extend((5 + "새 이름.txt".len() as u16).to_le_bytes());
        x.push(1);
        x.extend(crc.to_le_bytes());
        x.extend("새 이름.txt".bytes());
        x
    };
    let ok = field(crc32fast::hash(b"old.txt"));
    let z = RawZip::new()
        .add(ZipEntry { extra: ok, ..ZipEntry::new(b"old.txt", b"") })
        .add(ZipEntry { extra: field(1), ..ZipEntry::new(b"stale.txt", b"") });
    let (_, got) = unpack("a.zip", &z.build());
    assert_eq!(got.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["stale.txt", "새 이름.txt"]);
}

#[test]
fn fr_arc_023_024_encoding_can_be_changed_before_writing() {
    let t = Tmp::new();
    let sjis = |s: &str| encoding_rs::SHIFT_JIS.encode(s).0.into_owned();
    let src = t.write("a.zip", &RawZip::new().file(&sjis("桜花.txt"), b"x").build());
    let o = ExtractOpts { read: read_opts(), ..Default::default() };
    let mut h = Host::start(JobKind::Extract(o), &[src.clone()], Some(&t.dir("o")));
    let (o, _) = h.listing().unwrap();
    assert!(o.encoding.ambiguous && o.encoding.undeclared);
    let sj = o.encoding.candidates.iter().find(|c| c.encoding == "shift-jis").unwrap();
    assert_eq!(sj.samples, ["桜花.txt"]);
    // 고를 때까지 아무것도 쓰지 않는다.
    assert!(paths(&t.path("o")).is_empty());
    h.tx.send(&ToWorker::Reencode("shift-jis".into())).unwrap();
    let (o, e) = h.listing().unwrap();
    assert_eq!(
        (o.encoding.encoding.as_str(), o.encoding.ambiguous, e[0].path.as_str()),
        ("shift-jis", false, "桜花.txt")
    );
    h.tx.send(&ToWorker::Proceed { skip: vec![] }).unwrap();
    h.finish(no_answer).unwrap();
    assert_eq!(paths(&t.path("o")), ["桜花.txt"]);
    // 기억한 인코딩을 주면 처음부터 그것으로 읽는다 (FR-ARC-025).
    let (o, e) = list(&src, ReadOpts { encoding: Some("shift-jis".into()), ..read_opts() }).unwrap();
    assert_eq!((o.encoding.ambiguous, e[0].path.as_str()), (false, "桜花.txt"));
}

#[test]
fn fr_arc_001_signature_beats_extension() {
    let t = Tmp::new();
    let src = t.write("a.rar", &korean_zip());
    let (o, _) = list(&src, read_opts()).unwrap();
    assert_eq!((o.format.as_str(), o.mismatch), ("zip", true));
    let src = t.write("책.epub", &korean_zip());
    assert!(!list(&src, read_opts()).unwrap().0.mismatch);
}

#[test]
fn fr_arc_030_035_listing_streams_in_batches() {
    let t = Tmp::new();
    let z = (0..4500).fold(RawZip::new(), |z, i| z.file(format!("d/{i}.txt").as_bytes(), b"12345"));
    let mut h = Host::start(JobKind::Browse(read_opts()), &[t.write("a.zip", &z.build())], None);
    let FromWorker::Opened(o) = h.recv() else { panic!() };
    assert_eq!((o.entries, o.total_bytes, o.top), (4500, 22500, vec!["d".to_string()]));
    let mut sizes = vec![];
    loop {
        let FromWorker::Entries { items, last } = h.recv() else { panic!() };
        sizes.push(items.len());
        assert!(items.iter().all(|e| e.size == Some(5) && e.packed == Some(5) && e.mtime.is_some() && !e.encrypted));
        if last {
            break;
        }
    }
    assert_eq!(sizes, [2000, 2000, 500]);
}

#[test]
fn fr_arc_032_078_previews() {
    let png = {
        let mut b = Cursor::new(Vec::new());
        image::RgbImage::from_fn(300, 200, |x, _| image::Rgb([x as u8, 0, 0]))
            .write_to(&mut b, image::ImageFormat::Png)
            .unwrap();
        b.into_inner()
    };
    let long = "긴 글\n".repeat(200_000);
    let korean = cp949("안녕하세요. 회의 자료를 보냅니다.\n감사합니다.");
    let entries: &[(&[u8], &[u8])] = &[
        (b"a.txt", "글".as_bytes()),
        (b"b.png", &png),
        (b"c.sh", b"echo"),
        (b"d.txt", b"MZ\x90\0fake"),
        (b"e.png", b"not an image"),
        (b"f.dat", b"\0\x01\x02"),
        (b"g.log", long.as_bytes()),
        (b"h.txt", &korean),
        (b"X.app/Contents/Info.txt", b"x"),
        (b"i.pkg", b"xar!"),
    ];
    let z = entries.iter().fold(RawZip::new(), |z, (n, b)| z.file(n, b));
    let t = Tmp::new();
    let mut h = Host::start(JobKind::Browse(read_opts()), &[t.write("a.zip", &z.build())], None);
    h.listing().unwrap();
    let mut show = |i: u32, max: u64| {
        h.tx.send(&ToWorker::Preview { index: i, max_bytes: max, max_pixels: 100 }).unwrap();
        let FromWorker::Preview { index, data } = h.recv() else { panic!() };
        assert_eq!(index, i);
        data
    };
    let big = 100 << 20;
    assert!(matches!(show(0, big), PreviewData::Text { text, truncated: false } if text == "글"));
    let PreviewData::Image { width, height, rgba } = show(1, big) else { panic!() };
    assert!(width == 100 && height <= 67 && rgba.len() as u32 == width * height * 4);
    assert!(
        matches!(show(6, big), PreviewData::Text { truncated: true, text } if text.starts_with("긴 글\n") && text.ends_with('\n'))
    );
    assert!(matches!(show(7, big), PreviewData::Text { text, .. } if text.starts_with("안녕하세요. 회의")));
    let why = |d| if let PreviewData::Unavailable(r) = d { r } else { panic!("{d:?}") };
    for (i, r) in [
        (2, PreviewReason::Executable),
        (3, PreviewReason::Executable),
        (4, PreviewReason::Unreadable),
        (5, PreviewReason::NotPreviewable),
        (8, PreviewReason::Executable),
        (9, PreviewReason::Executable),
        (99, PreviewReason::NotPreviewable),
    ] {
        assert_eq!(why(show(i, big)), r, "{i}");
    }
    assert_eq!(why(show(1, 10)), PreviewReason::TooLarge);
}

#[test]
fn fr_arc_086_repair_rebuilds_the_directory() {
    let t = Tmp::new();
    t.write("d/1.txt", &b"one ".repeat(1000));
    t.write("d/2.txt", b"two");
    t.write("d/3.txt", &b"three ".repeat(1000));
    create(&[t.path("d")], t.0.path(), create_opts(CreateFormat::Zip, "a.zip")).unwrap();
    let mut bytes = std::fs::read(t.path("a.zip")).unwrap();
    // 중앙 디렉터리를 잘라 내고 두 번째 파일의 내용을 망가뜨린다.
    let dir = bytes.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    bytes.truncate(dir + 10);
    let at = bytes.windows(3).position(|w| w == b"two").unwrap();
    bytes[at] = b'X';
    let src = t.write("broken.zip", &bytes);
    assert!(extract(&src, &t.dir("no")).is_err());
    let out: PathBuf = t.dir("fixed");
    let r = Host::start(JobKind::Repair(read_opts(), "ok.zip".into()), &[src], Some(&out)).finish(no_answer).unwrap();
    assert_eq!(r.rejected, [Problem { name: "d/2.txt".into(), reason: Reason::Checksum }]);
    assert_eq!((r.entries, r.files), (3, vec!["ok.zip".to_string()]));
    extract(&out.join("ok.zip"), &t.dir("o")).unwrap();
    assert_eq!(paths(&t.path("o")), ["d", "d/1.txt", "d/3.txt"]);
    assert_eq!(std::fs::read(t.path("o/d/3.txt")).unwrap(), std::fs::read(t.path("d/3.txt")).unwrap());
}

#[test]
fn fr_arc_033_only_selected_entries_are_written() {
    let t = Tmp::new();
    for n in ["d/a/1.txt", "d/a/2.txt", "d/b.txt"] {
        t.write(n, n.as_bytes());
    }
    for f in [CreateFormat::Zip, CreateFormat::SevenZ, CreateFormat::TarXz] {
        let w = Tmp::new();
        create(&[t.path("d")], w.0.path(), create_opts(f, "a")).unwrap();
        let o = ExtractOpts { read: read_opts(), select: Some(vec!["d/a".into()]), ..Default::default() };
        let r = extract_with(&[w.path("a")], &w.dir("o"), o, no_answer).unwrap();
        assert_eq!(paths(&w.path("o")), ["a", "a/1.txt", "a/2.txt"], "{f:?}");
        assert_eq!(r.entries, 3);
    }
}

#[test]
fn fr_arc_026_zip_comments_use_the_same_encoding() {
    let names = [cp949("회의록 최종본.txt"), cp949("거래처 목록.txt")];
    let mut z = RawZip::new().file(&names[0], b"1").file(&names[1], b"2").build();
    let comment = cp949("작성자: 총무팀");
    let n = z.len();
    z[n - 2..].copy_from_slice(&(comment.len() as u16).to_le_bytes());
    z.extend(&comment);
    let t = Tmp::new();
    let (opened, _) = list(&t.write("a.zip", &z), read_opts()).unwrap();
    assert_eq!((opened.encoding.encoding.as_str(), opened.comment.as_str()), ("cp949", "작성자: 총무팀"));
}
