//! 해제: 스테이징 폴더 핸들 아래에만 쓴다 (FR-ARC-063, 071, 073, 076).
//!
//! 순서는 폴더·일반 파일 → 하드 링크 → 심볼릭 링크 → 폴더 시각이다. 심볼릭 링크를 마지막에 만들기 때문에
//! 파일을 쓰는 동안 경로 중간에 링크가 있을 수 없고, 그래도 여는 곳마다 `O_NOFOLLOW`를 준다.

use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use x_ipc::archive::{Limits, NameRules, Normalize, Problem, Question, Reason, Report};

use crate::entry::{Error, Kind, RawEntry, Result};
use crate::formats::{Backend, Sink};
use crate::input::Control;
use crate::names::Codec;
use crate::policy::{self, Item};
use crate::sys::{self, Handle};

/// 심볼릭 링크 대상의 최대 길이.
const MAX_LINK: usize = 4096;

pub struct Options {
    pub codec: Codec,
    pub normalize: Normalize,
    pub rules: NameRules,
    pub limits: Limits,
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
    file: Option<File>,
    link: Option<Vec<u8>>,
    /// 심볼릭 링크 대상. 형식이 내용으로 저장하면 읽을 때 채운다.
    links: HashMap<usize, Vec<u8>>,
    /// 원래 경로 → 실제로 쓴 경로. 하드 링크의 대상을 찾는 데 쓴다.
    paths: HashMap<String, Vec<String>>,
    report: Report,
}

pub fn reason(e: &Error) -> Reason {
    match e {
        Error::Checksum => Reason::Checksum,
        Error::Unsupported(_) | Error::Memory(_) => Reason::Unsupported,
        _ => Reason::Unreadable,
    }
}

/// 권한: 소유자는 언제나 읽고 쓸 수 있고, 그룹·기타의 쓰기와 setuid·setgid·sticky는 뺀다 (FR-ARC-017, 076).
fn file_mode(mode: Option<u32>) -> u32 {
    let m = mode.filter(|m| m & 0o777 != 0).unwrap_or(0o644);
    m & 0o755 | 0o600
}

impl Extractor<'_> {
    /// 폴더를 만들며 내려가 핸들을 돌려준다.
    fn dir(&mut self, root: &Handle, parts: &[String]) -> Result<Handle> {
        if let Some((p, fd)) = &self.parent
            && p == parts
        {
            return Ok(fd.try_clone()?);
        }
        let mut at = root.try_clone()?;
        for p in parts {
            at = sys::make_dir(&at, p)?;
        }
        self.parent = Some((parts.to_vec(), at.try_clone()?));
        Ok(at)
    }

    fn split<'p>(&mut self, root: &Handle, parts: &'p [String]) -> Result<(Handle, &'p str)> {
        let (last, dir) = parts.split_last().ok_or_else(|| Error::corrupt("empty path"))?;
        Ok((self.dir(root, dir)?, last))
    }

    fn reject(&mut self, i: usize, reason: Reason) {
        self.report.rejected.push(Problem { name: self.items[i].shown.clone(), reason });
    }

    fn created(&mut self, i: usize) {
        self.report.entries += 1;
        self.ctl.entries.fetch_add(1, Relaxed);
        let it = &self.items[i];
        if it.renamed && self.root.is_some() {
            self.report.renamed.push((it.shown.clone(), it.path()));
        }
    }

    fn limit(&mut self) -> Result<()> {
        let l = &self.opts.limits;
        let ratio = self.written > l.ratio_min_bytes && self.written / self.opts.archive_bytes.max(1) >= l.ratio;
        if self.accepted || !(ratio || self.written > l.size_bytes) {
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
            let Some(from) = self.paths.get(&policy::fold(&t.parts, self.opts.rules.case_sensitive)).cloned() else {
                self.reject(i, Reason::Unreadable);
                continue;
            };
            let Some(root) = self.root else {
                self.created(i);
                continue;
            };
            let items = self.items;
            let (from_dir, from_name) = self.split(root, &from)?;
            let (dir, name) = self.split(root, &items[i].parts)?;
            match sys::hard_link(&from_dir, from_name, &dir, name) {
                Ok(()) => self.created(i),
                Err(e) if e.kind() == ErrorKind::StorageFull => return Err(Error::NoSpace),
                Err(_) => self.reject(i, Reason::Unreadable),
            }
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
            let (dir, name) = self.split(root, &items[i].parts)?;
            match sys::symlink(&target.replace('\\', "/"), &dir, name) {
                Ok(()) => self.created(i),
                Err(e) if e.kind() == ErrorKind::StorageFull => return Err(Error::NoSpace),
                Err(e) if e.kind() == ErrorKind::Unsupported => self.reject(i, Reason::SpecialFile),
                Err(_) => self.reject(i, Reason::Unreadable),
            }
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
            let d = self.dir(root, &items[i].parts)?;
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
        self.link = None;
        self.file = None;
        if let Kind::Symlink(_) = self.entries[i].kind {
            self.link = Some(Vec::new());
            return Ok(());
        }
        let Some(root) = self.root else { return Ok(()) };
        let items = self.items;
        let (dir, name) = self.split(root, &items[i].parts)?;
        self.file = Some(sys::create_new(&dir, name, 0o600)?);
        Ok(())
    }

    fn data(&mut self, buf: &[u8]) -> Result<()> {
        if let Some(l) = &mut self.link {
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
            if let Some(f) = &mut self.file {
                f.write_all(part)?;
            }
            self.ctl.bytes.fetch_add(part.len() as u64, Relaxed);
        }
        Ok(())
    }

    fn end(&mut self, i: usize, error: Option<Error>) -> Result<()> {
        let file = self.file.take();
        if let Some(e) = error {
            drop(file);
            if let Some(root) = self.root
                && self.link.is_none()
            {
                let items = self.items;
                let (dir, name) = self.split(root, &items[i].parts)?;
                sys::remove_file(&dir, name)?;
            }
            self.link = None;
            self.reject(i, reason(&e));
            return Ok(());
        }
        if let Some(l) = self.link.take() {
            self.links.insert(i, l);
            return Ok(());
        }
        if let Some(f) = file {
            sys::set_mode(&f, file_mode(self.entries[i].mode))?;
            if let Some(t) = self.entries[i].mtime {
                let _ = sys::set_time(&f, t);
            }
        }
        let items = self.items;
        if let Ok(p) = policy::safe_path(&items[i].shown, self.opts.normalize, self.opts.rules) {
            self.paths.insert(policy::fold(&p.parts, self.opts.rules.case_sensitive), items[i].parts.clone());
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
        file: None,
        link: None,
        links: HashMap::new(),
        paths: HashMap::new(),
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
