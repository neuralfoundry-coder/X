//! 원본을 에이전트에게서 묶음으로 받는다 (FR-ARC-040). 한 묶음만 들고 있으므로 원본이 많아도 핸들이 늘지 않는다.

use std::fs::File;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, PoisonError};

use x_ipc::Sender;
use x_ipc::archive::{FromWorker, SOURCE_BATCH, SourceInfo, SourceKind};

use crate::entry::{Error, Result};

/// 받은 원본 하나.
#[derive(Debug)]
pub struct Source {
    pub name: String,
    pub kind: SourceKind,
    /// `kind`가 `Handle`일 때만 있다.
    pub fd: Option<OwnedFd>,
}

pub type Batch = Vec<Source>;

/// 메시지와 딸려 온 핸들을 짝짓는다. 핸들 수는 [`handles`]와 같아야 한다.
pub fn pair(infos: Vec<SourceInfo>, fds: Vec<OwnedFd>) -> Batch {
    let mut fds = fds.into_iter();
    infos
        .into_iter()
        .map(|i| Source {
            fd: if i.kind == SourceKind::Handle { fds.next() } else { None },
            name: i.name,
            kind: i.kind,
        })
        .collect()
}

pub fn handles(infos: &[SourceInfo]) -> usize {
    infos.iter().filter(|i| i.kind == SourceKind::Handle).count()
}

pub struct Feed {
    count: usize,
    /// 없으면 처음부터 모두 들고 있다.
    ask: Option<(Sender, Mutex<Receiver<Batch>>)>,
    /// 지금 들고 있는 묶음과 그 첫 번호.
    now: Mutex<(usize, Vec<Arc<Source>>)>,
}

impl Feed {
    pub fn held(name: &str, fds: Vec<OwnedFd>) -> Self {
        let all: Vec<_> = fds
            .into_iter()
            .map(|fd| Arc::new(Source { name: name.into(), kind: SourceKind::Handle, fd: Some(fd) }))
            .collect();
        Self { count: all.len(), ask: None, now: Mutex::new((0, all)) }
    }

    pub fn asking(count: usize, tx: Sender, rx: Receiver<Batch>) -> Self {
        Self { count, ask: Some((tx, Mutex::new(rx))), now: Mutex::default() }
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn get(&self, i: usize) -> Result<Arc<Source>> {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(s) = i.checked_sub(now.0).and_then(|at| now.1.get(at)) {
            return Ok(s.clone());
        }
        let Some((tx, rx)) = self.ask.as_ref().filter(|_| i < self.count) else {
            return Err(Error::corrupt("source index"));
        };
        // 앞의 묶음을 먼저 닫는다.
        now.1.clear();
        let count = SOURCE_BATCH.min(self.count - i);
        tx.send(&FromWorker::Need { first: i as u32, count: count as u32 }).map_err(|_| Error::Cancelled)?;
        // 연결이 끊기면 보내는 쪽이 버려져 깨어난다.
        let got = rx.lock().unwrap_or_else(PoisonError::into_inner).recv().map_err(|_| Error::Cancelled)?;
        if got.len() != count {
            return Err(Error::Cancelled);
        }
        *now = (i, got.into_iter().map(Arc::new).collect());
        Ok(now.1[0].clone())
    }

    /// 모든 원본의 핸들 (읽기 작업의 조각들).
    pub fn files(&self) -> Result<Vec<File>> {
        (0..self.count)
            .map(|i| match &self.get(i)?.fd {
                Some(fd) => Ok(File::from(fd.as_fd().try_clone_to_owned()?)),
                None => Err(Error::corrupt("source kind")),
            })
            .collect()
    }
}
