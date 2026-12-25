//! TAR과 압축된 TAR. 중간 `.tar`를 남기지 않고 흐름으로 읽는다 (FR-ARC-006).
//!
//! TAR에는 목차가 없어 목록을 만들 때 한 번, 풀 때 한 번 모두 두 번 읽는다.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use tar::EntryType;

use super::{Backend, Format, Guard, MAX_ENTRIES, Sink, deliver, pump, stream};
use crate::entry::{Error, Kind, RawEntry, Result};
use crate::input::Input;

/// 512바이트가 tar 머리인가. 옛 tar에는 `ustar` 표시가 없으므로 체크섬으로 본다.
pub fn is_header(b: &[u8]) -> bool {
    let Some(b) = b.get(..512) else { return false };
    let field = &b[148..156];
    let digits: Vec<u8> = field.iter().copied().skip_while(|c| *c == b' ').take_while(u8::is_ascii_digit).collect();
    let Some(want) = std::str::from_utf8(&digits).ok().and_then(|s| u32::from_str_radix(s, 8).ok()) else {
        return false;
    };
    let sum: u32 = b.iter().enumerate().map(|(i, c)| if (148..156).contains(&i) { 32 } else { *c as u32 }).sum();
    sum == want
}

pub(crate) type Opener = Box<dyn Fn() -> Result<Box<dyn Read + Send>> + Send>;

pub struct Tar {
    open: Opener,
    format: String,
    entries: Vec<RawEntry>,
    damaged: bool,
    compressed: bool,
    unterminated: bool,
}

/// 입력이 끝까지 갔는지 본다. 끝 표시(0으로 찬 블록)를 만난 해석기는 더 읽지 않으므로, 끝을 보았다면
/// 표시가 없었던 것이다.
struct Watched {
    inner: Box<dyn Read + Send>,
    ended: Arc<AtomicBool>,
}

impl Read for Watched {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n == 0 && !buf.is_empty() {
            self.ended.store(true, Relaxed);
        }
        Ok(n)
    }
}

impl Tar {
    pub fn open(input: &Input, outer: Option<Format>, guard: Guard) -> Result<Self> {
        let i = input.clone();
        let open: Opener = Box::new(move || match outer {
            Some(f) => stream::reader(f, &i),
            None => Ok(Box::new(i.buffered())),
        });
        let format = outer.map_or("tar".into(), |f| format!("tar.{}", stream::id(f)));
        Self::with(open, format, outer.is_some(), guard)
    }

    pub(crate) fn with(open: Opener, format: String, compressed: bool, guard: Guard) -> Result<Self> {
        let mut entries = Vec::new();
        let mut damaged = false;
        let ended = Arc::new(AtomicBool::new(false));
        let mut a = tar::Archive::new(Watched { inner: guard.wrap(open()?), ended: ended.clone() });
        for e in a.entries()? {
            let e = e.map_err(Error::from).and_then(|mut e| convert(&mut e));
            match e {
                Ok(Some(e)) => entries.push(e),
                Ok(None) => {}
                Err(e) if e.fatal() => return Err(e),
                Err(e) if entries.is_empty() => return Err(e),
                // 잘린 파일: 읽은 데까지는 보여 주고 풀 수 있다.
                Err(_) => {
                    damaged = true;
                    break;
                }
            }
            if entries.len() > MAX_ENTRIES {
                return Err(Error::Limit);
            }
        }
        Ok(Self { open, format, unterminated: !damaged && ended.load(Relaxed), entries, damaged, compressed })
    }
}

fn convert<R: Read>(e: &mut tar::Entry<'_, R>) -> Result<Option<RawEntry>> {
    let kind = match e.header().entry_type() {
        EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => {
            // 옛 tar는 폴더를 이름 끝의 `/`로만 나타낸다.
            if e.path_bytes().ends_with(b"/") { Kind::Dir } else { Kind::File }
        }
        EntryType::Directory => Kind::Dir,
        EntryType::Symlink => Kind::Symlink(Some(e.link_name_bytes().unwrap_or_default().into_owned())),
        EntryType::Link => Kind::Hardlink(e.link_name_bytes().unwrap_or_default().into_owned()),
        EntryType::Char | EntryType::Block | EntryType::Fifo => Kind::Special,
        _ => return Ok(None),
    };
    let mut r = RawEntry::new(e.path_bytes().into_owned(), kind);
    r.size = Some(e.size());
    r.mtime = e.header().mtime().ok().and_then(|t| i64::try_from(t).ok());
    r.mode = e.header().mode().ok();
    if let Ok(Some(x)) = e.pax_extensions() {
        for x in x.flatten() {
            match x.key_bytes() {
                b"path" => r.utf8 = true,
                b"mtime" => {
                    let secs = x.value().ok().and_then(|v| v.split('.').next()?.parse().ok());
                    r.mtime = secs.or(r.mtime);
                }
                _ => {}
            }
        }
    }
    Ok(Some(r))
}

impl Backend for Tar {
    fn format(&self) -> &str {
        &self.format
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entries
    }
    fn solid(&self) -> bool {
        self.compressed
    }
    fn damaged(&self) -> bool {
        self.damaged
    }

    fn unterminated(&self) -> bool {
        self.unterminated
    }

    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        let mut a = tar::Archive::new((self.open)()?);
        let mut index = 0;
        for e in a.entries()? {
            let mut e = match e {
                Ok(e) => e,
                Err(e) => {
                    let e = Error::from(e);
                    self.damaged = true;
                    return if e.fatal() { Err(e) } else { Ok(()) };
                }
            };
            if convert(&mut e)?.is_none() {
                continue;
            }
            // 두 번 읽는 사이에 파일이 바뀌었으면 목록에 없는 항목은 풀지 않는다.
            if self.entries.get(index).is_none_or(|k| k.name != *e.path_bytes()) {
                self.damaged = true;
                return Ok(());
            }
            if want(index) {
                let size = e.size();
                deliver(sink, index, |s| match pump(&mut e, s, None)? {
                    n if n == size => Ok(()),
                    _ => Err(Error::corrupt("truncated")),
                })?;
            }
            index += 1;
        }
        // 끝까지 읽어야 압축 스트림의 체크섬이 확인된다.
        if let Err(e) = std::io::copy(&mut a.into_inner(), &mut std::io::sink()) {
            let e = Error::from(e);
            if e.fatal() {
                return Err(e);
            }
            self.damaged = true;
        }
        Ok(())
    }
}
