//! 유닉스 소켓 위의 프레임과 핸들 전달, 작업 프로세스 띄우기.

use std::collections::VecDeque;
use std::io::{IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::frame::{FrameError, MAX_FRAME, decode, encode};

/// `sendmsg` 한 번에 싣는 핸들 수.
const FDS_PER_MSG: usize = 64;
/// 받아 두고 아직 쓰지 않은 핸들의 상한. 상대가 핸들을 쏟아부어 자원을 바닥내지 못하게 한다.
const MAX_PENDING_FDS: usize = 4096;

/// 보내는 쪽. 여러 스레드가 나눠 쓸 수 있고 프레임이 섞이지 않는다.
#[derive(Clone, Debug)]
pub struct Sender(Arc<Mutex<UnixStream>>);

/// 받는 쪽. 한 스레드가 쓴다.
#[derive(Debug)]
pub struct Receiver {
    stream: UnixStream,
    fds: VecDeque<OwnedFd>,
}

/// 상대가 죽은 소켓에 쓸 때 신호(SIGPIPE)로 앱이 끝나지 않고 오류를 받게 한다. 앱의 본체는 Swift라서
/// Rust 실행 파일처럼 이 신호를 미리 무시해 두지 않는다. 다른 OS는 표준 라이브러리가 호출마다 막는다.
fn quiet(s: &UnixStream) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    rustix::net::sockopt::set_socket_nosigpipe(s, true)?;
    let _ = s;
    Ok(())
}

pub fn channel(stream: UnixStream) -> std::io::Result<(Sender, Receiver)> {
    quiet(&stream)?;
    let tx = stream.try_clone()?;
    Ok((Sender(Arc::new(Mutex::new(tx))), Receiver { stream, fds: VecDeque::new() }))
}

/// 픽셀이 흐르는 통로. 우리 쪽 끝이다.
pub(crate) struct Data(UnixStream);

impl Data {
    /// 둘째는 워커에 넘길 끝이다. 어느 쪽이든 `stall`만큼 진전이 없으면 오류로 끝난다.
    pub fn pair(stall: Option<std::time::Duration>) -> std::io::Result<(Self, OwnedFd)> {
        let (ours, theirs) = UnixStream::pair()?;
        quiet(&ours)?;
        ours.set_read_timeout(stall)?;
        ours.set_write_timeout(stall)?;
        Ok((Self(ours), theirs.into()))
    }

    /// 다 보냈다고 알리고, 워커가 통로를 놓을 때까지 기다린다. 멈춘 워커에 매달리지 않게 시간 제한이 있는 쪽에서
    /// 기다린다. 무언가를 보내왔으면 거짓이다.
    pub fn finish(&mut self, _: &Receiver) -> bool {
        self.0.shutdown(std::net::Shutdown::Write).is_ok() && matches!(self.read(&mut [0; 1]), Ok(0))
    }
}

impl Read for Data {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Data {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 작업 프로세스 쪽: 표준 입력으로 받은 소켓.
pub fn stdin_channel() -> std::io::Result<(Sender, Receiver)> {
    channel(UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?))
}

impl Sender {
    pub fn send<T: Serialize>(&self, msg: &T) -> Result<(), FrameError> {
        self.send_with(msg, &[])
    }

    /// 메시지와 핸들을 함께 보낸다. 받는 쪽은 메시지를 읽은 뒤 [`Receiver::take_fds`]로 꺼낸다.
    pub fn send_with<T: Serialize>(&self, msg: &T, fds: &[BorrowedFd<'_>]) -> Result<(), FrameError> {
        let buf = encode(msg)?;
        // 다른 스레드가 쓰다 패닉했어도 소켓 자체는 쓸 수 있다. 프레임이 잘렸으면 받는 쪽이 끊는다.
        let mut s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut sent = 0;
        // 핸들은 데이터 바이트에 실려야 하므로, 앞쪽 바이트를 하나씩 떼어 나눠 싣는다.
        for chunk in fds.chunks(FDS_PER_MSG) {
            if sent >= buf.len() {
                return Err(FrameError::MissingHandles);
            }
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(FDS_PER_MSG))];
            let mut anc = SendAncillaryBuffer::new(&mut space);
            if !anc.push(SendAncillaryMessage::ScmRights(chunk)) {
                return Err(FrameError::MissingHandles);
            }
            sent += rustix::net::sendmsg(&*s, &[IoSlice::new(&buf[sent..=sent])], &mut anc, SendFlags::empty())
                .map_err(std::io::Error::from)?;
        }
        s.write_all(&buf[sent..])?;
        Ok(())
    }

    /// 양쪽 방향을 모두 끊는다. 상대와 이쪽의 읽기 스레드가 깨어난다.
    pub fn shutdown(&self) {
        let s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
}

impl Receiver {
    /// 상대의 소식을 기다리는 시간. 이전 값을 돌려준다.
    pub(crate) fn patience(&self, t: Option<std::time::Duration>) -> std::io::Result<Option<std::time::Duration>> {
        let before = self.stream.read_timeout()?;
        self.stream.set_read_timeout(t)?;
        Ok(before)
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), FrameError> {
        let mut got = 0;
        while got < buf.len() {
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(FDS_PER_MSG))];
            let mut anc = RecvAncillaryBuffer::new(&mut space);
            let r = rustix::net::recvmsg(
                &self.stream,
                &mut [IoSliceMut::new(&mut buf[got..])],
                &mut anc,
                RecvFlags::empty(),
            );
            let n = match r {
                Ok(m) => m.bytes,
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::CONNRESET) => return Err(FrameError::Closed),
                Err(e) => return Err(FrameError::Io(e.into())),
            };
            for m in anc.drain() {
                if let RecvAncillaryMessage::ScmRights(fds) = m {
                    for fd in fds {
                        // macOS에는 MSG_CMSG_CLOEXEC가 없다. 자식 프로세스로 새지 않게 바로 표시한다.
                        let _ = rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC);
                        self.fds.push_back(fd);
                    }
                }
            }
            if self.fds.len() > MAX_PENDING_FDS {
                return Err(FrameError::Malformed);
            }
            if n == 0 {
                return Err(if got == 0 { FrameError::Closed } else { FrameError::Malformed });
            }
            got += n;
        }
        Ok(())
    }

    /// 다음 메시지를 기다린다.
    pub fn recv<T: DeserializeOwned>(&mut self) -> Result<T, FrameError> {
        let mut head = [0u8; 4];
        self.read_exact(&mut head)?;
        let len = u32::from_le_bytes(head) as usize;
        if len > MAX_FRAME {
            return Err(FrameError::TooLarge(len));
        }
        // 길이만 크고 내용이 없는 프레임으로 메모리를 잡지 못하게 받은 만큼만 늘린다.
        // 늘릴 때는 옛 버퍼도 지운다. 암호가 들어 있을 수 있다 (FR-ARC-058).
        let mut body = Zeroizing::new(Vec::new());
        while body.len() < len {
            let at = body.len();
            let mut more = Zeroizing::new(vec![0u8; len.min((at * 2).max(256 << 10))]);
            more[..at].copy_from_slice(&body);
            body = more;
            self.read_exact(&mut body[at..]).map_err(|e| match e {
                FrameError::Closed => FrameError::Malformed,
                e => e,
            })?;
        }
        decode(&body)
    }

    /// 앞서 받은 메시지에 딸린 핸들 `n`개.
    pub fn take_fds(&mut self, n: usize) -> Result<Vec<OwnedFd>, FrameError> {
        if self.fds.len() < n {
            return Err(FrameError::MissingHandles);
        }
        Ok(self.fds.drain(..n).collect())
    }
}

/// 띄운 작업 프로세스. 버리면 강제로 끝낸다.
#[derive(Debug)]
pub struct WorkerProcess {
    child: Child,
}

impl WorkerProcess {
    /// 표준 입력에 소켓을 물려 띄운다. 인자와 환경 변수는 넘기지 않는다: 프로세스 목록에 아무것도 보이지 않는다.
    /// `background`면 낮은 우선순위로 돌린다. 유닉스에서는 워커가 스스로 격리에 들어가므로 `_walks`를 쓰지 않는다.
    pub fn spawn(exe: &Path, background: bool, _walks: bool) -> std::io::Result<(Self, Sender, Receiver)> {
        let (ours, theirs) = UnixStream::pair()?;
        let mut cmd = Command::new(exe);
        cmd.env_clear()
            .current_dir("/")
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = cmd.spawn()?;
        if background {
            let pid = rustix::process::Pid::from_child(&child);
            let _ = rustix::process::setpriority_process(Some(pid), 10);
        }
        let (tx, rx) = channel(ours)?;
        Ok((Self { child }, tx, rx))
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// 스스로 끝나기를 잠깐 기다렸다가 강제로 끝낸다. 비정상 종료였으면 `false`.
    pub fn finish(&mut self, wait: std::time::Duration) -> bool {
        let until = std::time::Instant::now() + wait;
        loop {
            match self.child.try_wait() {
                Ok(Some(st)) => return st.success(),
                Ok(None) if std::time::Instant::now() < until => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                _ => {
                    self.kill();
                    return false;
                }
            }
        }
    }
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        self.kill();
    }
}
