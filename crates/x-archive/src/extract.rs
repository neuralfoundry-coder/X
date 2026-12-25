//! 해제: 스테이징 폴더 핸들 아래에만 쓴다 (FR-ARC-063, 071, 073, 076).
//!
//! 순서는 폴더·일반 파일 → 하드 링크 → 심볼릭 링크 → 폴더 시각이다. 심볼릭 링크를 마지막에 만들기 때문에
//! 파일을 쓰는 동안 경로 중간에 링크가 있을 수 없고, 그래도 여는 곳마다 `O_NOFOLLOW`를 준다.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use x_ipc::archive::{Collision, Limits, NameRules, Normalize, Problem, Question, Reason, Report};

use crate::entry::{Error, Kind, RawEntry, Result};
use crate::formats::{Backend, Sink};
use crate::input::Control;
use crate::names::Codec;
use crate::policy::{self, Item};
use crate::sys::{self, FileId, Handle};

/// 심볼릭 링크 대상의 최대 길이.
const MAX_LINK: usize = 4096;

pub struct Options {
    pub codec: Codec,
    pub normalize: Normalize,
    pub rules: NameRules,
    pub limits: Limits,
    /// 만들려는 이름을 파일 시스템이 이미 있는 이름과 같다고 볼 때.
    pub collision: Collision,
    /// 압축 파일의 크기. 비율 한도에 쓴다.
    pub archive_bytes: u64,
}

/// 한도를 넘었을 때 계속할지 묻는다.
pub type Ask<'a> = &'a mut dyn FnMut(Question) -> Result<bool>;

struct Extractor<'a> {
    /// 없으면 검사만 한다 (FR-ARC-018).
    root: Option<&'a Handle>,
    entries: &'a [RawEntry],
    items: &'a [Item],
    opts: &'a Options,
    ctl: Arc<Control>,
    ask: Ask<'a>,
    accepted: bool,
    written: u64,
    /// 마지막으로 연 상위 폴더. 같은 폴더의 파일이 이어질 때 다시 열지 않는다.
    parent: Option<(Vec<String>, Handle)>,
    out: Out,
    /// 심볼릭 링크 대상. 형식이 내용으로 저장하면 읽을 때 채운다.
    links: HashMap<usize, Vec<u8>>,
    /// 원래 경로 → 항목. 하드 링크의 대상을 찾는 데 쓴다.
    paths: HashMap<String, usize>,
    /// 항목 → 실제로 만든 상대 경로. 계획한 이름과 다른 것만 있다.
    actual: HashMap<usize, Vec<String>>,
    /// 폴더 경로 → 바꾼 이름. 파일 시스템이 먼저 만든 파일과 같은 이름으로 본 폴더다.
    aliases: HashMap<Vec<String>, String>,
    /// 만든 파일의 정체 → 항목. 덮어쓰기 정책에서 앞의 것을 찾는 데 쓴다.
    inodes: HashMap<FileId, usize>,
    report: Report,
}

/// 지금 받는 항목의 내용을 둘 곳.
enum Out {
    /// 검사만 한다.
    Check,
    File(File),
    Link(Vec<u8>),
    /// 이미 있는 이름이라 건너뛴다.
    Skip,
    /// 만들 수 없다.
    Refuse(Reason),
}

/// 이름 하나를 만든 결과.
enum Made<T> {
    Yes(T),
    Skipped,
    Refused(Reason),
}

pub fn reason(e: &Error) -> Reason {
    match e {
        Error::Checksum => Reason::Checksum,
        Error::Unsupported(_) | Error::Memory(_) => Reason::Unsupported,
        _ => Reason::Unreadable,
    }
}

/// 압축 폭탄 한도를 넘었는가 (FR-ARC-074).
pub fn over(l: &Limits, archive_bytes: u64, written: u64) -> bool {
    let ratio = written > l.ratio_min_bytes && written / archive_bytes.max(1) >= l.ratio;
    ratio || written > l.size_bytes
}

/// 권한: 소유자는 언제나 읽고 쓸 수 있고, 그룹·기타의 쓰기와 setuid·setgid·sticky는 뺀다 (FR-ARC-017, 076).
fn file_mode(mode: Option<u32>) -> u32 {
    let m = mode.filter(|m| m & 0o777 != 0).unwrap_or(0o644);
    m & 0o755 | 0o600
}

impl Extractor<'_> {
    /// 폴더를 만들며 내려가 핸들을 돌려준다.
    fn dir(&mut self, root: &Handle, parts: &[String]) -> io::Result<Handle> {
        if let Some((p, fd)) = &self.parent
            && p == parts
        {
            return fd.try_clone();
        }
        let mut at = root.try_clone()?;
        for (i, p) in parts.iter().enumerate() {
            let name = self.aliases.get(&parts[..=i]).unwrap_or(p).clone();
            at = match sys::make_dir(&at, &name) {
                // 파일 시스템이 같은 이름으로 보는 파일이 먼저 있다. 폴더 이름에 번호를 붙인다.
                Err(e) if sys::not_a_dir(&e) => {
                    let (next, fd) = self.free_dir(&at, p)?;
                    self.aliases.insert(parts[..=i].to_vec(), next);
                    fd
                }
                r => r?,
            };
        }
        self.parent = Some((parts.to_vec(), at.try_clone()?));
        Ok(at)
    }

    fn free_dir(&self, at: &Handle, name: &str) -> io::Result<(String, Handle)> {
        for n in 2..100_000 {
            let next = policy::numbered(name, n, self.opts.rules);
            match sys::create_dir(at, &next) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                r => return r.map(|fd| (next, fd)),
            }
        }
        Err(ErrorKind::AlreadyExists.into())
    }

    fn split<'p>(&mut self, root: &Handle, parts: &'p [String]) -> io::Result<(Handle, &'p str)> {
        let (last, dir) = parts.split_last().ok_or(ErrorKind::InvalidData)?;
        Ok((self.dir(root, dir)?, last))
    }

    /// 폴더의 실제 경로.
    fn real_dir(&self, parts: &[String]) -> Vec<String> {
        (0..parts.len()).map(|i| self.aliases.get(&parts[..=i]).unwrap_or(&parts[i]).clone()).collect()
    }

    /// 항목이 실제로 있는 경로. 폴더 부분은 계획한 이름 그대로다([`Self::dir`]가 바꾼 이름을 찾는다).
    fn at(&self, i: usize) -> Vec<String> {
        self.actual.get(&i).unwrap_or(&self.items[i].parts).clone()
    }

    /// 항목 `i`를 만든다. 무엇이 같은 이름인지는 파일 시스템만 안다. 우리가 다르다고 본 이름이 겹치면
    /// 만들기가 `EEXIST`로 실패하고, 그때 충돌 정책을 적용한다 (FR-ARC-015).
    fn make<T>(
        &mut self,
        root: &Handle,
        i: usize,
        create: &mut dyn FnMut(&Handle, &str) -> io::Result<T>,
    ) -> Result<Made<T>> {
        let items = self.items;
        let (dir, name) = match self.split(root, &items[i].parts) {
            Ok(x) => x,
            Err(e) if sys::bad_name(&e) => return Ok(Made::Refused(Reason::NameInvalid)),
            Err(e) => return Err(e.into()),
        };
        match create(&dir, name) {
            Ok(v) => return Ok(Made::Yes(v)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) if sys::bad_name(&e) => return Ok(Made::Refused(Reason::NameInvalid)),
            Err(e) => return Err(e.into()),
        }
        match self.opts.collision {
            Collision::Skip => return Ok(Made::Skipped),
            Collision::Overwrite => {
                let before = sys::stat(&dir, name.as_bytes(), false)?;
                if before.kind == sys::Kind::File {
                    sys::remove_file(&dir, name)?;
                    if let Some(old) = self.inodes.remove(&before.id) {
                        self.report.entries -= 1;
                        self.report.skipped.push(items[old].shown.clone());
                        self.paths.retain(|_, p| *p != old);
                    }
                    return Ok(Made::Yes(create(&dir, name)?));
                }
            }
            Collision::Rename => {}
        }
        for n in 2..100_000 {
            let next = policy::numbered(name, n, self.opts.rules);
            match create(&dir, &next) {
                Ok(v) => {
                    let mut p = items[i].parts.clone();
                    p.pop();
                    p.push(next);
                    self.actual.insert(i, p);
                    return Ok(Made::Yes(v));
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(io::Error::from(ErrorKind::AlreadyExists).into())
    }

    fn reject(&mut self, i: usize, reason: Reason) {
        self.report.rejected.push(Problem { name: self.items[i].shown.clone(), reason });
    }

    fn created(&mut self, i: usize) {
        self.report.entries += 1;
        self.ctl.entries.fetch_add(1, Relaxed);
        if self.root.is_none() {
            return;
        }
        let it = &self.items[i];
        let planned = self.at(i);
        let (last, dir) = planned.split_last().map_or(("", &[][..]), |(l, d)| (l.as_str(), d));
        let mut real = self.real_dir(dir);
        // 폴더 항목은 자신의 이름도 바뀌었을 수 있다.
        real.push(self.aliases.get(&planned).map_or(last, String::as_str).to_string());
        if it.renamed || real != it.parts {
            self.report.renamed.push((it.shown.clone(), real.join("/")));
        }
    }

    fn limit(&mut self) -> Result<()> {
        let l = &self.opts.limits;
        if self.accepted || !over(l, self.opts.archive_bytes, self.written) {
            return Ok(());
        }
        let q = Question::Limit {
            archive_bytes: self.opts.archive_bytes,
            written: self.written,
            entries: self.ctl.entries.load(Relaxed),
        };
        if !(self.ask)(q)? {
            return Err(Error::Limit);
        }
        self.accepted = true;
        Ok(())
    }

    fn text(&self, i: usize, raw: &[u8]) -> String {
        let s = if self.entries[i].utf8 {
            String::from_utf8_lossy(raw).into_owned()
        } else {
            self.opts.codec.decode(raw).into_owned()
        };
        policy::normalize(&s, self.opts.normalize)
    }

    fn hardlinks(&mut self) -> Result<()> {
        for i in 0..self.items.len() {
            let Kind::Hardlink(target) = &self.entries[i].kind else { continue };
            if !self.items[i].wanted() {
                continue;
            }
            self.ctl.check()?;
            let target = self.text(i, target);
            let Ok(t) = policy::safe_path(&target, self.opts.normalize, self.opts.rules) else {
                self.reject(i, Reason::LinkEscape);
                continue;
            };
            let Some(from) = self.paths.get(&policy::fold(&t.parts, self.opts.rules.case_sensitive)).copied() else {
                self.reject(i, Reason::Unreadable);
                continue;
            };
            let Some(root) = self.root else {
                self.created(i);
                continue;
            };
            let from = self.at(from);
            let (from_dir, from_name) = self.split(root, &from)?;
            let made = self.make(root, i, &mut |dir, name| sys::hard_link(&from_dir, from_name, dir, name));
            self.linked(i, made)?;
        }
        Ok(())
    }

    fn symlinks(&mut self) -> Result<()> {
        for i in 0..self.items.len() {
            if !self.items[i].wanted() {
                continue;
            }
            let raw = match &self.entries[i].kind {
                Kind::Symlink(Some(t)) => t.clone(),
                // 읽지 못한 것은 이미 결과에 적혔다.
                Kind::Symlink(None) => match self.links.remove(&i) {
                    Some(t) => t,
                    None => continue,
                },
                _ => continue,
            };
            self.ctl.check()?;
            let target = self.text(i, &raw);
            let items = self.items;
            if !policy::link_ok(&items[i].parts, &target) {
                self.reject(i, Reason::LinkEscape);
                continue;
            }
            let Some(root) = self.root else {
                self.created(i);
                continue;
            };
            let target = target.replace('\\', "/");
            let made = self.make(root, i, &mut |dir, name| sys::symlink(&target, dir, name));
            self.linked(i, made)?;
        }
        Ok(())
    }

    /// 링크를 만든 결과를 적는다.
    fn linked(&mut self, i: usize, made: Result<Made<()>>) -> Result<()> {
        match made {
            Ok(Made::Yes(())) => self.created(i),
            Ok(Made::Skipped) => self.report.skipped.push(self.items[i].shown.clone()),
            Ok(Made::Refused(r)) => self.reject(i, r),
            // 링크를 만들 권한이 없는 OS (Windows).
            Err(Error::Unsupported(_)) => self.reject(i, Reason::SpecialFile),
            Err(e) if e.fatal() => return Err(e),
            Err(_) => self.reject(i, Reason::Unreadable),
        }
        Ok(())
    }

    fn dirs(&mut self, finish: bool) -> Result<()> {
        let mut order: Vec<usize> =
            (0..self.items.len()).filter(|i| self.entries[*i].kind == Kind::Dir && self.items[*i].wanted()).collect();
        if finish {
            // 깊은 폴더부터 시각을 맞춰야 상위의 시각이 다시 바뀌지 않는다.
            order.sort_by_key(|i| std::cmp::Reverse(self.items[*i].parts.len()));
        }
        for i in order {
            let items = self.items;
            let Some(root) = self.root else {
                if !finish {
                    self.created(i);
                }
                continue;
            };
            self.ctl.check()?;
            let d = match self.dir(root, &items[i].parts) {
                Ok(d) => d,
                Err(e) if sys::bad_name(&e) => {
                    if !finish {
                        self.reject(i, Reason::NameInvalid);
                    }
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            if !finish {
                self.created(i);
                continue;
            }
            if let Some(m) = self.entries[i].mode {
                let _ = sys::set_mode(&d, m & 0o755 | 0o700);
            }
            if let Some(t) = self.entries[i].mtime {
                let _ = sys::set_time(&d, t);
            }
        }
        Ok(())
    }
}

impl Sink for Extractor<'_> {
    fn begin(&mut self, i: usize) -> Result<()> {
        self.ctl.check()?;
        self.ctl.current(&self.items[i].path());
        self.out = Out::Check;
        if let Kind::Symlink(_) = self.entries[i].kind {
            self.out = Out::Link(Vec::new());
            return Ok(());
        }
        let Some(root) = self.root else { return Ok(()) };
        self.out = match self.make(root, i, &mut |d, n| sys::create_new(d, n, 0o600))? {
            Made::Yes(f) => Out::File(f),
            Made::Skipped => Out::Skip,
            Made::Refused(r) => Out::Refuse(r),
        };
        Ok(())
    }

    fn data(&mut self, buf: &[u8]) -> Result<()> {
        if let Out::Link(l) = &mut self.out {
            if l.len() + buf.len() > MAX_LINK {
                return Err(Error::corrupt("link target"));
            }
            l.extend(buf);
            return Ok(());
        }
        // 한 번에 오래 쓰지 않아야 정지 요청이 바로 먹는다 (FR-ARC-061).
        for part in buf.chunks(256 << 10) {
            self.ctl.check()?;
            self.written += part.len() as u64;
            self.limit()?;
            if let Out::File(f) = &mut self.out {
                f.write_all(part)?;
            }
            self.ctl.bytes.fetch_add(part.len() as u64, Relaxed);
        }
        Ok(())
    }

    fn end(&mut self, i: usize, error: Option<Error>) -> Result<()> {
        let out = std::mem::replace(&mut self.out, Out::Check);
        if let Some(e) = error {
            if let (Some(root), Out::File(f)) = (self.root, out) {
                drop(f);
                let at = self.at(i);
                let (dir, name) = self.split(root, &at)?;
                sys::remove_file(&dir, name)?;
                self.actual.remove(&i);
            }
            self.reject(i, reason(&e));
            return Ok(());
        }
        match out {
            Out::Link(l) => {
                self.links.insert(i, l);
                return Ok(());
            }
            Out::Skip => {
                self.report.skipped.push(self.items[i].shown.clone());
                return Ok(());
            }
            Out::Refuse(r) => {
                self.reject(i, r);
                return Ok(());
            }
            Out::File(f) => {
                sys::set_mode(&f, file_mode(self.entries[i].mode))?;
                if let Some(t) = self.entries[i].mtime {
                    let _ = sys::set_time(&f, t);
                }
                if self.opts.collision == Collision::Overwrite {
                    self.inodes.insert(FileId::held(&f)?, i);
                }
            }
            Out::Check => {}
        }
        let items = self.items;
        if let Ok(p) = policy::safe_path(&items[i].shown, self.opts.normalize, self.opts.rules) {
            self.paths.insert(policy::fold(&p.parts, self.opts.rules.case_sensitive), i);
        }
        self.created(i);
        Ok(())
    }
}

/// `items`에서 원하는 항목을 `root` 아래에 쓴다. `root`가 없으면 읽어서 확인만 한다.
pub fn extract(
    backend: &mut dyn Backend,
    entries: &[RawEntry],
    items: &[Item],
    root: Option<&Handle>,
    opts: &Options,
    ctl: &Arc<Control>,
    ask: Ask<'_>,
) -> Result<Report> {
    let mut x = Extractor {
        root,
        entries,
        items,
        opts,
        ctl: ctl.clone(),
        ask,
        accepted: false,
        written: 0,
        parent: None,
        out: Out::Check,
        links: HashMap::new(),
        paths: HashMap::new(),
        actual: HashMap::new(),
        aliases: HashMap::new(),
        inodes: HashMap::new(),
        report: Report::default(),
    };
    for (i, it) in items.iter().enumerate() {
        if let Some(r) = it.rejected {
            x.reject(i, r);
        } else if it.skipped {
            x.report.skipped.push(it.shown.clone());
        } else if it.ignored && policy::is_metadata(&it.parts) {
            x.report.metadata += 1;
        }
    }
    x.dirs(false)?;
    let want = |i: usize| {
        items.get(i).is_some_and(Item::wanted) && matches!(entries[i].kind, Kind::File | Kind::Symlink(None))
    };
    backend.read(&want, &mut x)?;
    x.hardlinks()?;
    x.symlinks()?;
    x.dirs(true)?;
    x.report.bytes = x.written;
    Ok(x.report)
}
