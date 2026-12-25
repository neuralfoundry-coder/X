//! 제어 소켓 서버.

#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
#[cfg(unix)]
use tokio::sync::oneshot;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use crate::{EVENT_METHOD, Request, Response, RpcError, SUBSCRIBE_METHOD};

/// 요청을 보낸 연결.
#[derive(Clone, Debug)]
pub struct Peer {
    /// 상대 프로세스. OS가 알려 주지 않으면 `None`이고, 처리기는 모르는 클라이언트로 다룬다.
    pub pid: Option<i32>,
    tx: mpsc::Sender<String>,
}

impl Peer {
    /// 이 연결로 알림 한 줄을 보낸다. 상대가 읽지 않아 밀리면 버린다.
    pub fn notify(&self, method: &str, params: Value) {
        let _ = self.tx.try_send(line(&json!({ "jsonrpc": "2.0", "method": method, "params": params })));
    }

    /// 연결 없이 부르는 시험용. 알림은 버려진다.
    pub fn detached(pid: Option<i32>) -> Self {
        Self { pid, tx: mpsc::channel(1).0 }
    }
}

/// 메서드 처리기. 에이전트가 구현한다.
#[async_trait::async_trait]
pub trait ControlHandler: Send + Sync + 'static {
    /// `params`가 없으면 빈 객체 `{}`가 온다.
    async fn call(&self, peer: &Peer, method: &str, params: Value) -> Result<Value, RpcError>;

    /// `events.subscribe`. 주제 목록(신호 ID, 커맨드 결과, 모듈 상태)을 받아 알림 `params`의 수신기를 돌려준다.
    /// `Err`는 그대로 응답 오류가 된다. 기본 구현은 구독을 지원하지 않는다.
    fn subscribe(&self, peer: &Peer, topics: Vec<String>) -> Result<broadcast::Receiver<Value>, RpcError> {
        let _ = (peer, topics);
        Err(RpcError::method_not_found(SUBSCRIBE_METHOD))
    }
}

/// 실행 중인 서버. 버리거나 [`shutdown`](Self::shutdown)하면 멈추고 소켓 파일을 지운다.
#[cfg(unix)]
pub struct ControlServer {
    path: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

#[cfg(unix)]
impl std::fmt::Debug for ControlServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlServer").field("path", &self.path).finish_non_exhaustive()
    }
}

/// 상대 프로세스의 유효 uid.
#[cfg(unix)]
fn peer_uid(s: &UnixStream) -> io::Result<u32> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
        getsockopt(s, PeerCredentials).map(|c| c.uid()).map_err(io::Error::from)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        nix::unistd::getpeereid(s).map(|(u, _)| u.as_raw()).map_err(io::Error::from)
    }
}

#[cfg(unix)]
impl ControlServer {
    /// 소켓을 열고 받기 시작한다. 경로에 남은 소켓이 있으면 듣는 쪽이 없을 때만 지운다
    /// (누가 듣고 있으면 `AddrInUse`).
    pub fn start(
        path: impl AsRef<Path>,
        handler: Arc<dyn ControlHandler>,
        rt: &tokio::runtime::Handle,
    ) -> io::Result<ControlServer> {
        let path = path.as_ref().to_path_buf();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        if path.exists() {
            if std::os::unix::net::UnixStream::connect(&path).is_ok() {
                return Err(io::Error::new(io::ErrorKind::AddrInUse, "control socket in use"));
            }
            std::fs::remove_file(&path)?;
        }
        let std_listener = std::os::unix::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        std_listener.set_nonblocking(true)?;
        let listener = {
            let _g = rt.enter();
            UnixListener::from_std(std_listener)?
        };
        let (stop_tx, stop_rx) = oneshot::channel();
        let task = rt.spawn(accept_loop(listener, handler, stop_rx));
        Ok(ControlServer { path, stop: Some(stop_tx), task: Some(task) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 받기를 멈추고 소켓 파일을 지운다. 이미 연결된 세션은 끊길 때까지 남는다.
    pub async fn shutdown(mut self) {
        self.stop_inner();
        if let Some(t) = self.task.take() {
            let _ = t.await;
        }
    }

    fn stop_inner(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
impl Drop for ControlServer {
    fn drop(&mut self) {
        self.stop_inner();
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

#[cfg(unix)]
async fn accept_loop(listener: UnixListener, handler: Arc<dyn ControlHandler>, mut stop: oneshot::Receiver<()>) {
    let my_uid = nix::unistd::geteuid().as_raw();
    loop {
        tokio::select! {
            _ = &mut stop => break,
            r = listener.accept() => match r {
                Ok((stream, _)) => {
                    match peer_uid(&stream) {
                        Ok(uid) if uid == my_uid => {
                            let pid = stream.peer_cred().ok().and_then(|c| c.pid());
                            let (rd, wr) = stream.into_split();
                            tokio::spawn(serve_conn(rd, wr, pid, handler.clone()));
                        }
                        Ok(_) => tracing::warn!("제어 소켓: 다른 사용자의 연결을 거부"),
                        Err(e) => tracing::warn!(error = %e, "제어 소켓: 상대 확인 실패"),
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "제어 소켓 accept 실패");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
    }
}

fn line(v: &impl serde::Serialize) -> String {
    serde_json::to_string(v)
        .unwrap_or_else(|_| r#"{"jsonrpc":"2.0","error":{"code":-32603,"message":"serialize"},"id":null}"#.to_string())
}

/// 연결 하나를 끝까지 처리한다. 상대가 우리 사용자인지는 부르는 쪽이 이미 확인했다.
pub(crate) async fn serve_conn(
    rd: impl AsyncRead + Unpin,
    mut wr: impl AsyncWrite + Unpin + Send + 'static,
    pid: Option<i32>,
    handler: Arc<dyn ControlHandler>,
) {
    let (tx, mut rx) = mpsc::channel::<String>(256);
    let peer = Peer { pid, tx: tx.clone() };
    let writer = tokio::spawn(async move {
        while let Some(mut l) = rx.recv().await {
            l.push('\n');
            if wr.write_all(l.as_bytes()).await.is_err() || wr.flush().await.is_err() {
                break;
            }
        }
    });
    let mut subs: Vec<JoinHandle<()>> = Vec::new();
    let mut lines = BufReader::new(rd).lines();
    while let Ok(Some(l)) = lines.next_line().await {
        if l.trim().is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str::<Value>(&l) {
            Err(e) => {
                let _ = tx
                    .send(line(&Response::err(Value::Null, RpcError::new(RpcError::PARSE_ERROR, e.to_string()))))
                    .await;
                continue;
            }
            Ok(v) => match serde_json::from_value::<Request>(v.clone()) {
                Ok(r) if r.jsonrpc == "2.0" => r,
                _ => {
                    let id = v.get("id").cloned().unwrap_or(Value::Null);
                    let _ = tx
                        .send(line(&Response::err(id, RpcError::new(RpcError::INVALID_REQUEST, "invalid request"))))
                        .await;
                    continue;
                }
            },
        };
        let params = req.params.unwrap_or_else(|| json!({}));
        if req.method == SUBSCRIBE_METHOD {
            let topics = parse_topics(&params);
            let resp = match handler.subscribe(&peer, topics) {
                Ok(mut brx) => {
                    let tx2 = tx.clone();
                    subs.push(tokio::spawn(async move {
                        loop {
                            match brx.recv().await {
                                Ok(p) => {
                                    let n = json!({ "jsonrpc": "2.0", "method": EVENT_METHOD, "params": p });
                                    if tx2.send(line(&n)).await.is_err() {
                                        break;
                                    }
                                }
                                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                                Err(broadcast::error::RecvError::Closed) => break,
                            }
                        }
                    }));
                    Ok(json!({ "subscribed": true }))
                }
                Err(e) => Err(e),
            };
            if let Some(id) = req.id {
                let r = match resp {
                    Ok(v) => Response::ok(id, v),
                    Err(e) => Response::err(id, e),
                };
                let _ = tx.send(line(&r)).await;
            }
            continue;
        }
        let h = handler.clone();
        let tx2 = tx.clone();
        let peer = peer.clone();
        // 연결이 끊겨도 진행 중인 커맨드는 끝까지 실행한다 (응답만 버린다).
        tokio::spawn(async move {
            // 처리기 패닉이 연결을 멈춘 채 두지 않도록 오류 응답으로 바꾼다.
            let res = match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(h.call(
                &peer,
                &req.method,
                params,
            )))
            .await
            {
                Ok(r) => r,
                Err(_) => Err(RpcError::internal("handler panicked")),
            };
            if let Some(id) = req.id {
                let r = match res {
                    Ok(v) => Response::ok(id, v),
                    Err(e) => Response::err(id, e),
                };
                let _ = tx2.send(line(&r)).await;
            }
        });
    }
    // 연결이 끊기면 구독을 정리한다.
    for s in subs {
        s.abort();
    }
    drop(tx);
    drop(peer);
    let _ = writer.await;
}

/// `["a","b"]` 또는 `{"topics":["a","b"]}`.
fn parse_topics(p: &Value) -> Vec<String> {
    let arr = p.as_array().or_else(|| p.get("topics").and_then(Value::as_array));
    arr.map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
}
