//! 이미지 해독과 GIF 만들기를 작업 프로세스에 맡긴다 (specs/08, ADR-003). 블로킹이므로 블로킹 풀에서 부른다.
//!
//! 픽셀은 프레임이 아니라 따로 넘긴 소켓으로 흐른다. 머리말(폭, 높이, hidpi)이 붙은 RGBA가 이어진다.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::archive::{Failure, FromWorker, Job, JobKind};
use crate::channel::quiet;
use crate::launch::{Launcher, Link};

/// 소식이 이만큼 없으면 멈춘 것으로 본다.
const STALL: Duration = Duration::from_secs(60);

/// 이미지 크기의 상한. 받는 쪽도 다시 확인한다. 스크롤 캡처(32,000 px)를 줄이지 않고 다시 열 수 있어야 한다.
pub const MAX_SIDE: u32 = 40_000;
pub const MAX_PIXELS: u64 = 1 << 28;

/// 알파를 곱하지 않은 sRGB RGBA.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub w: u32,
    pub h: u32,
    /// 144 dpi 이상으로 적힌 이미지.
    pub hidpi: bool,
    pub rgba: Vec<u8>,
}

impl Picture {
    pub fn write(out: &mut impl Write, w: u32, h: u32, hidpi: bool, rgba: &[u8]) -> io::Result<()> {
        let mut head = [0u8; 9];
        head[..4].copy_from_slice(&w.to_le_bytes());
        head[4..8].copy_from_slice(&h.to_le_bytes());
        head[8] = hidpi.into();
        out.write_all(&head)?;
        out.write_all(rgba)
    }

    /// 다음 그림. 머리말 전에 끝났으면 `None`. 크기를 믿지 않고 온 만큼만 메모리를 잡는다.
    pub fn read(from: &mut impl Read) -> io::Result<Option<Self>> {
        let bad = || io::Error::from(io::ErrorKind::InvalidData);
        let mut head = Vec::with_capacity(9);
        from.by_ref().take(9).read_to_end(&mut head)?;
        let Ok(head) = <[u8; 9]>::try_from(head.as_slice()) else {
            return if head.is_empty() { Ok(None) } else { Err(bad()) };
        };
        let n = |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
        let (w, h) = (n(0), n(4));
        let pixels = u64::from(w) * u64::from(h);
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || pixels > MAX_PIXELS || head[8] > 1 {
            return Err(bad());
        }
        let mut rgba = Vec::new();
        from.by_ref().take(pixels * 4).read_to_end(&mut rgba)?;
        if rgba.len() as u64 != pixels * 4 {
            return Err(bad());
        }
        Ok(Some(Self { w, h, hidpi: head[8] == 1, rgba }))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("worker unavailable")]
    Launch,
    /// 죽었거나, 멈췄거나, 깨진 답을 보냈다.
    #[error("worker crashed")]
    Crashed,
    #[error(transparent)]
    Failed(Failure),
}

/// 작업 중인 워커. 버리면 강제로 끝난다.
struct Running {
    link: Link,
    data: UnixStream,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.link.tx.shutdown();
        self.link.worker.kill();
    }
}

impl Running {
    /// 핸들 순서는 입력, 출력이다. `data_first`면 픽셀 통로가 입력이다.
    fn start(launcher: &dyn Launcher, kind: JobKind, other: &File, data_first: bool) -> Result<Self, MediaError> {
        let (data, theirs) = UnixStream::pair().map_err(|_| MediaError::Launch)?;
        for t in [quiet(&data), data.set_read_timeout(Some(STALL)), data.set_write_timeout(Some(STALL))] {
            t.map_err(|_| MediaError::Launch)?;
        }
        let link = launcher.launch(false).map_err(|_| MediaError::Launch)?;
        let mut r = Self { link, data };
        let fds = if data_first { [theirs.as_fd(), other.as_fd()] } else { [other.as_fd(), theirs.as_fd()] };
        let job = Job { kind, sources: vec!["in".into(), "out".into()], staging: false };
        r.link.begin(job, &fds).map_err(|_| MediaError::Launch)?;
        Ok(r)
    }

    fn done(&mut self) -> Result<(), MediaError> {
        loop {
            match self.link.rx.recv::<FromWorker>() {
                Ok(FromWorker::Done(_)) => return Ok(()),
                Ok(FromWorker::Failed(f)) => return Err(MediaError::Failed(f)),
                Ok(FromWorker::Ready { .. } | FromWorker::Progress(_)) => {}
                _ => return Err(MediaError::Crashed),
            }
        }
    }
}

/// 이미지 파일을 작업 프로세스에서 해독한다. 이 프로세스는 받은 픽셀의 크기만 확인한다.
pub fn decode_image(launcher: &dyn Launcher, file: &File) -> Result<Picture, MediaError> {
    let mut r = Running::start(launcher, JobKind::Image, file, false)?;
    let got = Picture::read(&mut r.data);
    match got {
        Ok(Some(p)) => r.done().map(|()| p),
        // 한 바이트도 없이 끝났으면 이유가 메시지로 온다.
        Ok(None) => Err(r.done().err().unwrap_or(MediaError::Crashed)),
        Err(_) => Err(MediaError::Crashed),
    }
}

/// 파일이 아닌 바이트(클립보드 등)를 해독한다.
pub fn decode_bytes(launcher: &dyn Launcher, bytes: &[u8]) -> Result<Picture, MediaError> {
    let (mut ours, theirs) = UnixStream::pair().map_err(|_| MediaError::Launch)?;
    quiet(&ours).map_err(|_| MediaError::Launch)?;
    std::thread::scope(|s| {
        // 워커가 먼저 죽으면 쓰기가 오류로 끝난다.
        s.spawn(move || ours.write_all(bytes));
        let theirs = File::from(std::os::fd::OwnedFd::from(theirs));
        let r = decode_image(launcher, &theirs);
        drop(theirs);
        r
    })
}

/// 프레임을 하나씩 넘겨 GIF를 만든다 (FR-CAP-052).
pub struct GifJob(Running);

impl GifJob {
    /// `out`은 새로 만든 빈 파일이다. 실패하면 부른 쪽이 지운다.
    pub fn start(launcher: &dyn Launcher, out: &File, fps: u32) -> Result<Self, MediaError> {
        Running::start(launcher, JobKind::Gif { fps }, out, true).map(Self)
    }

    pub fn push(&mut self, w: u32, h: u32, rgba: &[u8]) -> Result<(), MediaError> {
        Picture::write(&mut self.0.data, w, h, false, rgba).map_err(|_| MediaError::Crashed)
    }

    pub fn finish(mut self) -> Result<(), MediaError> {
        let d = &mut self.0.data;
        d.shutdown(std::net::Shutdown::Write).map_err(|_| MediaError::Crashed)?;
        // 워커가 통로를 놓을 때까지 기다린다. 멈춘 워커에 매달리지 않게 시간 제한이 있는 쪽에서 기다린다.
        match d.read(&mut [0u8; 1]) {
            Ok(0) => self.0.done(),
            _ => Err(MediaError::Crashed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_cap_052_pixel_stream_rejects_bad_headers() {
        let mut b = Vec::new();
        Picture::write(&mut b, 2, 1, true, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let mut r = &b[..];
        let p = Picture::read(&mut r).unwrap().unwrap();
        assert_eq!((p.w, p.h, p.hidpi, p.rgba.len()), (2, 1, true, 8));
        assert!(Picture::read(&mut r).unwrap().is_none());
        for n in 1..b.len() {
            assert!(Picture::read(&mut &b[..n]).is_err(), "{n}바이트에서 잘림");
        }
        let head = |w: u32, h: u32, f: u8| [&w.to_le_bytes()[..], &h.to_le_bytes()[..], &[f]].concat();
        for h in [head(0, 1, 0), head(u32::MAX, u32::MAX, 0), head(1 << 14, 1 << 15, 0), head(1, 1, 7)] {
            assert!(Picture::read(&mut &h[..]).is_err());
        }
    }
}
