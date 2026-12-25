//! 압축 만들기 (specs/04 §4.5). 원본은 이미 열린 핸들로 묶음씩 받고, 폴더 안의 것만 상대 경로로 연다.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Cursor, Read, Seek, Write};
use std::num::NonZeroU64;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, PoisonError};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, fstat, openat, readlinkat, statat};
use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, Password};
use x_ipc::archive::{CreateFormat, CreateOpts, Preset, Problem, Reason, Report, SourceKind, numbered_name};

use crate::entry::{Error, Result, carry};
use crate::feed::Feed;
use crate::formats::sevenz;
use crate::formats::zipwrite::{Item as ZipItem, ZipWriter};
use crate::input::Control;
use crate::output::{SplitOut, wipe};
use crate::policy::normalize;

/// 이미 압축된 파일 종류 (FR-ARC-044).
const COMPRESSED: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "avif", "jxl", "mp4", "m4v", "mov", "mkv", "webm", "mp3",
    "m4a", "aac", "ogg", "opus", "flac", "zip", "7z", "rar", "alz", "egg", "gz", "tgz", "bz2", "tbz2", "xz", "txz",
    "zst", "lz4", "cab", "dmg", "docx", "xlsx", "pptx", "hwpx", "odt", "ods", "odp", "epub", "jar", "apk", "ipa",
    "whl", "woff", "woff2",
];

const MAX_DEPTH: usize = 128;
/// 스테이징과 보관 폴더의 접두어. 압축 대상 안에 있어도 넣지 않는다.
const OURS: [&str; 2] = [".x-partial-", ".x-backup-"];
/// 링크를 따라가 같은 폴더에 들어가는 횟수의 상한. 서로 가리키는 폴더들이 있으면 갈래가 지수로 늘어난다.
const MAX_REVISIT: u32 = 16;
/// 쓰는 도중에 원본이 사라져 처음부터 다시 만드는 횟수의 상한.
const MAX_RESTART: usize = 5;

/// 글로브: `*`와 `?`. `/`가 없으면 이름에, 있으면 경로 전체에 맞춘다. 대소문자를 구분하지 않는다.
pub fn glob(pattern: &str, path: &str) -> bool {
    let target = if pattern.contains('/') { path } else { path.rsplit('/').next().unwrap_or(path) };
    let p: Vec<char> = pattern.trim_end_matches('/').to_lowercase().chars().collect();
    let s: Vec<char> = target.to_lowercase().chars().collect();
    let (mut i, mut j, mut star) = (0, 0, None);
    while j < s.len() {
        match p.get(i) {
            Some('*') => {
                star = Some((i, j));
                i += 1;
            }
            Some(c) if *c == '?' || *c == s[j] => {
                i += 1;
                j += 1;
            }
            _ => match star {
                Some((a, b)) => {
                    star = Some((a, b + 1));
                    i = a + 1;
                    j = b + 1;
                }
                None => return false,
            },
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

#[derive(Clone, Debug)]
enum What {
    File,
    Dir,
    Link(Vec<u8>),
}

#[derive(Clone, Debug)]
struct Item {
    /// 압축 파일에 쓸 이름. 정규화했다.
    name: String,
    root: usize,
    /// 원본 핸들 아래의 상대 경로. 비어 있으면 핸들 자신이다.
    rel: Vec<u8>,
    what: What,
    size: u64,
    mode: u32,
    mtime: i64,
}

struct Walk<'a> {
    opts: &'a CreateOpts,
    ctl: &'a Control,
    items: Vec<Item>,
    problems: Vec<Problem>,
    /// 지금 내려와 있는 폴더들의 (장치, inode). 링크를 따라갈 때만 채운다.
    above: Vec<(u64, u64)>,
    linked: HashMap<(u64, u64), u32>,
}

/// 원본들을 훑어 넣을 항목을 정한다. 읽을 수 없는 것은 적고 넘어간다 (FR-ARC-050).
fn walk(feed: &Feed, opts: &CreateOpts, ctl: &Control) -> Result<(Vec<Item>, Vec<Problem>)> {
    let mut w = Walk { opts, ctl, items: Vec::new(), problems: Vec::new(), above: Vec::new(), linked: HashMap::new() };
    let mut used = std::collections::HashSet::new();
    for i in 0..feed.len() {
        ctl.check()?;
        let src = feed.get(i)?;
        let base = normalize(&src.name, opts.normalize);
        // 다른 폴더에서 온 같은 이름
        let mut name = base.clone();
        let mut n = 2;
        while !used.insert(name.to_lowercase()) {
            name = numbered_name(&base, n);
            n += 1;
        }
        match (&src.kind, &src.fd) {
            _ if w.excluded(&name) => {}
            (SourceKind::Handle, Some(fd)) => w.visit(fd, i, Vec::new(), name, 0)?,
            // 고른 것이 링크면 링크로 넣는다 (FR-ARC-049).
            (SourceKind::Link { target, mtime }, _) => w.items.push(Item {
                name,
                root: i,
                rel: Vec::new(),
                size: target.len() as u64,
                what: What::Link(target.clone()),
                mode: 0o120_777,
                mtime: *mtime,
            }),
            (SourceKind::Special, _) => w.problems.push(Problem { name, reason: Reason::SpecialFile }),
            _ => w.unreadable(name),
        }
    }
    Ok((w.items, w.problems))
}

impl Walk<'_> {
    fn unreadable(&mut self, name: String) {
        self.problems.push(Problem { name, reason: Reason::Unreadable });
    }

    fn excluded(&self, name: &str) -> bool {
        let last = name.rsplit('/').next().unwrap_or(name);
        OURS.iter().any(|p| last.starts_with(p)) || self.opts.exclude.iter().any(|p| glob(p, name))
    }

    /// 링크를 따라 이 폴더에 들어가도 되는가.
    fn enter(&mut self, root: &OwnedFd, rel: &[u8], id: (u64, u64)) -> bool {
        if self.above.contains(&id) {
            return false;
        }
        let link = !rel.is_empty()
            && statat(root, rel, AtFlags::SYMLINK_NOFOLLOW)
                .is_ok_and(|s| FileType::from_raw_mode(s.st_mode) == FileType::Symlink);
        if !link {
            return true;
        }
        let n = self.linked.entry(id).or_default();
        *n += 1;
        *n <= MAX_REVISIT
    }

    fn visit(&mut self, root: &OwnedFd, index: usize, rel: Vec<u8>, name: String, depth: usize) -> Result<()> {
        self.ctl.check()?;
        if self.excluded(&name) {
            return Ok(());
        }
        let flags = if self.opts.follow_symlinks { AtFlags::empty() } else { AtFlags::SYMLINK_NOFOLLOW };
        let st = if rel.is_empty() { fstat(root) } else { statat(root, &rel[..], flags) };
        let Ok(st) = st else {
            self.unreadable(name);
            return Ok(());
        };
        let what = match FileType::from_raw_mode(st.st_mode) {
            FileType::RegularFile => What::File,
            FileType::Directory => What::Dir,
            FileType::Symlink => match readlinkat(root, &rel[..], Vec::new()) {
                Ok(t) => What::Link(t.into_bytes()),
                Err(_) => {
                    self.unreadable(name);
                    return Ok(());
                }
            },
            _ => {
                self.problems.push(Problem { name, reason: Reason::SpecialFile });
                return Ok(());
            }
        };
        let is_dir = matches!(what, What::Dir);
        let id = (st.st_dev as u64, st.st_ino);
        if is_dir && self.opts.follow_symlinks && !self.enter(root, &rel, id) {
            self.problems.push(Problem { name, reason: Reason::LinkLoop });
            return Ok(());
        }
        self.items.push(Item {
            name: name.clone(),
            root: index,
            rel: rel.clone(),
            size: if is_dir { 0 } else { st.st_size.max(0) as u64 },
            what,
            mode: st.st_mode as u32,
            mtime: st.st_mtime,
        });
        if !is_dir {
            return Ok(());
        }
        if depth >= MAX_DEPTH {
            self.unreadable(name);
            return Ok(());
        }
        let list = (|| {
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
            let path: &[u8] = if rel.is_empty() { b"." } else { &rel };
            let d = Dir::new(openat(root, path, flags, Mode::empty())?)?;
            let mut v: Vec<Vec<u8>> = Vec::new();
            for e in d {
                let n = e?.file_name().to_bytes().to_vec();
                if n != b"." && n != b".." {
                    v.push(n);
                }
            }
            v.sort();
            Ok::<_, rustix::io::Errno>(v)
        })();
        let Ok(list) = list else {
            self.unreadable(name);
            return Ok(());
        };
        self.above.push(id);
        for n in list {
            let mut r = rel.clone();
            if !r.is_empty() {
                r.push(b'/');
            }
            r.extend(&n);
            let child = normalize(&String::from_utf8_lossy(&n), self.opts.normalize);
            self.visit(root, index, r, format!("{name}/{child}"), depth + 1)?;
        }
        self.above.pop();
        Ok(())
    }
}

/// 원본 파일 읽기. 진행률을 세고 취소를 확인한다.
struct Source {
    file: File,
    ctl: Arc<Control>,
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.ctl.check().map_err(carry)?;
        let n = self.file.read(buf)?;
        self.ctl.bytes.fetch_add(n as u64, Relaxed);
        Ok(n)
    }
}

type Problems = Arc<Mutex<Vec<Problem>>>;

fn note(problems: &Problems, name: &str) {
    let p = Problem { name: name.to_string(), reason: Reason::Unreadable };
    problems.lock().unwrap_or_else(PoisonError::into_inner).push(p);
}

struct Job<'a> {
    feed: &'a Arc<Feed>,
    opts: &'a CreateOpts,
    ctl: &'a Arc<Control>,
    problems: Problems,
    /// 쓰는 도중에 읽지 못하게 된 항목.
    broken: Problems,
}

fn open(feed: &Feed, it: &Item, follow: bool, ctl: &Arc<Control>) -> io::Result<Source> {
    let root = feed.get(it.root).map_err(carry)?;
    let root = root.fd.as_ref().ok_or(io::ErrorKind::NotFound)?;
    let mut file = if it.rel.is_empty() {
        File::from(root.as_fd().try_clone_to_owned()?)
    } else {
        let mut flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
        if !follow {
            flags |= OFlags::NOFOLLOW;
        }
        File::from(openat(root, &it.rel[..], flags, Mode::empty())?)
    };
    // 훑은 뒤에 다른 것으로 바뀌었으면 넣지 않는다.
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // 복제한 핸들은 읽던 위치를 나눠 쓴다.
    file.rewind()?;
    Ok(Source { file, ctl: ctl.clone() })
}

impl Job<'_> {
    fn open(&self, it: &Item) -> io::Result<Source> {
        open(self.feed, it, self.opts.follow_symlinks, self.ctl)
    }

    fn threads(&self) -> usize {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        match self.opts.threads as usize {
            0 => cores,
            n => n.min(256),
        }
    }

    fn stored(&self, name: &str) -> bool {
        self.opts.store_compressed
            && name.rsplit_once('.').is_some_and(|(_, e)| COMPRESSED.contains(&e.to_ascii_lowercase().as_str()))
    }

    fn done(&self, it: &Item) {
        self.ctl.current(&it.name);
        self.ctl.entries.fetch_add(1, Relaxed);
    }
}

/// 압축 파일을 만든다. 결과의 `rejected`에는 넣지 못한 원본이 들어 있다.
pub fn create(feed: Feed, staging: Arc<OwnedFd>, opts: &CreateOpts, ctl: &Arc<Control>) -> Result<Report> {
    let (mut items, mut found) = walk(&feed, opts, ctl)?;
    let feed = Arc::new(feed);
    let part = if opts.format.supports_password() { opts.split_bytes } else { 0 };
    for _ in 0..MAX_RESTART {
        if items.is_empty() {
            return Err(Error::Empty);
        }
        ctl.reset(items.iter().map(|i| i.size).sum(), items.len() as u64);
        ctl.send();
        let job = Job { feed: &feed, opts, ctl, problems: Problems::default(), broken: Problems::default() };
        let out = SplitOut::new(staging.clone(), &opts.file_name, part, ctl.clone());
        let r = match opts.format {
            CreateFormat::Zip => zip(&job, &items, out),
            CreateFormat::SevenZ => sevenz(&job, items.clone(), out),
            _ => tar(&job, &items, out),
        };
        let take = |p: &Problems| std::mem::take(&mut *p.lock().unwrap_or_else(PoisonError::into_inner));
        let broken = take(&job.broken);
        if broken.is_empty() {
            let (files, entries) = r?;
            if entries == 0 {
                return Err(Error::Empty);
            }
            found.extend(take(&job.problems));
            return Ok(Report { entries, bytes: ctl.bytes.load(Relaxed), rejected: found, files, ..Report::default() });
        }
        // 이 형식들은 쓴 것을 무를 수 없다. 잘린 내용이나 0으로 채운 내용을 남기지 않고, 그 항목을 뺀 채
        // 다시 만든다 (FR-ARC-050).
        ctl.check()?;
        wipe(&staging, &opts.file_name)?;
        items.retain(|i| !broken.iter().any(|b| b.name == i.name));
        found.extend(broken);
    }
    // 원본이 계속 바뀐다.
    Err(Error::Broken)
}

fn zip(job: &Job<'_>, items: &[Item], out: SplitOut) -> Result<(Vec<String>, u64)> {
    let level = match job.opts.preset {
        Preset::Store => 0,
        Preset::Fast => 1,
        Preset::Normal => 6,
        Preset::Max => 9,
    };
    let mut z = ZipWriter::new(out, job.opts.password.clone(), job.threads(), job.opts.utc_offset);
    for it in items {
        let dir = matches!(it.what, What::Dir);
        let name = if dir { format!("{}/", it.name) } else { it.name.clone() };
        if name.len() > u16::MAX as usize {
            note(&job.problems, &it.name);
            continue;
        }
        let item = ZipItem {
            name: &name,
            mode: it.mode,
            mtime: it.mtime,
            size: it.size,
            is_dir: dir,
            level: if job.stored(&it.name) || !matches!(it.what, What::File) { 0 } else { level },
        };
        let r = match &it.what {
            What::Dir => z.add(&item, &mut io::empty())?,
            What::Link(t) => z.add(&item, &mut Cursor::new(t))?,
            What::File => match job.open(it) {
                Ok(mut f) => z.add(&item, &mut f)?,
                Err(e) => Err(e.into()),
            },
        };
        match r {
            Ok(_) => job.done(it),
            Err(_) => note(&job.problems, &it.name),
        }
    }
    let (out, n) = z.finish()?;
    Ok((out.finish()?, n))
}

/// 7z 블록에 이어서 넣는 원본. 차례가 왔을 때 열어 핸들을 많이 잡지 않는다.
struct Lazy {
    feed: Arc<Feed>,
    item: Item,
    follow: bool,
    ctl: Arc<Control>,
    broken: Problems,
    src: Option<Box<dyn Read>>,
}

impl Read for Lazy {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.src.is_none() {
            self.ctl.current(&self.item.name);
            self.src = Some(match &self.item.what {
                What::Link(t) => Box::new(Cursor::new(t.clone())),
                _ => match open(&self.feed, &self.item, self.follow, &self.ctl) {
                    Ok(f) => Box::new(f),
                    Err(e) => return Err(self.give_up(e)),
                },
            });
        }
        let Some(src) = &mut self.src else { return Ok(0) };
        match src.read(buf) {
            Ok(0) if !buf.is_empty() => {
                self.ctl.entries.fetch_add(1, Relaxed);
                // 다시 불려도 끝이다. 핸들은 바로 닫는다.
                self.src = Some(Box::new(io::empty()));
                Ok(0)
            }
            Err(e) if e.kind() != io::ErrorKind::Interrupted => Err(self.give_up(e)),
            r => r,
        }
    }
}

impl Lazy {
    fn give_up(&self, e: io::Error) -> io::Error {
        broken(&self.broken, &self.item.name, e)
    }
}

/// 이미 머리를 썼거나 블록에 이어 넣던 항목을 못 읽게 됐다. 적어 두고 만들기를 멈춘다.
fn broken(list: &Problems, name: &str, e: io::Error) -> io::Error {
    match Error::from(e) {
        e @ (Error::Cancelled | Error::Broken) => carry(e),
        _ => {
            note(list, name);
            carry(Error::Broken)
        }
    }
}

fn sevenz(job: &Job<'_>, items: Vec<Item>, out: SplitOut) -> Result<(Vec<String>, u64)> {
    let (level, solid) = match job.opts.preset {
        Preset::Store => (0, false),
        Preset::Fast => (1, false),
        Preset::Normal => (5, job.opts.solid),
        Preset::Max => (9, job.opts.solid),
    };
    let threads = job.threads() as u32;
    let methods = |copy: bool| -> Vec<EncoderConfiguration> {
        let mut m = Vec::new();
        if let Some(p) = &job.opts.password {
            m.push(AesEncoderOptions::new(Password::from(p.expose())).into());
        }
        m.push(if copy {
            EncoderConfiguration::new(EncoderMethod::COPY)
        } else {
            // 조각이 클수록 잘 줄지만 스레드마다 그만큼 메모리를 쓴다.
            Lzma2Options::from_level_mt(level, threads, 32 << 20).into()
        });
        m
    };
    let mut w = ArchiveWriter::new(BufWriter::with_capacity(256 << 10, out)).map_err(sevenz::error)?;
    w.set_encrypt_header(job.opts.password.is_some() && job.opts.encrypt_names);
    let mut packed: Vec<(ArchiveEntry, Lazy)> = Vec::new();
    let mut plain: Vec<(ArchiveEntry, Lazy)> = Vec::new();
    let mut count = 0;
    for it in items {
        let dir = matches!(it.what, What::Dir);
        let mut e = if dir { ArchiveEntry::new_directory(&it.name) } else { ArchiveEntry::new_file(&it.name) };
        if let Some(t) = u64::try_from(it.mtime + 11_644_473_600).ok().and_then(|t| t.checked_mul(10_000_000)) {
            e.has_last_modified_date = true;
            e.last_modified_date = t.into();
        }
        e.has_windows_attributes = true;
        e.windows_attributes = it.mode << 16 | 0x8000 | if dir { 0x10 } else { 0x20 };
        let empty = !dir && it.size == 0;
        if !dir && matches!(it.what, What::File) && job.open(&it).is_err() {
            note(&job.problems, &it.name);
            continue;
        }
        count += 1;
        if dir || empty {
            job.done(&it);
            w.push_archive_entry(e, None::<io::Empty>).map_err(sevenz::error)?;
            continue;
        }
        let copy = level == 0 || job.stored(&it.name);
        let lazy = Lazy {
            feed: job.feed.clone(),
            item: it,
            follow: job.opts.follow_symlinks,
            ctl: job.ctl.clone(),
            broken: job.broken.clone(),
            src: None,
        };
        if copy { plain.push((e, lazy)) } else { packed.push((e, lazy)) }
    }
    if !packed.is_empty() {
        w.set_content_methods(methods(false));
        if solid {
            let (e, r): (Vec<_>, Vec<_>) = packed.into_iter().map(|(e, r)| (e, r.into())).unzip();
            w.push_archive_entries(e, r).map_err(sevenz::error)?;
        } else {
            for (e, r) in packed {
                w.push_archive_entry(e, Some(r)).map_err(sevenz::error)?;
            }
        }
    }
    if !plain.is_empty() {
        w.set_content_methods(methods(true));
        for (e, r) in plain {
            w.push_archive_entry(e, Some(r)).map_err(sevenz::error)?;
        }
    }
    let out = w.finish()?.into_inner().map_err(|e| Error::from(e.into_error()))?;
    Ok((out.finish_all()?, count))
}

/// 압축기를 끝내고 출력을 돌려준다.
enum TarOut {
    Plain(BufWriter<SplitOut>),
    Gz(flate2::write::GzEncoder<SplitOut>),
    Bz(bzip2::write::BzEncoder<SplitOut>),
    Xz(Box<lzma_rust2::XzWriterMt<SplitOut>>),
    Zst(zstd::stream::write::Encoder<'static, SplitOut>),
    Lz4(lz4::Encoder<SplitOut>),
}

impl TarOut {
    fn new(job: &Job<'_>, out: SplitOut) -> Result<Self> {
        let pick = |fast, normal, max| match job.opts.preset {
            Preset::Store | Preset::Fast => fast,
            Preset::Normal => normal,
            Preset::Max => max,
        };
        let threads = job.threads() as u32;
        // `store`는 형식과 무관하게 압축하지 않은 tar다 (§8.5).
        Ok(match job.opts.format {
            _ if job.opts.preset == Preset::Store => Self::Plain(BufWriter::with_capacity(256 << 10, out)),
            CreateFormat::TarGz => {
                Self::Gz(flate2::write::GzEncoder::new(out, flate2::Compression::new(pick(1, 6, 9))))
            }
            CreateFormat::TarBz2 => Self::Bz(bzip2::write::BzEncoder::new(out, bzip2::Compression::new(pick(1, 9, 9)))),
            CreateFormat::TarXz => {
                let mut o = lzma_rust2::XzOptions::with_preset(pick(1, 6, 9));
                o.set_block_size(NonZeroU64::new((o.lzma_options.dict_size as u64 * 3).max(4 << 20)));
                Self::Xz(Box::new(lzma_rust2::XzWriterMt::new(out, o, threads)?))
            }
            CreateFormat::TarZst => {
                let mut e = zstd::stream::write::Encoder::new(out, pick(3, 9, 19) as i32)?;
                e.include_checksum(true)?;
                e.multithread(threads)?;
                Self::Zst(e)
            }
            CreateFormat::TarLz4 => Self::Lz4(
                lz4::EncoderBuilder::new()
                    .level(pick(0, 0, 9))
                    .checksum(lz4::ContentChecksum::ChecksumEnabled)
                    .build(out)?,
            ),
            _ => Self::Plain(BufWriter::with_capacity(256 << 10, out)),
        })
    }

    fn finish(self) -> Result<SplitOut> {
        Ok(match self {
            Self::Plain(w) => w.into_inner().map_err(|e| Error::from(e.into_error()))?,
            Self::Gz(w) => w.finish()?,
            Self::Bz(w) => w.finish()?,
            Self::Xz(w) => w.finish()?,
            Self::Zst(w) => w.finish()?,
            Self::Lz4(w) => {
                let (o, r) = w.finish();
                r?;
                o
            }
        })
    }
}

impl Write for TarOut {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(w) => w.write(buf),
            Self::Gz(w) => w.write(buf),
            Self::Bz(w) => w.write(buf),
            Self::Xz(w) => w.write(buf),
            Self::Zst(w) => w.write(buf),
            Self::Lz4(w) => w.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// tar는 머리에 적은 크기만큼 정확히 써야 한다. 그새 줄어든 파일은 넣을 수 없다.
struct Exact<'a> {
    src: Source,
    left: u64,
    broken: &'a Problems,
    name: &'a str,
}

impl Read for Exact<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let want = (buf.len() as u64).min(self.left) as usize;
        if want == 0 {
            return Ok(0);
        }
        match self.src.read(&mut buf[..want]) {
            Ok(0) => Err(broken(self.broken, self.name, io::ErrorKind::UnexpectedEof.into())),
            Ok(n) => {
                self.left -= n as u64;
                Ok(n)
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Err(e),
            Err(e) => Err(broken(self.broken, self.name, e)),
        }
    }
}

fn tar(job: &Job<'_>, items: &[Item], out: SplitOut) -> Result<(Vec<String>, u64)> {
    let mut b = tar::Builder::new(TarOut::new(job, out)?);
    let mut count = 0;
    for it in items {
        let dir = matches!(it.what, What::Dir);
        let name = if dir { format!("{}/", it.name) } else { it.name.clone() };
        let src = match it.what {
            What::File => match job.open(it) {
                Ok(f) => Some(f),
                Err(_) => {
                    note(&job.problems, &it.name);
                    continue;
                }
            },
            _ => None,
        };
        // 이름이 UTF-8임을 선언한다. 옛 도구를 위해 기본 머리에도 같은 이름이 들어간다.
        if !name.is_ascii() {
            b.append_pax_extensions([("path", name.as_bytes())])?;
        }
        let mut h = tar::Header::new_gnu();
        h.set_mode(it.mode & 0o777);
        h.set_mtime(it.mtime.max(0) as u64);
        h.set_uid(0);
        h.set_gid(0);
        h.set_size(0);
        match (&it.what, src) {
            (What::Link(t), _) => {
                h.set_entry_type(tar::EntryType::Symlink);
                b.append_link(&mut h, &name, std::ffi::OsStr::from_bytes(t))?;
            }
            (What::File, Some(src)) => {
                let size = src.file.metadata()?.len();
                h.set_size(size);
                h.set_entry_type(tar::EntryType::Regular);
                let r = Exact { src, left: size, broken: &job.broken, name: &it.name };
                b.append_data(&mut h, &name, r)?;
            }
            _ => {
                h.set_entry_type(tar::EntryType::Directory);
                b.append_data(&mut h, &name, io::empty())?;
            }
        }
        count += 1;
        job.done(it);
    }
    Ok((b.into_inner()?.finish()?.finish()?, count))
}

#[cfg(test)]
mod tests {
    use super::glob;

    #[test]
    fn fr_arc_029_exclude_patterns() {
        assert!(glob(".DS_Store", "a/b/.DS_Store"));
        assert!(glob("*.tmp", "a/x.TMP"));
        assert!(glob("a/*/c", "a/b/c"));
        assert!(glob("~$*", "~$문서.docx"));
        assert!(glob("?.txt", "가.txt"));
        assert!(!glob("*.tmp", "a.tmpx"));
        assert!(!glob("DS_Store", ".DS_Store"));
        assert!(glob("node_modules", "p/node_modules"));
    }
}
