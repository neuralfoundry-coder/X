//! 시험용 에이전트: 소켓 쌍 너머의 워커를 스레드로 돌리고 대화한다.
#![allow(dead_code)]

use std::fs::File;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;
use x_ipc::archive::*;
use x_ipc::sources::{Sources, name_of};
use x_ipc::{PROTOCOL_VERSION, Receiver, Sender, channel};

pub struct Host {
    pub tx: Sender,
    pub rx: Receiver,
    give: Sources,
    early: Report,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Host {
    pub fn start(kind: JobKind, sources: &[PathBuf], staging: Option<&Path>) -> Self {
        let (a, b) = UnixStream::pair().unwrap();
        let thread = std::thread::spawn(move || {
            let (tx, rx) = channel(b).unwrap();
            let _ = x_archive::worker::run(tx.clone(), rx, &|_| Ok(None), &x_archive::media::decode_portable);
            tx.shutdown();
        });
        let (tx, mut rx) = channel(a).unwrap();
        tx.send(&ToWorker::Hello { version: PROTOCOL_VERSION }).unwrap();
        assert!(matches!(rx.recv().unwrap(), FromWorker::Hello { .. }));
        let give = match &kind {
            JobKind::Create(o) => Sources::packing(sources.to_vec(), o.follow_symlinks),
            _ => Sources::reading(sources.to_vec()),
        };
        let job = Job {
            kind,
            name: name_of(&sources[0]),
            sources: sources.len() as u32,
            held: false,
            staging: staging.is_some(),
            reach: give.reach(),
        };
        let staging = staging.map(|p| File::open(p).unwrap());
        let fds: Vec<_> = staging.iter().map(|f| f.as_fd()).collect();
        tx.send_with(&ToWorker::Start(Box::new(job)), &fds).unwrap();
        assert!(matches!(rx.recv().unwrap(), FromWorker::Ready { .. }));
        Self { tx, rx, give, early: Report::default(), thread: Some(thread) }
    }

    pub fn recv(&mut self) -> FromWorker {
        loop {
            match self.rx.recv().unwrap() {
                FromWorker::Need { first, count } => self.give.give(&self.tx, first, count).unwrap(),
                FromWorker::Partial(r) => self.early = r.after(std::mem::take(&mut self.early)),
                FromWorker::Done(r) => return FromWorker::Done(Box::new(r.after(std::mem::take(&mut self.early)))),
                m => return m,
            }
        }
    }

    /// 요약과 전체 목록.
    pub fn listing(&mut self) -> Result<(Opened, Vec<EntryInfo>), Failure> {
        let mut opened = None;
        let mut all = Vec::new();
        loop {
            match self.recv() {
                FromWorker::Opened(o) => opened = Some(*o),
                FromWorker::Entries { items, last } => {
                    all.extend(items);
                    if last {
                        return Ok((opened.unwrap(), all));
                    }
                }
                FromWorker::Failed(f) => return Err(f),
                FromWorker::Question(q) => panic!("{q:?}"),
                _ => {}
            }
        }
    }

    /// 끝까지 돌린다. 질문에는 `answer`가 답한다.
    pub fn finish(&mut self, mut answer: impl FnMut(Question) -> Answer) -> Result<Report, Failure> {
        loop {
            match self.recv() {
                FromWorker::Done(r) => return Ok(*r),
                FromWorker::Failed(f) => return Err(f),
                FromWorker::Question(q) => self.tx.send(&ToWorker::Answer(answer(q))).unwrap(),
                FromWorker::Opened(_) => self.tx.send(&ToWorker::Proceed { skip: vec![] }).unwrap(),
                _ => {}
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.tx.shutdown();
        if let Some(t) = self.thread.take() {
            t.join().expect("워커가 패닉했다");
        }
    }
}

pub fn read_opts() -> ReadOpts {
    ReadOpts { locale: "ko".into(), ..ReadOpts::default() }
}

pub fn no_answer(q: Question) -> Answer {
    panic!("묻지 않아야 한다: {q:?}")
}

pub fn extract_with(
    src: &[PathBuf],
    out: &Path,
    opts: ExtractOpts,
    answer: impl FnMut(Question) -> Answer,
) -> Result<Report, Failure> {
    Host::start(JobKind::Extract(opts), src, Some(out)).finish(answer)
}

pub fn extract(src: &Path, out: &Path) -> Result<Report, Failure> {
    extract_with(&[src.into()], out, ExtractOpts { read: read_opts(), ..Default::default() }, no_answer)
}

pub fn create_opts(format: CreateFormat, name: &str) -> CreateOpts {
    CreateOpts {
        format,
        preset: Preset::Normal,
        file_name: name.into(),
        password: None,
        encrypt_names: false,
        split_bytes: 0,
        threads: 4,
        normalize: Normalize::Nfc,
        exclude: vec![".DS_Store".into(), "__MACOSX".into()],
        store_compressed: true,
        solid: true,
        follow_symlinks: false,
        utc_offset: 9 * 3600,
    }
}

pub fn create(src: &[PathBuf], out: &Path, opts: CreateOpts) -> Result<Report, Failure> {
    Host::start(JobKind::Create(opts), src, Some(out)).finish(no_answer)
}

pub fn list(src: &Path, opts: ReadOpts) -> Result<(Opened, Vec<EntryInfo>), Failure> {
    Host::start(JobKind::Browse(opts), &[src.into()], None).listing()
}

/// 폴더의 모든 것: (상대 경로, 종류, 내용).
pub fn tree(root: &Path) -> Vec<(String, char, Vec<u8>)> {
    fn go(root: &Path, at: &Path, v: &mut Vec<(String, char, Vec<u8>)>) {
        for e in std::fs::read_dir(at).unwrap() {
            let p = e.unwrap().path();
            let rel = p.strip_prefix(root).unwrap().to_str().unwrap().to_string();
            let m = std::fs::symlink_metadata(&p).unwrap();
            if m.is_symlink() {
                // 어떤 도구는 링크 대상을 다른 정규화 형태로 바꾼다.
                let t: String = std::fs::read_link(&p).unwrap().to_str().unwrap().nfc().collect();
                v.push((rel, 'l', t.into()));
            } else if m.is_dir() {
                v.push((rel, 'd', vec![]));
                go(root, &p, v);
            } else {
                v.push((rel, 'f', std::fs::read(&p).unwrap()));
            }
        }
    }
    let mut v = Vec::new();
    go(root, root, &mut v);
    v.sort();
    v
}

pub fn paths(root: &Path) -> Vec<String> {
    tree(root).into_iter().map(|e| e.0).collect()
}

/// 시험용 ZIP: 이름과 속성을 마음대로 적는다. 압축하지 않는다.
pub struct RawZip {
    buf: Vec<u8>,
    dir: Vec<u8>,
    count: u16,
}

pub struct ZipEntry<'a> {
    pub name: &'a [u8],
    pub body: &'a [u8],
    pub flags: u16,
    pub method: u16,
    pub mode: u32,
    /// 선언할 원래 크기. 없으면 `body`의 길이.
    pub size: Option<u32>,
    pub crc: Option<u32>,
    pub extra: Vec<u8>,
}

impl<'a> ZipEntry<'a> {
    pub fn new(name: &'a [u8], body: &'a [u8]) -> Self {
        Self { name, body, flags: 0, method: 0, mode: 0, size: None, crc: None, extra: vec![] }
    }
}

impl RawZip {
    pub fn new() -> Self {
        Self { buf: vec![], dir: vec![], count: 0 }
    }

    pub fn add(mut self, e: ZipEntry<'_>) -> Self {
        let crc = e.crc.unwrap_or_else(|| crc32fast::hash(e.body));
        let mut common = Vec::new();
        for v in [20u16, e.flags, e.method, 0, 0x5a21] {
            common.extend(v.to_le_bytes());
        }
        common.extend(crc.to_le_bytes());
        common.extend((e.body.len() as u32).to_le_bytes());
        common.extend(e.size.unwrap_or(e.body.len() as u32).to_le_bytes());
        common.extend((e.name.len() as u16).to_le_bytes());
        common.extend((e.extra.len() as u16).to_le_bytes());
        let at = self.buf.len() as u32;
        self.buf.extend(b"PK\x03\x04");
        self.buf.extend(&common);
        self.buf.extend(e.name);
        self.buf.extend(&e.extra);
        self.buf.extend(e.body);
        self.dir.extend(b"PK\x01\x02");
        self.dir.extend([20, if e.mode != 0 { 3 } else { 0 }]);
        self.dir.extend(&common);
        self.dir.extend([0; 6]);
        self.dir.extend((e.mode << 16).to_le_bytes());
        self.dir.extend(at.to_le_bytes());
        self.dir.extend(e.name);
        self.dir.extend(&e.extra);
        self.count += 1;
        self
    }

    pub fn file(self, name: &[u8], body: &[u8]) -> Self {
        self.add(ZipEntry::new(name, body))
    }

    pub fn build(mut self) -> Vec<u8> {
        let at = self.buf.len() as u32;
        self.buf.extend(&self.dir);
        self.buf.extend(b"PK\x05\x06\0\0\0\0");
        self.buf.extend(self.count.to_le_bytes());
        self.buf.extend(self.count.to_le_bytes());
        self.buf.extend((self.dir.len() as u32).to_le_bytes());
        self.buf.extend(at.to_le_bytes());
        self.buf.extend([0; 2]);
        self.buf
    }
}

pub struct Tmp(pub tempfile::TempDir);

impl Tmp {
    pub fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    pub fn path(&self, n: &str) -> PathBuf {
        self.0.path().join(n)
    }
    pub fn write(&self, n: &str, b: &[u8]) -> PathBuf {
        let p = self.path(n);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b).unwrap();
        p
    }
    pub fn dir(&self, n: &str) -> PathBuf {
        let p = self.path(n);
        std::fs::create_dir_all(&p).unwrap();
        p
    }
}
