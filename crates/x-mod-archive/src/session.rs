//! 작업 프로세스 하나와의 대화.

use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::mpsc;
use x_ipc::Sender;
use x_ipc::archive::{Failure, FromWorker, Job, JobKind, ToWorker};
pub use x_ipc::launch::{Launcher, Link, ProcessLauncher, SharedLauncher, Worker};

/// 진행 소식이 이만큼 없으면 멈춘 것으로 본다 (specs/04 §11).
pub const STALL: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq, Eq)]
pub enum End {
    /// 작업 프로세스가 죽었거나 깨진 메시지를 보냈다.
    Crashed,
    /// 60초 동안 소식이 없다.
    Stalled,
    /// 원본을 열 수 없다.
    Source(io::ErrorKind),
    /// 워커를 띄우지 못했다.
    Launch,
    Failure(Failure),
}

impl From<Failure> for End {
    fn from(f: Failure) -> Self {
        End::Failure(f)
    }
}

pub struct Session {
    tx: Sender,
    rx: mpsc::Receiver<Option<FromWorker>>,
    worker: Option<Box<dyn Worker>>,
}

impl Session {
    /// 워커를 띄우고 핸들을 넘긴다. 블로킹 풀에서 부른다.
    pub fn open(
        launcher: &dyn Launcher,
        kind: JobKind,
        sources: &[PathBuf],
        staging: Option<&Path>,
        background: bool,
    ) -> Result<Self, End> {
        let files: Vec<File> = sources
            .iter()
            .map(PathBuf::as_path)
            .chain(staging)
            .map(|p| File::open(p).map_err(|e| End::Source(e.kind())))
            .collect::<Result<_, _>>()?;
        let names = sources.iter().map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
        let mut link = launcher.launch(background).map_err(|e| {
            tracing::error!(kind = %e.kind(), "작업 프로세스를 띄우지 못함");
            End::Launch
        })?;
        let fds: Vec<_> = files.iter().map(|f| f.as_fd()).collect();
        if let Err(e) = link.begin(Job { kind, sources: names, staging: staging.is_some() }, &fds) {
            tracing::error!(error = %e, "작업 프로세스와 인사하지 못함");
            link.worker.kill();
            return Err(End::Launch);
        }
        let Link { tx, mut rx, worker } = link;
        // 받는 쪽은 블로킹이라 스레드 하나가 맡는다. 화면이 밀리면 워커도 기다리도록 통로를 좁게 둔다.
        let (up, down) = mpsc::channel(64);
        std::thread::Builder::new()
            .name("x-archive-rx".into())
            .spawn(move || {
                loop {
                    let m = rx.recv::<FromWorker>().ok();
                    let last = m.is_none();
                    if up.blocking_send(m).is_err() || last {
                        return;
                    }
                }
            })
            .map_err(|_| End::Launch)?;
        Ok(Self { tx, rx: down, worker: Some(worker) })
    }

    pub fn sender(&self) -> Sender {
        self.tx.clone()
    }

    pub fn send(&self, m: &ToWorker) -> Result<(), End> {
        self.tx.send(m).map_err(|_| End::Crashed)
    }

    /// 다음 소식. `paused`가 참인 동안에는 침묵을 세지 않는다.
    pub async fn next(&mut self, paused: impl Fn() -> bool) -> Result<FromWorker, End> {
        loop {
            match tokio::time::timeout(STALL, self.rx.recv()).await {
                Ok(Some(Some(FromWorker::Failed(f)))) => return Err(End::Failure(f)),
                Ok(Some(Some(m))) => return Ok(m),
                Ok(_) => return Err(End::Crashed),
                Err(_) if paused() => {}
                Err(_) => return Err(End::Stalled),
            }
        }
    }

    /// 제한 없이 기다린다 (탐색 창).
    pub async fn wait(&mut self) -> Result<FromWorker, End> {
        match self.rx.recv().await {
            Some(Some(FromWorker::Failed(f))) => Err(End::Failure(f)),
            Some(Some(m)) => Ok(m),
            _ => Err(End::Crashed),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // 채널을 끊으면 받는 스레드가 깨어나고, 워커는 남은 일을 버린다.
        self.tx.shutdown();
        if let Some(mut w) = self.worker.take() {
            w.kill();
        }
    }
}
