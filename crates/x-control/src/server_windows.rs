//! 제어 API 서버의 Windows 전송: 이 사용자만 열 수 있는 명명된 파이프.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::pipe_name;
use crate::server::{ControlHandler, serve_conn};

/// 실행 중인 서버. 버리거나 [`shutdown`](Self::shutdown)하면 멈춘다. 파이프는 마지막 핸들이 닫히면 사라진다.
pub struct ControlServer {
    path: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ControlServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlServer").field("path", &self.path).finish_non_exhaustive()
    }
}

impl ControlServer {
    /// 파이프를 열고 받기 시작한다. `path`는 이름을 만드는 데만 쓴다. 같은 이름이 이미 있으면 실패한다.
    pub fn start(
        path: impl AsRef<Path>,
        handler: Arc<dyn ControlHandler>,
        rt: &tokio::runtime::Handle,
    ) -> io::Result<ControlServer> {
        let path = path.as_ref().to_path_buf();
        let name = pipe_name(&path);
        let first = {
            let _g = rt.enter();
            x_pal_windows::pipe::create(&name, true)?
        };
        let (stop_tx, stop_rx) = oneshot::channel();
        let task = rt.spawn(accept_loop(name, first, handler, stop_rx));
        Ok(ControlServer { path, stop: Some(stop_tx), task: Some(task) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 받기를 멈춘다. 이미 연결된 세션은 끊길 때까지 남는다.
    pub async fn shutdown(mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        if let Some(t) = self.task.take() {
            let _ = t.await;
        }
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

/// 다음 파이프를 먼저 만든 뒤 연결된 것을 넘긴다. 이름이 비는 순간이 없어야 남이 가로채지 못한다.
async fn accept_loop(
    name: String,
    mut pipe: NamedPipeServer,
    handler: Arc<dyn ControlHandler>,
    mut stop: oneshot::Receiver<()>,
) {
    loop {
        let r = tokio::select! {
            _ = &mut stop => break,
            r = pipe.connect() => r,
        };
        if let Err(e) = r {
            tracing::warn!(error = %e, "제어 파이프 연결 실패");
            // 연결 직후 끊긴 상대. 같은 파이프를 다시 쓴다.
            let _ = pipe.disconnect();
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            continue;
        }
        match x_pal_windows::pipe::create(&name, false) {
            Ok(next) => {
                let conn = std::mem::replace(&mut pipe, next);
                let pid = x_pal_windows::pipe::client_pid(&conn);
                let (rd, wr) = tokio::io::split(conn);
                tokio::spawn(serve_conn(rd, wr, pid, handler.clone()));
            }
            Err(e) => {
                tracing::warn!(error = %e, "제어 파이프를 더 만들지 못함");
                let _ = pipe.disconnect();
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
    }
}
