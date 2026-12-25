//! 암호가 로그·화면·결과 어디에도 남지 않는지 실제로 모아서 본다 (FR-ARC-058, specs/04 §13).
//! 로그 받는 쪽은 프로세스 전체의 것이라 시험 하나만 둔다.
#![cfg(unix)]

#[path = "../../x-archive/tests/common/mod.rs"]
mod common;
mod rig;

use std::io::Write;
use std::sync::{Arc, Mutex};

use common::Tmp;
use rig::*;
use serde_json::json;
use x_core::{ArgValue, Origin};
use x_ipc::archive::{CreateFormat, CreateOpts, Secret};
use x_mod_archive::memory::{SavedPassword, save_passwords};

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

const RIGHT: &str = "Ssap-맞음-7731";
const WRONG: &str = "Ssap-틀림-7731";
const SAVED: &str = "Ssap-저장-7731";

#[tokio::test(flavor = "multi_thread")]
async fn fr_arc_058_passwords_never_reach_logs_views_or_results() {
    let log = Log::default();
    let sink = log.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || sink.clone())
        .init();
    tracing::info!("기록이 모인다");

    let (t, r) = (Tmp::new(), Rig::new().await);
    let mut seen = String::new();
    let saved = SavedPassword { label: "목록".into(), password: Secret::new(SAVED), last_used: 1 };
    save_passwords(&r.fake, &[saved]).unwrap();
    let src = t.write("src/기밀문서.txt", b"secret");
    for (i, format) in [CreateFormat::Zip, CreateFormat::SevenZ].into_iter().enumerate() {
        // 만들기, 인자로 풀기(틀린 것과 맞는 것), 창에 입력하기(틀린 뒤 맞음), 저장된 것으로 검사·목록.
        let call = inv("archive.create.quick", &[&src], Origin::Cli)
            .with_arg("format", ArgValue::Str(format.id().into()))
            .with_arg("password", ArgValue::Str(RIGHT.into()))
            .with_arg("dest", ArgValue::Str(t.dir(&format!("made{i}")).to_str().unwrap().into()));
        let v = r.handle(call).await.unwrap().result.unwrap();
        let z = std::path::PathBuf::from(v["files"][0].as_str().unwrap());
        seen += &v.to_string();
        for pw in [WRONG, RIGHT] {
            let call = inv("archive.extract.here", &[&z], Origin::Cli).with_arg("password", ArgValue::Str(pw.into()));
            seen += &format!("{:?}", r.handle(call).await);
        }
        let n = std::sync::atomic::AtomicU32::new(0);
        r.answer(move |k, v| {
            if k != "archive_dialog" || v["visible"] != true {
                return None;
            }
            let i = n.load(std::sync::atomic::Ordering::SeqCst);
            // 틀렸다는 안내가 붙은 뒤에만 다시 답한다.
            if i == 1 && v["error"] == "" {
                return None;
            }
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let pw = if i == 0 { WRONG } else { RIGHT };
            Some(json!({ "button": "ok", "values": { "password": pw, "save": "true" } }))
        });
        seen += &format!("{:?}", r.run("archive.verify.run", &[&z], Origin::Panel).await.unwrap());
        seen += &format!("{:?}", r.run("archive.browse.list", &[&z], Origin::Cli).await.unwrap());
        r.run("archive.browse.open", &[&z], Origin::Panel).await.unwrap();
        // 틀린 저장 암호로 끝나는 실패.
        let o = CreateOpts { password: Some(Secret::new("other")), ..common::create_opts(format, "x") };
        common::create(std::slice::from_ref(&src), &t.dir(&format!("other{i}")), o).unwrap();
        seen += &format!("{:?}", r.run("archive.extract.here", &[t.path(&format!("other{i}/x"))], Origin::Cli).await);
    }
    // 죽은 워커에 대한 기록도 본다.
    r.launcher.crash.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = r.run("archive.verify.run", &[&src], Origin::Cli).await;

    for (kind, v) in r.sink.views.lock().iter() {
        seen += &format!("{kind} {v}");
    }
    seen += &format!("{:?}", r.sink.huds.lock());
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("기록이 모인다") && log.contains("작업 프로세스가 비정상 종료했다"), "{log}");
    for secret in [RIGHT, WRONG, SAVED, "Ssap"] {
        assert!(!log.contains(secret), "로그에 암호가 있다");
        assert!(!seen.contains(secret), "화면이나 결과에 암호가 있다");
    }
    // 이름과 경로도 로그에는 남지 않는다 (specs/04 §12).
    assert!(!log.contains("기밀문서") && !log.contains(t.0.path().to_str().unwrap()), "{log}");
}
