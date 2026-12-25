//! 07 §9.2 제어 API.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::broadcast;
use x_control::*;

struct Dummy {
    events: broadcast::Sender<Value>,
}

#[async_trait::async_trait]
impl ControlHandler for Dummy {
    async fn call(&self, peer: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "app.status" => Ok(json!({ "version": "0.1.0", "safe_mode": false })),
            "echo" => Ok(params),
            "slow" => {
                peer.notify("progress", json!({ "run": 7, "fraction": 0.5 }));
                Ok(json!({ "pid": peer.pid }))
            }
            "command.run" => {
                Err(RpcError::new(RpcError::COMMAND_FAILED, "unknown command").with_data(json!({ "exit_code": 64 })))
            }
            _ => Err(RpcError::method_not_found(method)),
        }
    }

    fn subscribe(&self, _: &Peer, topics: Vec<String>) -> Result<broadcast::Receiver<Value>, RpcError> {
        assert_eq!(topics, vec!["power.awake.active".to_string()]);
        Ok(self.events.subscribe())
    }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

fn start(dir: &std::path::Path, rt: &tokio::runtime::Runtime) -> (ControlServer, broadcast::Sender<Value>) {
    let (tx, _) = broadcast::channel(16);
    let h = Arc::new(Dummy { events: tx.clone() });
    let s = ControlServer::start(dir.join("run/control.sock"), h, rt.handle()).unwrap();
    (s, tx)
}

#[test]
fn round_trip_and_permissions() {
    let t = tempfile::tempdir().unwrap();
    let rt = rt();
    let (srv, _tx) = start(t.path(), &rt);
    let sock = t.path().join("run/control.sock");
    assert_eq!(std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::metadata(t.path().join("run")).unwrap().permissions().mode() & 0o777, 0o700);

    // 같은 uid는 받아들인다
    let mut c = ControlClient::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(c.call("app.status", json!({})).unwrap()["version"], "0.1.0");
    assert_eq!(c.call("echo", json!({"a": [1, 2]})).unwrap(), json!({"a": [1, 2]}));
    match c.call("nope", json!({})) {
        Err(ClientError::Rpc(e)) => assert_eq!(e.code, RpcError::METHOD_NOT_FOUND),
        other => panic!("{other:?}"),
    }
    match c.call("command.run", json!({"id": "x.y.z"})) {
        Err(ClientError::Rpc(e)) => assert_eq!(e.exit_code(), Some(64)),
        other => panic!("{other:?}"),
    }
    drop(srv);
    assert!(!sock.exists(), "멈추면 소켓 파일을 지운다");
    assert!(matches!(ControlClient::connect(&sock), Err(ClientError::NotRunning(_))));
}

#[test]
fn malformed_lines_get_errors() {
    use std::io::{BufRead, BufReader, Write};
    let t = tempfile::tempdir().unwrap();
    let rt = rt();
    let (_srv, _tx) = start(t.path(), &rt);
    let mut s = std::os::unix::net::UnixStream::connect(t.path().join("run/control.sock")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(b"{not json\n{\"jsonrpc\":\"1.0\",\"method\":\"x\",\"id\":7}\n").unwrap();
    let mut r = BufReader::new(s);
    let mut l = String::new();
    r.read_line(&mut l).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&l).unwrap()["error"]["code"], RpcError::PARSE_ERROR);
    l.clear();
    r.read_line(&mut l).unwrap();
    let v: Value = serde_json::from_str(&l).unwrap();
    assert_eq!(v["error"]["code"], RpcError::INVALID_REQUEST);
    assert_eq!(v["id"], 7);
}

#[test]
fn stale_socket_is_removed_but_live_one_is_kept() {
    let t = tempfile::tempdir().unwrap();
    let sock = t.path().join("run/control.sock");
    std::fs::create_dir_all(sock.parent().unwrap()).unwrap();
    // 듣는 쪽 없는 소켓 파일
    drop(std::os::unix::net::UnixListener::bind(&sock).unwrap());
    assert!(sock.exists());
    let rt = rt();
    let (srv, _tx) = start(t.path(), &rt);
    assert!(ControlClient::connect(&sock).is_ok());
    // 이미 듣고 있으면 두 번째 서버는 실패
    let (tx, _) = broadcast::channel(1);
    let err = ControlServer::start(&sock, Arc::new(Dummy { events: tx }), rt.handle()).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
    drop(srv);
}

#[test]
fn notifications_stream() {
    let t = tempfile::tempdir().unwrap();
    let rt = rt();
    let (_srv, tx) = start(t.path(), &rt);
    let mut c = ControlClient::connect(t.path().join("run/control.sock")).unwrap();
    c.set_timeout(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(c.subscribe(&["power.awake.active".to_string()]).unwrap(), json!({"subscribed": true}));
    tx.send(json!({"id": "power.awake.active", "value": true})).unwrap();
    tx.send(json!({"id": "power.awake.active", "value": false})).unwrap();
    assert_eq!(c.next_event().unwrap()["value"], true);
    // 알림 사이에 요청을 끼워도 섞이지 않는다
    assert_eq!(c.call("app.status", json!({})).unwrap()["safe_mode"], false);
    assert_eq!(c.next_event().unwrap()["value"], false);
}

/// FR-CMD-034, 045: 진행 알림이 응답보다 먼저 오고, 서버는 상대 프로세스를 안다.
#[test]
fn fr_cmd_034_progress_notifications_and_peer() {
    let dir = tempfile::tempdir().unwrap();
    let rt = rt();
    let (server, _tx) = start(dir.path(), &rt);
    let mut c = ControlClient::connect(server.path()).unwrap();
    let mut seen = Vec::new();
    let r = c.call_with("slow", json!({}), |n| seen.push(n)).unwrap();
    assert_eq!(r["pid"], std::process::id());
    assert_eq!((seen.len(), seen[0].method.as_str()), (1, "progress"));
    assert_eq!(seen[0].params["run"], 7);
}
