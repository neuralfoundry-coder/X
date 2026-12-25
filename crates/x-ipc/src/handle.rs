//! 프로세스 사이로 넘기는 핸들의 OS별 이름.

use std::fs::File;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[cfg(unix)]
pub use std::os::fd::{BorrowedFd as HandleRef, OwnedFd as Handle};
#[cfg(windows)]
pub use std::os::windows::io::{BorrowedHandle as HandleRef, OwnedHandle as Handle};

pub fn borrow(f: &File) -> HandleRef<'_> {
    #[cfg(unix)]
    return std::os::fd::AsFd::as_fd(f);
    #[cfg(windows)]
    return std::os::windows::io::AsHandle::as_handle(f);
}

/// 링크를 따라가지 않고, 폴더도 열고, FIFO에서 멈추지 않게 하는 표시들. `follow`면 링크를 따라간다.
fn flags(o: &mut std::fs::OpenOptions, follow: bool) {
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        let mut f = OFlags::NONBLOCK;
        f.set(OFlags::NOFOLLOW, !follow);
        std::os::unix::fs::OpenOptionsExt::custom_flags(o, f.bits() as _);
    }
    #[cfg(windows)]
    {
        // FILE_FLAG_BACKUP_SEMANTICS(폴더를 연다)와 FILE_FLAG_OPEN_REPARSE_POINT(링크 자신을 연다)
        let f = 0x0200_0000 | if follow { 0 } else { 0x0020_0000 };
        std::os::windows::fs::OpenOptionsExt::custom_flags(o, f);
    }
}

/// 읽으려고 연다. `follow`가 거짓이면 유닉스에서는 링크를 거절하고, Windows에서는 링크 자신을 연다.
pub(crate) fn open(path: &Path, follow: bool) -> io::Result<File> {
    let mut o = File::options();
    o.read(true);
    flags(&mut o, follow);
    o.open(path)
}

/// 워커에 넘길 파일이나 폴더를 읽기용으로 연다.
pub fn open_source(path: &Path) -> io::Result<File> {
    open(path, true)
}

/// 파일의 정체. 경로가 바뀌어도 같은 파일인지 안다. 유닉스는 장치와 inode, Windows는 볼륨 일련번호와 파일 ID다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileId {
    pub dev: u64,
    /// ReFS의 파일 ID는 128비트다.
    pub ino: u128,
}

impl FileId {
    /// 이 경로에 있는 것 자신. 링크를 따라가지 않는다.
    pub fn of(p: &Path) -> Option<Self> {
        #[cfg(unix)]
        return std::fs::symlink_metadata(p).ok().map(|m| Self::from_meta(&m));
        #[cfg(windows)]
        return Self::at(p, false);
    }

    /// 링크면 그 대상.
    pub fn followed(p: &Path) -> Option<Self> {
        #[cfg(unix)]
        return std::fs::metadata(p).ok().map(|m| Self::from_meta(&m));
        #[cfg(windows)]
        return Self::at(p, true);
    }

    pub fn held(f: &File) -> io::Result<Self> {
        #[cfg(unix)]
        return Ok(Self::from_meta(&f.metadata()?));
        #[cfg(windows)]
        {
            let (dev, ino) = x_pal_sandbox::win::fs::id(borrow(f))?;
            Ok(Self { dev, ino })
        }
    }

    #[cfg(unix)]
    fn from_meta(m: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self { dev: m.dev(), ino: m.ino().into() }
    }

    #[cfg(windows)]
    fn at(p: &Path, follow: bool) -> Option<Self> {
        let mut o = File::options();
        // 정체만 묻는다. 권한 0이면 다른 프로그램이 독점해 연 파일도 물을 수 있다.
        std::os::windows::fs::OpenOptionsExt::access_mode(&mut o, 0);
        flags(&mut o, follow);
        Self::held(&o.open(p).ok()?).ok()
    }
}
