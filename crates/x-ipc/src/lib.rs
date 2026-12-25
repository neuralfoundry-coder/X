//! 에이전트와 작업 프로세스(`x-worker`) 사이의 통신 (07 §9.1).
//!
//! - 프레임: 리틀 엔디언 `u32` 길이 + postcard 본문. 길이는 [`MAX_FRAME`]을 넘을 수 없다.
//! - 파일은 경로가 아니라 **이미 열린 핸들**로 넘긴다(11 §5). 유닉스 소켓의 `SCM_RIGHTS`를 쓴다.
//! - 어느 쪽이든 상대가 보낸 프레임을 믿지 않는다. 깨진 프레임은 오류이고, 받은 쪽은 연결을 끊는다.
#![forbid(unsafe_code)]

pub mod archive;
#[cfg(unix)]
mod channel;
mod frame;
#[cfg(unix)]
pub mod launch;
#[cfg(unix)]
pub mod media;
#[cfg(unix)]
pub mod sources;

#[cfg(unix)]
pub use channel::{Receiver, Sender, WorkerProcess, channel, stdin_channel};
pub use frame::{FrameError, MAX_FRAME, decode, encode};

/// 프로토콜 버전. 맞지 않으면 연결을 거부한다.
pub const PROTOCOL_VERSION: u32 = 2;
