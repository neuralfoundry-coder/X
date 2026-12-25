//! 여러 파일을 한꺼번에 최종 위치로 옮기기 (FR-ARC-062, 063).
//!
//! 모두 옮기거나 하나도 옮기지 않은 것처럼 되돌린다. 덮어쓸 기존 파일은 지우지 않고, 스테이징과 같은 폴더의
//! 보관 폴더(`.x-backup-<작업 ID>`)로 먼저 옮긴다. 모두 끝나 기록에 `done`을 적은 뒤에만 보관본을 지운다.
//!
//! 무엇을 어디로 옮길지는 시작하기 전에 보관 폴더의 기록 파일에 쓰고 디스크에 내린다. 도중에 강제로 끝나면
//! 다음 시작 때 [`recover`]가 그 기록을 읽어 되돌린다.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use x_ipc::archive::numbered_name;
use x_pal::FileOps;

use crate::publish::{PREFIX, exists, text};

pub const BACKUP: &str = ".x-backup-";
const LOG: &str = "log";

/// 파일의 정체. 경로가 바뀌어도 같은 파일인지 안다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Id {
    pub dev: u64,
    pub ino: u64,
}

impl Id {
    /// 링크를 따라가지 않는다.
    pub fn of(p: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(p).ok().map(|m| Self { dev: m.dev(), ino: m.ino() })
    }

    pub fn followed(p: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(p).ok().map(|m| Self { dev: m.dev(), ino: m.ino() })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error("cancelled")]
    Cancelled,
    /// 정확히 그 이름이어야 하는데 이미 있다.
    #[error("name taken")]
    Taken,
    #[error(transparent)]
    Io(#[from] io::Error),
    /// 되돌리지 못한 것이 있다. 보관 폴더를 남겨 두었고 다음 시작 때 다시 되돌린다.
    #[error("could not roll back: {0}")]
    Rollback(io::Error),
}

/// 옮길 것 하나.
#[derive(Clone, Debug)]
pub struct Step {
    pub from: PathBuf,
    pub to: PathBuf,
    /// 그 자리의 기존 파일을 바꾼다.
    pub over: bool,
}

/// 옮긴 결과.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    pub to: PathBuf,
    /// 기존 파일을 바꿨다.
    pub replaced: bool,
}

/// 기록 한 줄. 경로는 보관 폴더가 있는 폴더 기준이다. 같은 번호가 다시 나오면 뒤의 것이 맞다.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Line {
    n: usize,
    to: PathBuf,
    /// 옮기는 새 파일. 다른 파일이 그 자리에 있으면 건드리지 않는다.
    id: Id,
    #[serde(default)]
    done: bool,
}

/// 스테이징 폴더에 딸린 보관 폴더.
pub fn backup_of(staging: &Path) -> Option<PathBuf> {
    let id = staging.file_name()?.to_str()?.strip_prefix(PREFIX)?;
    Some(staging.with_file_name(format!("{BACKUP}{id}")))
}

fn pal(e: x_pal::PalError) -> io::Error {
    io::Error::other(e.to_string())
}

fn rename_new(ops: &dyn FileOps, from: &Path, to: &Path) -> io::Result<bool> {
    ops.rename_new(&text(from), &text(to)).map_err(pal)
}

/// `이름`, `이름 2`, `이름 3` …
pub fn numbered(to: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    let name = to.file_name().unwrap_or_default().to_string_lossy().into_owned();
    (2..100_000).map(move |n| to.with_file_name(numbered_name(&name, n)))
}

/// 겹치지 않는 이름으로 옮긴다. 옮긴 자리를 돌려준다.
pub fn place_new(ops: &dyn FileOps, from: &Path, to: &Path) -> io::Result<PathBuf> {
    for at in std::iter::once(to.to_path_buf()).chain(numbered(to)) {
        if rename_new(ops, from, &at)? {
            return Ok(at);
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

struct Log {
    base: PathBuf,
    dir: PathBuf,
    file: File,
}

impl Log {
    fn create(base: &Path, dir: &Path, steps: &[Step]) -> io::Result<Self> {
        std::fs::create_dir(dir)?;
        let r = (|| {
            let file = File::create_new(dir.join(LOG))?;
            let mut log = Self { base: base.into(), dir: dir.into(), file };
            let mut all = Vec::new();
            for (n, s) in steps.iter().enumerate() {
                all.extend(log.line(n, &s.to, Id::of(&s.from).ok_or(io::ErrorKind::NotFound)?, false)?);
            }
            log.write(&all)?;
            // 기록 파일의 이름도 디스크에 남아야 다음 시작 때 찾는다.
            File::open(dir)?.sync_all()?;
            File::open(base)?.sync_all()?;
            Ok(log)
        })();
        if r.is_err() {
            let _ = std::fs::remove_file(dir.join(LOG));
            let _ = std::fs::remove_dir(dir);
        }
        r
    }

    fn line(&self, n: usize, to: &Path, id: Id, done: bool) -> io::Result<Vec<u8>> {
        let to = to.strip_prefix(&self.base).map_err(|_| io::ErrorKind::InvalidInput)?.to_path_buf();
        let mut v = serde_json::to_vec(&Line { n, to, id, done })?;
        v.push(b'\n');
        Ok(v)
    }

    fn write(&mut self, b: &[u8]) -> io::Result<()> {
        self.file.write_all(b)?;
        self.file.sync_all()
    }
}

/// 되돌릴 것 하나.
struct Undo {
    to: PathBuf,
    /// 새 파일을 `to`에 옮겼다.
    placed: bool,
    /// 기존 파일이 있는 자리.
    kept: PathBuf,
}

/// 모두 옮긴다. 실패하거나 `cancel`이 참이 되면 모두 되돌린다. `exact`면 이름이 겹칠 때 번호를 붙이지 않고 그만둔다.
///
/// 새 파일은 `staging` 아래에 있어야 한다. 되돌린 새 파일은 `staging`으로 돌아가 함께 지워진다.
pub fn run(
    ops: &dyn FileOps,
    staging: &Path,
    steps: &[Step],
    exact: bool,
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<Moved>, MoveError> {
    if cancel() {
        return Err(MoveError::Cancelled);
    }
    // 하나를 새 자리로 옮기는 것은 그 자체로 원자적이다.
    if let [one] = steps
        && !one.over
    {
        let to = if exact {
            if !rename_new(ops, &one.from, &one.to)? {
                return Err(MoveError::Taken);
            }
            one.to.clone()
        } else {
            place_new(ops, &one.from, &one.to)?
        };
        return Ok(vec![Moved { to, replaced: false }]);
    }
    if steps.is_empty() {
        return Ok(Vec::new());
    }
    let (Some(dir), Some(base)) = (backup_of(staging), staging.parent()) else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    };
    let mut log = Log::create(base, &dir, steps)?;
    let mut undo: Vec<Undo> = Vec::with_capacity(steps.len());
    let r = (|| {
        let mut out = Vec::with_capacity(steps.len());
        for (n, s) in steps.iter().enumerate() {
            if cancel() {
                return Err(MoveError::Cancelled);
            }
            out.push(step(ops, &mut log, &mut undo, n, s, exact)?);
        }
        if cancel() {
            return Err(MoveError::Cancelled);
        }
        // 여기부터는 되돌리지 않는다.
        let end = log.line(steps.len(), base, Id { dev: 0, ino: 0 }, true)?;
        log.write(&end)?;
        Ok(out)
    })();
    match r {
        Ok(out) => {
            // 지우다 실패해도 결과는 바뀌지 않는다. 남은 보관본은 다음 시작 때 지운다.
            let _ = std::fs::remove_dir_all(&dir);
            Ok(out)
        }
        Err(e) => {
            let to_staging = |p: &Path, n: usize| std::fs::rename(p, staging.join(format!(".back-{n}")));
            match restore(ops, &undo, &to_staging).and_then(|()| discard(&log.dir)) {
                Ok(()) => Err(e),
                Err(why) => Err(MoveError::Rollback(why)),
            }
        }
    }
}

fn step(
    ops: &dyn FileOps,
    log: &mut Log,
    undo: &mut Vec<Undo>,
    n: usize,
    s: &Step,
    exact: bool,
) -> Result<Moved, MoveError> {
    let kept = log.dir.join(n.to_string());
    undo.push(Undo { to: s.to.clone(), placed: false, kept: kept.clone() });
    let replaced = s.over && exists(&s.to) && {
        if !rename_new(ops, &s.to, &kept)? {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
        }
        true
    };
    if !rename_new(ops, &s.from, &s.to)? {
        // 그 사이에 누가 같은 이름을 만들었다. 옮기기 전에 새 자리를 기록한다.
        if exact {
            return Err(MoveError::Taken);
        }
        let id = Id::of(&s.from).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        for at in numbered(&s.to) {
            if exists(&at) {
                continue;
            }
            let line = log.line(n, &at, id, false)?;
            log.write(&line)?;
            if rename_new(ops, &s.from, &at)? {
                // 비켜 둔 기존 파일은 되돌릴 때 원래 이름을 찾아가야 하므로 따로 적는다.
                if let Some(u) = undo.last_mut() {
                    u.placed = false;
                }
                undo.push(Undo { to: at.clone(), placed: true, kept: log.dir.join("-") });
                return Ok(Moved { to: at, replaced });
            }
        }
        return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
    }
    if let Some(u) = undo.last_mut() {
        u.placed = true;
    }
    Ok(Moved { to: s.to.clone(), replaced })
}

/// 되돌리느라 `.back-<번호>`로 스테이징에 돌아온 파일들을 원래 이름으로 돌려놓는다.
pub fn unback(staging: &Path, steps: &[Step]) -> io::Result<()> {
    for (n, s) in steps.iter().enumerate() {
        let b = staging.join(format!(".back-{n}"));
        if exists(&b) {
            std::fs::rename(b, &s.from)?;
        }
    }
    Ok(())
}

/// 새 파일을 치우고 기존 파일을 제자리에 놓는다. 하나가 실패해도 나머지는 되돌린다.
fn restore(ops: &dyn FileOps, undo: &[Undo], away: &dyn Fn(&Path, usize) -> io::Result<()>) -> io::Result<()> {
    let mut failed = None;
    for (n, u) in undo.iter().enumerate().rev() {
        if u.placed
            && let Err(e) = away(&u.to, n)
        {
            failed = Some(e);
        }
        // 그 자리에 다른 파일이 생겼으면 번호를 붙여서라도 잃지 않는다.
        if exists(&u.kept)
            && let Err(e) = place_new(ops, &u.kept, &u.to)
        {
            failed = Some(e);
        }
    }
    failed.map_or(Ok(()), Err)
}

/// 기존 파일이 남아 있지 않은 보관 폴더만 지운다.
fn discard(dir: &Path) -> io::Result<()> {
    let left = std::fs::read_dir(dir)?.filter_map(Result::ok).any(|e| e.file_name() != LOG);
    if left {
        return Err(io::ErrorKind::DirectoryNotEmpty.into());
    }
    std::fs::remove_file(dir.join(LOG))?;
    std::fs::remove_dir(dir)
}

/// 지난 실행이 남긴 보관 폴더를 처리한다. 끝까지 옮긴 것이면 보관본을 지우고, 아니면 되돌린다.
/// 새로 만들었던 파일은 그 사이에 사용자가 고쳤을 수 있으므로 휴지통으로 옮긴다.
pub fn recover(ops: &dyn FileOps, dir: &Path) -> io::Result<()> {
    let ours = dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(BACKUP));
    let (true, Some(base)) = (ours && Id::of(dir).is_some(), dir.parent()) else {
        return Ok(());
    };
    let mut lines: Vec<Line> = Vec::new();
    match File::open(dir.join(LOG)) {
        Ok(f) => {
            for l in BufReader::new(f).lines() {
                // 쓰다 만 마지막 줄은 그 일을 시작하기 전에 끝났다는 뜻이다.
                let Ok(l) = serde_json::from_str::<Line>(&l?) else { break };
                lines.push(l);
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if lines.last().is_some_and(|l| l.done) {
        return std::fs::remove_dir_all(dir);
    }
    let safe = |p: &Path| p.components().all(|c| matches!(c, Component::Normal(_)));
    let undo: Vec<Undo> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| safe(&l.to))
        .map(|(i, l)| {
            let to = base.join(&l.to);
            // 번호를 다시 적은 줄에는 보관본이 없다. 보관본의 원래 이름은 첫 줄에 있다.
            let first = !lines[..i].iter().any(|x| x.n == l.n);
            let kept = if first { dir.join(l.n.to_string()) } else { dir.join("-") };
            Undo { placed: Id::of(&to) == Some(l.id), to, kept }
        })
        .collect();
    restore(ops, &undo, &|p, _| ops.trash(&[text(p)]).map_err(pal))?;
    discard(dir)
}
