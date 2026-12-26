//! Windows 파이프 위의 프레임과 핸들 전달, 작업 프로세스 띄우기.
//!
//! 프레임 머리에 핸들 개수와 값이 더 붙는다. 핸들은 에이전트가 워커 프로세스 안에 복제해 넣는다. 반대 방향은 없다:
//! 덜 믿는 워커가 보낸 값을 에이전트가 자기 핸들로 여기면 안 되기 때문이다.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use x_pal_sandbox::win::{self, Child, Inbox, Level, Pipe};
use zeroize::Zeroizing;

use crate::HandleRef;
use crate::frame::{FrameError, MAX_FRAME, decode, encode};

/// 메시지 하나에 싣는 핸들의 상한.
const MAX_HANDLES: usize = 4096;

/// 보내는 쪽. 여러 스레드가 나눠 쓸 수 있고 프레임이 섞이지 않는다.
#[derive(Clone, Debug)]
pub struct Sender {
    pipe: Arc<Pipe>,
    /// 한 프레임을 다 쓸 때까지 잡는다.
    turn: Arc<Mutex<()>>,
    /// 핸들을 넣어 줄 프로세스. 워커 쪽에는 없다.
    peer: Option<Arc<OwnedHandle>>,
}

/// 받는 쪽. 한 스레드가 쓴다.
#[derive(Debug)]
pub struct Receiver {
    pipe: Arc<Pipe>,
    /// 핸들을 받을 자격. 워커 쪽에만 있다.
    inbox: Option<Inbox>,
    fds: VecDeque<OwnedHandle>,
}

fn make(pipe: Pipe, peer: Option<OwnedHandle>, inbox: Option<Inbox>) -> (Sender, Receiver) {
    let pipe = Arc::new(pipe);
    let rx = Receiver { pipe: pipe.clone(), inbox, fds: VecDeque::new() };
    (Sender { pipe, turn: Arc::default(), peer: peer.map(Arc::new) }, rx)
}

/// 작업 프로세스 쪽: 표준 입력으로 받은 파이프.
pub fn stdin_channel() -> io::Result<(Sender, Receiver)> {
    let (pipe, inbox) = win::from_stdin()?;
    Ok(make(pipe, None, Some(inbox)))
}

impl Sender {
    pub fn send<T: Serialize>(&self, msg: &T) -> Result<(), FrameError> {
        self.send_with(msg, &[])
    }

    /// 메시지와 핸들을 함께 보낸다. 받는 쪽은 메시지를 읽은 뒤 [`Receiver::take_fds`]로 꺼낸다.
    pub fn send_with<T: Serialize>(&self, msg: &T, fds: &[HandleRef<'_>]) -> Result<(), FrameError> {
        if fds.len() > MAX_HANDLES {
            return Err(FrameError::MissingHandles);
        }
        let body = encode(msg)?;
        let (len, body) = body.split_at(4);
        // 처음부터 다 들어갈 만큼 잡는다. 도중에 늘리면 지우지 않은 사본이 남는다 (FR-ARC-058).
        let mut buf = Zeroizing::new(Vec::with_capacity(8 + fds.len() * 8 + body.len()));
        buf.extend(len);
        buf.extend((fds.len() as u32).to_le_bytes());
        if !fds.is_empty() {
            let peer = self.peer.as_ref().ok_or(FrameError::MissingHandles)?;
            for h in fds {
                buf.extend(win::send_to(peer, *h)?.to_le_bytes());
            }
        }
        buf.extend(body);
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        (&*self.pipe).write_all(&buf)?;
        Ok(())
    }

    /// 이쪽의 읽기 스레드를 깨우고 더 보내지 못하게 한다. 상대는 워커가 끝나거나 양쪽을 버릴 때 안다.
    pub fn shutdown(&self) {
        self.pipe.shutdown();
    }
}

impl Receiver {
    /// 상대의 소식을 기다리는 시간. 이전 값을 돌려준다.
    pub(crate) fn patience(&self, t: Option<Duration>) -> io::Result<Option<Duration>> {
        let before = self.pipe.timeout();
        self.pipe.set_timeout(t);
        Ok(before)
    }

    fn read_exact(&self, buf: &mut [u8]) -> Result<(), FrameError> {
        let mut got = 0;
        while got < buf.len() {
            match (&*self.pipe).read(&mut buf[got..])? {
                0 => return Err(if got == 0 { FrameError::Closed } else { FrameError::Malformed }),
                n => got += n,
            }
        }
        Ok(())
    }

    /// 머리 뒤에서 끊겼으면 깨진 프레임이다.
    fn rest(&self, buf: &mut [u8]) -> Result<(), FrameError> {
        self.read_exact(buf).map_err(|e| match e {
            FrameError::Closed => FrameError::Malformed,
            e => e,
        })
    }

    /// 다음 메시지를 기다린다.
    pub fn recv<T: DeserializeOwned>(&mut self) -> Result<T, FrameError> {
        let mut n = [0u8; 4];
        self.read_exact(&mut n)?;
        let len = u32::from_le_bytes(n) as usize;
        if len > MAX_FRAME {
            return Err(FrameError::TooLarge(len));
        }
        self.rest(&mut n)?;
        let handles = u32::from_le_bytes(n) as usize;
        if handles > 0 && (self.inbox.is_none() || self.fds.len() + handles > MAX_HANDLES) {
            return Err(FrameError::Malformed);
        }
        for _ in 0..handles {
            let mut v = [0u8; 8];
            self.rest(&mut v)?;
            let h = self.inbox.as_ref().and_then(|i| i.receive(u64::from_le_bytes(v)));
            self.fds.push_back(h.ok_or(FrameError::MissingHandles)?);
        }
        // 길이만 크고 내용이 없는 프레임으로 메모리를 잡지 못하게 받은 만큼만 늘린다.
        // 늘릴 때는 옛 버퍼도 지운다. 암호가 들어 있을 수 있다 (FR-ARC-058).
        let mut body = Zeroizing::new(Vec::new());
        while body.len() < len {
            let at = body.len();
            let mut more = Zeroizing::new(vec![0u8; len.min((at * 2).max(256 << 10))]);
            more[..at].copy_from_slice(&body);
            body = more;
            self.rest(&mut body[at..])?;
        }
        decode(&body)
    }

    /// 앞서 받은 메시지에 딸린 핸들 `n`개.
    pub fn take_fds(&mut self, n: usize) -> Result<Vec<OwnedHandle>, FrameError> {
        if self.fds.len() < n {
            return Err(FrameError::MissingHandles);
        }
        Ok(self.fds.drain(..n).collect())
    }
}

/// 픽셀이 흐르는 통로. 우리 쪽 끝이다.
pub(crate) struct Data {
    pipe: Option<Pipe>,
    stall: Option<Duration>,
}

impl Data {
    /// 둘째는 워커에 넘길 끝이다. 어느 쪽이든 `stall`만큼 진전이 없으면 오류로 끝난다.
    pub fn pair(stall: Option<Duration>) -> io::Result<(Self, OwnedHandle)> {
        // 워커는 이 통로를 한 방향으로만 쓴다. 보통 파일처럼 읽고 쓸 수 있게 연다.
        let (pipe, theirs) = win::pair(false)?;
        pipe.set_timeout(stall);
        Ok((Self { pipe: Some(pipe), stall }, theirs))
    }

    /// 다 보냈다고 알린다. 파이프는 한쪽 방향만 닫을 수 없어 통째로 닫는다. 이미 쓴 것은 워커가 끝까지 읽는다.
    /// 끝났다는 소식은 메시지로 오므로 그쪽에 시간 제한을 건다.
    pub fn finish(&mut self, rx: &Receiver) -> bool {
        rx.pipe.set_timeout(self.stall);
        self.pipe.take().is_some()
    }
}

impl Read for Data {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.pipe.as_ref().ok_or(io::ErrorKind::BrokenPipe).map_err(io::Error::from).and_then(|mut p| p.read(buf))
    }
}

impl Write for Data {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pipe.as_ref().ok_or(io::ErrorKind::BrokenPipe).map_err(io::Error::from).and_then(|mut p| p.write(buf))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 띄운 작업 프로세스. 버리면 강제로 끝낸다.
#[derive(Debug)]
pub struct WorkerProcess {
    child: Child,
}

impl WorkerProcess {
    /// 표준 입력에 파이프를 물려 격리된 채로 띄운다. 격리할 수 없으면 띄우지 않는다. `walks`면 원본 폴더를 읽을 수
    /// 있는 격리를 쓴다. `background`면 낮은 우선순위로 돌린다.
    pub fn spawn(exe: &Path, background: bool, walks: bool) -> io::Result<(Self, Sender, Receiver)> {
        let (ours, theirs) = win::pair(true)?;
        let level = if walks { Level::ReadsFiles } else { Level::Sealed };
        let child = win::spawn(exe, &theirs, background, level, None)?;
        let (tx, rx) = make(ours, Some(child.process()?), None);
        Ok((Self { child }, tx, rx))
    }

    /// 다른 앱의 설정 파일을 해석하는 워커. 파일이 사용자 폴더에 있어 읽기는 되고 쓰기만 막은 격리를 쓴다.
    /// 요청과 답은 JSON 문자열 프레임 하나씩이다.
    pub fn spawn_import(exe: &Path) -> io::Result<(Self, Sender, Receiver)> {
        let (ours, theirs) = win::pair(true)?;
        let child = win::spawn(exe, &theirs, false, Level::ReadsFiles, Some("import"))?;
        let (tx, rx) = make(ours, Some(child.process()?), None);
        Ok((Self { child }, tx, rx))
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub(crate) fn grant(&mut self, staging: HandleRef<'_>) -> io::Result<()> {
        self.child.grant(staging)
    }

    pub fn kill(&mut self) {
        self.child.kill();
    }

    /// 스스로 끝나기를 잠깐 기다렸다가 강제로 끝낸다. 비정상 종료였으면 `false`.
    pub fn finish(&mut self, wait: Duration) -> bool {
        let r = self.child.wait(wait);
        self.kill();
        r.unwrap_or(false)
    }
}
