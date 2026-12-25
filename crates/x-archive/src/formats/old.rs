//! 해제만 하는 형식: RAR, ALZ, CAB, LZH, ARJ.

use std::io::{self, BufReader, Read, Seek, SeekFrom};

use delharc::decode::{Decoder, DecoderAny};
use delharc::header::{CompressionMethod, LhaHeader};
use x_ipc::archive::Secret;

use super::zip::Discard;
use super::{Backend, MAX_ENTRIES, MEMORY_KB, Sink, SinkWriter, deliver, pump};
use crate::entry::{Error, Kind, RawEntry, Result};
use crate::input::{Input, civil, dos_time, filetime, le};

// ───────────── RAR ─────────────

/// RAR v4·v5. `rar-reader`(BSD-2-Clause)를 쓴다. unRAR 코드는 넣지 않았다.
/// 암호가 걸린 파일은 이 라이브러리가 지원하지 않는다.
pub struct Rar {
    archive: rar_reader::Archive<BufReader<Input>>,
    entries: Vec<RawEntry>,
}

fn rar_error(e: rar_reader::Error) -> Error {
    use rar_reader::{Error as E, LimitKind as L, Unsupported as U};
    match e {
        E::Io(e) | E::Output(e) => e.into(),
        E::ChecksumMismatch => Error::Checksum,
        E::Unsupported(U::EncryptedData | U::EncryptedHeaders) => Error::Unsupported("rar password".into()),
        E::Unsupported(u) => Error::Unsupported(format!("rar {u:?}")),
        E::Limit(L::Memory) => Error::Memory(MEMORY_KB as u64 / 1024),
        E::Limit(_) => Error::Limit,
        e => Error::Corrupt(format!("{e:?}")),
    }
}

impl Rar {
    pub fn open(input: &Input, utc_offset: i32) -> Result<Self> {
        use rar_reader::{EntryKind as K, HostOs, NameEncoding as N};
        let first = input.part(0)?.ok_or(Error::UnknownFormat)?;
        let mut limits = rar_reader::Limits::default();
        // 비율과 크기 한도는 모든 형식이 지나는 정책이 센다. 여기서는 메모리와 항목 수만 묶는다.
        limits.max_memory = MEMORY_KB as u64 * 1024;
        limits.max_entry_size = u64::MAX;
        limits.max_total_size = u64::MAX;
        limits.max_ratio = u64::MAX;
        limits.max_entries = MAX_ENTRIES as u32;
        limits.max_volumes = 10_000;
        let archive = rar_reader::Archive::with_volumes(
            BufReader::new(first),
            |i| Ok(input.part(i as usize)?.map(BufReader::new)),
            limits,
        )
        .map_err(rar_error)?;
        let entries = archive
            .entries()
            .iter()
            .map(|e| {
                let unix = matches!(e.host_os, HostOs::Unix);
                let mode = unix.then_some(e.attributes & 0xffff);
                let kind = match &e.kind {
                    K::File if mode.is_some_and(|m| !matches!(m & 0o170000, 0 | 0o100000)) => Kind::Special,
                    K::File => Kind::File,
                    K::Directory => Kind::Dir,
                    K::Symlink { target, .. } => Kind::Symlink(Some(target.clone())),
                    K::Hardlink { target } | K::FileCopy { target } => Kind::Hardlink(target.clone()),
                    _ => Kind::Special,
                };
                let utf8 = e.name_encoding != N::CodePage && e.name_encoding != N::Lossy;
                let mut r = RawEntry::new(if utf8 { e.name.as_bytes() } else { &e.raw_name }, kind);
                r.utf8 = utf8;
                r.size = Some(e.size);
                r.packed = Some(e.packed_size);
                r.mtime = e.modified.and_then(|t| {
                    let v = civil(
                        t.year as i64,
                        t.month as u32,
                        t.day as u32,
                        t.hour as u32,
                        t.minute as u32,
                        t.second as u32,
                    )?;
                    Some(if t.utc { v } else { v - utc_offset as i64 })
                });
                r.mode = mode;
                r.encrypted = e.encrypted;
                r
            })
            .collect();
        Ok(Self { archive, entries })
    }
}

impl Backend for Rar {
    fn format(&self) -> &str {
        "rar"
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entries
    }
    fn solid(&self) -> bool {
        self.archive.is_solid()
    }
    fn try_password(&mut self, _: usize, _: &Secret) -> Result<bool> {
        Err(Error::Unsupported("rar password".into()))
    }
    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        for i in (0..self.entries.len()).filter(|i| want(*i)) {
            let has_data = self.entries[i].kind == Kind::File;
            deliver(sink, i, |s| {
                if has_data {
                    self.archive.extract(i, &mut SinkWriter(s)).map_err(rar_error)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

// ───────────── ALZ ─────────────

/// ALZ. 이름은 언제나 CP949이고 라이브러리가 바꿔 준다.
pub struct Alz {
    archive: unalz::AlzArchive,
    entries: Vec<RawEntry>,
    password: Option<Secret>,
}

fn alz_error(e: unalz::AlzError) -> Error {
    use unalz::AlzError as E;
    match e {
        E::Io(e) | E::CantOpenFile(e) | E::CantOpenDestFile(e) => e.into(),
        E::PasswordNotSet => Error::NeedPassword,
        E::InvalidPassword => Error::WrongPassword,
        E::InvalidFileCrc { .. } | E::UncompressedSizeExceeded { .. } => Error::Checksum,
        E::UnknownCompressionMethod(m) => Error::Unsupported(format!("alz method {m}")),
        e => Error::Corrupt(format!("{e:?}")),
    }
}

impl Alz {
    pub fn open(input: &Input, utc_offset: i32) -> Result<Self> {
        // 조각마다 붙은 8바이트 머리와 16바이트 꼬리를 떼고 하나로 읽는다.
        let archive = unalz::AlzArchive::from_reader(BufReader::new(input.trimmed(8, 16)?)).map_err(alz_error)?;
        let entries = archive
            .entries()
            .iter()
            .map(|e| {
                let mut r = RawEntry::new(e.file_name.as_str(), if e.is_directory() { Kind::Dir } else { Kind::File });
                r.utf8 = true;
                r.size = Some(e.uncompressed_size);
                r.packed = Some(e.compressed_size);
                r.mtime = dos_time((e.file_time_date >> 16) as u16, e.file_time_date as u16, utc_offset);
                r.encrypted = e.is_encrypted();
                r
            })
            .collect();
        Ok(Self { archive, entries, password: None })
    }
}

impl Backend for Alz {
    fn format(&self) -> &str {
        "alz"
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entries
    }
    fn damaged(&self) -> bool {
        self.archive.is_truncated()
    }
    fn try_password(&mut self, i: usize, pw: &Secret) -> Result<bool> {
        if self.password.as_ref() == Some(pw) {
            return Ok(true);
        }
        // 확인 값이 1바이트뿐이라 실제로 풀어 본다.
        match self.archive.extract_to(i, &mut SinkWriter(&mut Discard), Some(pw.expose())).map_err(alz_error) {
            Ok(()) => {
                self.password = Some(pw.clone());
                Ok(true)
            }
            Err(e @ (Error::Cancelled | Error::Io(_) | Error::Unsupported(_))) => Err(e),
            Err(_) => Ok(false),
        }
    }
    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        for i in (0..self.entries.len()).filter(|i| want(*i)) {
            let pw = self.password.as_ref().map(Secret::expose);
            deliver(sink, i, |s| self.archive.extract_to(i, &mut SinkWriter(s), pw).map_err(alz_error))?;
        }
        Ok(())
    }
}

// ───────────── CAB ─────────────

/// CAB. 라이브러리는 파일마다 폴더(압축 단위)를 처음부터 다시 풀고 이름의 원본 바이트를 주지 않는다.
/// 그래서 파일 표는 직접 읽고, 라이브러리에는 폴더마다 큰 파일 하나가 든 것처럼 보이는 표를 준다.
pub struct Cab {
    input: Input,
    entries: Vec<RawEntry>,
    /// 폴더 번호, 폴더 안의 위치, 크기
    place: Vec<(u16, u64, u64)>,
    table: Vec<u8>,
    folders: u16,
}

/// 머리와 파일 표만 바꿔치기한 입력.
struct Overlay {
    input: Input,
    head: Vec<u8>,
    tail: Vec<u8>,
    pos: u64,
}

impl Read for Overlay {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let end = self.input.len();
        let from = |b: &[u8], at: u64, buf: &mut [u8]| {
            let rest = b.get(at as usize..).unwrap_or(&[]);
            let n = rest.len().min(buf.len());
            buf[..n].copy_from_slice(&rest[..n]);
            n
        };
        let n = if self.pos < self.head.len() as u64 {
            from(&self.head, self.pos, buf)
        } else if self.pos < end {
            self.input.at(self.pos).read(buf)?
        } else {
            from(&self.tail, self.pos - end, buf)
        };
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Overlay {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.pos = match to {
            SeekFrom::Start(p) => p,
            SeekFrom::Current(d) => self.pos.checked_add_signed(d).ok_or(io::ErrorKind::InvalidInput)?,
            SeekFrom::End(_) => return Err(io::ErrorKind::Unsupported.into()),
        };
        Ok(self.pos)
    }
}

impl Cab {
    pub fn open(input: &Input, utc_offset: i32) -> Result<Self> {
        let bad = || Error::corrupt("cab header");
        let h = input.peek(0, 36)?;
        let first = le::u32(&h, 16).ok_or_else(bad)? as u64;
        let folders = le::u16(&h, 26).ok_or_else(bad)?;
        let files = le::u16(&h, 28).ok_or_else(bad)?;
        let mut r = BufReader::new(input.at(first));
        let mut entries = Vec::new();
        let mut place = Vec::new();
        for _ in 0..files {
            let mut f = [0u8; 16];
            r.read_exact(&mut f)?;
            let mut name = Vec::new();
            io::BufRead::read_until(&mut (&mut r).take(257), 0, &mut name)?;
            if name.pop() != Some(0) || name.is_empty() {
                return Err(bad());
            }
            let folder = le::u16(&f, 8).ok_or_else(bad)?;
            let size = le::u32(&f, 0).ok_or_else(bad)? as u64;
            let attr = le::u16(&f, 14).ok_or_else(bad)?;
            // 다른 CAB에서 이어지거나 다음 CAB으로 이어지는 파일의 폴더 번호는 특수 값이다.
            let mut e = RawEntry::new(name, Kind::File);
            e.utf8 = attr & 0x80 != 0 && std::str::from_utf8(&e.name).is_ok();
            e.size = Some(size);
            e.mtime = dos_time(le::u16(&f, 10).ok_or_else(bad)?, le::u16(&f, 12).ok_or_else(bad)?, utc_offset);
            entries.push(e);
            place.push((folder, le::u32(&f, 4).ok_or_else(bad)? as u64, size));
        }
        let mut table = Vec::new();
        for i in 0..folders {
            table.extend(u32::MAX.to_le_bytes());
            table.extend([0; 4]);
            table.extend(i.to_le_bytes());
            table.extend([0; 6]);
            table.extend(format!("{i}\0").bytes());
        }
        let c = Self { input: input.clone(), entries, place, table, folders };
        // 폴더 표가 읽히는지 미리 확인한다.
        c.cabinet()?;
        Ok(c)
    }

    fn cabinet(&self) -> Result<cab::Cabinet<Overlay>> {
        let mut head = self.input.peek(0, 36)?;
        let end = u32::try_from(self.input.len()).map_err(|_| Error::corrupt("cab size"))?;
        head[16..20].copy_from_slice(&end.to_le_bytes());
        head[28..30].copy_from_slice(&self.folders.to_le_bytes());
        Ok(cab::Cabinet::new(Overlay { input: self.input.clone(), head, tail: self.table.clone(), pos: 0 })?)
    }
}

impl Backend for Cab {
    fn format(&self) -> &str {
        "cab"
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entries
    }
    fn solid(&self) -> bool {
        self.entries.len() > self.folders as usize
    }
    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        let mut cab = self.cabinet()?;
        for folder in 0..self.folders {
            let mut order: Vec<usize> =
                (0..self.place.len()).filter(|i| self.place[*i].0 == folder && want(*i)).collect();
            order.sort_by_key(|i| self.place[*i].1);
            if order.is_empty() {
                continue;
            }
            let mut r = cab.read_file(&folder.to_string());
            let mut at = 0u64;
            for i in order {
                let (_, start, size) = self.place[i];
                deliver(sink, i, |s| {
                    let r = r.as_mut().map_err(|e| Error::from(io::Error::new(e.kind(), e.to_string())))?;
                    if start < at {
                        // 두 파일이 같은 내용을 가리키면 되감는다.
                        r.seek(SeekFrom::Start(start))?;
                        at = start;
                    }
                    at += io::copy(&mut r.by_ref().take(start - at), &mut io::sink())?;
                    let n = pump(&mut r.by_ref().take(size), s, None)?;
                    at += n;
                    if n == size { Ok(()) } else { Err(Error::corrupt("cab data")) }
                })?;
            }
        }
        for i in (0..self.place.len()).filter(|i| self.place[*i].0 >= self.folders && want(*i)) {
            deliver(sink, i, |_| Err(Error::Unsupported("split cab".into())))?;
        }
        Ok(())
    }
}

// ───────────── LZH ─────────────

pub struct Lzh {
    input: Input,
    entries: Vec<RawEntry>,
    /// 머리와 내용이 시작하는 위치
    place: Vec<(LhaHeader, u64)>,
    damaged: bool,
}

impl Lzh {
    pub fn open(input: &Input, utc_offset: i32) -> Result<Self> {
        let mut z = Self { input: input.clone(), entries: Vec::new(), place: Vec::new(), damaged: false };
        let mut pos = 0;
        while z.entries.len() < MAX_ENTRIES {
            let mut r = BufReader::with_capacity(4096, input.at(pos));
            let h = match LhaHeader::read(&mut r) {
                Ok(Some(h)) => h,
                Ok(None) => break,
                Err(_) => {
                    input.control().check()?;
                    if z.entries.is_empty() {
                        return Err(Error::corrupt("lzh header"));
                    }
                    z.damaged = true;
                    break;
                }
            };
            let data = r.stream_position()?;
            z.entries.push(lzh_entry(&h, utc_offset));
            pos = data.saturating_add(h.compressed_size);
            z.damaged |= pos > input.len();
            z.place.push((h, data));
        }
        Ok(z)
    }
}

fn lzh_entry(h: &LhaHeader, utc_offset: i32) -> RawEntry {
    let mut dir = Vec::new();
    let mut base = h.filename.to_vec();
    let mut mode = None;
    let mut mtime = if h.level >= 2 {
        Some(h.last_modified as i64)
    } else {
        dos_time((h.last_modified >> 16) as u16, h.last_modified as u16, utc_offset)
    };
    for x in h.iter_extra() {
        match x {
            [0x01, name @ ..] => base = name.to_vec(),
            // 폴더 구분자는 0xff다. 이름 안의 `\`는 문자의 둘째 바이트일 수 있어 건드리지 않는다.
            [0x02, path @ ..] => dir = path.iter().map(|b| if *b == 0xff { b'/' } else { *b }).collect(),
            [0x50, m @ ..] => mode = le::u16(m, 0).map(u32::from),
            [0x54, t @ ..] => mtime = le::u32(t, 0).map(i64::from).or(mtime),
            [0x41, t @ ..] => mtime = le::u64(t, 8).and_then(filetime).or(mtime),
            _ => {}
        }
    }
    if !dir.is_empty() && !dir.ends_with(b"/") {
        dir.push(b'/');
    }
    dir.extend(base.split(|b| *b == 0).next().unwrap_or_default());
    let mut kind = Kind::File;
    if h.is_directory() {
        kind = Kind::Dir;
        // 유닉스 LHA는 심볼릭 링크를 `이름|대상`으로 저장한다.
        if mode.is_some_and(|m| m & 0o170000 == 0o120000)
            && let Some(i) = dir.iter().position(|b| *b == b'|')
        {
            kind = Kind::Symlink(Some(dir.split_off(i + 1)));
            dir.pop();
        }
    }
    let mut e = RawEntry::new(dir, kind);
    e.size = Some(h.original_size);
    e.packed = Some(h.compressed_size);
    e.mtime = mtime;
    e.mode = mode;
    e
}

/// CRC-16/ARC. LZH가 쓴다.
fn crc16(mut crc: u16, buf: &[u8]) -> u16 {
    for b in buf {
        crc ^= *b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { crc >> 1 ^ 0xa001 } else { crc >> 1 };
        }
    }
    crc
}

/// LHA 계열 압축을 정해진 크기만큼 푼다. `check`는 내용 조각을 받아 체크섬을 갱신한다.
fn lha_decode(
    method: CompressionMethod,
    r: impl Read,
    packed: u64,
    size: u64,
    sink: &mut dyn Sink,
    check: &mut dyn FnMut(&[u8]),
) -> Result<()> {
    let mut d = DecoderAny::new_from_compression(method, r.take(packed));
    if !d.is_supported() {
        return Err(Error::Unsupported(format!("{method:?}")));
    }
    let mut buf = vec![0u8; 64 << 10];
    let mut left = size;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        d.fill_buffer(&mut buf[..n]).map_err(|e| match e {
            delharc::LhaError::Io(e) => Error::from(e),
            e => Error::Corrupt(e.to_string()),
        })?;
        check(&buf[..n]);
        sink.data(&buf[..n])?;
        left -= n as u64;
    }
    Ok(())
}

impl Backend for Lzh {
    fn format(&self) -> &str {
        "lzh"
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entries
    }
    fn damaged(&self) -> bool {
        self.damaged
    }
    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        for i in (0..self.entries.len()).filter(|i| want(*i)) {
            let (h, at) = &self.place[i];
            let is_file = self.entries[i].kind == Kind::File;
            deliver(sink, i, |s| {
                if !is_file {
                    return Ok(());
                }
                let m = h
                    .compression_method()
                    .map_err(|e| Error::Unsupported(format!("lzh {}", String::from_utf8_lossy(&e.0))))?;
                let mut crc = 0;
                let r = BufReader::new(self.input.at(*at));
                lha_decode(m, r, h.compressed_size, h.original_size, s, &mut |b| crc = crc16(crc, b))?;
                if crc == h.file_crc { Ok(()) } else { Err(Error::Checksum) }
            })?;
        }
        Ok(())
    }
}

// ───────────── ARJ ─────────────

/// ARJ. 머리는 직접 읽고, 방식 1–3은 LH6과 같은 압축이라 LHA 해제기로 푼다. 방식 4와 암호는 지원하지 않는다.
pub struct Arj {
    input: Input,
    entries: Vec<RawEntry>,
    place: Vec<ArjFile>,
    damaged: bool,
}

struct ArjFile {
    at: u64,
    packed: u64,
    size: u64,
    crc: u32,
    method: u8,
    /// 여러 볼륨에 걸친 파일이거나 암호가 걸렸다.
    flags: u8,
}

/// 머리 하나: (본문, 다음 위치). 끝 표시면 본문이 비어 있다.
fn arj_header(input: &Input, at: u64) -> Result<(Vec<u8>, u64)> {
    let bad = || Error::corrupt("arj header");
    let h = input.peek(at, 4)?;
    if !h.starts_with(b"\x60\xea") {
        return Err(bad());
    }
    let n = le::u16(&h, 2).ok_or_else(bad)? as usize;
    if n == 0 {
        return Ok((Vec::new(), at + 4));
    }
    let b = input.peek(at + 4, n + 6)?;
    let body = b.get(..n).ok_or_else(bad)?;
    if n > 2600 || le::u32(&b, n) != Some(crc32fast::hash(body)) {
        return Err(bad());
    }
    let mut next = at + 4 + n as u64 + 4;
    // 확장 머리: 길이 2바이트, 있으면 본문과 CRC가 따른다.
    loop {
        let x = le::u16(&input.peek(next, 2)?, 0).ok_or_else(bad)?;
        next += 2;
        if x == 0 {
            return Ok((body.to_vec(), next));
        }
        next += x as u64 + 4;
    }
}

impl Arj {
    pub fn open(input: &Input, utc_offset: i32) -> Result<Self> {
        let bad = || Error::corrupt("arj header");
        let (_, mut pos) = arj_header(input, 0)?;
        let mut a = Self { input: input.clone(), entries: Vec::new(), place: Vec::new(), damaged: false };
        while a.entries.len() < MAX_ENTRIES {
            let (h, data) = match arj_header(input, pos) {
                Ok(v) => v,
                Err(e) if e.fatal() => return Err(e),
                Err(_) => {
                    a.damaged = true;
                    break;
                }
            };
            if h.is_empty() {
                break;
            }
            let packed = le::u32(&h, 12).ok_or_else(bad)? as u64;
            pos = data + packed;
            let first = *h.first().ok_or_else(bad)? as usize;
            let name = h.get(first..).ok_or_else(bad)?.split(|b| *b == 0).next().unwrap_or_default();
            let (host, flags, method, ty) = (h[3], h[4], h[5], h[6]);
            let size = le::u32(&h, 16).ok_or_else(bad)? as u64;
            let kind = match ty {
                0 | 1 => Kind::File,
                3 => Kind::Dir,
                _ => continue,
            };
            let mut e = RawEntry::new(name, kind);
            e.size = Some(size);
            e.packed = Some(packed);
            let t = le::u32(&h, 8).ok_or_else(bad)?;
            e.mtime = dos_time((t >> 16) as u16, t as u16, utc_offset);
            // 2: 유닉스
            e.mode = if host == 2 { le::u16(&h, 26).map(u32::from) } else { None };
            // 암호는 지원하지 않으므로 묻지 않고, 항목을 읽을 때 지원하지 않는다고 알린다.
            a.entries.push(e);
            let crc = le::u32(&h, 20).ok_or_else(bad)?;
            a.place.push(ArjFile { at: data, packed, size, crc, method, flags });
        }
        Ok(a)
    }
}

impl Backend for Arj {
    fn format(&self) -> &str {
        "arj"
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entries
    }
    fn damaged(&self) -> bool {
        self.damaged
    }
    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        for i in (0..self.entries.len()).filter(|i| want(*i)) {
            let f = &self.place[i];
            let is_file = self.entries[i].kind == Kind::File;
            deliver(sink, i, |s| {
                if !is_file {
                    return Ok(());
                }
                if f.flags & 1 != 0 {
                    return Err(Error::Unsupported("arj password".into()));
                }
                if f.flags & 0x0c != 0 {
                    return Err(Error::Unsupported("split arj".into()));
                }
                let m = match f.method {
                    0 => CompressionMethod::Lh0,
                    1..=3 => CompressionMethod::Lh6,
                    m => return Err(Error::Unsupported(format!("arj method {m}"))),
                };
                let mut crc = crc32fast::Hasher::new();
                let r = BufReader::new(self.input.at(f.at));
                lha_decode(m, r, f.packed, f.size, s, &mut |b| crc.update(b))?;
                if crc.finalize() == f.crc { Ok(()) } else { Err(Error::Checksum) }
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_matches_reference() {
        assert_eq!(crc16(0, b"123456789"), 0xbb3d);
    }
}
