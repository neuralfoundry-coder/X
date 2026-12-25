//! 묶음 형식: CPIO, ar·deb, rpm, ISO 9660, DMG. 패키지의 스크립트는 파일로만 다룬다 (FR-ARC-004, 005).

use std::collections::{HashMap, HashSet};
use std::io::{self, BufReader, Cursor, Read};

use super::tarball::{Opener, Tar};
use super::{Backend, Guard, MAX_ENTRIES, Sink, SinkWriter, deliver, pump, stream};
use crate::entry::{Error, Kind, RawEntry, Result};
use crate::input::{Input, civil, le};

// ───────────── CPIO ─────────────

pub struct Cpio {
    open: Opener,
    format: &'static str,
    entries: Vec<RawEntry>,
    damaged: bool,
    solid: bool,
}

struct CpioHead {
    entry: RawEntry,
    size: u64,
    pad: u64,
    /// 하드 링크 묶음의 열쇠 (장치, 아이노드). 링크가 하나면 `None`.
    link: Option<(u64, u64)>,
}

fn number(b: &[u8], radix: u32) -> Option<u64> {
    u64::from_str_radix(std::str::from_utf8(b).ok()?, radix).ok()
}

/// 머리 하나를 읽는다. 끝 표시면 `None`.
fn cpio_next(r: &mut dyn Read) -> Result<Option<CpioHead>> {
    let bad = || Error::corrupt("cpio header");
    let mut m = [0u8; 6];
    r.read_exact(&mut m)?;
    let mut h = [0u8; 104];
    // (mode, nlink, mtime, size, dev, ino, 이름 길이, 이름 채움, 내용 채움)
    let (mode, nlink, mtime, size, dev, ino, nlen, name_pad, pad);
    if &m == b"070701" || &m == b"070702" {
        r.read_exact(&mut h)?;
        let f = |i: usize| number(&h[i * 8..i * 8 + 8], 16).ok_or_else(bad);
        (ino, mode, nlink, mtime, size) = (f(0)?, f(1)?, f(4)?, f(5)?, f(6)?);
        dev = f(7)? << 32 | f(8)?;
        nlen = f(11)?;
        name_pad = (110 + nlen).next_multiple_of(4) - 110 - nlen;
        pad = size.next_multiple_of(4) - size;
    } else if &m == b"070707" {
        r.read_exact(&mut h[..70])?;
        let f = |a: usize, n: usize| number(&h[a..a + n], 8).ok_or_else(bad);
        (dev, ino, mode, nlink) = (f(0, 6)?, f(6, 6)?, f(12, 6)?, f(30, 6)?);
        (mtime, nlen, size) = (f(42, 11)?, f(53, 6)?, f(59, 11)?);
        (name_pad, pad) = (0, 0);
    } else if &m[..2] == b"\xc7\x71" || &m[..2] == b"\x71\xc7" {
        r.read_exact(&mut h[4..24])?;
        h[..4].copy_from_slice(&m[2..6]);
        let big = m[0] == 0x71;
        let f = |i: usize| {
            let b = [h[i * 2], h[i * 2 + 1]];
            (if big { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) }) as u64
        };
        (dev, ino, mode, nlink) = (f(0), f(1), f(2), f(5));
        (mtime, nlen, size) = (f(7) << 16 | f(8), f(9), f(10) << 16 | f(11));
        (name_pad, pad) = (nlen & 1, size & 1);
    } else {
        return Err(bad());
    }
    if nlen == 0 || nlen > 64 << 10 {
        return Err(bad());
    }
    let mut name = vec![0u8; (nlen + name_pad) as usize];
    r.read_exact(&mut name)?;
    name.truncate(nlen as usize - 1);
    if name == b"TRAILER!!!" {
        return Ok(None);
    }
    let kind = match mode & 0o170000 {
        0o040000 => Kind::Dir,
        0o100000 | 0 => Kind::File,
        0o120000 => Kind::Symlink(None),
        _ => Kind::Special,
    };
    let link = (nlink > 1 && kind == Kind::File).then_some((dev, ino));
    let mut entry = RawEntry::new(name, kind);
    entry.size = Some(size);
    entry.mtime = Some(mtime as i64);
    entry.mode = Some(mode as u32);
    Ok(Some(CpioHead { entry, size, pad, link }))
}

impl Cpio {
    pub fn open(input: &Input) -> Result<Self> {
        let i = input.clone();
        Self::with(Box::new(move || Ok(Box::new(i.buffered()))), "cpio", false, Guard::off())
    }

    fn with(open: Opener, format: &'static str, solid: bool, guard: Guard) -> Result<Self> {
        let mut r = guard.wrap(open()?);
        let mut entries: Vec<RawEntry> = Vec::new();
        let mut links: HashMap<(u64, u64), Vec<usize>> = HashMap::new();
        let mut damaged = false;
        while entries.len() < MAX_ENTRIES {
            match cpio_next(&mut r) {
                Ok(None) => break,
                Ok(Some(h)) => {
                    if let Some(k) = h.link {
                        links.entry(k).or_default().push(entries.len());
                    }
                    entries.push(h.entry);
                    if io::copy(&mut r.by_ref().take(h.size + h.pad), &mut io::sink())? < h.size {
                        damaged = true;
                        break;
                    }
                }
                Err(e) if e.fatal() || entries.is_empty() => return Err(e),
                Err(_) => {
                    damaged = true;
                    break;
                }
            }
        }
        // 하드 링크 묶음은 하나만 내용을 갖는다. 나머지를 그 항목의 링크로 바꾼다.
        for group in links.values() {
            if let Some(&owner) = group.iter().find(|i| entries[**i].size != Some(0)) {
                let target = entries[owner].name.clone();
                for &i in group.iter().filter(|i| **i != owner) {
                    if entries[i].size == Some(0) {
                        entries[i].kind = Kind::Hardlink(target.clone());
                    }
                }
            }
        }
        Ok(Self { open, format, entries, damaged, solid })
    }
}

impl Backend for Cpio {
    fn format(&self) -> &str {
        self.format
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entries
    }
    fn solid(&self) -> bool {
        self.solid
    }
    fn damaged(&self) -> bool {
        self.damaged
    }
    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        let mut r = (self.open)()?;
        for i in 0..self.entries.len() {
            let Some(h) = cpio_next(&mut r)? else { break };
            let mut body = r.by_ref().take(h.size);
            if want(i) {
                deliver(sink, i, |s| {
                    if pump(&mut body, s, None)? == h.size { Ok(()) } else { Err(Error::corrupt("truncated")) }
                })?;
            }
            io::copy(&mut body, &mut io::sink())?;
            io::copy(&mut r.by_ref().take(h.pad), &mut io::sink())?;
        }
        Ok(())
    }
}

// ───────────── ar, deb ─────────────

/// 유닉스 `ar`. deb이면 안의 `data.tar`를 연다.
pub struct Ar {
    input: Input,
    entries: Vec<RawEntry>,
    place: Vec<(u64, u64)>,
}

impl Ar {
    pub fn open(input: &Input, guard: Guard) -> Result<Box<dyn Backend>> {
        let bad = || Error::corrupt("ar header");
        let mut a = Self { input: input.clone(), entries: Vec::new(), place: Vec::new() };
        let mut long = Vec::new();
        let mut pos = 8;
        while pos + 60 <= input.len() && a.entries.len() < MAX_ENTRIES {
            let h = input.peek(pos, 60)?;
            if h.get(58..60) != Some(b"`\n") {
                return Err(bad());
            }
            let text = |a: usize, b: usize| std::str::from_utf8(&h[a..b]).unwrap_or("").trim();
            let mut size: u64 = text(48, 58).parse().map_err(|_| bad())?;
            let mut at = pos + 60;
            pos = at.checked_add(size).ok_or_else(bad)?.next_multiple_of(2);
            let raw = h[..16].trim_ascii_end();
            let name = if raw == b"//" {
                long = input.peek(at, size.min(16 << 20) as usize)?;
                continue;
            } else if raw == b"/" || raw == b"/SYM64/" || raw.starts_with(b"__.SYMDEF") {
                continue;
            } else if let Some(n) = raw.strip_prefix(b"#1/") {
                // BSD: 이름이 내용 앞에 있다.
                let n = number(n, 10).filter(|n| *n <= size && *n < 4096).ok_or_else(bad)?;
                let v = input.peek(at, n as usize)?;
                at += n;
                size -= n;
                v.split(|b| *b == 0).next().unwrap_or_default().to_vec()
            } else if let Some(o) = raw.strip_prefix(b"/") {
                let o = number(o, 10).ok_or_else(bad)? as usize;
                long.get(o..).ok_or_else(bad)?.split(|b| matches!(b, b'\n' | b'/')).next().unwrap_or_default().to_vec()
            } else {
                raw.strip_suffix(b"/").unwrap_or(raw).to_vec()
            };
            let mut e = RawEntry::new(name, Kind::File);
            e.size = Some(size);
            e.packed = Some(size);
            e.mtime = text(16, 28).parse().ok();
            e.mode = number(text(40, 48).as_bytes(), 8).map(|m| m as u32);
            a.entries.push(e);
            a.place.push((at, size));
        }
        if a.entries.first().is_some_and(|e| e.name == b"debian-binary") {
            let i = a.entries.iter().position(|e| e.name.starts_with(b"data.tar")).ok_or_else(bad)?;
            let (at, size) = a.place[i];
            let src = input.clone();
            let open: Opener = Box::new(move || stream::sniff(src.at(at).take(size)));
            return Ok(Box::new(Tar::with(open, "deb".into(), true, guard)?));
        }
        Ok(Box::new(a))
    }
}

impl Backend for Ar {
    fn format(&self) -> &str {
        "ar"
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entries
    }
    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        for i in (0..self.entries.len()).filter(|i| want(*i)) {
            let (at, size) = self.place[i];
            deliver(sink, i, |s| match pump(&mut self.input.at(at).take(size), s, None)? {
                n if n == size => Ok(()),
                _ => Err(Error::corrupt("truncated")),
            })?;
        }
        Ok(())
    }
}

// ───────────── rpm ─────────────

pub struct Rpm;

impl Rpm {
    pub fn open(input: &Input, guard: Guard) -> Result<Cpio> {
        let bad = || Error::corrupt("rpm header");
        let skip = |at: u64| -> Result<u64> {
            let h = input.peek(at, 16)?;
            if !h.starts_with(b"\x8e\xad\xe8\x01") || h.len() < 16 {
                return Err(bad());
            }
            let be = |i: usize| u32::from_be_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]) as u64;
            Ok(at + 16 + be(8) * 16 + be(12))
        };
        let signature = skip(96)?.next_multiple_of(8);
        let payload = skip(signature)?;
        if payload >= input.len() {
            return Err(bad());
        }
        let src = input.clone();
        Cpio::with(Box::new(move || stream::sniff(src.at(payload))), "rpm", true, guard)
    }
}

// ───────────── ISO 9660 ─────────────

const SECTOR: u64 = 2048;
const MAX_ISO_DEPTH: usize = 64;

/// ISO 9660. 이름은 Rock Ridge, Joliet, 기본 이름의 순서로 고른다. UDF만 있는 디스크는 지원하지 않는다.
pub struct Iso {
    input: Input,
    entries: Vec<RawEntry>,
    extents: Vec<Vec<(u64, u64)>>,
}

#[derive(Default)]
struct RockRidge {
    name: Vec<u8>,
    mode: Option<u32>,
    link: Option<Vec<u8>>,
    child: Option<u32>,
    relocated: bool,
}

impl Iso {
    pub fn open(input: &Input) -> Result<Self> {
        let bad = || Error::corrupt("iso volume");
        let (mut primary, mut joliet) = (None, None);
        for s in 16..80u64 {
            let d = input.peek(s * SECTOR, SECTOR as usize)?;
            if d.get(1..6) != Some(b"CD001") || d.len() < SECTOR as usize {
                break;
            }
            match d[0] {
                1 if primary.is_none() => primary = Some(d[156..190].to_vec()),
                2 if matches!(&d[88..91], b"%/@" | b"%/C" | b"%/E") => joliet = Some(d[156..190].to_vec()),
                255 => break,
                _ => {}
            }
        }
        let primary = primary.ok_or_else(bad)?;
        let root = extent(&primary).ok_or_else(bad)?;
        let mut iso = Self { input: input.clone(), entries: Vec::new(), extents: Vec::new() };
        let mut seen = HashSet::new();
        let rr = iso.probe(root)?;
        match joliet {
            // Rock Ridge 이름이 가장 정확하다. macOS는 표시만 하고 이름은 Joliet 쪽에만 적는다.
            Some(j) if !rr.is_some_and(|r| r.1) => {
                let root = extent(&j).ok_or_else(bad)?;
                let rr = iso.probe(root)?;
                iso.walk(root, &[], true, rr.map(|r| r.0), 0, &mut seen)?
            }
            _ => iso.walk(root, &[], false, rr.map(|r| r.0), 0, &mut seen)?,
        }
        Ok(iso)
    }

    /// 루트의 첫 기록에 SUSP 표시가 있으면 건너뛸 바이트 수와, 이름까지 적혀 있는지를 돌려준다.
    fn probe(&self, (at, len): (u64, u64)) -> Result<Option<(usize, bool)>> {
        let dir = self.input.peek(at, len.min(SECTOR) as usize)?;
        let first = dir.first().and_then(|n| dir.get(34..*n as usize)).unwrap_or_default();
        if !first.starts_with(b"SP") || first.get(4..6) != Some(b"\xbe\xef") {
            return Ok(None);
        }
        let skip = first.get(6).copied().unwrap_or(0) as usize;
        let mut i = 0;
        while let Some(rec) = dir.get(i).and_then(|n| dir.get(i..i + *n as usize)).filter(|r| r.len() > 33) {
            i += rec.len();
            let id = rec[32] as usize;
            let mut ridge = RockRidge::default();
            self.susp(rec.get(33 + id + (id + 1) % 2 + skip..).unwrap_or_default(), &mut ridge)?;
            if !ridge.name.is_empty() {
                return Ok(Some((skip, true)));
            }
        }
        Ok(Some((skip, false)))
    }

    fn walk(
        &mut self,
        (at, len): (u64, u64),
        prefix: &[u8],
        joliet: bool,
        rr: Option<usize>,
        depth: usize,
        seen: &mut HashSet<u64>,
    ) -> Result<()> {
        // 자기 자신을 가리키는 폴더로 끝없이 돌지 않게 한다.
        if depth > MAX_ISO_DEPTH || !seen.insert(at) || len > 64 << 20 {
            return Err(Error::corrupt("iso directory"));
        }
        let dir = self.input.peek(at, len as usize)?;
        let mut i = 0;
        let mut more = false;
        while i < dir.len() {
            let n = dir[i] as usize;
            if n == 0 {
                // 기록은 섹터를 넘지 않는다. 남은 자리는 0으로 채운다.
                i = (i / SECTOR as usize + 1) * SECTOR as usize;
                continue;
            }
            let bad = || Error::corrupt("iso record");
            let rec = dir.get(i..i + n).ok_or_else(bad)?;
            i += n;
            let ext = extent(rec).ok_or_else(bad)?;
            let flags = rec[25];
            let id = rec.get(33..33 + rec[32] as usize).ok_or_else(bad)?;
            if matches!(id, [0] | [1]) {
                continue;
            }
            let mut ridge = RockRidge::default();
            if let Some(skip) = rr {
                let from = 33 + id.len() + (id.len() + 1) % 2 + skip;
                self.susp(rec.get(from..).unwrap_or_default(), &mut ridge)?;
            }
            if ridge.relocated {
                continue;
            }
            let plain = joliet || ridge.name.is_empty();
            let (own, utf8) = if joliet {
                let wide = id.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c));
                (char::decode_utf16(wide).map(|c| c.unwrap_or('\u{fffd}')).collect::<String>().into_bytes(), true)
            } else if !ridge.name.is_empty() {
                (std::mem::take(&mut ridge.name), false)
            } else {
                (id.to_vec(), false)
            };
            // 기본 이름과 Joliet 이름 끝의 판 번호(`;1`)와 남은 점을 뗀다.
            let mut own = own;
            if plain {
                if let Some(p) = own.iter().rposition(|b| *b == b';') {
                    own.truncate(p);
                }
                if flags & 2 == 0 && own.last() == Some(&b'.') {
                    own.pop();
                }
            }
            let mut name = prefix.to_vec();
            name.extend(own);
            // 4 GB가 넘는 파일은 기록 여러 개로 나뉜다.
            if more && let (Some(last), Some(x)) = (self.entries.last_mut(), self.extents.last_mut()) {
                x.push(ext);
                last.size = last.size.map(|s| s + ext.1);
                last.packed = last.size;
                more = flags & 0x80 != 0;
                continue;
            }
            more = flags & 0x80 != 0;
            let is_dir = flags & 2 != 0 || ridge.child.is_some();
            let kind = if is_dir {
                Kind::Dir
            } else if let Some(t) = ridge.link {
                Kind::Symlink(Some(t))
            } else if ridge.mode.is_some_and(|m| !matches!(m & 0o170000, 0 | 0o100000)) {
                Kind::Special
            } else {
                Kind::File
            };
            let mut e = RawEntry::new(name.clone(), kind);
            e.utf8 = utf8;
            e.mode = ridge.mode;
            let d = &rec[18..25];
            e.mtime = civil(1900 + d[0] as i64, d[1] as u32, d[2] as u32, d[3] as u32, d[4] as u32, d[5] as u32)
                .map(|t| t - d[6] as i8 as i64 * 900);
            if !is_dir {
                e.size = Some(ext.1);
                e.packed = Some(ext.1);
            }
            self.entries.push(e);
            self.extents.push(if is_dir { Vec::new() } else { vec![ext] });
            if self.entries.len() > MAX_ENTRIES {
                return Err(Error::Limit);
            }
            if is_dir {
                name.push(b'/');
                let ext = match ridge.child {
                    Some(b) => {
                        // 깊은 폴더를 옮겨 둔 자리. 크기는 그 폴더의 첫 기록에 있다.
                        let at = b as u64 * SECTOR;
                        (at, extent(&self.input.peek(at, 34)?).ok_or_else(bad)?.1)
                    }
                    None => ext,
                };
                self.walk(ext, &name, joliet, rr, depth + 1, seen)?;
            }
        }
        Ok(())
    }

    /// SUSP 항목들을 읽는다. 이어지는 영역(CE)은 정해진 횟수까지만 따라간다.
    fn susp(&self, area: &[u8], out: &mut RockRidge) -> Result<()> {
        let mut area = area.to_vec();
        for _ in 0..32 {
            let mut next = None;
            let mut a = &area[..];
            while let Some(n) = a.get(2).map(|n| *n as usize).filter(|n| *n >= 4 && *n <= a.len()) {
                let (e, rest) = a.split_at(n);
                match &e[..2] {
                    b"NM" if n > 5 && e[4] & 6 == 0 => out.name.extend(&e[5..]),
                    b"PX" => out.mode = le::u32(e, 4),
                    b"SL" if n > 5 => sl(&e[5..], out.link.get_or_insert_default()),
                    b"CL" => out.child = le::u32(e, 4),
                    b"RE" => out.relocated = true,
                    b"CE" => {
                        next = le::u32(e, 4).zip(le::u32(e, 12)).zip(le::u32(e, 20));
                    }
                    b"ST" => break,
                    _ => {}
                }
                a = rest;
            }
            let Some(((block, off), len)) = next else { return Ok(()) };
            area = self.input.peek(block as u64 * SECTOR + off as u64, len.min(64 << 10) as usize)?;
        }
        Ok(())
    }
}

/// 심볼릭 링크 구성 요소를 경로로 잇는다.
fn sl(mut c: &[u8], out: &mut Vec<u8>) {
    while let [flags, n, rest @ ..] = c {
        let n = (*n as usize).min(rest.len());
        if !out.is_empty() && !out.ends_with(b"/") {
            out.push(b'/');
        }
        match flags & 0x0e {
            2 => out.push(b'.'),
            4 => out.extend(b".."),
            8 => out.push(b'/'),
            _ => out.extend(&rest[..n]),
        }
        c = &rest[n..];
    }
}

fn extent(rec: &[u8]) -> Option<(u64, u64)> {
    // 확장 속성 영역은 내용 앞에 온다.
    let xattr = *rec.get(1)? as u64;
    rec.get(33)?;
    Some(((le::u32(rec, 2)? as u64 + xattr) * SECTOR, le::u32(rec, 10)? as u64))
}

impl Backend for Iso {
    fn format(&self) -> &str {
        "iso"
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entries
    }
    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        for i in (0..self.entries.len()).filter(|i| want(*i)) {
            deliver(sink, i, |s| {
                for (at, len) in &self.extents[i] {
                    if pump(&mut self.input.at(*at).take(*len), s, None)? != *len {
                        return Err(Error::corrupt("truncated"));
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

// ───────────── DMG ─────────────

/// DMG 안의 HFS+ 볼륨. 파티션을 메모리에 풀어 놓고 읽으므로 크기 상한이 있다. APFS는 지원하지 않는다.
pub struct Dmg {
    volume: hfsplus::HfsVolume<Cursor<Vec<u8>>>,
    entries: Vec<RawEntry>,
    ids: Vec<u32>,
}

const MAX_DMG: u64 = 2 << 30;

fn dmg_error(e: udif::DppError) -> Error {
    match e {
        udif::DppError::Io(e) => e.into(),
        e => Error::Corrupt(e.to_string()),
    }
}

fn hfs_error(e: hfsplus::HfsPlusError) -> Error {
    match e {
        hfsplus::HfsPlusError::Io(e) => e.into(),
        e => Error::Corrupt(e.to_string()),
    }
}

impl Dmg {
    pub fn open(input: &Input) -> Result<Self> {
        let opts = udif::DmgReaderOptions { max_in_memory: Some(MAX_DMG), ..Default::default() };
        let mut r = udif::DmgReader::with_options(BufReader::new(input.fresh()), opts).map_err(dmg_error)?;
        let Ok(id) = r.hfs_partition_id() else {
            return Err(Error::Unsupported("dmg without HFS+".into()));
        };
        let size = r.partitions().iter().find(|p| p.id == id).map_or(0, |p| p.block_map.uncompressed_size());
        if size > MAX_DMG {
            return Err(Error::Memory(size >> 20));
        }
        let image = r.decompress_partition(id).map_err(dmg_error)?;
        input.control().check()?;
        let mut volume = match hfsplus::HfsVolume::open(Cursor::new(image)) {
            Err(hfsplus::HfsPlusError::InvalidSignature(_)) => {
                return Err(Error::Unsupported("dmg without HFS+".into()));
            }
            v => v.map_err(hfs_error)?,
        };
        volume.set_max_in_memory(Some(MAX_DMG));
        let mut entries = Vec::new();
        let mut ids = Vec::new();
        for w in volume.walk().map_err(hfs_error)? {
            let path = w.path.trim_start_matches('/');
            // 파일 시스템이 스스로 쓰는 폴더
            if path.starts_with("\u{0}") || path.starts_with(".HFS+ Private") {
                continue;
            }
            let kind = match w.entry.kind {
                hfsplus::EntryKind::File => Kind::File,
                hfsplus::EntryKind::Directory => Kind::Dir,
                hfsplus::EntryKind::Symlink => Kind::Symlink(None),
            };
            let mut e = RawEntry::new(path, kind);
            e.utf8 = true;
            e.size = Some(w.entry.size);
            // 1904년부터 센 초
            e.mtime = Some(w.entry.modify_date as i64 - 2_082_844_800);
            e.mode = volume.stat(&w.path).ok().map(|s| s.permissions.mode as u32).filter(|m| *m != 0);
            entries.push(e);
            ids.push(w.entry.cnid);
        }
        Ok(Self { volume, entries, ids })
    }
}

impl Backend for Dmg {
    fn format(&self) -> &str {
        "dmg"
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entries
    }
    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        for i in (0..self.entries.len()).filter(|i| want(*i)) {
            let has_data = self.entries[i].kind != Kind::Dir;
            deliver(sink, i, |s| {
                if has_data {
                    self.volume.read_file_to_by_id(self.ids[i], SinkWriter(s)).map_err(hfs_error)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}
