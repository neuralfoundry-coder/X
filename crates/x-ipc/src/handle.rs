//! 프로세스 사이로 넘기는 핸들의 OS별 이름.

use std::fs::File;
use std::io;
use std::path::Path;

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

/// 워커에 넘길 파일이나 폴더를 읽기용으로 연다.
pub fn open_source(path: &Path) -> io::Result<File> {
    let mut o = File::options();
    o.read(true);
    // Windows는 이 표시(FILE_FLAG_BACKUP_SEMANTICS)가 있어야 폴더를 연다.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut o, 0x0200_0000);
    o.open(path)
}
