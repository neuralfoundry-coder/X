//! 작업 프로세스를 띄우고 작업 하나를 맡기는 에이전트 쪽 코드. 압축과 캡처 모듈이 함께 쓴다.

use std::io;
use std::sync::Arc;

use crate::archive::{FromWorker, Job, JobKind, ToWorker};
use crate::{FrameError, HandleRef, PROTOCOL_VERSION, Receiver, Sender, WorkerProcess};

/// 띄운 워커. 버리면 끝난다.
pub trait Worker: Send {
    fn kill(&mut self);

    /// 스테이징 폴더를 쓸 수 있게 한다. 워커가 스스로 격리에 들어가는 OS에서는 할 일이 없다.
    fn admit(&mut self, _staging: HandleRef<'_>) -> io::Result<()> {
        Ok(())
    }
}

impl Worker for WorkerProcess {
    fn kill(&mut self) {
        WorkerProcess::kill(self);
    }

    #[cfg(windows)]
    fn admit(&mut self, staging: HandleRef<'_>) -> io::Result<()> {
        self.grant(staging)
    }
}

pub struct Link {
    pub tx: Sender,
    pub rx: Receiver,
    pub worker: Box<dyn Worker>,
}

/// 워커를 띄우는 방법. 시험에서는 스레드로 바꾼다.
pub trait Launcher: Send + Sync {
    fn launch(&self, background: bool) -> io::Result<Link>;

    /// 맡길 일을 알고 띄운다. Windows는 띄울 때 격리의 종류를 정해야 한다.
    fn launch_for(&self, _kind: &JobKind, background: bool) -> io::Result<Link> {
        self.launch(background)
    }
}

pub type SharedLauncher = Arc<dyn Launcher>;

/// 앱 번들 안, 실행 파일 옆의 `x-worker`.
#[derive(Debug, Default)]
pub struct ProcessLauncher;

impl Launcher for ProcessLauncher {
    fn launch(&self, background: bool) -> io::Result<Link> {
        start(background, false)
    }

    fn launch_for(&self, kind: &JobKind, background: bool) -> io::Result<Link> {
        start(background, matches!(kind, JobKind::Create(_)))
    }
}

fn start(background: bool, walks: bool) -> io::Result<Link> {
    let exe = std::env::current_exe()?;
    let name = if cfg!(windows) { "x-worker.exe" } else { "x-worker" };
    let (p, tx, rx) = WorkerProcess::spawn(&exe.with_file_name(name), background, walks)?;
    Ok(Link { tx, rx, worker: Box::new(p) })
}

impl Link {
    /// 버전을 맞추고 작업과 핸들을 넘긴다.
    pub fn begin(&mut self, job: Job, fds: &[HandleRef<'_>]) -> Result<(), FrameError> {
        if let (true, Some(dir)) = (job.staging, fds.last()) {
            self.worker.admit(*dir)?;
        }
        self.tx.send(&ToWorker::Hello { version: PROTOCOL_VERSION })?;
        match self.rx.recv()? {
            FromWorker::Hello { version: PROTOCOL_VERSION } => {}
            _ => return Err(FrameError::Malformed),
        }
        self.tx.send_with(&ToWorker::Start(Box::new(job)), fds)
    }
}
