//! 작업 프로세스 하나와의 대화.

use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use x_ipc::Sender;
use x_ipc::archive::{Failure, FromWorker, Job, JobKind, Report, ToWorker};
pub use x_ipc::launch::{Launcher, Link, ProcessLauncher, SharedLauncher, Worker};
use x_ipc::sources::{SourceError, Sources, name_of};

/// 워커가 보낸 목록을 이만큼까지만 쌓는다. 넘으면 폭탄으로 보고 끝낸다.
pub const MAX_LISTING: usize = 256 << 20;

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
    rx: mpsc::Receiver<Result<FromWorker, End>>,
    /// 나눠서 온 결과 목록.
    early: Report,
    /// 지금까지 쌓은 목록의 어림 크기.
    held: usize,
    worker: Option<Box<dyn Worker>>,
}

impl Session {
    /// 워커를 띄우고 핸들을 넘긴다. 블로킹 풀에서 부른다.
    pub fn open(
        launcher: &dyn Launcher,
        kind: JobKind,
        sources: Arc<Sources>,
        staging: Option<&Path>,
        background: bool,
    ) -> Result<Self, End> {
        let staging = staging.map(File::open).transpose().map_err(|e| End::Source(e.kind()))?;
        let job = Job {
            kind,
            name: sources.paths().first().map(|p| name_of(p)).unwrap_or_default(),
            sources: u32::try_from(sources.paths().len()).map_err(|_| End::Failure(Failure::Limit))?,
            held: false,
            staging: staging.is_some(),
            reach: sources.reach(),
        };
        let mut link = launcher.launch(background).map_err(|e| {
            tracing::error!(kind = %e.kind(), "작업 프로세스를 띄우지 못함");
            End::Launch
        })?;
        let fds: Vec<_> = staging.iter().map(|f| f.as_fd()).collect();
        if let Err(e) = link.begin(job, &fds) {
            tracing::error!(error = %e, "작업 프로세스와 인사하지 못함");
            link.worker.kill();
            return Err(End::Launch);
        }
        let Link { tx, mut rx, worker } = link;
        // 받는 쪽은 블로킹이라 스레드 하나가 맡는다. 화면이 밀리면 워커도 기다리도록 통로를 좁게 둔다.
        let (up, down) = mpsc::channel(64);
        let give = tx.clone();
        std::thread::Builder::new()
            .name("x-archive-rx".into())
            .spawn(move || {
                loop {
                    let m = match rx.recv::<FromWorker>() {
                        // 원본은 달라는 만큼만 열어 보내고 바로 닫는다 (FR-ARC-040).
                        Ok(FromWorker::Need { first, count }) => match sources.give(&give, first, count) {
                            Ok(()) => continue,
                            Err(SourceError::Open(k)) => Err(End::Source(k)),
                            Err(SourceError::Frame(_)) => Err(End::Crashed),
                        },
                        Ok(m) => Ok(m),
                        Err(_) => Err(End::Crashed),
                    };
                    let last = m.is_err();
                    if up.blocking_send(m).is_err() || last {
                        return;
                    }
                }
            })
            .map_err(|_| End::Launch)?;
        Ok(Self { tx, rx: down, early: Report::default(), held: 0, worker: Some(worker) })
    }

    pub fn sender(&self) -> Sender {
        self.tx.clone()
    }

    pub fn send(&self, m: &ToWorker) -> Result<(), End> {
        self.tx.send(m).map_err(|_| End::Crashed)
    }

    /// 워커의 메시지 하나를 정리한다. 묶음이면 쌓아 두고 `None`이다.
    fn take(&mut self, m: Option<Result<FromWorker, End>>) -> Result<Option<FromWorker>, End> {
        let mut grow = |n: usize| {
            self.held += n;
            if self.held > MAX_LISTING { Err(End::Failure(Failure::Limit)) } else { Ok(()) }
        };
        match m.unwrap_or(Err(End::Crashed))? {
            FromWorker::Failed(f) => Err(End::Failure(f)),
            FromWorker::Partial(r) => {
                grow(r.weight())?;
                self.early = r.after(std::mem::take(&mut self.early));
                Ok(None)
            }
            FromWorker::Done(r) => Ok(Some(FromWorker::Done(Box::new(r.after(std::mem::take(&mut self.early)))))),
            FromWorker::Opened(o) => {
                // 인코딩을 바꾸면 목록이 처음부터 다시 온다.
                self.held = 0;
                Ok(Some(FromWorker::Opened(o)))
            }
            FromWorker::Entries { items, last } => {
                grow(items.iter().map(|e| e.path.len() + 100).sum())?;
                Ok(Some(FromWorker::Entries { items, last }))
            }
            m => Ok(Some(m)),
        }
    }

    /// 다음 소식. `paused`가 참인 동안에는 침묵을 세지 않는다.
    pub async fn next(&mut self, paused: impl Fn() -> bool) -> Result<FromWorker, End> {
        loop {
            match tokio::time::timeout(STALL, self.rx.recv()).await {
                Ok(m) => {
                    if let Some(m) = self.take(m)? {
                        return Ok(m);
                    }
                }
                Err(_) if paused() => {}
                Err(_) => return Err(End::Stalled),
            }
        }
    }

    /// 제한 없이 기다린다 (탐색 창).
    pub async fn wait(&mut self) -> Result<FromWorker, End> {
        loop {
            let m = self.rx.recv().await;
            if let Some(m) = self.take(m)? {
                return Ok(m);
            }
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
