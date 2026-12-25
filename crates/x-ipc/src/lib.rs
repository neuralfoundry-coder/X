//! 에이전트와 작업 프로세스(`x-worker`) 사이의 통신 (07 §9.1).
//!
//! - 프레임: 리틀 엔디언 `u32` 길이 + postcard 본문. 길이는 [`MAX_FRAME`]을 넘을 수 없다.
//! - 파일은 경로가 아니라 **이미 열린 핸들**로 넘긴다(11 §5). 유닉스는 소켓의 `SCM_RIGHTS`를 쓰고, Windows는
//!   에이전트가 워커 프로세스 안에 핸들을 복제한 뒤 그 값을 보낸다. Windows의 워커는 핸들을 보낼 수 없다.
//! - 어느 쪽이든 상대가 보낸 프레임을 믿지 않는다. 깨진 프레임은 오류이고, 받은 쪽은 연결을 끊는다.
#![forbid(unsafe_code)]

pub mod archive;
#[cfg_attr(windows, path = "channel_windows.rs")]
mod channel;
pub mod ext;
mod frame;
mod handle;
pub mod inputd;
pub mod launch;
pub mod media;
pub mod sources;

#[cfg(unix)]
pub use channel::channel;
pub use channel::{Receiver, Sender, WorkerProcess, stdin_channel};
pub use frame::{FrameError, MAX_FRAME, decode, encode};
pub use handle::{FileId, Handle, HandleRef, borrow, open_source};

/// 프로토콜 버전. 맞지 않으면 연결을 거부한다.
pub const PROTOCOL_VERSION: u32 = 2;
