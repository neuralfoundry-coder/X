//! 형식 백엔드가 돌려주는 항목과 공통 오류 (specs/04 §8.2).

use std::io;

use x_ipc::archive::Failure;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// 대상. 형식이 대상을 내용으로 저장하면 `None`이고, 풀 때 내용을 읽는다.
    Symlink(Option<Vec<u8>>),
    /// 같은 압축 파일 안의 다른 항목 이름.
    Hardlink(Vec<u8>),
    /// 장치 파일, FIFO, 소켓.
    Special,
}

/// 항목 하나. 이름은 디코딩하지 않은 원본 바이트다. 크기는 헤더의 선언이라 믿지 않는다.
#[derive(Clone, Debug)]
pub struct RawEntry {
    pub name: Vec<u8>,
    /// 형식이 UTF-8을 선언했거나 백엔드가 유니코드 이름을 UTF-8로 바꿔 주었다.
    pub utf8: bool,
    pub kind: Kind,
    pub size: Option<u64>,
    pub packed: Option<u64>,
    /// 유닉스 초.
    pub mtime: Option<i64>,
    pub mode: Option<u32>,
    pub encrypted: bool,
}

impl RawEntry {
    pub fn new(name: impl Into<Vec<u8>>, kind: Kind) -> Self {
        Self {
            name: name.into(),
            utf8: false,
            kind,
            size: None,
            packed: None,
            mtime: None,
            mode: None,
            encrypted: false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cancelled")]
    Cancelled,
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("corrupt: {0}")]
    Corrupt(String),
    #[error("checksum mismatch")]
    Checksum,
    #[error("password required")]
    NeedPassword,
    #[error("wrong password")]
    WrongPassword,
    #[error("limit exceeded")]
    Limit,
    #[error("needs {0} MiB of memory")]
    Memory(u64),
    #[error("unknown format")]
    UnknownFormat,
    /// 넣거나 꺼낼 것이 없다.
    #[error("nothing to do")]
    Empty,
    /// 이미 쓰기 시작한 원본을 끝까지 읽지 못했다. 그 항목을 빼고 처음부터 다시 만든다.
    #[error("source changed while reading")]
    Broken,
    #[error("no space")]
    NoSpace,
    #[error("io: {0}")]
    Io(io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// 작업 전체를 멈춰야 하는 오류인가. 아니면 그 항목만 실패로 적고 계속한다.
    pub fn fatal(&self) -> bool {
        matches!(
            self,
            Error::Cancelled
                | Error::Limit
                | Error::NoSpace
                | Error::Broken
                | Error::NeedPassword
                | Error::WrongPassword
        )
    }

    pub fn corrupt(s: &str) -> Self {
        Error::Corrupt(s.to_string())
    }
}

/// 엔진이 `io::Error` 안에 실어 보낸 자기 오류를 다시 꺼낸다. 해제 라이브러리의 `Read`를 지나온 오류에 쓴다.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Carried(pub Error);

pub fn carry(e: Error) -> io::Error {
    io::Error::other(Carried(e))
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        if e.get_ref().is_some_and(|r| r.is::<Carried>()) {
            return e.into_inner().and_then(|b| b.downcast::<Carried>().ok()).map_or(Error::Checksum, |c| c.0);
        }
        match e.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Error::NoSpace,
            io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput => {
                Error::Corrupt(e.to_string())
            }
            io::ErrorKind::Unsupported => Error::Unsupported(e.to_string()),
            _ => Error::Io(e),
        }
    }
}

impl From<rustix::io::Errno> for Error {
    fn from(e: rustix::io::Errno) -> Self {
        io::Error::from(e).into()
    }
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        match e {
            Error::Cancelled => Failure::Cancelled,
            Error::Unsupported(s) => Failure::Unsupported(s),
            Error::Corrupt(_) | Error::Checksum => Failure::Corrupt,
            Error::NeedPassword => Failure::PasswordRequired,
            Error::WrongPassword => Failure::WrongPassword,
            Error::Limit => Failure::Limit,
            Error::Memory(m) => Failure::Memory(m),
            Error::UnknownFormat => Failure::UnknownFormat,
            Error::NoSpace => Failure::NoSpace,
            Error::Empty => Failure::Empty,
            Error::Io(_) | Error::Broken => Failure::Io,
        }
    }
}
