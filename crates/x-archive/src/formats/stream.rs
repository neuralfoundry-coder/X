//! 단일 파일 스트림: gzip, bzip2, xz, zstd, lz4, lzma (FR-ARC-002, 006).

use std::io::{self, BufRead, BufReader, Read};

use super::{Backend, Format, MEMORY_KB, Sink, deliver, pump};
use crate::entry::{Error, Kind, RawEntry, Result};
use crate::input::{Input, le};

/// zstd가 허용할 창 크기의 로그 (1 GiB).
const ZSTD_WINDOW: u32 = 30;

pub fn id(f: Format) -> &'static str {
    match f {
        Format::Gzip => "gz",
        Format::Bzip2 => "bz2",
        Format::Xz => "xz",
        Format::Zstd => "zst",
        Format::Lz4 => "lz4",
        _ => "lzma",
    }
}

/// 압축을 푸는 리더. 이어 붙인 스트림도 끝까지 읽는다.
pub fn reader(f: Format, input: &Input) -> Result<Box<dyn Read + Send>> {
    decoder(f, input.buffered())
}

pub(crate) fn decoder<R: BufRead + Send + 'static>(f: Format, r: R) -> Result<Box<dyn Read + Send>> {
    Ok(match f {
        Format::Gzip => Box::new(Gz(flate2::bufread::MultiGzDecoder::new(r))),
        Format::Bzip2 => Box::new(bzip2::bufread::MultiBzDecoder::new(r)),
        Format::Xz => Box::new(lzma_rust2::XzReader::new_mem_limit(r, true, MEMORY_KB)),
        Format::Lzma => Box::new(lzma_rust2::LzmaReader::new_mem_limit(r, MEMORY_KB, None)?),
        Format::Zstd => {
            let mut d = zstd::stream::read::Decoder::with_buffer(r)?;
            d.window_log_max(ZSTD_WINDOW)?;
            Box::new(d)
        }
        Format::Lz4 => Box::new(Lz4 { inner: Some(lz4::Decoder::new(r)?), first: true }),
        _ => return Err(Error::UnknownFormat),
    })
}

/// 파일 뒤에 붙은 채움 바이트는 오류가 아니다. `gzip` 명령도 넘어간다.
struct Gz<R: BufRead>(flate2::bufread::MultiGzDecoder<R>);

impl<R: BufRead> Read for Gz<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::InvalidInput && e.to_string().contains("invalid gzip header") => Ok(0),
            r => r,
        }
    }
}

/// LZ4 프레임을 이어서 읽는다.
struct Lz4<R: BufRead> {
    inner: Option<lz4::Decoder<R>>,
    first: bool,
}

impl<R: BufRead> Read for Lz4<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while let Some(d) = self.inner.as_mut() {
            let n = d.read(buf)?;
            if n > 0 {
                self.first = false;
                return Ok(n);
            }
            let (mut r, done) = self.inner.take().map(lz4::Decoder::finish).ok_or(io::ErrorKind::Other)?;
            // 라이브러리는 잘린 프레임을 `Interrupted`로 알린다. 그대로 내보내면 부르는 쪽이 다시 시도하다 정상 끝으로 안다.
            done.map_err(|_| io::ErrorKind::UnexpectedEof)?;
            if r.fill_buf()?.is_empty() {
                return Ok(0);
            }
            self.inner = Some(lz4::Decoder::new(r)?);
        }
        Ok(0)
    }
}

/// tar가 아닌 단일 파일.
pub struct Single {
    input: Input,
    format: Format,
    entry: [RawEntry; 1],
}

impl Single {
    pub fn open(input: &Input, format: Format, name: &str) -> Result<Self> {
        let mut e = None;
        let mut mtime = None;
        if format == Format::Gzip {
            let head = input.peek(0, 64 << 10)?;
            mtime = le::u32(&head, 4).filter(|t| *t != 0).map(i64::from);
            // 경로가 들어 있어도 마지막 이름만 쓴다.
            e = gzip_name(&head)
                .map(|n| n.rsplit(|b| *b == b'/' || *b == b'\\').next().unwrap_or(n))
                .filter(|n| !n.is_empty() && *n != b"." && *n != b"..")
                .map(|n| RawEntry::new(n, Kind::File));
        }
        let mut e = e.unwrap_or_else(|| {
            let mut e = RawEntry::new(stem(name), Kind::File);
            e.utf8 = true;
            e
        });
        e.mtime = mtime;
        e.packed = Some(input.len());
        Ok(Self { input: input.clone(), format, entry: [e] })
    }
}

/// 확장자를 뗀 이름. 떼고 남는 것이 없으면 `data`.
fn stem(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s.to_string(),
        _ if base.is_empty() => "data".to_string(),
        _ => format!("{base}.out"),
    }
}

fn gzip_name(h: &[u8]) -> Option<&[u8]> {
    let flags = *h.get(3)?;
    let mut at = 10;
    if flags & 4 != 0 {
        at += 2 + le::u16(h, at)? as usize;
    }
    if flags & 8 == 0 {
        return None;
    }
    let rest = h.get(at..)?;
    Some(&rest[..rest.iter().position(|b| *b == 0)?])
}

impl Backend for Single {
    fn format(&self) -> &str {
        id(self.format)
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entry
    }
    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        if !want(0) {
            return Ok(());
        }
        deliver(sink, 0, |s| pump(&mut reader(self.format, &self.input)?, s, None).map(drop))
    }
}

/// 다른 형식 안에 든 압축 스트림을 앞부분만 보고 연다 (rpm, deb).
pub(crate) fn sniff(r: impl Read + Send + 'static) -> Result<Box<dyn Read + Send>> {
    let mut b = BufReader::with_capacity(128 << 10, r);
    let head = b.fill_buf()?;
    let f = match head {
        [0x1f, 0x8b, ..] => Format::Gzip,
        [b'B', b'Z', b'h', ..] => Format::Bzip2,
        [0xfd, b'7', b'z', ..] => Format::Xz,
        [0x28, 0xb5, 0x2f, 0xfd, ..] => Format::Zstd,
        [0x5d, 0, 0, ..] => Format::Lzma,
        _ => return Ok(Box::new(b)),
    };
    decoder(f, b)
}
