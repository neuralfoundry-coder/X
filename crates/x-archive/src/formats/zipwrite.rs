//! ZIP 쓰기 (FR-ARC-002, 028, 043–046). 이름에는 항상 UTF-8 플래그를 쓰고 암호는 AES-256(AE-2)뿐이다.
//!
//! 내용을 1 MiB 조각으로 나눠 여러 스레드에서 압축하고 순서대로 기록한다. 조각은 deflate의 동기 표시로 끝나므로
//! 이어 붙이면 하나의 스트림이다. 큰 파일 하나도, 작은 파일 여러 개도 같은 길로 병렬 처리된다.

use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};

use flate2::{Compress, Compression, FlushCompress, Status};
use x_ipc::archive::Secret;

use super::zipcrypto::{Aes, TAG_LEN, salt_len};
use crate::entry::{Error, Result};
use crate::input::date_of;

const CHUNK: usize = 1 << 20;
/// 이 크기부터는 지역 머리에 ZIP64 자리를 잡아 둔다. 압축이 안 되어 늘어나는 몫을 남긴 값이다.
const WIDE: u64 = 0xf000_0000;
const MAX32: u64 = u32::MAX as u64;

/// 넣을 항목 하나.
pub struct Item<'a> {
    pub name: &'a str,
    pub mode: u32,
    pub mtime: i64,
    /// 읽기 전에 안 크기. ZIP64 자리를 정하는 데만 쓴다.
    pub size: u64,
    pub is_dir: bool,
    /// 0이면 그대로 넣는다.
    pub level: u32,
}

struct Head {
    name: String,
    mode: u32,
    mtime: i64,
    is_dir: bool,
    wide: bool,
    offset: u64,
    method: u16,
    crc: u32,
    size: u64,
    packed: u64,
}

struct Done {
    out: Vec<u8>,
    crc: crc32fast::Hasher,
    len: u64,
    /// 압축하지 않고 그대로 두었다.
    stored: bool,
}

enum Step {
    Start(Box<Head>),
    Chunk(Receiver<Done>),
    End,
    /// 읽다가 실패했다. 쓰던 항목을 없던 일로 한다.
    Abort,
}

struct Job {
    data: Vec<u8>,
    last: bool,
    /// 파일이 조각 하나뿐이다. 줄지 않으면 그대로 넣을 수 있다.
    only: bool,
    level: u32,
    reply: SyncSender<Done>,
}

pub struct ZipWriter<W> {
    out: W,
    password: Option<Secret>,
    utc_offset: i32,
    jobs: Option<SyncSender<Job>>,
    threads: Vec<std::thread::JoinHandle<()>>,
    queue: VecDeque<Step>,
    limit: usize,
    /// 쓰는 중인 항목과 그 암호화 상태, 지역 머리를 썼는지.
    open: Option<(Box<Head>, Option<Aes>, bool)>,
    done: Vec<Head>,
}

fn deflate(job: &Job) -> Done {
    let mut crc = crc32fast::Hasher::new();
    crc.update(&job.data);
    let len = job.data.len() as u64;
    if job.level == 0 {
        return Done { out: Vec::new(), crc, len, stored: true };
    }
    let mut c = Compress::new(Compression::new(job.level), false);
    let mut out = Vec::with_capacity(job.data.len() / 2 + 64);
    let flush = if job.last { FlushCompress::Finish } else { FlushCompress::Sync };
    loop {
        out.reserve(64 << 10);
        let at = c.total_in() as usize;
        match c.compress_vec(&job.data[at..], &mut out, flush) {
            Ok(Status::StreamEnd) => break,
            // 출력 자리가 남았으면 동기 표시까지 모두 나온 것이다.
            Ok(_) if !job.last && c.total_in() == len && out.len() < out.capacity() => break,
            Ok(_) => {}
            // 메모리 입력에서는 나지 않는다. 나면 출력을 비우고, 받는 쪽이 그것을 실패로 다룬다.
            Err(_) => {
                out.clear();
                break;
            }
        }
    }
    let stored = job.only && out.len() as u64 >= len;
    Done { out, crc, len, stored }
}

impl<W: Write + Seek> ZipWriter<W> {
    pub fn new(out: W, password: Option<Secret>, threads: usize, utc_offset: i32) -> Self {
        let threads = threads.clamp(1, 256);
        let (tx, rx) = sync_channel::<Job>(threads * 2);
        let rx = Arc::new(Mutex::new(rx));
        let threads: Vec<_> = (0..threads)
            .map(|_| {
                let rx = rx.clone();
                std::thread::spawn(move || {
                    loop {
                        let job = rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
                        let Ok(mut job) = job else { return };
                        let mut done = deflate(&job);
                        if done.stored {
                            done.out = std::mem::take(&mut job.data);
                        }
                        let _ = job.reply.send(done);
                    }
                })
            })
            .collect();
        let limit = threads.len() * 4;
        Self {
            out,
            password,
            utc_offset,
            jobs: Some(tx),
            threads,
            queue: VecDeque::new(),
            limit,
            open: None,
            done: Vec::new(),
        }
    }

    /// 항목을 넣는다. 원본을 읽다 난 오류는 `Ok(Err(…))`로 돌려주고, 그 항목은 결과에 남지 않는다.
    pub fn add(&mut self, item: &Item<'_>, src: &mut dyn Read) -> Result<std::result::Result<u64, Error>> {
        self.push(Step::Start(Box::new(Head {
            name: item.name.to_string(),
            mode: item.mode,
            mtime: item.mtime,
            is_dir: item.is_dir,
            wide: item.size >= WIDE,
            offset: 0,
            method: if item.level == 0 { 0 } else { 8 },
            crc: 0,
            size: 0,
            packed: 0,
        })))?;
        let mut total = 0;
        let mut next = match chunk(src) {
            Ok(c) => c,
            Err(e) => return self.abort(e),
        };
        let mut first = true;
        loop {
            let data = next;
            if data.is_empty() && first {
                break;
            }
            next = if data.len() < CHUNK {
                Vec::new()
            } else {
                match chunk(src) {
                    Ok(c) => c,
                    Err(e) => return self.abort(e),
                }
            };
            total += data.len() as u64;
            let last = next.is_empty();
            let (reply, rx) = sync_channel(1);
            let job = Job { data, last, only: first && last, level: item.level, reply };
            let gone = || Error::Io(io::Error::other("deflate thread"));
            self.jobs.as_ref().ok_or_else(gone)?.send(job).map_err(|_| gone())?;
            self.push(Step::Chunk(rx))?;
            first = false;
            if last {
                break;
            }
        }
        self.push(Step::End)?;
        Ok(Ok(total))
    }

    fn abort(&mut self, e: Error) -> Result<std::result::Result<u64, Error>> {
        if e.fatal() {
            return Err(e);
        }
        self.push(Step::Abort)?;
        Ok(Err(e))
    }

    fn push(&mut self, s: Step) -> Result<()> {
        self.queue.push_back(s);
        while self.queue.len() > self.limit {
            self.drain()?;
        }
        Ok(())
    }

    fn drain(&mut self) -> Result<()> {
        let gone = || Error::Io(io::Error::other("deflate thread"));
        match self.queue.pop_front() {
            None => {}
            Some(Step::Start(mut h)) => {
                h.offset = self.out.stream_position()?;
                self.open = Some((h, None, false));
            }
            Some(Step::Chunk(rx)) => {
                let mut d = rx.recv().map_err(|_| gone())?;
                let (mut h, mut aes, written) = self.open.take().ok_or_else(gone)?;
                if d.len > 0 && d.out.is_empty() {
                    return Err(gone());
                }
                if !written {
                    if d.stored {
                        h.method = 0;
                    }
                    aes = self.begin(&mut h)?;
                }
                let mut crc = crc32fast::Hasher::new_with_initial_len(h.crc, h.size);
                crc.combine(&d.crc);
                h.crc = crc.finalize();
                h.size += d.len;
                h.packed += d.out.len() as u64;
                if let Some(a) = &mut aes {
                    a.encrypt(&mut d.out);
                }
                self.out.write_all(&d.out)?;
                self.open = Some((h, aes, true));
            }
            Some(Step::End) => {
                let (mut h, mut aes, written) = self.open.take().ok_or_else(gone)?;
                if !written {
                    h.method = 0;
                    aes = self.begin(&mut h)?;
                }
                if let Some(a) = aes {
                    self.out.write_all(&a.tag())?;
                }
                if !h.wide && (h.size >= MAX32 || h.packed >= MAX32) {
                    // 읽는 동안 4 GB를 넘게 자란 파일
                    return Err(Error::Io(io::Error::other("file grew past 4 GB")));
                }
                let end = self.out.stream_position()?;
                self.out.seek(SeekFrom::Start(h.offset))?;
                let head = self.local(&h);
                self.out.write_all(&head)?;
                self.out.seek(SeekFrom::Start(end))?;
                self.done.push(*h);
            }
            Some(Step::Abort) => {
                if let Some((h, _, _)) = self.open.take() {
                    self.out.seek(SeekFrom::Start(h.offset))?;
                }
            }
        }
        Ok(())
    }

    fn encrypted(&self, h: &Head) -> bool {
        self.password.is_some() && !h.is_dir
    }

    /// 지역 머리 자리를 쓰고, 암호가 있으면 솔트와 확인 값을 쓴다.
    fn begin(&mut self, h: &mut Head) -> Result<Option<Aes>> {
        let head = self.local(h);
        self.out.write_all(&head)?;
        if !self.encrypted(h) {
            return Ok(None);
        }
        let Some(pw) = &self.password else { return Ok(None) };
        let mut salt = vec![0u8; salt_len(3).unwrap_or(16)];
        getrandom::fill(&mut salt).map_err(|_| Error::Io(io::Error::other("random")))?;
        let aes = Aes::new(pw.expose().as_bytes(), &salt, 3)?;
        self.out.write_all(&salt)?;
        self.out.write_all(&aes.verify)?;
        h.packed = salt.len() as u64 + 2 + TAG_LEN;
        Ok(Some(aes))
    }

    /// 두 머리에 공통인 부분: 버전, 플래그, 방식, 시각, CRC.
    fn common(&self, h: &Head) -> Vec<u8> {
        let enc = self.encrypted(h);
        let version: u16 = if enc { 51 } else { 45 };
        let (y, mo, d, hh, mi, s) = date_of(h.mtime + self.utc_offset as i64);
        let (date, time) = if (1980..2108).contains(&y) {
            ((((y - 1980) as u16) << 9) | ((mo as u16) << 5) | d as u16, ((hh << 11) | (mi << 5) | (s / 2)) as u16)
        } else {
            ((1 << 5) | 1, 0)
        };
        let mut v = Vec::with_capacity(16);
        v.extend(version.to_le_bytes());
        v.extend((0x800u16 | enc as u16).to_le_bytes());
        v.extend(if enc { 99 } else { h.method }.to_le_bytes());
        v.extend(time.to_le_bytes());
        v.extend(date.to_le_bytes());
        // AE-2는 CRC를 비운다. 평문을 짐작할 단서를 남기지 않기 위해서다.
        v.extend(if enc { 0 } else { h.crc }.to_le_bytes());
        v
    }

    fn extra(&self, h: &Head) -> Vec<u8> {
        let mut x = vec![0x55, 0x54, 5, 0, 1];
        x.extend((h.mtime.clamp(i32::MIN as i64, i32::MAX as i64) as i32).to_le_bytes());
        if self.encrypted(h) {
            x.extend([0x01, 0x99, 7, 0, 2, 0, b'A', b'E', 3]);
            x.extend(h.method.to_le_bytes());
        }
        x
    }

    fn local(&self, h: &Head) -> Vec<u8> {
        let mut x = Vec::new();
        if h.wide {
            x.extend([1, 0, 16, 0]);
            x.extend(h.size.to_le_bytes());
            x.extend(h.packed.to_le_bytes());
        }
        x.extend(self.extra(h));
        let mut v = b"PK\x03\x04".to_vec();
        v.extend(self.common(h));
        let (packed, size) = if h.wide { (MAX32, MAX32) } else { (h.packed, h.size) };
        v.extend((packed as u32).to_le_bytes());
        v.extend((size as u32).to_le_bytes());
        v.extend((h.name.len() as u16).to_le_bytes());
        v.extend((x.len() as u16).to_le_bytes());
        v.extend(h.name.as_bytes());
        v.extend(x);
        v
    }

    fn central(&self, h: &Head) -> Vec<u8> {
        let mut wide = Vec::new();
        let mut cap = |v: u64| {
            if v >= MAX32 {
                wide.extend(v.to_le_bytes());
                u32::MAX
            } else {
                v as u32
            }
        };
        // ZIP64 추가 필드의 순서: 크기, 압축 크기, 위치
        let (size, packed, offset) = (cap(h.size), cap(h.packed), cap(h.offset));
        let mut x = Vec::new();
        if !wide.is_empty() {
            x.extend([1, 0]);
            x.extend((wide.len() as u16).to_le_bytes());
            x.extend(wide);
        }
        x.extend(self.extra(h));
        let mut v = b"PK\x01\x02".to_vec();
        // 유닉스에서 만들었다: 속성의 위쪽에 권한이 들어 있다.
        v.extend([63, 3]);
        v.extend(self.common(h));
        v.extend(packed.to_le_bytes());
        v.extend(size.to_le_bytes());
        v.extend((h.name.len() as u16).to_le_bytes());
        v.extend((x.len() as u16).to_le_bytes());
        // 설명 길이, 디스크 번호, 내부 속성
        v.extend([0; 6]);
        v.extend((h.mode << 16 | (h.is_dir as u32) << 4).to_le_bytes());
        v.extend(offset.to_le_bytes());
        v.extend(h.name.as_bytes());
        v.extend(x);
        v
    }

    /// 중앙 디렉터리를 쓰고 출력을 돌려준다. 항목 수를 함께 돌려준다.
    pub fn finish(mut self) -> Result<(W, u64)> {
        while !self.queue.is_empty() {
            self.drain()?;
        }
        self.jobs = None;
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        let start = self.out.stream_position()?;
        for h in &self.done {
            let c = self.central(h);
            self.out.write_all(&c)?;
        }
        let end = self.out.stream_position()?;
        let (count, size) = (self.done.len() as u64, end - start);
        if count >= 0xffff || size >= MAX32 || start >= MAX32 {
            let mut v = b"PK\x06\x06".to_vec();
            v.extend(44u64.to_le_bytes());
            v.extend([45, 0, 45, 0]);
            v.extend([0; 8]);
            for n in [count, count, size, start] {
                v.extend(n.to_le_bytes());
            }
            v.extend(b"PK\x06\x07");
            v.extend([0; 4]);
            v.extend(end.to_le_bytes());
            v.extend(1u32.to_le_bytes());
            self.out.write_all(&v)?;
        }
        let n = (count.min(0xffff) as u16).to_le_bytes();
        let mut v = b"PK\x05\x06\0\0\0\0".to_vec();
        v.extend(n);
        v.extend(n);
        v.extend((size.min(MAX32) as u32).to_le_bytes());
        v.extend((start.min(MAX32) as u32).to_le_bytes());
        v.extend([0; 2]);
        self.out.write_all(&v)?;
        Ok((self.out, count))
    }
}

/// 조각 하나를 가득 채워 읽는다. 파일 끝이면 짧다.
fn chunk(src: &mut dyn Read) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    src.take(CHUNK as u64).read_to_end(&mut v)?;
    Ok(v)
}
