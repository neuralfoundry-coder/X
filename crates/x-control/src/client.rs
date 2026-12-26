//! 블로킹 클라이언트 (`xctl`용).

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::{EVENT_METHOD, Request, Response, RpcError, SUBSCRIBE_METHOD};

#[cfg(unix)]
type Conn = std::os::unix::net::UnixStream;
/// 파이프는 파일로 열린다. 요청과 응답이 번갈아 오가므로 한 핸들을 나눠 써도 된다.
#[cfg(windows)]
type Conn = std::fs::File;

#[cfg(unix)]
fn open(path: &Path) -> io::Result<Conn> {
    Conn::connect(path)
}

#[cfg(windows)]
fn open(path: &Path) -> io::Result<Conn> {
    use std::os::windows::fs::OpenOptionsExt;
    // 서버가 우리 권한을 빌려 쓰지 못하게 한다 (SECURITY_IDENTIFICATION).
    const IDENTIFICATION: u32 = 0x0001_0000;
    const PIPE_BUSY: i32 = 231;
    let name = crate::pipe_name(path);
    for _ in 0..20 {
        match std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(IDENTIFICATION).open(&name) {
            // 서버가 다음 파이프를 만드는 짧은 틈.
            Err(e) if e.raw_os_error() == Some(PIPE_BUSY) => std::thread::sleep(Duration::from_millis(50)),
            r => return r,
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// 소켓이 없거나 연결이 거부됨 → 에이전트가 실행 중이 아니다 (xctl 종료 코드 69).
    #[error("agent not running: {0}")]
    NotRunning(io::Error),
    #[error("io: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Rpc(RpcError),
    #[error("protocol: {0}")]
    Protocol(String),
}

/// 서버가 보낸 알림.
#[derive(Clone, Debug, PartialEq)]
pub struct Notification {
    pub method: String,
    pub params: Value,
}

pub struct ControlClient {
    reader: BufReader<Conn>,
    writer: Conn,
    next_id: u64,
    pending: VecDeque<Notification>,
}

impl std::fmt::Debug for ControlClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlClient").field("next_id", &self.next_id).finish_non_exhaustive()
    }
}

impl ControlClient {
    pub fn connect(path: impl AsRef<Path>) -> Result<ControlClient, ClientError> {
        let s = open(path.as_ref()).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => ClientError::NotRunning(e),
            _ => ClientError::Io(e),
        })?;
        let writer = s.try_clone()?;
        Ok(ControlClient { reader: BufReader::new(s), writer, next_id: 1, pending: VecDeque::new() })
    }

    /// 읽기 시간 제한 (`None`은 무제한). Windows 파이프에는 없다.
    #[cfg(unix)]
    pub fn set_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.writer.set_read_timeout(t)
    }

    fn read_msg(&mut self) -> Result<Value, ClientError> {
        let mut l = String::new();
        loop {
            l.clear();
            if self.reader.read_line(&mut l)? == 0 {
                return Err(ClientError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed")));
            }
            if !l.trim().is_empty() {
                return serde_json::from_str(&l).map_err(|e| ClientError::Protocol(e.to_string()));
            }
        }
    }

    /// 요청을 보내고 같은 id의 응답을 기다린다. 기다리는 동안 온 알림은 쌓아 둔다.
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, ClientError> {
        let mut queued = Vec::new();
        let r = self.call_with(method, params, |n| queued.push(n));
        self.pending.extend(queued);
        r
    }

    /// `call`과 같지만 기다리는 동안 온 알림을 바로 넘긴다 (진행률).
    pub fn call_with(
        &mut self,
        method: &str,
        params: Value,
        mut on_notify: impl FnMut(Notification),
    ) -> Result<Value, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let req = Request { jsonrpc: "2.0".into(), method: method.into(), params: Some(params), id: Some(json!(id)) };
        let mut s = serde_json::to_string(&req).map_err(|e| ClientError::Protocol(e.to_string()))?;
        s.push('\n');
        self.writer.write_all(s.as_bytes())?;
        self.writer.flush()?;
        loop {
            let v = self.read_msg()?;
            if v.get("id").is_none() {
                if let Some(m) = v.get("method").and_then(Value::as_str) {
                    on_notify(Notification {
                        method: m.to_string(),
                        params: v.get("params").cloned().unwrap_or(Value::Null),
                    });
                }
                continue;
            }
            let resp: Response = serde_json::from_value(v).map_err(|e| ClientError::Protocol(e.to_string()))?;
            if resp.id != json!(id) {
                // 다른 요청의 응답 (이 클라이언트는 한 번에 하나만 보내므로 무시).
                if resp.id.is_null()
                    && let Some(e) = resp.error
                {
                    return Err(ClientError::Rpc(e));
                }
                continue;
            }
            return match (resp.result, resp.error) {
                (_, Some(e)) => Err(ClientError::Rpc(e)),
                (Some(r), None) => Ok(r),
                (None, None) => Ok(Value::Null),
            };
        }
    }

    /// `events.subscribe`를 부른다. 이후 [`next_event`](Self::next_event)로 받는다.
    pub fn subscribe(&mut self, topics: &[String]) -> Result<Value, ClientError> {
        self.call(SUBSCRIBE_METHOD, json!({ "topics": topics }))
    }

    /// 다음 알림 (블로킹).
    pub fn next_notification(&mut self) -> Result<Notification, ClientError> {
        if let Some(n) = self.pending.pop_front() {
            return Ok(n);
        }
        loop {
            let v = self.read_msg()?;
            if v.get("id").is_none()
                && let Some(m) = v.get("method").and_then(Value::as_str)
            {
                return Ok(Notification {
                    method: m.to_string(),
                    params: v.get("params").cloned().unwrap_or(Value::Null),
                });
            }
        }
    }

    /// 다음 `event` 알림의 `params`.
    pub fn next_event(&mut self) -> Result<Value, ClientError> {
        loop {
            let n = self.next_notification()?;
            if n.method == EVENT_METHOD {
                return Ok(n.params);
            }
        }
    }
}
