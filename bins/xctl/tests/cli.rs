//! specs/10 §8.8 xctl.
#![cfg(target_os = "macos")]

use std::process::Command;
use std::sync::Arc;

use serde_json::{Value, json};
use x_control::{ControlHandler, ControlServer, RpcError};

fn xctl(home: &std::path::Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_xctl"));
    c.env("HOME", home).env("TMPDIR", home.join("tmp")).env("LANG", "ko_KR.UTF-8").env_remove("X_CONFIG_DIR");
    c.env_remove("LC_ALL").env_remove("LC_MESSAGES");
    c
}

fn dirs_for(home: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let support = home.join("Library/Application Support/X");
    let uid = std::process::Command::new("id").arg("-u").output().unwrap();
    let uid = String::from_utf8(uid.stdout).unwrap().trim().to_string();
    (support.join("data"), home.join("tmp").join(format!("x-{uid}")).join("control.sock"))
}

#[test]
fn not_running_exits_69() {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(t.path().join("tmp")).unwrap();
    let out = xctl(t.path()).arg("status").output().unwrap();
    assert_eq!(out.status.code(), Some(69));
    assert_eq!(String::from_utf8_lossy(&out.stderr).trim(), "X가 실행 중이 아닙니다");
}

#[test]
fn safe_mode_writes_marker_and_recover_without_agent() {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(t.path().join("tmp")).unwrap();
    let out = xctl(t.path()).arg("safe-mode").output().unwrap();
    assert!(out.status.success());
    let (data, _) = dirs_for(t.path());
    assert!(data.join("safe-mode-next").exists());

    {
        let db = x_store::StateDb::open(data.join("state.db")).unwrap();
        x_core::store::Ledger::record(&db, "power", "charge_limit", json!(100)).unwrap();
    }
    let out = xctl(t.path()).args(["--json", "recover"]).output().unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v[0]["module"], "power");
    assert_eq!(v[0]["original"], 100);
}

struct H;

#[async_trait::async_trait]
impl ControlHandler for H {
    async fn call(&self, _: &x_control::Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        match (method, params["id"].as_str()) {
            ("command.run", Some("power.awake.start")) => {
                assert_eq!(params["args"]["duration"], "2h");
                assert_eq!(params["args"]["secret"], "pw");
                Ok(json!({"status": "done", "result": null, "message": null, "undoable": true}))
            }
            ("command.run", _) => {
                Err(RpcError::new(RpcError::COMMAND_FAILED, "unknown").with_data(json!({"exit_code": 64})))
            }
            ("config.get", _) => Ok(json!("ko")),
            _ => Err(RpcError::method_not_found(method)),
        }
    }
}

#[test]
fn run_passes_args_and_exit_codes() {
    use std::io::Write;
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(t.path().join("tmp")).unwrap();
    let (_, sock) = dirs_for(t.path());
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let _srv = ControlServer::start(&sock, Arc::new(H), rt.handle()).unwrap();

    let mut child = xctl(t.path())
        .args(["--json", "run", "power.awake.start", "--arg", "duration=2h", "--arg-stdin", "secret"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"pw\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["status"], "done");

    let out = xctl(t.path()).args(["run", "nope.nope.nope"]).output().unwrap();
    assert_eq!(out.status.code(), Some(64));

    let out = xctl(t.path()).args(["config", "get", "settings.language"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ko");
}

/// 신뢰할 수 없는 파일은 이 숨은 프로세스에서만 해석한다 (FR-SET-016, FR-SET-070).
#[test]
fn fr_set_016_import_parser_runs_in_its_own_process() {
    use std::io::Write;
    let t = tempfile::tempdir().unwrap();
    let ask = |input: &[u8]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_xctl"));
        c.arg("__import").env_clear().stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped());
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
    // 도움말에는 나오지 않는다.
    let help = xctl(t.path()).arg("--help").output().unwrap();
    assert!(!String::from_utf8_lossy(&help.stdout).contains("__import"));
}
