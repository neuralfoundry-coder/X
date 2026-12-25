//! 원본 파일을 필요한 만큼씩 열어 워커에 넘긴다 (FR-ARC-040, 071).
//!
//! 워커가 `Need`로 달라고 한 묶음만 열고, 보내자마자 닫는다. 원본이 수만 개여도 이 프로세스가 잡는 핸들은
//! 한 묶음을 넘지 않는다. 처음 연 파일의 정체를 적어 두어, 원본을 지우기 전에 같은 파일인지 확인한다.

use std::collections::HashSet;
use std::fs::{File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use crate::archive::{SOURCE_BATCH, SourceInfo, SourceKind, ToWorker};
use crate::handle::{FileId, borrow, open};
use crate::{FrameError, Sender};

/// 샌드박스에 여는 경로의 상한. 프로파일이 커지면 격리에 들어가는 시간이 크게 는다(1,000개에 0.2초, 5,000개에 3초).
const MAX_REACH: usize = 500;
/// 링크 하나를 풀 때 거치는 링크 수. macOS의 한도(32)보다 넉넉하다.
const MAX_HOPS: usize = 40;
/// 링크를 따라갈 때 미리 훑는 폴더 수의 상한.
const MAX_SCAN: usize = 1_000_000;

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// 원본을 열 수 없다.
    #[error("cannot open source")]
    Open(io::ErrorKind),
    #[error(transparent)]
    Frame(#[from] FrameError),
}

/// 연 파일의 정체. 내용이 바뀌었는지도 크기와 시각으로 본다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    id: FileId,
    len: u64,
    mtime: Option<SystemTime>,
}

impl Seen {
    fn new(id: FileId, m: &Metadata) -> Self {
        Self { id, len: m.len(), mtime: m.modified().ok() }
    }
}

#[derive(Debug)]
pub struct Sources {
    paths: Vec<PathBuf>,
    follow: bool,
    /// 하나라도 열지 못하면 작업을 끝낸다 (압축 파일을 읽는 작업).
    all: bool,
    seen: Mutex<Vec<Option<Seen>>>,
}

impl Sources {
    /// 압축 파일의 조각들. 모두 있어야 한다.
    pub fn reading(paths: Vec<PathBuf>) -> Self {
        Self { seen: Mutex::new(vec![None; paths.len()]), paths, follow: true, all: true }
    }

    /// 압축할 원본들. 열 수 없는 것은 없다고 알리고 계속한다.
    pub fn packing(paths: Vec<PathBuf>, follow: bool) -> Self {
        Self { seen: Mutex::default(), paths, follow, all: false }
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    fn open(&self, i: usize) -> io::Result<(SourceKind, Option<File>)> {
        let p = &self.paths[i];
        if !self.follow
            && let Some(k) = link(p)?
        {
            return Ok((k, None));
        }
        let m = if self.follow { std::fs::metadata(p)? } else { std::fs::symlink_metadata(p)? };
        if !m.is_file() && !m.is_dir() {
            return Ok((SourceKind::Special, None));
        }
        // 그 사이에 FIFO로 바뀌어도 여는 데서 멈추지 않는다.
        let f = open(p, self.follow)?;
        let m = f.metadata()?;
        if m.is_symlink() {
            // 방금 링크로 바뀌었다 (Windows는 링크 자신을 연다).
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if self.all {
            let seen = Seen::new(FileId::held(&f)?, &m);
            let mut all = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            all[i].get_or_insert(seen);
        }
        Ok((SourceKind::Handle, Some(f)))
    }

    /// 워커가 달라고 한 묶음을 열어 보낸다. 범위는 믿지 않는다.
    pub fn give(&self, tx: &Sender, first: u32, count: u32) -> Result<(), SourceError> {
        let (first, count) = (first as usize, count as usize);
        if count > SOURCE_BATCH || first.checked_add(count).is_none_or(|e| e > self.paths.len()) {
            return Err(FrameError::Malformed.into());
        }
        let (mut infos, mut files) = (Vec::with_capacity(count), Vec::new());
        for i in first..first + count {
            let kind = match self.open(i) {
                Ok((k, f)) => {
                    files.extend(f);
                    k
                }
                Err(e) if self.all => return Err(SourceError::Open(e.kind())),
                Err(_) => SourceKind::Missing,
            };
            let name = self.paths[i].file_name().unwrap_or_default().to_string_lossy().into_owned();
            infos.push(SourceInfo { name, kind });
        }
        let fds: Vec<_> = files.iter().map(borrow).collect();
        Ok(tx.send_with(&ToWorker::Sources(infos), &fds)?)
    }

    /// 경로들이 아직 처음 연 그 파일들인가. 심볼릭 링크를 거쳐 연 것은 링크 자신이 다른 파일이므로 거짓이다.
    pub fn unchanged(&self) -> bool {
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.len() == self.paths.len()
            && self.paths.iter().zip(seen.iter()).all(|(p, s)| {
                let m = std::fs::symlink_metadata(p).ok().filter(Metadata::is_file);
                s.is_some() && m.zip(FileId::of(p)).map(|(m, id)| Seen::new(id, &m)) == *s
            })
    }

    /// 워커가 직접 열어야 하는 곳: 압축할 폴더들과, 링크를 따라갈 때 폴더 밖의 대상들.
    /// 파일 원본은 핸들로 받으므로 넣지 않는다.
    pub fn reach(&self) -> Vec<PathBuf> {
        // Windows의 압축 워커는 쓰기만 막힌 토큰으로 돌아 원본을 스스로 읽는다. 열어 줄 곳이 없다.
        if self.all || cfg!(windows) {
            return Vec::new();
        }
        let dirs = self.paths.iter().filter(|p| {
            let m = if self.follow { std::fs::metadata(p) } else { std::fs::symlink_metadata(p) };
            m.is_ok_and(|m| m.is_dir())
        });
        let mut v = outermost(dirs.filter_map(|p| p.canonicalize().ok()).collect());
        if v.len() > MAX_REACH {
            // 너무 많으면 상위 폴더로 묶는다. 읽을 수 있는 곳이 그만큼 넓어진다.
            v = outermost(v.iter().filter_map(|p| p.parent()).map(PathBuf::from).collect());
        }
        if self.follow {
            follow(&mut v);
        }
        v.truncate(MAX_REACH);
        v
    }
}

/// 고른 것이 링크면 그 대상. 구분자는 `/`다.
#[cfg(unix)]
fn link(p: &Path) -> io::Result<Option<SourceKind>> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(p)?;
    if !m.is_symlink() {
        return Ok(None);
    }
    let target = std::fs::read_link(p)?.as_os_str().as_bytes().to_vec();
    Ok(Some(SourceKind::Link { target, mtime: m.mtime() }))
}

/// 고른 것이 링크면 그 대상. 정션은 폴더 안에 있을 때처럼 넣지 않는다.
#[cfg(windows)]
fn link(p: &Path) -> io::Result<Option<SourceKind>> {
    use x_pal_sandbox::win::fs::{Kind, read_link, stat};
    let f = open(p, false)?;
    let s = stat(borrow(&f), "", false)?;
    Ok(match s.kind {
        Kind::File | Kind::Dir => None,
        Kind::Symlink => Some(SourceKind::Link { target: read_link(borrow(&f), "")?.into_bytes(), mtime: s.mtime }),
        Kind::Other => Some(SourceKind::Special),
    })
}

/// 다른 것 안에 든 경로를 뺀다.
fn outermost(mut v: Vec<PathBuf>) -> Vec<PathBuf> {
    v.sort();
    let mut out: Vec<PathBuf> = Vec::new();
    for p in v {
        if out.last().is_none_or(|l| !p.starts_with(l)) {
            out.push(p);
        }
    }
    out
}

/// 폴더 안의 링크가 가리키는 바깥 대상을 찾아 넣는다. 이름과 링크만 보고 내용은 읽지 않는다.
fn follow(reach: &mut Vec<PathBuf>) {
    let mut todo: Vec<PathBuf> = reach.clone();
    let mut done: HashSet<FileId> = HashSet::new();
    while let Some(d) = todo.pop() {
        if done.len() >= MAX_SCAN || reach.len() >= MAX_REACH {
            return;
        }
        if !FileId::followed(&d).is_some_and(|id| done.insert(id)) {
            continue;
        }
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                todo.push(e.path());
            } else if t.is_symlink()
                && let Ok(target) = e.path().canonicalize()
            {
                for hop in hops(&e.path()) {
                    if !reach.iter().any(|r| hop.starts_with(r)) {
                        reach.push(hop);
                    }
                }
                if !reach.iter().any(|r| target.starts_with(r)) {
                    if target.is_dir() {
                        todo.push(target.clone());
                    }
                    reach.push(target);
                }
            }
        }
    }
}

/// 링크를 따라갈 때 거치는 다른 링크들 (`/tmp`, `/var`처럼 중간에 있는 것 포함). macOS의 격리된 워커는 허용한
/// 링크만 지나갈 수 있다. 링크의 경로를 허용해도 열리는 것은 링크 자신뿐이다.
///
/// Linux의 Landlock은 링크를 지나는 것을 막지 않는다. 링크의 경로를 허용하면 그 대상 전체가 열리므로 넘기지 않는다.
fn hops(link: &Path) -> Vec<PathBuf> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    let mut left: Vec<PathBuf> = link.components().rev().map(|c| PathBuf::from(c.as_os_str())).collect();
    let (mut at, mut out) = (PathBuf::new(), Vec::new());
    while let Some(c) = left.pop() {
        if c.as_os_str() == ".." {
            at.pop();
            continue;
        }
        at.push(&c);
        if let Ok(to) = std::fs::read_link(&at) {
            if out.len() >= MAX_HOPS {
                break;
            }
            out.push(at.clone());
            at.pop();
            left.extend(to.components().rev().map(|c| PathBuf::from(c.as_os_str())));
        }
    }
    out
}

/// 원본의 이름. 화면과 형식 판별에 쓴다.
pub fn name_of(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}
