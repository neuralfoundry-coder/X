//! 형식 판별과 백엔드 (specs/04 §8.2).
//!
//! 백엔드는 목록과 내용만 안다. 이름을 디코딩하지 않고, 파일을 만들지 않고, 정책을 모른다.

mod old;
mod pack;
pub mod sevenz;
pub mod stream;
mod tarball;
pub mod zip;
pub mod zipcrypto;
pub mod zipwrite;

use std::io::Read;

use x_ipc::archive::Secret;

use crate::entry::{Error, RawEntry, Result};
use crate::input::Input;

/// 해제기 하나가 쓸 수 있는 메모리 (KiB). 사전 크기가 이보다 큰 압축 파일은 필요한 양을 알리고 거절한다.
pub const MEMORY_KB: u32 = 2 << 20;
/// 어떤 설정에서도 읽지 않을 항목 수. 목록만으로 메모리를 바닥내지 못하게 한다.
pub const MAX_ENTRIES: usize = 20_000_000;

/// 목록을 만들려고 푸는 바이트의 한도. 압축된 tar는 목록만 보려 해도 전체를 풀어야 해서,
/// 폭탄을 여는 것만으로 끝없이 돌 수 있다 (FR-ARC-074).
#[derive(Clone, Copy, Debug)]
pub struct Guard(u64);

impl Guard {
    pub fn new(l: &x_ipc::archive::Limits, archive: u64) -> Self {
        Self(l.size_bytes.min(archive.saturating_mul(l.ratio).max(l.ratio_min_bytes)))
    }
    pub fn off() -> Self {
        Self(u64::MAX)
    }
    pub fn active(self) -> bool {
        self.0 != u64::MAX
    }
    pub fn bytes(self) -> u64 {
        self.0
    }
    pub(crate) fn wrap(self, inner: Box<dyn Read + Send>) -> Box<dyn Read + Send> {
        Box::new(Guarded { inner, left: self.0 })
    }
}

struct Guarded {
    inner: Box<dyn Read + Send>,
    left: u64,
}

impl Read for Guarded {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.left = self.left.checked_sub(n as u64).ok_or_else(|| crate::entry::carry(Error::Limit))?;
        Ok(n)
    }
}

/// 해제한 내용을 받는 쪽. 백엔드는 항목마다 `begin` → `data`* → `end`를 부른다.
pub trait Sink {
    fn begin(&mut self, index: usize) -> Result<()>;
    fn data(&mut self, buf: &[u8]) -> Result<()>;
    /// `error`가 있으면 그 항목은 쓰지 못했다. 전체를 멈출 오류는 여기로 오지 않는다.
    fn end(&mut self, index: usize, error: Option<Error>) -> Result<()>;
}

pub trait Backend {
    /// 화면에 보일 형식 이름. `zip`, `tar.gz`.
    fn format(&self) -> &str;
    fn entries(&self) -> &[RawEntry];
    /// 고른 항목만 꺼내도 앞부분을 먼저 풀어야 하는가.
    fn solid(&self) -> bool {
        false
    }
    /// 압축 파일의 설명. 인코딩은 이름과 같다.
    fn comment(&self) -> &[u8] {
        b""
    }
    /// 끝이 잘렸거나 일부를 읽지 못했다.
    fn damaged(&self) -> bool {
        false
    }
    /// 끝 표시가 없다. 항목 사이에서 잘렸으면 뒤에 더 있었는지 알 수 없다.
    fn unterminated(&self) -> bool {
        false
    }
    /// 항목 `index`의 암호로 맞는지 확인하고, 맞으면 기억한다.
    fn try_password(&mut self, _index: usize, _password: &Secret) -> Result<bool> {
        Ok(true)
    }
    /// `want`가 참인 항목의 내용을 저장된 순서로 내보낸다.
    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()>;
}

/// 항목 하나를 내보낸다. 항목만의 실패는 `end`로 알리고 계속한다.
pub(crate) fn deliver(sink: &mut dyn Sink, index: usize, body: impl FnOnce(&mut dyn Sink) -> Result<()>) -> Result<()> {
    sink.begin(index)?;
    match body(sink) {
        Err(e) if e.fatal() => Err(e),
        r => sink.end(index, r.err()),
    }
}

/// 끝까지 읽어 내보낸다. 읽은 바이트 수를 돌려준다.
pub(crate) fn pump(r: &mut dyn Read, sink: &mut dyn Sink, max: Option<u64>) -> Result<u64> {
    let mut buf = vec![0u8; 128 << 10];
    let mut total = 0u64;
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        total += n as u64;
        // 선언보다 긴 내용은 손상이거나 폭탄이다. 끝까지 풀어 보지 않는다.
        if max.is_some_and(|m| total > m) {
            return Err(Error::Checksum);
        }
        sink.data(&buf[..n])?;
    }
}

/// `Write`로 내보내는 라이브러리를 `Sink`에 잇는다.
pub(crate) struct SinkWriter<'a>(pub &'a mut dyn Sink);

impl std::io::Write for SinkWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.data(buf).map_err(crate::entry::carry)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZ,
    Rar,
    Alz,
    Egg,
    Tar,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
    Lz4,
    Lzma,
    Cab,
    Lzh,
    Arj,
    Cpio,
    Ar,
    Rpm,
    Iso,
    Dmg,
}

/// 시그니처로 판별한다 (FR-ARC-001). 이름은 시그니처가 없는 형식(`.lzma`)에만 쓴다.
pub fn detect(input: &Input, name: &str) -> Result<Format> {
    // 디스크 이미지는 압축된 블록으로 시작해서 앞부분만 보면 bzip2 등으로 보인다. 꼬리표를 먼저 본다.
    if input.peek(input.len().saturating_sub(512), 4)? == b"koly" {
        return Ok(Format::Dmg);
    }
    let head = input.peek(0, 512)?;
    let starts = |s: &[u8]| head.starts_with(s);
    let table: &[(&[u8], Format)] = &[
        (b"PK\x03\x04", Format::Zip),
        (b"PK\x05\x06", Format::Zip),
        (b"PK\x07\x08PK", Format::Zip),
        (b"PK00PK", Format::Zip),
        (b"7z\xbc\xaf\x27\x1c", Format::SevenZ),
        (b"Rar!\x1a\x07", Format::Rar),
        (b"ALZ\x01", Format::Alz),
        (b"EGGA", Format::Egg),
        (b"\x1f\x8b\x08", Format::Gzip),
        (b"\xfd7zXZ\x00", Format::Xz),
        (b"\x28\xb5\x2f\xfd", Format::Zstd),
        (b"\x04\x22\x4d\x18", Format::Lz4),
        (b"MSCF\0\0\0\0", Format::Cab),
        (b"!<arch>\n", Format::Ar),
        (b"\xed\xab\xee\xdb", Format::Rpm),
        (b"070701", Format::Cpio),
        (b"070702", Format::Cpio),
        (b"070707", Format::Cpio),
        (b"\xc7\x71", Format::Cpio),
        (b"\x71\xc7", Format::Cpio),
        (b"\x60\xea", Format::Arj),
    ];
    if let Some((_, f)) = table.iter().find(|(s, _)| starts(s)) {
        return Ok(*f);
    }
    if starts(b"BZh") && head.get(4..10).is_some_and(|b| b == b"1AY&SY" || b == b"\x17\x72\x45\x38\x50\x90") {
        return Ok(Format::Bzip2);
    }
    // zstd의 건너뛰는 프레임으로 시작하는 파일
    if head.len() > 8 && (0x50..=0x5f).contains(&head[0]) && head[1..4] == *b"\x2a\x4d\x18" {
        return Ok(Format::Zstd);
    }
    if head.len() > 21 && (head[2..5] == *b"-lh" || head[2..5] == *b"-lz") && head[6] == b'-' {
        return Ok(Format::Lzh);
    }
    if tarball::is_header(&head) {
        return Ok(Format::Tar);
    }
    if input.peek(32769, 5)? == b"CD001" {
        return Ok(Format::Iso);
    }
    // 앞에 다른 내용이 붙은 ZIP (자동 풀림 실행 파일, 손상된 앞부분)
    if zip::find_end(input)?.is_some() {
        return Ok(Format::Zip);
    }
    if name.to_ascii_lowercase().ends_with(".lzma") && head.len() > 13 && head[0] < 225 {
        return Ok(Format::Lzma);
    }
    Err(Error::UnknownFormat)
}

/// 목록을 만들고 백엔드를 돌려준다. `name`은 원본 파일의 이름이고, `password`는 이름까지 암호화된 형식에 쓴다.
/// 그런 형식에서 암호가 없거나 틀리면 `NeedPassword`·`WrongPassword`를 돌려준다.
pub fn open(
    input: &Input,
    name: &str,
    password: Option<&Secret>,
    utc_offset: i32,
    guard: Guard,
) -> Result<Box<dyn Backend>> {
    Ok(match detect(input, name)? {
        Format::Zip => Box::new(zip::Zip::open(input, utc_offset)?),
        Format::SevenZ => Box::new(sevenz::SevenZ::open(input, password)?),
        Format::Tar => Box::new(tarball::Tar::open(input, None, guard)?),
        f @ (Format::Gzip | Format::Bzip2 | Format::Xz | Format::Zstd | Format::Lz4 | Format::Lzma) => {
            // 압축을 풀어 첫 블록을 보면 tar인지 안다.
            let mut head = Vec::new();
            stream::reader(f, input)?.take(512).read_to_end(&mut head)?;
            if tarball::is_header(&head) {
                Box::new(tarball::Tar::open(input, Some(f), guard)?)
            } else {
                Box::new(stream::Single::open(input, f, name)?)
            }
        }
        Format::Rar => Box::new(old::Rar::open(input, utc_offset)?),
        Format::Alz => Box::new(old::Alz::open(input, utc_offset)?),
        Format::Cab => Box::new(old::Cab::open(input, utc_offset)?),
        Format::Lzh => Box::new(old::Lzh::open(input, utc_offset)?),
        Format::Arj => Box::new(old::Arj::open(input, utc_offset)?),
        Format::Cpio => Box::new(pack::Cpio::open(input)?),
        Format::Ar => pack::Ar::open(input, guard)?,
        Format::Rpm => Box::new(pack::Rpm::open(input, guard)?),
        Format::Iso => Box::new(pack::Iso::open(input)?),
        Format::Dmg => Box::new(pack::Dmg::open(input)?),
        // 해제 모듈의 재배포 조건을 확인하지 못했다 (SP-12, 14 §4).
        Format::Egg => return Err(Error::Unsupported("egg".into())),
    })
}

/// 확장자가 가리키는 형식. 실제 형식과 다르면 탐색 창에 알린다.
pub fn extension_matches(name: &str, format: &str) -> bool {
    let n = name.to_ascii_lowercase();
    // 분할 조각의 번호를 뗀다: `a.7z.001` → `a.7z`
    let n = match n.rsplit_once('.') {
        Some((a, b)) if b.len() == 3 && b.bytes().all(|c| c.is_ascii_digit()) => a.to_string(),
        _ => n,
    };
    let known: &[(&str, &[&str])] = &[
        (".tar.gz", &["tar.gz"]),
        (".tgz", &["tar.gz"]),
        (".tar.bz2", &["tar.bz2"]),
        (".tbz2", &["tar.bz2"]),
        (".tbz", &["tar.bz2"]),
        (".tar.xz", &["tar.xz"]),
        (".txz", &["tar.xz"]),
        (".tar.zst", &["tar.zst"]),
        (".tzst", &["tar.zst"]),
        (".tar.lz4", &["tar.lz4"]),
        (".tlz4", &["tar.lz4"]),
        (".tar", &["tar"]),
        (".gz", &["gz", "tar.gz"]),
        (".bz2", &["bz2", "tar.bz2"]),
        (".xz", &["xz", "tar.xz"]),
        (".zst", &["zst", "tar.zst"]),
        (".lz4", &["lz4", "tar.lz4"]),
        (".zip", &["zip"]),
        (".7z", &["7z"]),
        (".rar", &["rar"]),
        (".alz", &["alz"]),
        (".cab", &["cab"]),
        (".lzh", &["lzh"]),
        (".lha", &["lzh"]),
        (".arj", &["arj"]),
        (".cpio", &["cpio"]),
        (".deb", &["deb"]),
        (".rpm", &["rpm"]),
        (".iso", &["iso"]),
        (".dmg", &["dmg"]),
    ];
    // 모르는 확장자(`.jar`, `.docx`)는 다르다고 하지 않는다.
    known.iter().find(|(e, _)| n.ends_with(e)).is_none_or(|(_, f)| f.contains(&format))
}
