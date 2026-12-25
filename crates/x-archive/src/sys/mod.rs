//! 폴더 핸들 아래의 파일 접근. 두 OS가 같은 뜻의 함수를 준다. 링크를 따라가는 것은 `follow`를 받은 함수뿐이다.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;
pub use x_ipc::{FileId, Handle};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    /// 소켓, 장치, 정션 등 넣을 수 없는 것.
    Special,
}

#[derive(Clone, Copy, Debug)]
pub struct Stat {
    pub kind: Kind,
    pub size: u64,
    /// 파일 종류를 포함한 유닉스 모드.
    pub mode: u32,
    pub mtime: i64,
    pub id: FileId,
}
