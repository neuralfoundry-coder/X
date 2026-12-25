//! 압축 모듈 종단 시험. 워커는 스레드로 돌리고, 셸은 의도를 돌려주는 가짜다.
//! 파일은 모두 임시 폴더 안에 있고 휴지통은 가짜 PAL이다.
// 워커를 유닉스 소켓과 스레드로 흉내 낸다. Windows의 종단 시험은 `bins/x-worker/tests/windows.rs`.
#![cfg(unix)]

#[path = "../../x-archive/tests/common/mod.rs"]
mod common;
mod rig;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use common::{RawZip, Tmp, ZipEntry, paths};
use rig::*;
use serde_json::{Value, json};
use x_core::{ArgValue, CommandError, FeedbackKind, Invocation, Origin};
use x_ipc::archive::*;
use x_mod_archive::memory::{ArchiveMemory, SavedPassword, Volatile, save_passwords};

fn zip(files: &[(&str, &str)]) -> Vec<u8> {
    files.iter().fold(RawZip::new(), |z, (n, b)| z.file(n.as_bytes(), b.as_bytes())).build()
}

/// `桜花` (Shift-JIS). 두 글자뿐이라 한국어 시스템에서는 확신할 수 없다 (시나리오 2).
const SAKURA: &[u8] = &[0x8d, 0xf7, 0x89, 0xd4];

/// 압축되지 않는 바이트 (xorshift).
fn noise(n: usize) -> Vec<u8> {
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    std::iter::repeat_with(|| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 32) as u8
    })
    .take(n)
    .collect()
}

fn encrypted(t: &Tmp, format: CreateFormat, pw: &str) -> std::path::PathBuf {
    let src = t.write("src/비밀.txt", "secret".repeat(100).as_bytes());
    let name = format!("잠김.{}", format.id());
    let o = CreateOpts { password: Some(Secret::new(pw)), encrypt_names: true, ..common::create_opts(format, &name) };
    common::create(&[src], &t.dir("box"), o).unwrap();
    t.path("box").join(name)
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_010_smart_extract_makes_a_folder_only_when_needed() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let one = t.write("하나.zip", &zip(&[("폴더/a", "1"), ("폴더/b", "2"), ("__MACOSX/._a", "x")]));
    let many = t.write("여럿.zip", &zip(&[("a", "1"), ("b", "2")]));
    r.run("archive.extract.smart", &[&one], Origin::Panel).await.unwrap();
    r.run("archive.extract.smart", &[&many], Origin::Panel).await.unwrap();
    assert_eq!(paths(t.0.path()), ["여럿", "여럿.zip", "여럿/a", "여럿/b", "폴더", "폴더/a", "폴더/b", "하나.zip"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_011_extract_here_makes_no_folder() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("z.zip", &zip(&[("a", "1"), ("b", "2")]));
    r.run("archive.extract.here", &[&z], Origin::Panel).await.unwrap();
    assert_eq!(paths(t.0.path()), ["a", "b", "z.zip"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_012_extract_to_asks_and_remembers_places() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("in/z.zip", &zip(&[("a", "1"), ("b", "2")]));
    for i in 0..7 {
        let d = t.dir(&format!("out{i}"));
        r.pick(&d);
        r.run("archive.extract.to", &[&z], Origin::Panel).await.unwrap();
        assert_eq!(paths(&d), ["z", "z/a", "z/b"]);
    }
    let recent = r.memory.recent();
    assert_eq!(recent.len(), 5);
    assert_eq!(recent[0], t.path("out6").to_str().unwrap());
    // 다음에 물을 때 최근 위치를 제안한다. 취소하면 아무것도 하지 않는다.
    r.answer(|k, _| (k == "archive_pick").then(|| json!({ "paths": [] })));
    assert_eq!(r.run("archive.extract.to", &[&z], Origin::Panel).await.unwrap_err(), CommandError::Cancelled);
    assert_eq!(r.sink.last("archive_pick").unwrap()["recent"].as_array().unwrap().len(), 5);
    // 물을 수 없는 표면에서는 위치가 필요하다.
    assert!(matches!(r.run("archive.extract.to", &[&z], Origin::Cli).await, Err(CommandError::InvalidArg { .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_013_078_open_shows_folders_and_never_opens_files() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("z.zip", &zip(&[("a", "1"), ("b", "2")]));
    r.run("archive.extract.open", &[&z], Origin::Panel).await.unwrap();
    assert_eq!(r.opened(), [t.path("z").to_str().unwrap()]);
    // 파일 하나, 앱 묶음은 자리만 보인다.
    for (name, inner, out) in
        [("f.zip", "run.command", "run.command"), ("g.zip", "Evil.app/Contents/MacOS/x", "Evil.app")]
    {
        let z = t.write(name, &zip(&[(inner, "#!/bin/sh")]));
        r.run("archive.extract.open", &[&z], Origin::Panel).await.unwrap();
        assert_eq!(r.sink.revealed().last().unwrap(), t.path(out).to_str().unwrap());
    }
    assert_eq!(r.opened().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_014_delete_source_only_after_a_clean_run() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let whole = zip(&[("a", "1"), ("b", "2")]);
    let (x, y) = whole.split_at(40);
    let first = t.write("나눔.zip.001", x);
    let second = t.write("나눔.zip.002", y);
    let bad = t.write("bad.zip", &zip(&[("ok", "1"), ("../evil", "2")]));
    let del = |p| inv("archive.extract.smart", &[p], Origin::Panel).with_arg("delete_source", true_());
    let done = r.handle(del(&second)).await.unwrap();
    assert_eq!(done.result.unwrap()["source_deleted"], true);
    // 원본을 지운 실행은 되돌릴 수 없다.
    assert!(done.undo.is_none());
    assert_eq!(r.trashed(), [first.to_str().unwrap(), second.to_str().unwrap()]);
    let done = r.handle(del(&bad)).await.unwrap();
    assert_eq!(done.result.unwrap()["source_deleted"], false);
    assert!(bad.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_015_asks_once_when_applied_to_all() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("z.zip", &zip(&[("a", "new"), ("b", "new"), ("c", "new")]));
    let old = |t: &Tmp| ["a", "b", "c"].map(|n| t.write(n, b"old"));
    old(&t);
    let asked = Arc::new(AtomicU32::new(0));
    let n = asked.clone();
    r.answer(move |k, v| {
        (k == "archive_dialog" && v["visible"] == true).then(|| {
            // 첫 항목은 덮어쓰고, 둘째부터는 모두 건너뛴다.
            let first = n.fetch_add(1, Ordering::SeqCst) == 0;
            json!({ "button": if first { "overwrite" } else { "skip" }, "values": { "all": (!first).to_string() } })
        })
    });
    let done = r.run("archive.extract.here", &[&z], Origin::Panel).await.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert_eq!(["a", "b", "c"].map(|n| std::fs::read_to_string(t.path(n)).unwrap()), ["new", "old", "old"]);
    assert_eq!(done.result.unwrap()["skipped"].as_array().unwrap().len(), 2);
    assert!(done.undo.is_none(), "덮어쓴 실행은 되돌릴 수 없다");
    // 물을 수 없는 표면에서는 번호를 붙인다.
    old(&t);
    let done = r.run("archive.extract.here", &[&z], Origin::Rule("r".into())).await.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read_to_string(t.path("a 2")).unwrap(), "new");
    assert_eq!(done.result.unwrap()["renamed"][0], json!({ "from": "a", "to": "a 2" }));
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_016_one_failure_does_not_stop_the_rest() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let a = t.write("a.zip", &zip(&[("x", "1"), ("y", "1")]));
    let b = t.write("b.zip", b"not an archive at all");
    let c = t.write("c.zip", &zip(&[("x", "1"), ("y", "1")]));
    let done = r.run("archive.extract.smart", &[&a, &b, &c], Origin::Panel).await.unwrap();
    let v = done.result.unwrap();
    assert_eq!((v["failed"].as_u64(), v["items"].as_array().unwrap().len()), (Some(1), 3));
    assert_eq!(v["items"][1]["status"], "failed");
    let f = done.feedback.unwrap();
    assert_eq!((f.kind, f.text.key.as_str()), (FeedbackKind::Warning, "archive.done.many"));
    assert!(t.path("a/x").exists() && t.path("c/y").exists());
    // 하나뿐인데 실패하면 커맨드가 실패한다.
    let e = r.run("archive.extract.smart", &[&b], Origin::Cli).await.unwrap_err();
    assert_eq!((e.message().key.as_str(), e.exit_code()), ("archive.error.unknown_format", 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_023_024_025_encoding_preview_then_remembered() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("z.zip", &RawZip::new().file(SAKURA, b"x").build());
    let seen = Arc::new(parking_lot::Mutex::new(Vec::<Value>::new()));
    let s = seen.clone();
    r.answer(move |k, v| {
        if k != "archive_dialog" || v["visible"] != true {
            return None;
        }
        let mut s = s.lock();
        s.push(v.clone());
        Some(match s.len() {
            // 다른 인코딩을 고르면 이름을 바로 다시 그린다.
            1 => json!({ "values": { "encoding": "big5", "remember": "true" } }),
            _ => json!({ "button": "ok", "values": { "encoding": "shift-jis", "remember": "true" } }),
        })
    });
    let done = r.run("archive.extract.here", &[&z], Origin::Panel).await.unwrap();
    assert_eq!(done.result.unwrap()["encoding"], "shift-jis");
    assert!(t.path("桜花").exists());
    {
        let s = seen.lock();
        assert_eq!(s.len(), 2);
        let options = s[0]["fields"][0]["options"].as_array().unwrap();
        assert!(options.iter().any(|o| o["value"] == "shift-jis" && o["detail"][0] == "桜花"));
        assert!(s[0]["fields"][1]["options"].as_array().unwrap().len() >= 20);
        assert_ne!(s[0]["message"], s[1]["message"]);
    }
    // 같은 파일은 다시 묻지 않는다.
    r.config("[extract]\nconflict = \"rename\"").await;
    r.run("archive.extract.here", &[&z], Origin::Panel).await.unwrap();
    assert_eq!(seen.lock().len(), 2);
    assert!(t.path("桜花 2").exists());
    // 물을 수 없으면 1순위로 풀고 확신도를 적는다.
    let y = t.write("y.zip", &RawZip::new().file(SAKURA, b"y").build());
    let v = r.run("archive.extract.here", &[&y], Origin::Cli).await.unwrap().result.unwrap();
    assert!(v["encoding"].is_string() && v["encoding_confidence"].as_f64().unwrap() < 1.0);
    assert_eq!(seen.lock().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_055_056_password_is_asked_again_in_place_and_saved() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = encrypted(&t, CreateFormat::SevenZ, "맞음");
    let tries = Arc::new(AtomicU32::new(0));
    let n = tries.clone();
    r.answer(move |k, v| {
        let ready = k == "archive_dialog" && v["visible"] == true;
        // 틀렸다는 안내는 창을 띄운 직후에 붙는다. 안내가 붙은 뒤에만 다시 답한다.
        if !ready || (n.load(Ordering::SeqCst) == 1 && v["error"] == "") {
            return None;
        }
        let first = n.fetch_add(1, Ordering::SeqCst) == 0;
        Some(json!({ "button": "ok", "values": { "password": if first { "틀림" } else { "맞음" }, "save": "true" } }))
    });
    r.run("archive.extract.here", &[&z], Origin::Panel).await.unwrap();
    assert_eq!(tries.load(Ordering::SeqCst), 2);
    assert!(t.path("box/비밀.txt").exists());
    // 저장했으므로 규칙에서도 풀린다.
    r.run("archive.extract.here", &[&z], Origin::Rule("r".into())).await.unwrap();
    assert_eq!(tries.load(Ordering::SeqCst), 2);
    // 창을 닫으면 취소이고 남는 것이 없다.
    let other = Tmp::new();
    let y = encrypted(&other, CreateFormat::Zip, "다름");
    r.answer(|k, v| (k == "archive_dialog" && v["visible"] == true).then(|| json!({ "button": "cancel" })));
    assert_eq!(r.run("archive.extract.here", &[&y], Origin::Panel).await.unwrap_err(), CommandError::Cancelled);
    assert_eq!(paths(y.parent().unwrap()), ["잠김.zip"]);
    assert!(r.memory.journal().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_057_saved_passwords_are_tried_most_recent_first() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = encrypted(&t, CreateFormat::Zip, "셋째");
    let list: Vec<_> = ["첫째", "둘째", "셋째"]
        .iter()
        .enumerate()
        .map(|(i, p)| SavedPassword { label: p.to_string(), password: Secret::new(*p), last_used: 100 - i as i64 })
        .collect();
    save_passwords(&r.fake, &list).unwrap();
    r.run("archive.extract.here", &[&z], Origin::Rule("r".into())).await.unwrap();
    let after = x_mod_archive::memory::passwords(&r.fake);
    assert_eq!(after[0].label, "셋째");
    // 설정을 끄면 시도하지 않는다.
    r.config("[extract]\nauto_try_passwords = false").await;
    let e = r.run("archive.extract.here", &[&z], Origin::Cli).await.unwrap_err();
    assert_eq!(e.message().key, "archive.error.password_required");
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_057_password_manager_adds_and_deletes() {
    let r = Rig::new().await;
    let step = Arc::new(AtomicU32::new(0));
    let n = step.clone();
    r.answer(move |k, v| {
        (k == "archive_dialog" && v["visible"] == true).then(|| match n.fetch_add(1, Ordering::SeqCst) {
            0 => json!({ "button": "add", "values": { "label": "회사", "password-0": "p1" } }),
            1 => json!({ "button": "add", "values": { "label": "집", "password-1": "p2" } }),
            2 => json!({ "button": "delete", "values": { "saved": "0" } }),
            _ => json!({ "button": "close" }),
        })
    });
    r.run("archive.password.manage", NONE, Origin::Panel).await.unwrap();
    let left = x_mod_archive::memory::passwords(&r.fake);
    assert_eq!(left.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(), ["집"]);
    // 창의 내용에 암호가 실리지 않는다 (FR-ARC-058).
    for (_, v) in r.sink.views.lock().iter() {
        assert!(!v.to_string().contains("p1") && !v.to_string().contains("p2"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_058_results_and_errors_never_carry_the_password() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = encrypted(&t, CreateFormat::Zip, "hunter2");
    let call =
        |pw: &str, o| inv("archive.extract.here", &[&z], o).with_arg("password", x_core::ArgValue::Str(pw.to_string()));
    let done = r.handle(call("hunter2", Origin::Cli)).await.unwrap();
    assert!(!format!("{:?}{:?}", done.result, done.feedback).contains("hunter2"));
    let e = r.handle(call("wrongpw1", Origin::Cli)).await.unwrap_err();
    assert_eq!(e.message().key, "archive.error.wrong_password");
    assert!(!format!("{e:?}").contains("wrongpw1"));
    let pw = r.specs().into_iter().flat_map(|s| s.args).filter(|a| a.name == "password").collect::<Vec<_>>();
    assert!(!pw.is_empty() && pw.iter().all(|a| a.sensitive));
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_060_061_062_progress_pause_and_cancel() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = encrypted(&t, CreateFormat::Zip, "x");
    t.write("box/원래", b"keep");
    // 암호 창에서 멈춰 있는 작업을 취소한다.
    let (h, c) = (r.clone(), z.clone());
    let job = tokio::spawn(async move { h.run("archive.extract.smart", &[&c], Origin::Panel).await });
    r.until(|| r.sink.last("archive_dialog").is_some_and(|v| v["visible"] == true)).await;
    r.run("archive.job.show", NONE, Origin::Panel).await.unwrap();
    let vm = r.sink.last("archive_jobs").unwrap();
    assert_eq!((vm["show"].as_bool(), vm["jobs"][0]["running"].as_bool()), (Some(true), Some(true)));
    assert_eq!(vm["jobs"][0]["title"], "잠김.zip");
    assert_eq!(r.signal("archive.job.active"), json!(true));
    // 패널 타일에도 작업마다 진행 상황과 버튼이 있다.
    let job_vm = r.signal("ui.tiles.archive")[0]["jobs"][0].clone();
    assert_eq!(job_vm["title"], "잠김.zip");
    let commands: Vec<_> = job_vm["buttons"].as_array().unwrap().iter().map(|b| b["command"].clone()).collect();
    assert_eq!(commands, ["archive.job.pause", "archive.job.cancel"]);
    let paused = r.run("archive.job.pause", NONE, Origin::Panel).await.unwrap();
    assert_eq!(paused.result.unwrap()["paused"], true);
    assert_eq!(r.sink.last("archive_jobs").unwrap()["jobs"][0]["detail"], "일시 정지됨");
    let id = vm["jobs"][0]["id"].as_str().unwrap().to_string();
    assert!(paths(&t.path("box")).iter().any(|p| p.starts_with(".x-partial-")));
    let cancel = inv("archive.job.cancel", NONE, Origin::Panel).with_arg("id", x_core::ArgValue::Str(id));
    r.handle(cancel).await.unwrap();
    assert_eq!(job.await.unwrap().unwrap_err(), CommandError::Cancelled);
    assert_eq!(paths(&t.path("box")), ["원래", "잠김.zip"]);
    assert_eq!((r.signal("archive.job.active"), r.signal("archive.job.count")), (json!(false), json!(0)));
    assert!(r.run("archive.job.cancel", NONE, Origin::Panel).await.is_err());
    // 떠 있던 창도 닫힌다.
    assert_eq!(r.sink.last("archive_dialog").unwrap()["visible"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_064_only_two_jobs_run_at_once() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let first = encrypted(&t, CreateFormat::Zip, "x");
    let zs: Vec<_> = (0..4).map(|i| t.write(&format!("{i}/z.zip"), &std::fs::read(&first).unwrap())).collect();
    let (h, all) = (r.clone(), zs.clone());
    let job = tokio::spawn(async move {
        let refs: Vec<_> = all.iter().map(|p| p.as_path()).collect();
        h.run("archive.extract.here", &refs, Origin::Panel).await
    });
    r.until(|| r.launcher.live.load(Ordering::SeqCst) == 2).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(r.launcher.live.load(Ordering::SeqCst), 2);
    assert_eq!(r.signal("archive.job.count"), json!(4));
    // 한도를 올리면 기다리던 것이 바로 시작한다.
    r.config("max_parallel_jobs = 3").await;
    r.until(|| r.launcher.live.load(Ordering::SeqCst) == 3).await;
    while r.run("archive.job.cancel", NONE, Origin::Panel).await.is_ok() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(job.await.unwrap().is_err());
    r.until(|| r.launcher.live.load(Ordering::SeqCst) == 0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_065_orphans_are_removed_and_reported_at_start() {
    let t = Tmp::new();
    t.write(".x-partial-old/half", b"x");
    t.write("mine/keep", b"x");
    let memory = Arc::new(Volatile::default());
    memory.journal_add("old", t.path(".x-partial-old").to_str().unwrap()).unwrap();
    // 저널이 엉뚱한 곳을 가리켜도 우리 이름이 아니면 지우지 않는다.
    memory.journal_add("bad", t.path("mine").to_str().unwrap()).unwrap();
    let r = Rig::with(memory).await;
    assert_eq!(paths(t.0.path()), ["mine", "mine/keep"]);
    assert_eq!(r.sink.huds.lock().len(), 1);
    assert_eq!(r.memory.journal().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_066_done_hud_reveals_and_undo_moves_to_trash() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("z.zip", &zip(&[("a", "1"), ("b", "2")]));
    let done = r.run("archive.extract.smart", &[&z], Origin::Palette).await.unwrap();
    let f = done.feedback.unwrap();
    assert_eq!(f.kind, FeedbackKind::Success);
    assert_eq!(f.action.unwrap().1.as_str(), "archive.job.reveal");
    r.run("archive.job.reveal", NONE, Origin::Hud).await.unwrap();
    assert_eq!(r.opened(), [t.path("z").to_str().unwrap()]);
    let undo = done.undo.unwrap();
    (undo.run)().await.unwrap();
    assert_eq!(r.trashed(), [t.path("z").to_str().unwrap()]);
    assert!(z.exists());
    // 이미 없는 것은 오류가 아니다.
    (undo.run)().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_074_limits_ask_people_and_fail_elsewhere() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let src = t.write("zeros", &vec![0u8; 4 << 20]);
    common::create(&[src], &t.dir("out"), common::create_opts(CreateFormat::Zip, "z.zip")).unwrap();
    let z = t.path("out/z.zip");
    r.config("[extract.limits]\nratio = 10\nratio_min_gb = 0\nsize_gb = 50\nentries = 1000").await;
    let e = r.run("archive.extract.here", &[&z], Origin::Rule("r".into())).await.unwrap_err();
    assert_eq!(e.message().key, "archive.error.limit");
    assert_eq!(paths(&t.path("out")), ["z.zip"]);
    // 기본 버튼은 중단이다.
    let pressed = Arc::new(parking_lot::Mutex::new("stop"));
    let p = pressed.clone();
    r.answer(move |k, v| {
        (k == "archive_dialog" && v["visible"] == true).then(|| {
            let b = v["buttons"].as_array().unwrap().iter().find(|b| b["default"] == true).unwrap();
            assert_eq!(b["id"], "stop");
            json!({ "button": *p.lock() })
        })
    });
    assert!(r.run("archive.extract.here", &[&z], Origin::Panel).await.is_err());
    *pressed.lock() = "continue";
    r.run("archive.extract.here", &[&z], Origin::Panel).await.unwrap();
    assert_eq!(std::fs::metadata(t.path("out/zeros")).unwrap().len(), 4 << 20);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_075_not_enough_space_is_reported_before_starting() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("z.zip", &zip(&[("a", &"x".repeat(5000)), ("b", "2")]));
    r.fake.with(|w| w.file_ops.volume.free_bytes = 100);
    let e = r.run("archive.extract.smart", &[&z], Origin::Panel).await.unwrap_err();
    assert_eq!(e.message().key, "archive.error.space");
    assert_eq!(paths(t.0.path()), ["z.zip"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_077_download_mark_reaches_the_output_or_nothing_is_published() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("z.zip", &zip(&[("a", "1"), ("b", "2")]));
    let mark = x_pal::OriginMark(b"0083;web".to_vec());
    r.fake.with(|w| w.file_ops.marks.insert(z.to_str().unwrap().into(), mark.clone()));
    r.run("archive.extract.smart", &[&z], Origin::Panel).await.unwrap();
    let marked: Vec<String> = r
        .fake
        .with(|w| w.file_ops.marks.iter().filter(|(_, m)| **m == mark).map(|(p, _)| p.display().to_string()).collect());
    for n in ["z/a", "z/b"] {
        assert!(marked.contains(&t.path(n).display().to_string()), "{marked:?}");
    }
    // 표식을 붙이지 못하면 표식 없는 파일을 내놓지 않는다.
    r.fake.fail_next("origin_mark", x_pal::PalError::Os("xattr".into()));
    let e = r.run("archive.extract.smart", &[&z], Origin::Cli).await.unwrap_err();
    assert_eq!(e.message().key, "archive.error.mark");
    assert_eq!(paths(t.0.path()), ["z", "z.zip", "z/a", "z/b"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_079_refused_items_are_listed_and_strict_fails() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let mut link = ZipEntry::new(b"link", b"../../etc/passwd");
    link.mode = 0o120777;
    let z = RawZip::new().file(b"ok", b"1").file(b"../../.ssh/authorized_keys", b"2").add(link).build();
    let z = t.write("in/z.zip", &z);
    let done = r.run("archive.extract.here", &[&z], Origin::Cli).await.unwrap();
    let v = done.result.unwrap();
    assert_eq!(
        v["rejected"],
        json!([
            { "name": "../../.ssh/authorized_keys", "reason": "path-traversal" },
            { "name": "link", "reason": "link-escape" }
        ])
    );
    assert_eq!((v["status"].as_str(), v["entries"].as_u64()), (Some("done"), Some(1)));
    assert_eq!(done.feedback.unwrap().action.unwrap().1.as_str(), "archive.job.show");
    r.run("archive.job.show", NONE, Origin::Panel).await.unwrap();
    assert_eq!(r.sink.last("archive_jobs").unwrap()["jobs"][0]["notes"].as_array().unwrap().len(), 2);
    std::fs::remove_file(t.path("in/ok")).unwrap();
    let strict = inv("archive.extract.here", &[&z], Origin::Cli).with_arg("strict", true_());
    assert_eq!(r.handle(strict).await.unwrap_err().message().key, "archive.error.strict");
    assert_eq!(paths(t.0.path()), ["in", "in/z.zip"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_018_verify_writes_nothing() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let mut bad = ZipEntry::new(b"bad", b"1234");
    bad.crc = Some(7);
    let z = t.write("z.zip", &RawZip::new().file(b"ok", b"1").add(bad).build());
    let done = r.run("archive.verify.run", &[&z], Origin::Panel).await.unwrap();
    assert_eq!(done.result.unwrap()["damaged"], json!([{ "name": "bad", "reason": "checksum" }]));
    assert_eq!(done.feedback.unwrap().kind, FeedbackKind::Warning);
    assert_eq!(paths(t.0.path()), ["z.zip"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_007_missing_part_is_named_before_starting() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    t.write("a.zip.001", b"x");
    let last = t.write("a.zip.003", b"x");
    let e = r.run("archive.extract.smart", &[&last], Origin::Cli).await.unwrap_err();
    assert_eq!(e.message().key, "archive.error.missing_part");
    assert!(format!("{:?}", e.message()).contains("a.zip.002"));
    assert_eq!(r.launcher.started.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_040_048_quick_and_each_names() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let a = t.write("자료/가.txt", b"1");
    let b = t.write("자료/나.txt", b"2");
    t.write("자료/.DS_Store", b"x");
    let run = |ps: Vec<std::path::PathBuf>| {
        let r = r.clone();
        async move {
            let refs: Vec<_> = ps.iter().map(|p| p.as_path()).collect();
            r.run("archive.create.quick", &refs, Origin::Panel).await.unwrap()
        }
    };
    let done = run(vec![a.clone()]).await;
    assert_eq!(done.result.unwrap()["files"][0], t.path("자료/가.txt.zip").to_str().unwrap());
    run(vec![a.clone(), b.clone()]).await;
    let done = run(vec![a.clone(), b.clone()]).await;
    assert!(t.path("자료/자료.zip").exists() && t.path("자료/자료 2.zip").exists());
    (done.undo.unwrap().run)().await.unwrap();
    assert_eq!(r.trashed(), [t.path("자료/자료 2.zip").to_str().unwrap()]);
    let each = inv("archive.create.custom", &[&a, &b], Origin::Cli)
        .with_arg("each", true_())
        .with_arg("format", x_core::ArgValue::Str("7z".into()));
    r.handle(each).await.unwrap();
    assert!(t.path("자료/가.txt.7z").exists() && t.path("자료/나.txt.7z").exists());
    // 폴더 안의 .DS_Store는 들어가지 않는다 (FR-ARC-029).
    run(vec![t.path("자료")]).await;
    let v = r.run("archive.browse.list", &[&t.path("자료.zip")], Origin::Cli).await.unwrap().result.unwrap();
    assert!(!v.to_string().contains("DS_Store"));
    assert_eq!(v["format"], "zip");
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_041_045_046_options_dialog() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let a = t.write("큰파일", &noise(3_000_000));
    let step = Arc::new(AtomicU32::new(0));
    let n = step.clone();
    r.answer(move |k, v| {
        if k != "archive_dialog" || v["visible"] != true {
            return None;
        }
        let ids: Vec<&str> = v["fields"].as_array().unwrap().iter().map(|f| f["id"].as_str().unwrap()).collect();
        Some(match n.fetch_add(1, Ordering::SeqCst) {
            // ZIP은 이름이 보인다는 안내가 있다.
            0 => {
                assert!(ids.contains(&"zip_names") && ids.contains(&"password"));
                json!({ "values": { "format": "tar.gz" } })
            }
            // tar 조합에서는 암호와 나누기가 사라진다.
            1 => {
                assert!(!ids.contains(&"password") && !ids.contains(&"split_mb"));
                json!({ "values": { "format": "7z" } })
            }
            2 => {
                assert!(ids.contains(&"encrypt_names"));
                json!({ "values": { "format": "7z", "split_mb": "custom" } })
            }
            3 => json!({ "button": "ok", "values": { "password": "a", "again": "b", "split_size": "1" } }),
            4 => {
                assert_ne!(v["error"], "");
                json!({ "button": "ok", "values": { "password": "a", "again": "a", "split_size": "1" } })
            }
            _ => panic!("더 묻지 않아야 한다"),
        })
    });
    let done = r.run("archive.create.custom", &[&a], Origin::Panel).await.unwrap();
    let files = done.result.unwrap()["files"].as_array().unwrap().clone();
    assert!(files.len() >= 3, "{files:?}");
    assert!(files[0].as_str().unwrap().ends_with("큰파일.7z.001"));
    assert_eq!(std::fs::metadata(files[0].as_str().unwrap()).unwrap().len(), 1_000_000);
    // 이름까지 가렸으므로 암호 없이는 목록도 볼 수 없다.
    let e = r.run("archive.browse.list", &[&t.path("큰파일.7z.001")], Origin::Cli).await.unwrap_err();
    assert_eq!(e.message().key, "archive.error.password_required");
    // 지원하지 않는 조합은 조용히 무시하지 않는다.
    let bad = inv("archive.create.custom", &[&a], Origin::Cli)
        .with_arg("format", x_core::ArgValue::Str("tar.xz".into()))
        .with_arg("password", x_core::ArgValue::Str("p".into()));
    assert_eq!(r.handle(bad).await.unwrap_err().message().key, "archive.error.format_option");
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_080_081_082_files_from_the_shell_become_commands() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("a.zip", b"");
    let f = t.write("b.txt", b"");
    t.dir("c.zip");
    let send = |paths: Vec<&std::path::Path>, action: &str, option: bool| {
        let v = json!({ "paths": paths, "action": action, "option": option });
        let r = r.clone();
        async move {
            let before = r.invoked().len();
            r.module.on_intent("files", v).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            r.invoked().split_off(before)
        }
    };
    let c = t.path("c.zip");
    for (paths, action, option, want) in [
        (vec![z.as_path()], "drop", false, vec!["archive.extract.smart"]),
        (vec![z.as_path()], "drop", true, vec!["archive.extract.to"]),
        (vec![z.as_path(), f.as_path()], "drop", false, vec!["archive.create.quick"]),
        (vec![f.as_path()], "drop", true, vec!["archive.create.custom"]),
        // 이름만 압축 파일 같은 폴더는 압축한다.
        (vec![c.as_path()], "drop", false, vec!["archive.create.quick"]),
        (vec![z.as_path()], "open", false, vec!["archive.extract.smart"]),
        (vec![z.as_path()], "archive.extract.here", false, vec!["archive.extract.here"]),
        (vec![z.as_path(), f.as_path()], "archive.browse.open", false, vec!["archive.browse.open"; 2]),
        // 다른 모듈의 커맨드나 파일을 받지 않는 커맨드는 부르지 않는다.
        (vec![z.as_path()], "settings.app.quit", false, vec![]),
        (vec![z.as_path()], "archive.job.cancel", false, vec![]),
    ] {
        assert_eq!(send(paths, action, option).await, want, "{action} {option}");
    }
    r.config("open_action = \"browse\"").await;
    assert_eq!(send(vec![&z], "open", false).await, ["archive.browse.open"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_081_only_chosen_formats_are_claimed() {
    let r = Rig::new().await;
    r.fake.with(|w| w.file_ops.claimed.insert("zip".into()));
    r.answer(|k, v| {
        (k == "archive_dialog" && v["visible"] == true).then(|| {
            assert_eq!(v["fields"][0]["value"], "true");
            json!({ "button": "ok", "values": { "zip": "true", "7z": "true", "rar": "false" } })
        })
    });
    let done = r.run("archive.association.set", NONE, Origin::Settings).await.unwrap();
    assert_eq!(done.result.unwrap()["changed"], 1);
    assert_eq!(
        r.fake.with(|w| w.file_ops.claimed.iter().cloned().collect::<std::collections::BTreeSet<_>>()),
        ["7z", "zip"].map(String::from).into()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_030_033_browser_lists_searches_and_extracts() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("z.zip", &zip(&[("d/a.txt", "hello"), ("d/b.txt", "2"), ("c.txt", "3")]));
    r.run("archive.browse.open", &[&z], Origin::Panel).await.unwrap();
    let vm = r.sink.last("archive_browser").unwrap();
    let id = vm["id"].as_u64().unwrap();
    let names = |v: &Value| -> Vec<String> {
        v["rows"].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap().into()).collect()
    };
    assert_eq!(names(&vm), ["d", "c.txt"]);
    assert_eq!(vm["encodings"], json!([]));
    let send = |v: Value| {
        let r = r.clone();
        async move {
            let n = r.sink.count("archive_browser");
            let mut v = v;
            v["id"] = id.into();
            r.module.on_intent("browser", v).await;
            r.until(|| r.sink.count("archive_browser") > n).await;
            r.sink.last("archive_browser").unwrap()
        }
    };
    assert_eq!(names(&send(json!({ "intent": "toggle", "path": "d" })).await), ["d", "a.txt", "b.txt", "c.txt"]);
    assert_eq!(names(&send(json!({ "intent": "search", "text": "A.T" })).await), ["d/a.txt"]);
    send(json!({ "intent": "search", "text": "" })).await;
    send(json!({ "intent": "preview", "path": "d/a.txt" })).await;
    r.until(|| r.sink.last("archive_browser").unwrap()["preview"]["text"] == "hello").await;
    // 고른 항목만 푼다. 셸은 커맨드를 부를 뿐이다.
    let out = t.dir("out");
    r.pick(&out);
    r.module.on_intent("browser", json!({ "id": id, "intent": "extract", "paths": ["d"] })).await;
    r.until(|| r.invoked().iter().any(|c| c == "archive.extract.entries")).await;
    let call = r.calls.lock().last().unwrap().clone();
    r.handle(call).await.unwrap();
    assert_eq!(paths(&out), ["d", "d/a.txt", "d/b.txt"]);
    // 끌어내기: 정확히 받은 자리에 만든다 (FR-ARC-034).
    let to = t.path("dropped.txt");
    let v = json!({ "id": id, "intent": "promise", "token": 9, "path": "c.txt", "dest": to });
    r.module.on_intent("browser", v).await;
    r.until(|| r.sink.last("archive_promise").is_some()).await;
    assert_eq!(r.sink.last("archive_promise").unwrap(), json!({ "token": 9, "ok": true }));
    assert_eq!(std::fs::read(&to).unwrap(), b"3");
    // 창을 닫으면 워커도 끝난다.
    let v = send(json!({ "intent": "close" })).await;
    assert_eq!(v["visible"], false);
    r.until(|| r.launcher.live.load(Ordering::SeqCst) == 0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_036_nested_archives_open_in_a_new_window() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let inner = zip(&[("deep.txt", "1")]);
    let z = t.write("outer.zip", &RawZip::new().file(b"in.zip", &inner).build());
    r.run("archive.browse.open", &[&z], Origin::Panel).await.unwrap();
    let id = r.sink.last("archive_browser").unwrap()["id"].clone();
    r.module.on_intent("browser", json!({ "id": id, "intent": "open", "path": "in.zip" })).await;
    r.until(|| r.sink.last("archive_browser").unwrap()["title"] == "in.zip").await;
    let vm = r.sink.last("archive_browser").unwrap();
    assert_eq!(vm["rows"][0]["name"], "deep.txt");
    let nested = r.cache.path().join("archive-nested");
    assert!(paths(&nested).iter().any(|p| p.ends_with("in.zip")));
    r.module.on_intent("browser", json!({ "id": vm["id"], "intent": "close" })).await;
    r.until(|| !paths(&nested).iter().any(|p| p.ends_with("in.zip"))).await;
    assert_eq!(paths(t.0.path()), ["outer.zip"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_keeps_crashing_the_worker_is_named() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    let z = t.write("z.zip", &zip(&[("a", "1")]));
    r.launcher.crash.store(true, Ordering::SeqCst);
    let mut keys = Vec::new();
    for _ in 0..2 {
        keys.push(r.run("archive.extract.here", &[&z], Origin::Cli).await.unwrap_err().message().key);
    }
    assert_eq!(keys, ["archive.error.crashed", "archive.error.cannot_open"]);
    assert_eq!(paths(t.0.path()), ["z.zip"]);
    // 성공하면 다시 센다.
    r.launcher.crash.store(false, Ordering::SeqCst);
    r.run("archive.extract.here", &[&z], Origin::Cli).await.unwrap();
    r.launcher.crash.store(true, Ordering::SeqCst);
    let e = r.run("archive.extract.here", &[&z], Origin::Cli).await.unwrap_err();
    assert_eq!(e.message().key, "archive.error.crashed");
}

#[tokio::test(flavor = "multi_thread")]
async fn relative_and_missing_paths_are_refused() {
    let r = Rig::new().await;
    let bad = inv("archive.extract.smart", &[std::path::Path::new("./a.zip")], Origin::Cli);
    assert!(matches!(r.handle(bad).await, Err(CommandError::InvalidArg { .. })));
    assert!(matches!(
        r.run("archive.extract.smart", NONE, Origin::Rule("r".into())).await,
        Err(CommandError::InvalidArg { .. })
    ));
    let e = r.run("archive.extract.smart", &[std::path::Path::new("/nonexistent/a.zip")], Origin::Cli).await;
    assert_eq!(e.unwrap_err().message().key, "archive.error.not_found");
}

async fn until(f: impl Fn() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("기다리던 일이 일어나지 않았다");
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_066_long_jobs_post_a_notification_that_opens_their_result() {
    let t = Tmp::new();
    let quick = Rig::new().await;
    let z = t.write("a.zip", &zip(&[("a", "1"), ("b", "2")]));
    let y = t.write("b.zip", &zip(&[("a", "1"), ("b", "2")]));
    quick.run("archive.extract.smart", &[&z], Origin::Palette).await.unwrap();
    assert!(quick.fake.notifications().is_empty(), "짧은 작업은 HUD만");

    let r = Rig::build(Default::default(), Duration::ZERO).await;
    r.config("[extract]\nconflict = \"rename\"").await;
    r.run("archive.extract.smart", &[&z], Origin::Palette).await.unwrap();
    until(|| r.fake.notifications().len() == 1).await;
    let first = r.fake.notifications().remove(0);
    assert!(first.body.contains("a 2"), "{first:?}");
    assert_eq!(first.command, "archive.job.reveal");
    r.run("archive.extract.smart", &[&y], Origin::Palette).await.unwrap();
    until(|| r.fake.notifications().len() == 2).await;
    // 나중 작업이 끝난 뒤에 눌러도 그 알림의 결과를 연다.
    let args: Value = serde_json::from_str(&first.args_json).unwrap();
    let id = ArgValue::Str(args["id"].as_str().unwrap().into());
    r.handle(Invocation::new(first.command.as_str(), Origin::Panel).with_arg("id", id)).await.unwrap();
    assert_eq!(r.opened(), [t.path("a 2").to_str().unwrap()]);
    // 실패도 알린다. 알림을 보낼 수 없어도 결과는 그대로다.
    let bad = t.write("bad.zip", b"PK\x03\x04 broken");
    assert!(r.run("archive.extract.smart", &[&bad], Origin::Palette).await.is_err());
    r.fake.set_capability("notifications", x_pal::Capability::unsupported("pal.common.unsupported"));
    r.run("archive.extract.smart", &[&z], Origin::Palette).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_085_commands_use_the_file_manager_selection() {
    let (t, r) = (Tmp::new(), Rig::new().await);
    r.config("[extract]\nconflict = \"rename\"").await;
    let z = t.write("z.zip", &zip(&[("a", "1"), ("b", "2")]));
    let note = t.write("note.txt", b"x");
    let select = |v: Vec<&Path>| {
        let files = v.iter().map(|p| p.to_str().unwrap().to_string()).collect();
        r.fake.with(|w| w.launcher.selection = x_pal::Selected { text: None, files });
    };
    select(vec![&z, &note]);
    r.run("archive.extract.smart", NONE, Origin::Palette).await.unwrap();
    assert!(t.path("z/a").exists(), "압축 파일만 푼다");
    select(vec![&note]);
    r.run("archive.create.quick", NONE, Origin::Palette).await.unwrap();
    assert_eq!(paths(t.0.path()).iter().filter(|p| p.starts_with("note") && p.ends_with(".zip")).count(), 1);
    assert_eq!(r.sink.count("archive_pick"), 0);
    // 바깥 호출은 화면의 선택을 쓰지 않는다.
    assert!(r.run("archive.create.quick", NONE, Origin::Cli).await.is_err());
    // 권한이 없으면 파일 고르기로 넘어간다.
    let p = z.clone();
    r.answer(move |k, _| (k == "archive_pick").then(|| json!({ "paths": [p] })));
    r.fake.set_capability(
        "selection",
        x_pal::Capability::blocked("x", x_pal::Remedy::GrantPermission(x_pal::Permission::Accessibility)),
    );
    r.run("archive.extract.smart", NONE, Origin::Palette).await.unwrap();
    assert!(t.path("z 2/a").exists());
    assert_eq!(r.sink.count("archive_pick"), 1);
}
