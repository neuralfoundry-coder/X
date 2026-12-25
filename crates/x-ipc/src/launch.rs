//! 작업 프로세스를 띄우고 작업 하나를 맡기는 에이전트 쪽 코드. 압축과 캡처 모듈이 함께 쓴다.

use std::io;
use std::os::fd::BorrowedFd;
use std::sync::Arc;
use std::time::Duration;

use crate::archive::{FromWorker, Job, ToWorker};
use crate::{FrameError, PROTOCOL_VERSION, Receiver, Sender, WorkerProcess};

/// 띄운 워커. 버리면 끝난다.
pub trait Worker: Send {
    fn kill(&mut self);
}

impl Worker for WorkerProcess {
    fn kill(&mut self) {
        WorkerProcess::kill(self);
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
}

pub type SharedLauncher = Arc<dyn Launcher>;

/// 앱 번들 안, 실행 파일 옆의 `x-worker`.
#[derive(Debug, Default)]
pub struct ProcessLauncher;

impl Launcher for ProcessLauncher {
    fn launch(&self, background: bool) -> io::Result<Link> {
        let exe = std::env::current_exe()?;
        let name = if cfg!(windows) { "x-worker.exe" } else { "x-worker" };
        let (p, tx, rx) = WorkerProcess::spawn(&exe.with_file_name(name), background)?;
        Ok(Link { tx, rx, worker: Box::new(p) })
    }
}

/// 첫 인사를 기다리는 시간. 실행 파일의 첫 검사(공증 확인)로 늦을 수 있어 넉넉히 둔다.
const HELLO: Duration = Duration::from_secs(10);

impl Link {
    /// 버전을 맞추고 작업과 핸들을 넘긴다. 워커가 답하지 않으면 [`HELLO`] 뒤에 오류로 끝난다.
    pub fn begin(&mut self, job: Job, fds: &[BorrowedFd<'_>]) -> Result<(), FrameError> {
        self.begin_within(job, fds, HELLO)
    }

    pub fn begin_within(&mut self, job: Job, fds: &[BorrowedFd<'_>], wait: Duration) -> Result<(), FrameError> {
        let before = self.rx.patience(Some(wait))?;
        let r = self.greet(job, fds);
        self.rx.patience(before)?;
        r
    }

    fn greet(&mut self, job: Job, fds: &[BorrowedFd<'_>]) -> Result<(), FrameError> {
        self.tx.send(&ToWorker::Hello { version: PROTOCOL_VERSION })?;
        match self.rx.recv()? {
            FromWorker::Hello { version: PROTOCOL_VERSION } => {}
            _ => return Err(FrameError::Malformed),
        }
        self.tx.send_with(&ToWorker::Start(Box::new(job)), fds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::JobKind;

    struct Nobody;

    impl Worker for Nobody {
        fn kill(&mut self) {}
    }

    #[test]
    fn a_silent_worker_does_not_hold_the_agent() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let (tx, rx) = crate::channel(a).unwrap();
        let mut l = Link { tx, rx, worker: Box::new(Nobody) };
        let t = std::time::Instant::now();
        assert!(l.begin_within(Job::held(JobKind::Image, "", 0), &[], Duration::from_millis(50)).is_err());
        assert!(t.elapsed() < Duration::from_secs(5));
        // 작업이 시작된 뒤의 기다림에는 이 제한이 남지 않는다.
        assert_eq!(l.rx.patience(None).unwrap(), None);
    }
}
