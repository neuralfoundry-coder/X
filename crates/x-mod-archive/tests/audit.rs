//! 독립 감사에서 나온 결함의 회귀 시험 (2026-12-26). 파일은 모두 임시 폴더 안에 있고 휴지통은 가짜 PAL이다.
#![cfg(unix)]

#[path = "../../x-archive/tests/common/mod.rs"]
mod common;
mod rig;

use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use common::{RawZip, Tmp, paths};
use rig::*;
use serde_json::json;
use unicode_normalization::UnicodeNormalization;
use x_core::{ArgValue, Invocation, Origin};
use x_ipc::archive::*;
use x_mod_archive::memory::{ArchiveMemory, SavedPassword, Volatile, passwords, save_passwords};

fn zip(files: &[(&str, &str)]) -> Vec<u8> {
    files.iter().fold(RawZip::new(), |z, (n, b)| z.file(n.as_bytes(), b.as_bytes())).build()
}

fn with(id: &str, p: &Path, o: Origin, args: &[(&str, ArgValue)]) -> Invocation {
    args.iter().fold(inv(id, &[p], o), |i, (k, v)| i.with_arg(k, v.clone()))
}

fn s(v: &str) -> ArgValue {
    ArgValue::Str(v.into())
}

fn locked(t: &Tmp, name: &str, pw: &str) -> PathBuf {
    let src = t.write("src/비밀.txt", b"secret");
    let o = CreateOpts { password: Some(Secret::new(pw)), ..common::create_opts(CreateFormat::Zip, name) };
    common::create(&[src], &t.dir("box"), o).unwrap();
    t.path("box").join(name)
}

fn saved(r: &Rig, list: &[&str]) {
    let list: Vec<_> = list
        .iter()
        .enumerate()
        .map(|(i, p)| SavedPassword { label: p.to_string(), password: Secret::new(*p), last_used: 10_000 - i as i64 })
        .collect();
    save_passwords(&r.fake, &list).unwrap();
}

/// B1. 푼 파일이 원본을 덮어쓰지 않는다. 이름이 다르게 적혀 있어도, 링크를 거쳐도 같다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_014_the_source_is_never_overwritten() {
    let nfc = "\u{ac00}\u{b098}.zip";
    let nfd: String = nfc.nfd().collect();
    // (연 이름, 압축 파일 안의 이름)
    for (open, inner) in [("a.zip", "a.zip"), ("a.zip", "A.ZIP"), (nfd.as_str(), nfc)] {
        let (t, r) = (Tmp::new(), Rig::new().await);
        let body = zip(&[(inner, "inner")]);
        let z = t.write(open, &body);
        let ino = z.metadata().unwrap().ino();
        let args = [("conflict", s("overwrite"))];
        r.handle(with("archive.extract.smart", &z, Origin::Cli, &args)).await.unwrap();
        assert_eq!(std::fs::read(&z).unwrap(), body, "{open} {inner}: 원본이 바뀌었다");
        assert_eq!(z.metadata().unwrap().ino(), ino);
        // 둘 다 남고, 원본 삭제를 켜면 휴지통에는 원본이 간다.
        let args = [("conflict", s("overwrite")), ("delete_source", true_())];
        r.handle(with("archive.extract.smart", &z, Origin::Cli, &args)).await.unwrap();
        assert_eq!(r.trashed(), [z.to_str().unwrap()]);
        assert!(!z.exists());
        let left = paths(t.0.path());
        assert!(!left.is_empty());
        for p in left {
            assert_eq!(std::fs::read(t.path(&p)).unwrap(), b"inner", "{p}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_014_links_to_the_source_and_its_parts_are_kept() {
    let args = [("conflict", s("overwrite"))];
    // 하드 링크: 압축 파일 안의 이름이 원본의 다른 이름이다.
    let (t, r) = (Tmp::new(), Rig::new().await);
    let body = zip(&[("other.zip", "inner")]);
    let z = t.write("a.zip", &body);
    std::fs::hard_link(&z, t.path("other.zip")).unwrap();
    r.handle(with("archive.extract.smart", &z, Origin::Cli, &args)).await.unwrap();
    assert_eq!(std::fs::read(t.path("other.zip")).unwrap(), body);
    assert_eq!(std::fs::read(t.path("other 2.zip")).unwrap(), b"inner");
    // 심볼릭 링크로 열었고, 안의 이름이 진짜 원본의 이름이다.
    let t = Tmp::new();
    let body = zip(&[("real.zip", "inner")]);
    let real = t.write("real.zip", &body);
    symlink(&real, t.path("link.zip")).unwrap();
    r.handle(with("archive.extract.smart", &t.path("link.zip"), Origin::Cli, &args)).await.unwrap();
    assert_eq!(std::fs::read(&real).unwrap(), body);
    // 분할 조각도 원본이다.
    let t = Tmp::new();
    let body = zip(&[("p.zip.002", "inner")]);
    let (x, y) = body.split_at(30);
    let first = t.write("p.zip.001", x);
    t.write("p.zip.002", y);
    r.handle(with("archive.extract.smart", &first, Origin::Cli, &args)).await.unwrap();
    assert_eq!(std::fs::read(t.path("p.zip.002")).unwrap(), y);
}

/// B1. 푸는 사이에 다른 파일이 원본 자리에 놓이면 그것을 지우지 않는다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_014_a_replaced_source_is_not_deleted() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("in/z.zip", &zip(&[("a", "new")]));
    t.write("in/a", b"old");
    let at = z.clone();
    r.answer(move |k, v| {
        (k == "archive_dialog" && v["visible"] == true).then(|| {
            std::fs::remove_file(&at).unwrap();
            std::fs::write(&at, b"someone else's file").unwrap();
            json!({ "button": "rename" })
        })
    });
    let done = r.handle(with("archive.extract.here", &z, Origin::Panel, &[("delete_source", true_())])).await.unwrap();
    assert_eq!(done.result.unwrap()["source_deleted"], false);
    assert_eq!(std::fs::read(&z).unwrap(), b"someone else's file");
    assert!(r.trashed().is_empty());
}

/// B3. 목록을 읽을 수 없는 폴더의 조각은 이유와 함께 실패하고 작업이 끝난다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_007_parts_in_an_unlistable_folder_fail_with_a_reason() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("in/a.zip.001", &zip(&[("a", "1")]));
    std::fs::set_permissions(t.path("in"), std::fs::Permissions::from_mode(0o300)).unwrap();
    for id in ["archive.extract.smart", "archive.verify.run", "archive.browse.list"] {
        let e = r.run(id, &[&z], Origin::Cli).await.unwrap_err();
        assert_eq!(e.message().key, "archive.error.no_access", "{id}");
    }
    assert_eq!(r.signal("archive.job.count"), 0);
    std::fs::set_permissions(t.path("in"), std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_007_part_names_match_in_either_normal_form() {
    let nfc = "\u{ac00}\u{b098}.zip";
    let nfd: String = nfc.nfd().collect();
    let body = zip(&[("a", "1"), ("b", "2")]);
    let (x, y) = body.split_at(40);
    let nfd = nfd.as_str();
    // (첫 조각, 둘째 조각, 고른 이름). 고른 이름의 형식까지 다르면 파일 시스템이 같은 이름으로 볼 때만 열린다.
    let mut cases = vec![(nfd, nfc, nfc), (nfc, nfd, nfd), (nfd, nfd, nfd)];
    if cfg!(target_os = "macos") {
        cases.extend([(nfd, nfd, nfc), (nfc, nfc, nfd)]);
    }
    for (first, second, asked) in cases {
        let (t, r) = (Tmp::new(), Rig::new().await);
        t.write(&format!("{first}.001"), x);
        t.write(&format!("{second}.002"), y);
        r.run("archive.verify.run", &[t.path(&format!("{asked}.002"))], Origin::Cli).await.unwrap();
    }
}

/// B5, B6. 고른 원본이 사라졌거나 링크여도 나머지를 압축한다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_049_050_chosen_links_and_missing_sources() {
    for format in ["zip", "7z", "tar"] {
        let (t, r) = (Tmp::new(), Rig::new().await);
        let a = t.write("in/a", b"1");
        symlink("a", t.path("in/link")).unwrap();
        symlink("nowhere", t.path("in/broken")).unwrap();
        t.dir("out");
        let src = [a, t.path("in/gone"), t.path("in/link"), t.path("in/broken")];
        let call = inv("archive.create.quick", &src, Origin::Cli)
            .with_arg("format", s(format))
            .with_arg("dest", s(t.path("out").to_str().unwrap()));
        let v = r.handle(call).await.unwrap().result.unwrap();
        assert_eq!(v["rejected"], json!([{ "name": "gone", "reason": "unreadable" }]), "{format}");
        let z = PathBuf::from(v["files"][0].as_str().unwrap());
        common::extract(&z, &t.dir("back")).unwrap();
        assert_eq!(std::fs::read_link(t.path("back/link")).unwrap(), Path::new("a").to_path_buf());
        assert_eq!(std::fs::read_link(t.path("back/broken")).unwrap(), Path::new("nowhere").to_path_buf());
        assert_eq!(std::fs::read(t.path("back/a")).unwrap(), b"1");
    }
    // 하나도 넣지 못하면 이유를 알린다.
    let (t, r) = (Tmp::new(), Rig::new().await);
    let e = r.run("archive.create.quick", &[t.path("gone")], Origin::Cli).await.unwrap_err();
    assert_eq!(e.message().key, "archive.error.empty");
    assert!(paths(t.0.path()).is_empty());
}

/// B9. `.DS_Store`는 세지도 풀지도 않는다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_010_ds_store_never_reaches_the_users_folder() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("z.zip", &zip(&[(".DS_Store", "theirs"), ("dir/a", "1"), ("dir/.DS_Store", "x")]));
    t.write(".DS_Store", b"mine");
    let args = [("conflict", s("overwrite"))];
    r.handle(with("archive.extract.smart", &z, Origin::Cli, &args)).await.unwrap();
    assert_eq!(std::fs::read(t.path(".DS_Store")).unwrap(), b"mine");
    assert_eq!(paths(t.0.path()), [".DS_Store", "dir", "dir/a", "z.zip"]);
}

/// FR-ARC-015, 075. 고른 항목만 풀 때도 겹치는 이름을 묻고 여유 공간을 본다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_015_075_selected_entries_ask_and_check_space() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("in/z.zip", &zip(&[("d/a", "new"), ("d/b", &"x".repeat(5000))]));
    t.write("out/a", b"old");
    let asked = Arc::new(AtomicU32::new(0));
    let n = asked.clone();
    r.answer(move |k, v| {
        (k == "archive_dialog" && v["visible"] == true).then(|| {
            n.fetch_add(1, Ordering::SeqCst);
            json!({ "button": "overwrite" })
        })
    });
    let call = |e: &str| {
        with(
            "archive.extract.entries",
            &z,
            Origin::Panel,
            &[("entries", ArgValue::List(vec![s(e)])), ("dest", s(t.path("out").to_str().unwrap()))],
        )
    };
    r.handle(call("d/a")).await.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read(t.path("out/a")).unwrap(), b"new");
    r.fake.with(|w| w.file_ops.volume.free_bytes = 100);
    assert_eq!(r.handle(call("d/b")).await.unwrap_err().message().key, "archive.error.space");
    r.fake.with(|w| w.file_ops.volume.free_bytes = 1 << 40);
}

/// FR-ARC-056, 057. 무결성 검사에서도 맞은 암호를 저장하고, 통한 순서를 갱신한다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_056_057_verify_saves_and_reorders_passwords() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = locked(&t, "a.zip", "맞음");
    r.answer(|k, v| {
        (k == "archive_dialog" && v["visible"] == true)
            .then(|| json!({ "button": "ok", "values": { "password": "맞음", "save": "true" } }))
    });
    r.run("archive.verify.run", &[&z], Origin::Panel).await.unwrap();
    r.run("archive.verify.run", &[&z], Origin::Cli).await.expect("저장한 암호를 쓴다");
    let y = locked(&t, "b.zip", "둘째");
    saved(&r, &["첫째", "둘째"]);
    r.run("archive.verify.run", &[&y], Origin::Cli).await.unwrap();
    assert_eq!(passwords(&r.fake)[0].label, "둘째");
}

/// FR-ARC-056. 탐색 창은 맞는지 확인한 암호만 저장한다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_056_browser_saves_only_working_passwords() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let src = t.write("src/a", b"1");
    let o = CreateOpts {
        password: Some(Secret::new("맞음")),
        encrypt_names: true,
        ..common::create_opts(CreateFormat::SevenZ, "z.7z")
    };
    common::create(&[src], &t.dir("box"), o).unwrap();
    let n = AtomicU32::new(0);
    r.answer(move |k, v| {
        (k == "archive_dialog" && v["visible"] == true).then(|| match n.fetch_add(1, Ordering::SeqCst) {
            0 => json!({ "button": "ok", "values": { "password": "틀림", "save": "true" } }),
            _ => json!({ "button": "cancel" }),
        })
    });
    let z = t.path("box/z.7z");
    assert!(r.run("archive.browse.open", &[&z], Origin::Panel).await.is_err());
    let fp = x_mod_archive::memory::fingerprint(&z).unwrap();
    assert!(x_mod_archive::memory::file_password(&r.fake, &fp).is_none(), "틀린 암호를 저장했다");
}

/// 자동 시도: 이 파일의 암호를 먼저, 그다음 최근에 통한 것부터 정해진 수까지만.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_057_auto_try_is_limited_and_asks_after() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = locked(&t, "a.zip", "p30");
    let many: Vec<String> = (0..60).map(|i| format!("p{i}")).collect();
    saved(&r, &many.iter().map(String::as_str).collect::<Vec<_>>());
    // 서른한 번째 암호까지는 가지 않는다.
    let e = r.run("archive.extract.here", &[&z], Origin::Cli).await.unwrap_err();
    assert_eq!(e.message().key, "archive.error.wrong_password");
    let z = locked(&t, "b.zip", "p5");
    r.run("archive.extract.here", &[&z], Origin::Cli).await.unwrap();
    assert_eq!(passwords(&r.fake)[0].label, "p5");
}

/// B13. 끝 표시가 없는 tar는 알리고 원본을 지우지 않는다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_014_an_unterminated_tar_is_reported_and_kept() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let src = [t.write("s/a", b"1"), t.write("s/b", b"2")];
    common::create(&src, &t.dir("box"), common::create_opts(CreateFormat::Tar, "z.tar")).unwrap();
    let z = t.path("box/z.tar");
    let whole = std::fs::read(&z).unwrap();
    let end = (whole.iter().rposition(|b| *b != 0).unwrap() + 1).next_multiple_of(512);
    std::fs::write(&z, &whole[..end]).unwrap();
    let del = [("delete_source", true_())];
    let v = r.handle(with("archive.extract.smart", &z, Origin::Cli, &del)).await.unwrap().result.unwrap();
    assert_eq!((v["entries"].as_u64(), v["source_deleted"].as_bool()), (Some(2), Some(false)));
    assert_eq!(v["warnings"], json!(["unterminated"]));
    assert!(z.exists());
    std::fs::write(&z, &whole).unwrap();
    let v = r.handle(with("archive.extract.smart", &z, Origin::Cli, &del)).await.unwrap().result.unwrap();
    assert_eq!((v["source_deleted"].as_bool(), &v["warnings"]), (Some(true), &json!([])));
}

/// B16. 연결되지 않은 볼륨의 저널 때문에 시작할 때마다 알리지 않는다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_065_unmounted_volumes_do_not_repeat_the_notice() {
    let memory = Arc::new(Volatile::default());
    memory.journal_add("x", "/Volumes/없는 볼륨 9f3/.x-partial-x").unwrap();
    let r = Rig::with(memory).await;
    assert!(r.sink.huds.lock().is_empty());
    assert_eq!(r.memory.journal().len(), 1, "다시 연결되면 지운다");
}

/// FR-ARC-079. `strict` 실패도 어떤 항목이 왜 거부됐는지 알린다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_079_strict_failure_names_the_items() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("z.zip", &zip(&[("ok", "1"), ("../evil", "2")]));
    let e = r.handle(with("archive.extract.here", &z, Origin::Cli, &[("strict", true_())])).await.unwrap_err();
    assert!(format!("{:?}", e.message()).contains("../evil"), "{e:?}");
    r.run("archive.job.show", NONE, Origin::Panel).await.unwrap();
    let notes = r.sink.last("archive_jobs").unwrap()["jobs"][0]["notes"].to_string();
    assert!(notes.contains("../evil"), "{notes}");
    assert_eq!(paths(t.0.path()), ["z.zip"]);
}

/// 덮어쓰다가 에이전트가 강제로 끝났다. 다음 시작 때 기존 파일이 돌아오고 사용자에게 알린다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_063_065_a_killed_overwrite_is_undone_at_start() {
    use x_mod_archive::moves::Id;
    let t = Tmp::new();
    t.write(".x-backup-7/0", b"old");
    let new = t.write("a", b"new");
    t.write(".x-partial-7/b", b"new");
    let id = |p: &Path| serde_json::to_value(Id::of(p).unwrap()).unwrap();
    let log = [
        json!({ "n": 0, "to": "a", "id": id(&new) }),
        json!({ "n": 1, "to": "b", "id": id(&t.path(".x-partial-7/b")) }),
    ];
    t.write(".x-backup-7/log", log.map(|l| format!("{l}\n")).concat().as_bytes());
    let memory = Arc::new(Volatile::default());
    memory.journal_add("7", t.path(".x-partial-7").to_str().unwrap()).unwrap();
    let r = Rig::with(memory).await;
    assert_eq!(paths(t.0.path()), ["a"]);
    assert_eq!(std::fs::read(&new).unwrap(), b"old");
    assert_eq!(r.trashed(), [new.to_str().unwrap()]);
    assert_eq!(r.sink.huds.lock().len(), 1);
    assert!(r.memory.journal().is_empty());
}

/// 덮어쓰기가 도중에 실패하면 기존 파일이 그대로다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_062_063_a_failed_overwrite_keeps_the_old_files() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("in/z.zip", &zip(&[("a", "new"), ("b", "new")]));
    t.write("in/a", b"old");
    t.write("in/b", b"old");
    let before = common::tree(t.0.path());
    r.fake.fail_next("rename_new", x_pal::PalError::Os("io".into()));
    let args = [("conflict", s("overwrite"))];
    assert!(r.handle(with("archive.extract.here", &z, Origin::Cli, &args)).await.is_err());
    assert_eq!(common::tree(t.0.path()), before);
    assert!(r.memory.journal().is_empty());
}

/// B14. 고친 파일에도 출처 표식을 붙인다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_077_086_a_repaired_file_keeps_the_download_mark() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("z.zip", &zip(&[("a", "1")]));
    let mark = x_pal::OriginMark(b"0083;download".to_vec());
    r.fake.with(|w| w.file_ops.marks.insert(z.clone(), mark.clone()));
    // 표식을 붙이지 못하면 내보내지 않는다.
    r.fake.fail_next("origin_mark", x_pal::PalError::Os("io".into()));
    let e = r.run("archive.repair.run", &[&z], Origin::Cli).await.unwrap_err();
    assert_eq!(e.message().key, "archive.error.mark");
    assert_eq!(paths(t.0.path()), ["z.zip"]);
    let v = r.run("archive.repair.run", &[&z], Origin::Cli).await.unwrap().result.unwrap();
    let made = PathBuf::from(v["files"][0].as_str().unwrap());
    assert!(made.exists());
    assert!(r.fake.with(|w| w.file_ops.marks.get(&made) == Some(&mark)));
}

/// 인코딩 추정의 사전 확률은 시스템의 언어를 따른다. 앱의 표시 언어(여기서는 한국어)가 아니다.
#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_021_the_prior_is_the_system_language() {
    let t = Tmp::new();
    // `가나`의 CP949
    let z = t.write("z.zip", &RawZip::new().file(b"\xb0\xa1\xb3\xaa", b"1").build());
    let mut seen = Vec::new();
    for locale in ["ko-KR", "ja-JP", ""] {
        let r = Rig::speaking(Arc::default(), std::time::Duration::from_secs(10), locale).await;
        let v = r.run("archive.browse.list", &[&z], Origin::Cli).await.unwrap().result.unwrap();
        seen.push((v["encoding"].clone(), v["encoding_confidence"].as_f64().unwrap()));
    }
    assert_eq!(seen[0], seen[2], "정해지지 않았으면 앱의 언어를 쓴다");
    assert_ne!(seen[0], seen[1], "{seen:?}");
}
