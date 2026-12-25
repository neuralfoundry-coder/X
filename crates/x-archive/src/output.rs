//! 만들 압축 파일의 출력. 크기를 정하면 `이름.001`, `이름.002` …로 나눠 쓴다 (FR-ARC-045).

use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::sync::Arc;

use rustix::fs::{AtFlags, Mode, OFlags, openat, renameat, unlinkat};

use crate::entry::{Error, Result, carry};
use crate::input::Control;

pub struct SplitOut {
    dir: Arc<OwnedFd>,
    name: String,
    /// 0이면 나누지 않는다.
    part: u64,
    files: Vec<File>,
    pos: u64,
    /// 지금까지 쓴 가장 먼 위치.
    high: u64,
    ctl: Arc<Control>,
}

impl SplitOut {
    pub fn new(dir: Arc<OwnedFd>, name: &str, part: u64, ctl: Arc<Control>) -> Self {
        Self { dir, name: name.to_string(), part, files: Vec::new(), pos: 0, high: 0, ctl }
    }

    fn part_name(&self, i: usize) -> String {
        if self.part == 0 { self.name.clone() } else { format!("{}.{:03}", self.name, i + 1) }
    }

    fn file(&mut self, i: usize) -> io::Result<&File> {
        while self.files.len() <= i {
            let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let fd = openat(&*self.dir, self.part_name(self.files.len()), flags, Mode::from_raw_mode(0o644))?;
            self.files.push(fd.into());
        }
        Ok(&self.files[i])
    }

    /// 지금 위치 뒤를 자르고 닫는다. 만든 파일 이름들을 돌려준다.
    pub fn finish(self) -> Result<Vec<String>> {
        let end = self.pos;
        self.close(end)
    }

    /// 앞부분을 고치느라 위치가 되돌아간 출력을 닫는다. 쓴 것을 모두 남긴다.
    pub fn finish_all(self) -> Result<Vec<String>> {
        let end = self.high;
        self.close(end)
    }

    fn close(mut self, end: u64) -> Result<Vec<String>> {
        self.file(0)?;
        let mut names = Vec::new();
        for i in 0..self.files.len() {
            let start = self.part * i as u64;
            if i > 0 && start >= end {
                unlinkat(&*self.dir, self.part_name(i), AtFlags::empty())?;
                continue;
            }
            let len = if self.part == 0 { end } else { (end - start).min(self.part) };
            if self.files[i].metadata()?.len() > len {
                self.files[i].set_len(len)?;
            }
            names.push(self.part_name(i));
        }
        // 한 조각에 다 들어갔으면 나눈 것처럼 보이지 않게 한다.
        if self.part != 0 && names.len() == 1 {
            renameat(&*self.dir, &names[0], &*self.dir, &self.name)?;
            names[0] = self.name.clone();
        }
        Ok(names)
    }
}

/// 만들다 만 출력을 지운다. 다시 만들기 전에 부른다.
pub fn wipe(dir: &OwnedFd, name: &str) -> Result<()> {
    let gone = |n: &str| match unlinkat(dir, n, AtFlags::empty()) {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::NOENT) => Ok(false),
        Err(e) => Err(Error::from(e)),
    };
    gone(name)?;
    for i in 1.. {
        if !gone(&format!("{name}.{i:03}"))? {
            break;
        }
    }
    Ok(())
}

impl Write for SplitOut {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.ctl.check().map_err(carry)?;
        let (i, at, n) = if self.part == 0 {
            (0, self.pos, buf.len())
        } else {
            let at = self.pos % self.part;
            ((self.pos / self.part) as usize, at, (buf.len() as u64).min(self.part - at) as usize)
        };
        let n = self.file(i)?.write_at(&buf[..n], at)?;
        self.pos += n as u64;
        self.high = self.high.max(self.pos);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for SplitOut {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.pos = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(_) => None,
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}
