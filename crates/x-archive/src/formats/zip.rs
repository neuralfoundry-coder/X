//! ZIP 읽기. 이름의 원본 바이트를 그대로 내주고, 같은 이름의 항목을 합치지 않는다.
//!
//! 지원: ZIP64, 분할(`.z01`, `.zip.001`), 앞에 다른 내용이 붙은 파일, 유니코드 경로 추가 필드, AES와 ZipCrypto,
//! 방식 0·8·9·12·14·93·95.

use std::io::{BufReader, Read};

use x_ipc::archive::Secret;

use super::zipcrypto::{Aes, AesReader, TAG_LEN, ZipCrypto, ZipCryptoReader, salt_len};
use super::{Backend, MAX_ENTRIES, MEMORY_KB, Sink, deliver, pump};
use crate::entry::{Error, Kind, RawEntry, Result};
use crate::input::{Input, dos_time, filetime, le};

const EOCD: &[u8] = b"PK\x05\x06";
const CENTRAL: &[u8] = b"PK\x01\x02";
const LOCAL: &[u8; 4] = b"PK\x03\x04";
/// ZipCrypto는 확인 값이 1바이트뿐이다. 이 크기까지는 실제로 풀어 보고 암호를 확정한다.
const PROVE_BYTES: u64 = 16 << 20;

#[derive(Clone, Copy, Debug)]
struct AesInfo {
    strength: u8,
    /// AE-2는 CRC를 저장하지 않는다. 대신 인증 코드로 확인한다.
    has_crc: bool,
}

#[derive(Clone, Debug)]
struct Loc {
    /// 지역 머리의 절대 위치.
    offset: u64,
    packed: u64,
    size: u64,
    crc: u32,
    method: u16,
    encrypted: bool,
    /// ZipCrypto 확인 바이트.
    check: u8,
    aes: Option<AesInfo>,
}

pub struct Zip {
    input: Input,
    entries: Vec<RawEntry>,
    locs: Vec<Loc>,
    passwords: Vec<Option<Secret>>,
    /// 실제로 풀어 맞는 것을 확인한 암호.
    proven: Vec<Secret>,
    comment: Vec<u8>,
    damaged: bool,
}

/// 중앙 디렉터리의 끝 표시를 뒤에서부터 찾는다. 설명의 길이가 파일 끝과 맞는 것만 인정한다.
pub fn find_end(input: &Input) -> Result<Option<(u64, Vec<u8>)>> {
    let from = input.len().saturating_sub(22 + 0xffff);
    let tail = input.peek(from, 22 + 0xffff)?;
    for i in (0..tail.len().saturating_sub(21)).rev() {
        if tail[i..].starts_with(EOCD) {
            let clen = le::u16(&tail, i + 20).unwrap_or(0) as usize;
            if i + 22 + clen <= tail.len() {
                return Ok(Some((from + i as u64, tail[i..i + 22 + clen].to_vec())));
            }
        }
    }
    Ok(None)
}

impl Zip {
    pub fn open(input: &Input, utc_offset: i32) -> Result<Self> {
        let bad = || Error::corrupt("zip directory");
        let (end_pos, end) = find_end(input)?.ok_or_else(bad)?;
        let mut cd_disk = le::u16(&end, 6).ok_or_else(bad)? as u32;
        let mut count = le::u16(&end, 10).ok_or_else(bad)? as u64;
        let mut cd_size = le::u32(&end, 12).ok_or_else(bad)? as u64;
        let mut cd_offset = le::u32(&end, 16).ok_or_else(bad)? as u64;
        let mut cd_end = end_pos;
        if end_pos >= 20 {
            let loc = input.peek(end_pos - 20, 20)?;
            if loc.starts_with(b"PK\x06\x07") {
                let disk = le::u32(&loc, 4).ok_or_else(bad)?;
                let declared = le::u64(&loc, 8).ok_or_else(bad)?;
                // 앞에 다른 내용이 붙었으면 선언한 위치가 어긋난다. 바로 앞자리도 본다.
                for at in
                    [absolute(input, disk, declared), Some((end_pos - 20).saturating_sub(56))].into_iter().flatten()
                {
                    let z = input.peek(at, 56)?;
                    if z.starts_with(b"PK\x06\x06") && z.len() == 56 {
                        cd_disk = le::u32(&z, 20).ok_or_else(bad)?;
                        count = le::u64(&z, 32).ok_or_else(bad)?;
                        cd_size = le::u64(&z, 40).ok_or_else(bad)?;
                        cd_offset = le::u64(&z, 48).ok_or_else(bad)?;
                        cd_end = at;
                        break;
                    }
                }
            }
        }
        let declared = absolute(input, cd_disk, cd_offset).ok_or_else(bad)?;
        let actual = cd_end.checked_sub(cd_size).ok_or_else(bad)?;
        // 디렉터리가 선언한 자리에 없으면 끝 표시 바로 앞에 있다고 보고, 그 차이만큼 모든 위치를 민다.
        let empty = cd_size == 0;
        let (cd_at, shift) = if empty || input.peek(declared, 4)? == CENTRAL {
            (declared, 0)
        } else if input.peek(actual, 4)? == CENTRAL {
            (actual, actual.checked_sub(declared).ok_or_else(bad)?)
        } else {
            return Err(bad());
        };
        let mut z = Self {
            input: input.clone(),
            entries: Vec::new(),
            locs: Vec::new(),
            passwords: Vec::new(),
            proven: Vec::new(),
            comment: end[22..].to_vec(),
            damaged: false,
        };
        let mut r = BufReader::with_capacity(256 << 10, input.at(cd_at)).take(cd_size);
        while z.entries.len() < MAX_ENTRIES {
            let mut h = [0u8; 46];
            match r.read_exact(&mut h) {
                Ok(()) if h.starts_with(CENTRAL) => {}
                Ok(()) => {
                    z.damaged = true;
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e.into()),
            }
            let lens = [28, 30, 32].map(|i| le::u16(&h, i).unwrap_or(0) as usize);
            let mut var = vec![0u8; lens.iter().sum()];
            if r.read_exact(&mut var).is_err() {
                input.control().check()?;
                z.damaged = true;
                break;
            }
            let (e, l) = central(input, &h, &var[..lens[0]], &var[lens[0]..lens[0] + lens[1]], shift, utc_offset)
                .ok_or_else(bad)?;
            z.entries.push(e);
            z.locs.push(l);
        }
        // 16비트 항목 수는 65,536을 넘으면 돌아가 버린 값일 수 있다.
        z.damaged |= z.entries.len() as u64 & 0xffff != count & 0xffff;
        z.passwords = vec![None; z.entries.len()];
        Ok(z)
    }

    /// 중앙 디렉터리를 믿지 않고 지역 머리를 훑어 다시 만든다 (FR-ARC-086).
    pub fn rebuild(input: &Input, utc_offset: i32) -> Result<Self> {
        let mut z = Self {
            input: input.clone(),
            entries: Vec::new(),
            locs: Vec::new(),
            passwords: Vec::new(),
            proven: Vec::new(),
            comment: Vec::new(),
            damaged: true,
        };
        let mut pos = 0;
        while let Some(at) = find(input, pos, LOCAL)? {
            pos = at + 4;
            let h = input.peek(at, 30)?;
            let Some(flags) = le::u16(&h, 6) else { break };
            let (Some(nlen), Some(xlen)) = (le::u16(&h, 26), le::u16(&h, 28)) else { break };
            let var = input.peek(at + 30, nlen as usize + xlen as usize)?;
            if nlen == 0 || var.len() < nlen as usize + xlen as usize {
                continue;
            }
            // 중앙 디렉터리 항목 모양으로 바꿔 같은 해석기를 쓴다.
            let mut c = [0u8; 46];
            c[..4].copy_from_slice(CENTRAL);
            c[6..32].copy_from_slice(&h[4..30]);
            let (name, extra) = var.split_at(nlen as usize);
            let Some((e, mut l)) = central(input, &c, name, extra, 0, utc_offset) else { continue };
            l.offset = at;
            let data = at + 30 + var.len() as u64;
            if flags & 8 != 0 && l.packed == 0 {
                // 크기가 내용 뒤에 있다. 다음 서명까지를 내용으로 보고 그 앞의 설명자를 읽는다.
                let mut from = data;
                let mut found = false;
                while let Some(d) = find(input, from, b"PK\x07\x08")? {
                    let t = input.peek(d, 24)?;
                    let gap = d - data;
                    if le::u32(&t, 8) == Some(gap as u32) || le::u64(&t, 8) == Some(gap) {
                        l.crc = le::u32(&t, 4).unwrap_or(0);
                        l.packed = gap;
                        let wide = le::u64(&t, 8) == Some(gap);
                        l.size = if wide { le::u64(&t, 16) } else { le::u32(&t, 12).map(u64::from) }.unwrap_or(0);
                        found = true;
                        break;
                    }
                    from = d + 4;
                }
                if !found {
                    continue;
                }
            }
            pos = data.saturating_add(l.packed).min(input.len()).max(pos);
            let e = RawEntry { size: Some(l.size), packed: Some(l.packed), ..e };
            z.entries.push(e);
            z.locs.push(l);
            if z.entries.len() >= MAX_ENTRIES {
                break;
            }
        }
        if z.entries.is_empty() {
            return Err(Error::corrupt("no local headers"));
        }
        z.passwords = vec![None; z.entries.len()];
        Ok(z)
    }

    /// 압축된 바이트가 시작하는 위치.
    fn data_at(&self, l: &Loc) -> Result<u64> {
        let h = self.input.peek(l.offset, 30)?;
        if !h.starts_with(LOCAL) || h.len() < 30 {
            return Err(Error::corrupt("local header"));
        }
        let skip = le::u16(&h, 26).unwrap_or(0) as u64 + le::u16(&h, 28).unwrap_or(0) as u64;
        Ok(l.offset + 30 + skip)
    }

    fn aes(&self, l: &Loc, a: AesInfo, pw: &Secret) -> Result<(u64, Aes, bool)> {
        let at = self.data_at(l)?;
        let n = salt_len(a.strength).ok_or_else(|| Error::Unsupported("zip aes".into()))?;
        let head = self.input.peek(at, n + 2)?;
        if head.len() < n + 2 || l.packed < n as u64 + 2 + TAG_LEN {
            return Err(Error::corrupt("aes header"));
        }
        let aes = Aes::new(pw.expose().as_bytes(), &head[..n], a.strength)?;
        let ok = aes.verify == head[n..];
        Ok((at + n as u64 + 2, aes, ok))
    }

    fn crypto(&self, l: &Loc, pw: &Secret) -> Result<(u64, ZipCrypto, bool)> {
        let at = self.data_at(l)?;
        let mut head = self.input.peek(at, 12)?;
        if head.len() < 12 || l.packed < 12 {
            return Err(Error::corrupt("crypto header"));
        }
        let mut z = ZipCrypto::new(pw.expose().as_bytes());
        z.decrypt(&mut head);
        Ok((at + 12, z, head[11] == l.check))
    }

    /// 이미 확인한 항목의 내용. 체크섬은 다시 보지 않는다.
    pub fn reader(&self, i: usize) -> Result<Box<dyn Read>> {
        self.plain(i, self.passwords[i].as_ref())
    }

    /// 복호화와 압축 해제를 거친 리더.
    fn plain(&self, i: usize, pw: Option<&Secret>) -> Result<Box<dyn Read>> {
        let l = &self.locs[i];
        let raw: Box<dyn Read> = if !l.encrypted {
            Box::new(self.input.at(self.data_at(l)?).take(l.packed))
        } else {
            let pw = pw.ok_or(Error::NeedPassword)?;
            if let Some(a) = l.aes {
                let (at, aes, ok) = self.aes(l, a, pw)?;
                if !ok {
                    return Err(Error::WrongPassword);
                }
                let left = l.packed - (at - self.data_at(l)?) - TAG_LEN;
                Box::new(AesReader::new(BufReader::new(self.input.at(at)), left, aes))
            } else {
                let (at, z, ok) = self.crypto(l, pw)?;
                if !ok {
                    return Err(Error::WrongPassword);
                }
                Box::new(ZipCryptoReader(self.input.at(at).take(l.packed - 12), z))
            }
        };
        decompress(l.method, BufReader::with_capacity(128 << 10, raw), l.size)
    }

    /// 내용을 내보내고 크기와 체크섬을 확인한다.
    fn content(&self, i: usize, pw: Option<&Secret>, sink: &mut dyn Sink) -> Result<()> {
        let l = &self.locs[i];
        let mut r = self.plain(i, pw)?;
        let mut sum = Sum { crc: crc32fast::Hasher::new(), sink };
        let n = pump(&mut r, &mut sum, Some(l.size))?;
        let crc = sum.crc.finalize();
        if n != l.size || (crc != l.crc && l.aes.is_none_or(|a| a.has_crc)) {
            return Err(Error::Checksum);
        }
        Ok(())
    }
}

struct Sum<'a> {
    crc: crc32fast::Hasher,
    sink: &'a mut dyn Sink,
}

impl Sink for Sum<'_> {
    fn begin(&mut self, _: usize) -> Result<()> {
        Ok(())
    }
    fn data(&mut self, buf: &[u8]) -> Result<()> {
        self.crc.update(buf);
        self.sink.data(buf)
    }
    fn end(&mut self, _: usize, _: Option<Error>) -> Result<()> {
        Ok(())
    }
}

/// 내용을 버리는 싱크. 암호 확인에 쓴다.
pub(crate) struct Discard;

impl Sink for Discard {
    fn begin(&mut self, _: usize) -> Result<()> {
        Ok(())
    }
    fn data(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }
    fn end(&mut self, _: usize, _: Option<Error>) -> Result<()> {
        Ok(())
    }
}

/// 해제가 끝난 뒤 안쪽 스트림을 끝까지 읽어, 암호화 계층의 인증 코드를 반드시 확인하게 한다.
struct Drain<D, F> {
    dec: Option<D>,
    inner: F,
}

impl<D: Read, R: Read, F: FnMut(D) -> R> Read for Drain<D, F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Some(d) = self.dec.as_mut() else { return Ok(0) };
        let n = d.read(buf)?;
        if n == 0
            && !buf.is_empty()
            && let Some(d) = self.dec.take()
        {
            std::io::copy(&mut (self.inner)(d), &mut std::io::sink())?;
        }
        Ok(n)
    }
}

type Raw = BufReader<Box<dyn Read>>;

fn drain<D: Read + 'static, R: Read + 'static>(d: D, f: fn(D) -> R) -> Box<dyn Read> {
    Box::new(Drain { dec: Some(d), inner: f })
}

fn decompress(method: u16, mut r: Raw, size: u64) -> Result<Box<dyn Read>> {
    Ok(match method {
        0 => Box::new(r),
        8 => drain(flate2::bufread::DeflateDecoder::new(r), |d| d.into_inner()),
        9 => drain(deflate64::Deflate64Decoder::with_buffer(r), |d| d.into_inner()),
        12 => drain(bzip2::bufread::BzDecoder::new(r), |d| d.into_inner()),
        14 => {
            // 버전 2바이트, 속성 길이 2바이트, 속성 5바이트
            let mut h = [0u8; 9];
            r.read_exact(&mut h)?;
            let dict = le::u32(&h, 5).unwrap_or(0);
            let need = lzma_rust2::lzma_get_memory_usage_by_props(dict, h[4])?;
            if need > MEMORY_KB {
                return Err(Error::Memory(need as u64 / 1024));
            }
            drain(lzma_rust2::LzmaReader::new_with_props(r, size, h[4], dict, None)?, |d| d.into_inner())
        }
        93 => {
            let mut d = zstd::stream::read::Decoder::with_buffer(r)?;
            d.window_log_max(30)?;
            drain(d, |d| d.finish())
        }
        95 => drain(lzma_rust2::XzReader::new_mem_limit(r, true, MEMORY_KB), |d| d.into_inner()),
        m => return Err(Error::Unsupported(format!("zip method {m}"))),
    })
}

/// 디스크 번호와 그 안의 위치를 절대 위치로.
fn absolute(input: &Input, disk: u32, offset: u64) -> Option<u64> {
    if disk == 0 { Some(offset) } else { input.part_start(disk as usize)?.checked_add(offset) }
}

/// 서명을 찾는다. 겹쳐 읽어 경계에 걸린 것도 찾는다.
fn find(input: &Input, mut pos: u64, sig: &[u8; 4]) -> Result<Option<u64>> {
    const STEP: usize = 256 << 10;
    loop {
        let b = input.peek(pos, STEP)?;
        if let Some(i) = b.windows(4).position(|w| w == sig) {
            return Ok(Some(pos + i as u64));
        }
        if b.len() < STEP {
            return Ok(None);
        }
        pos += STEP as u64 - 3;
    }
}

fn central(
    input: &Input,
    h: &[u8; 46],
    name: &[u8],
    extra: &[u8],
    shift: u64,
    utc_offset: i32,
) -> Option<(RawEntry, Loc)> {
    let host = h[5];
    let flags = le::u16(h, 8)?;
    let mut method = le::u16(h, 10)?;
    let (time, date) = (le::u16(h, 12)?, le::u16(h, 14)?);
    let crc = le::u32(h, 16)?;
    let mut packed = le::u32(h, 20)? as u64;
    let mut size = le::u32(h, 24)? as u64;
    let mut disk = le::u16(h, 34)? as u32;
    let attr = le::u32(h, 38)?;
    let mut offset = le::u32(h, 42)? as u64;
    let mut utf8_name = None;
    let mut mtime = dos_time(date, time, utc_offset);
    let mut aes = None;
    let mut x = extra;
    while let (Some(id), Some(len)) = (le::u16(x, 0), le::u16(x, 2)) {
        let Some(body) = x.get(4..4 + len as usize) else { break };
        match id {
            // ZIP64: 32비트 자리가 가득 찬 값만 순서대로 들어 있다.
            1 => {
                let mut at = 0;
                for v in [&mut size, &mut packed, &mut offset] {
                    if *v == u32::MAX as u64
                        && let Some(n) = le::u64(body, at)
                    {
                        *v = n;
                        at += 8;
                    }
                }
                if disk == u16::MAX as u32
                    && let Some(n) = le::u32(body, at)
                {
                    disk = n;
                }
            }
            0x000a => {
                // NTFS: 예약 4바이트 뒤에 태그 1(24바이트)이 온다.
                if le::u16(body, 4) == Some(1) {
                    mtime = le::u64(body, 8).and_then(filetime).or(mtime);
                }
            }
            0x5455 if body.first().is_some_and(|f| f & 1 != 0) => {
                mtime = le::u32(body, 1).map(|t| t as i32 as i64).or(mtime);
            }
            // 원래 이름의 CRC가 맞을 때만 유니코드 이름을 믿는다.
            0x7075 if body.first() == Some(&1) && le::u32(body, 1) == Some(crc32fast::hash(name)) => {
                utf8_name = std::str::from_utf8(&body[5..]).ok().filter(|s| !s.is_empty());
            }
            0x9901 if body.len() >= 7 => {
                aes = Some(AesInfo { strength: body[4], has_crc: le::u16(body, 0)? == 1 });
                method = le::u16(body, 5)?;
            }
            _ => {}
        }
        x = &x[4 + len as usize..];
    }
    let mode = (matches!(host, 3 | 19) && attr >> 16 != 0).then_some(attr >> 16);
    let sep = |b: &u8| *b == b'/' || (*b == b'\\' && matches!(host, 0 | 10 | 11));
    let kind = match mode.map_or(0, |m| m & 0o170000) {
        0o120000 => Kind::Symlink(None),
        0o040000 => Kind::Dir,
        0 | 0o100000 if name.last().is_some_and(sep) || (host == 0 && attr & 0x10 != 0 && size == 0) => Kind::Dir,
        0 | 0o100000 => Kind::File,
        _ => Kind::Special,
    };
    let encrypted = flags & 1 != 0;
    let mut e = RawEntry::new(utf8_name.map_or(name, str::as_bytes), kind);
    e.utf8 = utf8_name.is_some() || (flags & 0x800 != 0 && std::str::from_utf8(name).is_ok());
    e.size = Some(size);
    e.packed = Some(packed);
    e.mtime = mtime;
    e.mode = mode;
    e.encrypted = encrypted;
    let check = if flags & 8 != 0 { (time >> 8) as u8 } else { (crc >> 24) as u8 };
    let offset = absolute(input, disk, offset)?.checked_add(shift)?;
    Some((e, Loc { offset, packed, size, crc, method, encrypted, check, aes }))
}

impl Backend for Zip {
    fn format(&self) -> &str {
        "zip"
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entries
    }
    fn comment(&self) -> &[u8] {
        &self.comment
    }
    fn damaged(&self) -> bool {
        self.damaged
    }

    fn try_password(&mut self, i: usize, pw: &Secret) -> Result<bool> {
        let l = self.locs[i].clone();
        if !l.encrypted || self.passwords[i].is_some() {
            return Ok(true);
        }
        let ok = match l.aes {
            Some(a) => self.aes(&l, a, pw)?.2,
            None => self.crypto(&l, pw)?.2,
        };
        if !ok {
            return Ok(false);
        }
        if !self.proven.contains(pw) && l.size <= PROVE_BYTES {
            match self.content(i, Some(pw), &mut Discard) {
                Ok(()) => self.proven.push(pw.clone()),
                Err(e @ (Error::Cancelled | Error::Io(_))) => return Err(e),
                Err(Error::Unsupported(_) | Error::Memory(_)) => {}
                Err(_) => return Ok(false),
            }
        }
        self.passwords[i] = Some(pw.clone());
        Ok(true)
    }

    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        for i in (0..self.entries.len()).filter(|i| want(*i)) {
            deliver(sink, i, |s| self.content(i, self.passwords[i].as_ref(), s))?;
        }
        Ok(())
    }
}
