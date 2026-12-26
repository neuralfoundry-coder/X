//! 7z 해제. 형식 해석은 `sevenz-rust2`가 맡는다.

use std::io::BufReader;

use sevenz_rust2::{Archive, BlockDecoder, Error as E7, Password};
use x_ipc::archive::Secret;

use super::{Backend, MEMORY_KB, Sink, deliver, pump};
use crate::entry::{Error, Kind, RawEntry, Result, carry};
use crate::input::{Input, filetime};

/// 7-Zip이 유닉스 권한을 속성의 위쪽 16비트에 담았다는 표시.
const UNIX_EXTENSION: u32 = 0x8000;

pub struct SevenZ {
    input: Input,
    archive: Archive,
    entries: Vec<RawEntry>,
    password: Password,
    /// 맞는 것을 확인한 암호. 파일 전체가 같은 암호를 쓰므로 항목마다 다시 풀어 보지 않는다.
    proven: Option<Secret>,
}

pub(crate) fn error(e: E7) -> Error {
    match e {
        E7::Io(e, _) | E7::FileOpen(e, _) => e.into(),
        E7::MaybeBadPassword(e) => match Error::from(e) {
            e if e.fatal() => e,
            _ => Error::WrongPassword,
        },
        E7::PasswordRequired => Error::NeedPassword,
        E7::ChecksumVerificationFailed | E7::NextHeaderCrcMismatch => Error::Checksum,
        E7::MaxMemLimited { actaul_kb, .. } => Error::Memory(actaul_kb as u64 / 1024),
        E7::UnsupportedCompressionMethod(m) => Error::Unsupported(m),
        E7::Unsupported(m) => Error::Unsupported(m.into_owned()),
        E7::ExternalUnsupported | E7::UnsupportedVersion { .. } => Error::Unsupported("7z".into()),
        e => Error::Corrupt(format!("{e:?}")),
    }
}

/// 라이브러리의 콜백 안에서 우리 오류를 실어 보낸다.
fn wrap(e: Error) -> E7 {
    E7::Io(carry(e), "".into())
}

impl SevenZ {
    pub fn open(input: &Input, password: Option<&Secret>) -> Result<Self> {
        let pw = password.map_or_else(Password::empty, |p| Password::from(p.expose()));
        let mut r = BufReader::new(input.fresh());
        let archive = Archive::read_with_memory_limit(&mut r, &pw, MEMORY_KB as usize).map_err(|e| match error(e) {
            // 이름이 암호화된 파일을 틀린 암호로 열면 머리가 깨진 것으로 보인다.
            Error::Corrupt(_) | Error::Checksum if password.is_some() => Error::WrongPassword,
            e => e,
        })?;
        let entries = archive.files.iter().enumerate().map(|(i, f)| convert(&archive, i, f)).collect();
        Ok(Self { input: input.clone(), archive, entries, password: pw, proven: None })
    }

    fn blocks(&self) -> impl Iterator<Item = (usize, std::ops::Range<usize>)> + '_ {
        let m = &self.archive.stream_map;
        (0..self.archive.blocks.len()).map(|b| {
            let first = m.block_first_file_index[b];
            let end = (first..self.entries.len())
                .find(|i| m.file_block_index[*i].is_some_and(|x| x != b))
                .unwrap_or(self.entries.len());
            (b, first..end)
        })
    }
}

fn convert(a: &Archive, i: usize, f: &sevenz_rust2::ArchiveEntry) -> RawEntry {
    let attr = f.windows_attributes();
    let mode = (attr & UNIX_EXTENSION != 0).then_some(attr >> 16);
    let kind = match mode.map(|m| m & 0o170000) {
        _ if f.is_directory() => Kind::Dir,
        Some(0o120000) => Kind::Symlink(None),
        Some(0o010000 | 0o020000 | 0o060000 | 0o140000) => Kind::Special,
        // Windows의 재분석 지점. 내용이 링크 대상인지 알 수 없어 만들지 않는다.
        None if attr & 0x400 != 0 => Kind::Special,
        _ => Kind::File,
    };
    let mut r = RawEntry::new(f.name(), kind);
    r.utf8 = true;
    r.size = Some(f.size());
    // 솔리드 블록에는 여러 파일이 섞여 있어 파일마다의 압축 크기가 없다.
    r.packed = (!a.is_solid && f.has_stream()).then_some(f.compressed_size);
    r.mtime = f.has_last_modified_date.then(|| filetime(u64::from(f.last_modified_date()))).flatten();
    r.mode = mode;
    r.encrypted = a.is_file_encrypted(i);
    r
}

impl Backend for SevenZ {
    fn format(&self) -> &str {
        "7z"
    }
    fn entries(&self) -> &[RawEntry] {
        &self.entries
    }
    fn solid(&self) -> bool {
        self.archive.is_solid
    }

    fn try_password(&mut self, _index: usize, password: &Secret) -> Result<bool> {
        if self.proven.as_ref() == Some(password) {
            return Ok(true);
        }
        let pw = Password::from(password.expose());
        // 암호 자체를 확인할 값이 형식에 없다. 암호화된 블록 가운데 가장 작은 첫 파일을 풀어 체크섬을 본다.
        let pick = self
            .blocks()
            .filter(|(_, r)| r.clone().any(|i| self.entries[i].encrypted))
            .min_by_key(|(_, r)| self.entries[r.start].size)
            .map(|(b, _)| b);
        let Some(block) = pick else { return Ok(true) };
        let mut src = BufReader::new(self.input.fresh());
        let dec = BlockDecoder::new_with_memory_limit(1, MEMORY_KB as usize, block, &self.archive, &pw, &mut src);
        let mut first = true;
        let r = dec.for_each_entries(&mut |f, r| {
            if !first {
                return Ok(false);
            }
            first = !f.has_stream();
            std::io::copy(r, &mut std::io::sink())?;
            Ok(true)
        });
        match r.map_err(error) {
            Ok(_) => {
                self.password = pw;
                self.proven = Some(password.clone());
                Ok(true)
            }
            Err(e @ (Error::Cancelled | Error::Memory(_) | Error::Unsupported(_) | Error::Io(_))) => Err(e),
            Err(_) => Ok(false),
        }
    }

    fn read(&mut self, want: &dyn Fn(usize) -> bool, sink: &mut dyn Sink) -> Result<()> {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
        let mut src = BufReader::with_capacity(128 << 10, self.input.fresh());
        let blocks: Vec<_> = self.blocks().collect();
        for (block, range) in blocks {
            let m = &self.archive.stream_map;
            let last = range.clone().rev().find(|i| m.file_block_index[*i] == Some(block) && want(*i));
            let Some(last) = last else { continue };
            let mut index = range.start;
            let mut open = None;
            let dec = BlockDecoder::new_with_memory_limit(
                threads,
                MEMORY_KB as usize,
                block,
                &self.archive,
                &self.password,
                &mut src,
            );
            let r = dec.for_each_entries(&mut |_, r| {
                let i = index;
                index += 1;
                if m.file_block_index[i].is_none() {
                    return Ok(true);
                }
                if want(i) {
                    sink.begin(i).map_err(wrap)?;
                    open = Some(i);
                    pump(r, sink, None).map_err(wrap)?;
                    sink.end(i, None).map_err(wrap)?;
                    open = None;
                } else {
                    std::io::copy(r, &mut std::io::sink())?;
                }
                // 필요한 파일을 모두 꺼냈으면 블록의 나머지는 풀지 않는다.
                Ok(i < last)
            });
            if let Err(e) = r {
                let e = error(e);
                if matches!(e, Error::Cancelled | Error::Limit | Error::NoSpace) {
                    return Err(e);
                }
                // 블록 안의 위치를 잃었으므로 이 블록의 나머지 파일은 읽을 수 없다.
                let mut e = Some(match e {
                    Error::WrongPassword | Error::NeedPassword => Error::Checksum,
                    e => e,
                });
                if let Some(i) = open {
                    sink.end(i, e.take())?;
                }
                for i in index..range.end {
                    if m.file_block_index[i] == Some(block) && want(i) {
                        deliver(sink, i, |_| Err(e.take().unwrap_or(Error::corrupt("solid block"))))?;
                    }
                }
            }
        }
        // 내용이 없는 파일
        for i in 0..self.entries.len() {
            if self.archive.stream_map.file_block_index[i].is_none() && want(i) {
                deliver(sink, i, |_| Ok(()))?;
            }
        }
        Ok(())
    }
}
