//! 작업 프로세스의 본체. 프로세스 하나가 작업 하나를 한다 (specs/04 §8.1).
//!
//! 메시지는 따로 도는 스레드가 받는다. 정지와 취소는 거기서 바로 처리하고 나머지는 작업 스레드로 넘긴다.

use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;

use x_ipc::archive::*;
use x_ipc::{FrameError, PROTOCOL_VERSION, Receiver, Sender};

use crate::entry::{Error, Kind, RawEntry, Result};
use crate::extract::{Options, extract};
use crate::feed::{self, Feed};
use crate::formats::zip::Zip;
use crate::formats::zipwrite::{Item as ZipItem, ZipWriter};
use crate::formats::{Backend, Guard, Sink, extension_matches, open};
use crate::input::{Control, Input};
use crate::media::{self, Decode};
use crate::names::{self, Codec, Guess};
use crate::output::SplitOut;
use crate::policy::{self, Item};
use crate::preview::preview;

/// 목록 한 묶음의 항목 수 (§7).
const BATCH: usize = 2000;
/// 목록 한 묶음의 글자 수. 이름이 아주 길면 항목 수가 적어도 끊는다.
const BATCH_BYTES: usize = 2 << 20;
/// 분할 조각의 상한. 읽는 동안 모두 열어 둔다.
const MAX_PARTS: u32 = 4000;
/// 화면과 결과에 보일 이름의 길이. 거부한 항목의 이름은 길이에 제한이 없다.
const MAX_SHOWN: usize = 1024;

/// 이 프로세스가 앞으로 접근해도 되는 곳.
pub struct Reach {
    pub write: Vec<PathBuf>,
    pub read: Vec<PathBuf>,
    /// OS의 이미지 해독기를 쓴다. HEIC는 시스템의 비디오 해독 서비스가 있어야 한다.
    pub images: bool,
}

/// 격리에 들어가는 함수. 성공하면 수단의 이름을, 이 OS에 구현이 없으면 `None`을 돌려준다.
pub type Isolate<'a> = &'a dyn Fn(Reach) -> std::result::Result<Option<String>, String>;

struct Worker {
    tx: Sender,
    rx: mpsc::Receiver<ToWorker>,
    ctl: Arc<Control>,
}

/// 핸들이 가리키는 경로. 샌드박스 허용 목록을 만드는 데만 쓴다.
fn path_of(fd: &OwnedFd) -> Option<PathBuf> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::unix::ffi::OsStringExt;
        let p = rustix::fs::getpath(fd).ok()?;
        Some(std::ffi::OsString::from_vec(p.into_bytes()).into())
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        use std::os::fd::AsRawFd;
        std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd())).ok()
    }
}

/// 작업 하나를 끝까지 한다. 연결이 끊기면 조용히 끝난다.
pub fn run(
    tx: Sender,
    mut rx: Receiver,
    isolate: Isolate<'_>,
    image: Decode<'_>,
) -> std::result::Result<(), FrameError> {
    match rx.recv()? {
        ToWorker::Hello { version } if version == PROTOCOL_VERSION => {}
        ToWorker::Hello { version } => return Err(FrameError::Version(version)),
        _ => return Err(FrameError::Malformed),
    }
    tx.send(&FromWorker::Hello { version: PROTOCOL_VERSION })?;
    let ToWorker::Start(job) = rx.recv()? else { return Err(FrameError::Malformed) };
    if job.sources > MAX_PARTS && (job.held || !matches!(job.kind, JobKind::Create(_))) {
        return Err(FrameError::Malformed);
    }
    let mut held = rx.take_fds(if job.held { job.sources as usize } else { 0 } + job.staging as usize)?;
    let staging = if job.staging { held.pop() } else { None };

    // 압축할 때만 원본 폴더를 훑는다. 푸는 작업은 열린 핸들만으로 충분하다.
    let creating = matches!(job.kind, JobKind::Create(_));
    let reach = Reach {
        write: staging.iter().filter_map(path_of).collect(),
        read: if creating { job.reach.clone() } else { Vec::new() },
        images: matches!(job.kind, JobKind::Image),
    };
    match isolate(reach) {
        Ok(sandbox) => tx.send(&FromWorker::Ready { sandbox })?,
        Err(_) => return tx.send(&FromWorker::Failed(Failure::Sandbox)),
    }

    let out = tx.clone();
    let ctl = Control::new(move |p| {
        let _ = out.send(&FromWorker::Progress(p));
    });
    let (mtx, mrx) = mpsc::channel();
    let (stx, srx) = mpsc::channel();
    let c = ctl.clone();
    std::thread::spawn(move || {
        loop {
            match rx.recv() {
                Ok(ToWorker::Pause(on)) => c.pause(on),
                Ok(ToWorker::Cancel) => c.cancel(),
                Ok(ToWorker::Sources(infos)) => match rx.take_fds(feed::handles(&infos)) {
                    // 받을 쪽이 끝났으면 버린다.
                    Ok(fds) => drop(stx.send(feed::pair(infos, fds))),
                    Err(_) => {
                        c.cancel();
                        return;
                    }
                },
                Ok(ToWorker::Close) | Err(_) => {
                    // 창이 닫혔거나 에이전트가 없어졌다. 하던 일을 멈춘다. `mtx`가 버려져 기다리던 쪽도 깨어난다.
                    c.cancel();
                    return;
                }
                Ok(m) => {
                    if mtx.send(m).is_err() {
                        return;
                    }
                }
            }
        }
    });

    let w = Worker { tx: tx.clone(), rx: mrx, ctl };
    let done = match job.kind {
        JobKind::Image => media::decode(held, image).map_err(Stop::Failure),
        JobKind::Gif { fps } => media::gif(held, fps).map_err(Stop::Failure),
        _ => {
            let feed = match job.held {
                true => Feed::held(&job.name, held),
                false => Feed::asking(job.sources as usize, tx.clone(), srx),
            };
            w.job(*job, feed, staging)
        }
    };
    let last = match done {
        Ok(r) => {
            let (early, last) = clip_report(r).split();
            for m in early {
                tx.send(&FromWorker::Partial(Box::new(m)))?;
            }
            FromWorker::Done(Box::new(last))
        }
        // 해제 라이브러리가 오류를 바꿔 버려도 취소는 취소다.
        Err(_) if w.ctl.is_cancelled() => FromWorker::Failed(Failure::Cancelled),
        Err(Stop::Failure(f)) => FromWorker::Failed(f),
        Err(Stop::Error(e)) => FromWorker::Failed(e.into()),
    };
    match tx.send(&last) {
        // 창을 닫아 끝난 작업은 받을 상대가 없다.
        Err(FrameError::Io(_)) => Ok(()),
        r => r,
    }
}

fn shown(s: &str) -> String {
    let mut s = s.to_string();
    clip(&mut s);
    s
}

/// 화면과 결과에 보일 만큼만 남긴다.
fn clip(s: &mut String) {
    if s.len() > MAX_SHOWN {
        let mut cut = MAX_SHOWN;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push('…');
    }
}

fn clip_report(mut r: Report) -> Report {
    r.renamed.iter_mut().for_each(|(a, _)| clip(a));
    r.skipped.iter_mut().for_each(clip);
    r.rejected.iter_mut().for_each(|p| clip(&mut p.name));
    r
}

enum Stop {
    Error(Error),
    Failure(Failure),
}

impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        Stop::Error(e)
    }
}

impl From<FrameError> for Stop {
    fn from(e: FrameError) -> Self {
        // 연결이 끊긴 것만 취소다. 너무 큰 메시지 같은 우리 쪽 잘못을 취소로 숨기지 않는다.
        Stop::Failure(match e {
            FrameError::Closed | FrameError::Io(_) => Failure::Cancelled,
            _ => Failure::Io,
        })
    }
}

/// 열린 압축 파일과 지금의 해석.
struct Opened_ {
    backend: Box<dyn Backend>,
    entries: Vec<RawEntry>,
    codec: Codec,
    guess: Guess,
    /// 사용자가 고르거나 기억해 둔 인코딩인가.
    chosen: bool,
    items: Vec<Item>,
    archive_bytes: u64,
}

/// 받은 암호들과 묻기.
struct Keys<'a> {
    worker: &'a Worker,
    known: Vec<(Secret, Option<u32>)>,
    ask: bool,
    used: Option<u32>,
    given: u32,
}

impl<'a> Keys<'a> {
    fn new(worker: &'a Worker, o: &ReadOpts) -> Self {
        let known = o.passwords.iter().enumerate().map(|(i, p)| (p.clone(), Some(i as u32))).collect();
        Self { worker, known, ask: o.ask_password, used: None, given: o.passwords.len() as u32 }
    }

    /// 맞는 암호를 찾을 때까지 알고 있는 것을 시도하고, 다 틀리면 그 자리에서 묻는다 (FR-ARC-055, 057).
    fn unlock(&mut self, mut test: impl FnMut(&Secret) -> Result<bool>) -> std::result::Result<(), Stop> {
        for at in 0..self.known.len() {
            self.worker.ctl.check()?;
            if test(&self.known[at].0)? {
                self.used = self.used.or(self.known[at].1);
                // 다음 항목도 같은 암호일 때가 많다.
                self.known[..=at].rotate_right(1);
                return Ok(());
            }
        }
        if !self.ask {
            let f = if self.given > 0 { Failure::WrongPassword } else { Failure::PasswordRequired };
            return Err(Stop::Failure(f));
        }
        let mut wrong = false;
        loop {
            self.worker.tx.send(&FromWorker::Question(Question::Password { wrong, tried: self.given }))?;
            match self.worker.answer()? {
                Answer::Password(p) => {
                    if test(&p)? {
                        self.known.insert(0, (p, None));
                        return Ok(());
                    }
                    wrong = true;
                }
                _ => return Err(Stop::Failure(Failure::Cancelled)),
            }
        }
    }
}

impl Worker {
    /// 답을 기다린다. 그사이 온 다른 메시지는 이 상태에서 뜻이 없으므로 버린다.
    fn answer(&self) -> std::result::Result<Answer, Stop> {
        loop {
            match self.rx.recv() {
                Ok(ToWorker::Answer(a)) => return Ok(a),
                Ok(_) => self.ctl.check()?,
                Err(_) => return Err(Stop::Failure(Failure::Cancelled)),
            }
        }
    }

    fn ask_limit(&self, q: Question) -> Result<bool> {
        self.tx.send(&FromWorker::Question(q)).map_err(|_| Error::Cancelled)?;
        match self.answer() {
            Ok(a) => Ok(a == Answer::Continue),
            Err(_) => Err(Error::Cancelled),
        }
    }

    fn job(&self, job: Job, feed: Feed, staging: Option<OwnedFd>) -> std::result::Result<Report, Stop> {
        let need = || Stop::Failure(Failure::Io);
        match job.kind {
            JobKind::Create(o) => {
                let dir = Arc::new(staging.ok_or_else(need)?);
                Ok(crate::create::create(feed, dir, &o, &self.ctl)?)
            }
            JobKind::Repair(o, name) => {
                let input = self.input(feed)?;
                self.repair(&input, &o, &name, Arc::new(staging.ok_or_else(need)?))
            }
            JobKind::Verify(o) => {
                let input = self.input(feed)?;
                let mut keys = Keys::new(self, &o);
                let mut a = self.open(&input, &job.name, &o, &mut keys, Collision::Rename)?;
                self.write(&mut a, &o, &mut keys, Collision::Rename, None)
            }
            JobKind::Extract(o) => {
                let input = self.input(feed)?;
                let mut keys = Keys::new(self, &o.read);
                let mut a = self.open(&input, &job.name, &o.read, &mut keys, o.collision)?;
                let pick = |a: &mut Opened_| {
                    if let Some(s) = &o.select {
                        policy::select(&a.entries, &mut a.items, s, o.read.rules, o.collision);
                    }
                };
                pick(&mut a);
                self.announce(&a, &job.name, &o.read)?;
                let mut skip = Vec::new();
                loop {
                    match self.rx.recv() {
                        Ok(ToWorker::Skip(mut more)) => skip.append(&mut more),
                        Ok(ToWorker::Proceed { skip: mut more }) => {
                            skip.append(&mut more);
                            break;
                        }
                        Ok(ToWorker::Reencode(e)) => {
                            self.reencode(&mut a, &e, &o.read, o.collision);
                            pick(&mut a);
                            self.announce(&a, &job.name, &o.read)?;
                        }
                        Ok(_) => self.ctl.check()?,
                        Err(_) => return Err(Stop::Failure(Failure::Cancelled)),
                    }
                }
                for i in skip {
                    if let Some(it) = a.items.get_mut(i as usize) {
                        it.skipped = true;
                    }
                }
                let strict = |r: &[Problem]| {
                    let mut items = r[..r.len().min(MAX_STRICT)].to_vec();
                    items.iter_mut().for_each(|p| clip(&mut p.name));
                    Err(Stop::Failure(Failure::Strict { items, total: r.len() as u64 }))
                };
                let early: Vec<Problem> = a
                    .items
                    .iter()
                    .filter_map(|i| Some(Problem { name: i.shown.clone(), reason: i.rejected? }))
                    .collect();
                if o.strict && !early.is_empty() {
                    return strict(&early);
                }
                let r = self.write(&mut a, &o.read, &mut keys, o.collision, Some(&staging.ok_or_else(need)?))?;
                if o.strict && !r.rejected.is_empty() {
                    return strict(&r.rejected);
                }
                Ok(r)
            }
            JobKind::Image | JobKind::Gif { .. } => Err(need()),
            JobKind::Browse(o) => self.browse(feed, &job.name, &o),
        }
    }

    fn input(&self, feed: Feed) -> std::result::Result<Input, Stop> {
        if feed.is_empty() {
            return Err(Stop::Failure(Failure::Empty));
        }
        Ok(Input::new(feed.files()?, self.ctl.clone()).map_err(Error::from)?)
    }

    fn open(
        &self,
        input: &Input,
        name: &str,
        o: &ReadOpts,
        keys: &mut Keys<'_>,
        collision: Collision,
    ) -> std::result::Result<Opened_, Stop> {
        let mut guard = Guard::new(&o.limits, input.len());
        let backend = loop {
            match open(input, name, None, o.utc_offset, guard) {
                Ok(b) => break b,
                Err(Error::NeedPassword) => {
                    let mut got = None;
                    keys.unlock(|p| match open(input, name, Some(p), o.utc_offset, guard) {
                        Ok(b) => {
                            got = Some(b);
                            Ok(true)
                        }
                        Err(Error::NeedPassword | Error::WrongPassword) => Ok(false),
                        Err(e) => Err(e),
                    })?;
                    break got.ok_or(Stop::Failure(Failure::WrongPassword))?;
                }
                // 목록을 만드느라 푸는 것만으로 한도를 넘었다 (압축된 tar).
                Err(Error::Limit) if guard.active() => {
                    let q = Question::Limit { archive_bytes: input.len(), written: guard.bytes(), entries: 0 };
                    if !self.ask_limit(q)? {
                        return Err(Error::Limit.into());
                    }
                    guard = Guard::off();
                }
                Err(e) => return Err(e.into()),
            }
        };
        let entries = backend.entries().to_vec();
        if entries.len() as u64 > o.limits.entries {
            let q = Question::Limit { archive_bytes: input.len(), written: 0, entries: entries.len() as u64 };
            if !self.ask_limit(q)? {
                return Err(Error::Limit.into());
            }
        }
        // 선언된 이름과 부가 정보는 표본에서 뺀다. 설명의 인코딩은 이름을 따른다 (FR-ARC-026).
        let guess = names::guess(entries.iter().filter(|e| !e.utf8).map(|e| e.name.as_slice()), &o.locale);
        let asked = o.encoding.as_deref().and_then(Codec::from_name);
        let (codec, chosen) = (asked.unwrap_or(guess.codec), asked.is_some());
        let mut a = Opened_ { backend, entries, codec, guess, chosen, items: Vec::new(), archive_bytes: input.len() };
        a.items = policy::plan(&a.entries, a.codec, o.normalize, o.rules, collision);
        Ok(a)
    }

    fn reencode(&self, a: &mut Opened_, name: &str, o: &ReadOpts, collision: Collision) {
        if let Some(c) = Codec::from_name(name) {
            (a.codec, a.chosen) = (c, true);
        }
        a.items = policy::plan(&a.entries, a.codec, o.normalize, o.rules, collision);
    }

    /// 요약과 목록을 보낸다.
    fn announce(&self, a: &Opened_, name: &str, o: &ReadOpts) -> std::result::Result<(), FrameError> {
        let raw: Vec<&[u8]> = a.entries.iter().filter(|e| !e.utf8).map(|e| e.name.as_slice()).collect();
        let undeclared = raw.iter().any(|n| !n.is_ascii());
        let chosen = a.chosen;
        let encoding = EncodingReport {
            encoding: a.codec.id(),
            confidence: if chosen { 1.0 } else { a.guess.confidence },
            undeclared,
            ambiguous: undeclared && !chosen && a.guess.ambiguous,
            candidates: if undeclared {
                let mut c = names::candidates(&a.guess.ranked, &names::sample_names(raw.iter().copied(), 3));
                c.iter_mut().flat_map(|c| &mut c.samples).for_each(clip);
                c
            } else {
                Vec::new()
            },
        };
        let format = a.backend.format().to_string();
        let comment = a.backend.comment();
        let comment = match std::str::from_utf8(comment) {
            Ok(s) => s.to_string(),
            Err(_) => a.codec.decode(comment).into_owned(),
        };
        self.tx.send(&FromWorker::Opened(Box::new(Opened {
            mismatch: !extension_matches(name, &format),
            format,
            encoding,
            entries: a.entries.len() as u64,
            total_bytes: a
                .entries
                .iter()
                .zip(&a.items)
                .filter(|(_, i)| i.wanted())
                .fold(0, |n, (e, _)| n.saturating_add(e.size.unwrap_or(0))),
            top: policy::top_level(&a.items, o.rules),
            solid: a.backend.solid(),
            encrypted: a.entries.iter().any(|e| e.encrypted),
            comment: comment.chars().take(4000).collect(),
        })))?;
        let mut from = 0;
        loop {
            // 이름의 길이까지 보고 끊는다. 한 묶음이 프레임 한도를 넘지 않아야 한다.
            let (mut to, mut bytes) = (from, 0);
            while to < a.entries.len() && to - from < BATCH && bytes < BATCH_BYTES {
                bytes += a.items[to].shown.len().min(MAX_SHOWN) + 100;
                to += 1;
            }
            let items = (from..to)
                .filter(|i| !a.items[*i].ignored && !a.items[*i].skipped)
                .map(|i| {
                    let (e, it) = (&a.entries[i], &a.items[i]);
                    EntryInfo {
                        index: i as u32,
                        path: if it.rejected.is_some() { shown(&it.shown) } else { it.path() },
                        kind: match e.kind {
                            Kind::File => EntryKind::File,
                            Kind::Dir => EntryKind::Dir,
                            Kind::Symlink(_) => EntryKind::Symlink,
                            Kind::Hardlink(_) => EntryKind::Hardlink,
                            Kind::Special => EntryKind::Special,
                        },
                        size: e.size,
                        packed: e.packed,
                        mtime: e.mtime,
                        encrypted: e.encrypted,
                        rejected: it.rejected,
                    }
                })
                .collect();
            let last = to == a.entries.len();
            self.tx.send(&FromWorker::Entries { items, last })?;
            if last {
                return Ok(());
            }
            from = to;
        }
    }

    /// 풀거나 검사한다. 필요한 암호를 먼저 모두 확인해 두고 쓰기 시작한다.
    fn write(
        &self,
        a: &mut Opened_,
        o: &ReadOpts,
        keys: &mut Keys<'_>,
        collision: Collision,
        root: Option<&OwnedFd>,
    ) -> std::result::Result<Report, Stop> {
        for i in 0..a.entries.len() {
            if a.entries[i].encrypted && a.items[i].wanted() && a.entries[i].kind != Kind::Dir {
                keys.unlock(|p| match a.backend.try_password(i, p) {
                    // 이 항목만 읽을 수 없다. 읽을 때 결과에 적힌다.
                    Err(Error::Corrupt(_) | Error::Checksum) => Ok(true),
                    r => r,
                })?;
            }
        }
        let total = a.entries.iter().zip(&a.items).filter(|(_, i)| i.wanted());
        let (n, bytes) = total.fold((0, 0u64), |(n, b), (e, _)| (n + 1, b.saturating_add(e.size.unwrap_or(0))));
        self.ctl.reset(bytes, n);
        self.ctl.send();
        let opts = Options {
            codec: a.codec,
            normalize: o.normalize,
            rules: o.rules,
            limits: o.limits,
            collision,
            archive_bytes: a.archive_bytes,
        };
        let mut ask = |q| self.ask_limit(q);
        let mut r = extract(&mut *a.backend, &a.entries, &a.items, root, &opts, &self.ctl, &mut ask)?;
        if a.backend.damaged() {
            r.rejected.push(Problem { name: String::new(), reason: Reason::Unreadable });
        }
        r.unterminated = a.backend.unterminated();
        r.password_index = keys.used;
        self.ctl.send();
        Ok(r)
    }

    fn browse(&self, feed: Feed, name: &str, o: &ReadOpts) -> std::result::Result<Report, Stop> {
        let input = self.input(feed)?;
        let mut keys = Keys::new(self, o);
        let mut a = self.open(&input, name, o, &mut keys, Collision::Rename)?;
        self.announce(&a, name, o)?;
        let mut password = keys.known.first().map(|k| k.0.clone());
        while let Ok(m) = self.rx.recv() {
            match m {
                ToWorker::Reencode(e) => {
                    self.reencode(&mut a, &e, o, Collision::Rename);
                    self.announce(&a, name, o)?;
                }
                ToWorker::Preview { index, max_bytes, max_pixels } => {
                    let path = a.items.get(index as usize).map(Item::path).unwrap_or_default();
                    let mut show = |p: Option<&Secret>| {
                        preview(&mut *a.backend, index as usize, &path, max_bytes, max_pixels, &o.locale, p)
                    };
                    let mut d = show(password.as_ref());
                    for (p, _) in &keys.known {
                        if matches!(d, Ok(PreviewData::Unavailable(PreviewReason::Password))) {
                            d = show(Some(p));
                        }
                    }
                    let data = match d {
                        Ok(d) => d,
                        Err(Error::Cancelled) => return Err(Error::Cancelled.into()),
                        Err(_) => PreviewData::Unavailable(PreviewReason::Unreadable),
                    };
                    self.tx.send(&FromWorker::Preview { index, data })?;
                }
                // 미리보기에서 받은 암호
                ToWorker::Answer(Answer::Password(p)) => password = Some(p),
                _ => {}
            }
        }
        Err(Stop::Failure(Failure::Cancelled))
    }

    /// 중앙 디렉터리를 다시 만들고 체크섬이 맞는 항목만 새 ZIP으로 옮긴다 (FR-ARC-086).
    fn repair(&self, input: &Input, o: &ReadOpts, name: &str, dir: Arc<OwnedFd>) -> std::result::Result<Report, Stop> {
        if input.peek(0, 2).map_err(Error::from)? != b"PK" && crate::formats::zip::find_end(input)?.is_none() {
            return Err(Stop::Failure(Failure::Unsupported("repair".into())));
        }
        let mut z = Zip::rebuild(input, o.utc_offset)?;
        let entries = z.entries().to_vec();
        if entries.len() as u64 > o.limits.entries {
            let q = Question::Limit { archive_bytes: input.len(), written: 0, entries: entries.len() as u64 };
            if !self.ask_limit(q)? {
                return Err(Error::Limit.into());
            }
        }
        let guess = names::guess(entries.iter().filter(|e| !e.utf8).map(|e| e.name.as_slice()), &o.locale);
        let codec = o.encoding.as_deref().and_then(Codec::from_name).unwrap_or(guess.codec);
        self.ctl.reset(entries.iter().map(|e| e.size.unwrap_or(0)).sum(), entries.len() as u64);
        let mut r = Report::default();
        // 두 번 읽는다: 먼저 체크섬이 맞는 항목을 가리고, 맞는 것만 다시 압축한다. 내용을 메모리에 쌓지 않기 위해서다.
        let mut ask = |q| self.ask_limit(q);
        let mut check = Checked {
            bad: Default::default(),
            written: 0,
            limits: o.limits,
            archive_bytes: input.len(),
            accepted: false,
            ask: &mut ask,
        };
        z.read(&|i| !entries[i].encrypted, &mut check)?;
        let out = SplitOut::new(dir, name, 0, self.ctl.clone());
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        let mut w = ZipWriter::new(out, None, threads, o.utc_offset);
        for (i, e) in entries.iter().enumerate() {
            let shown = policy::decode(e, codec);
            let bad = check.bad.get(&i).copied().or(e.encrypted.then_some(Reason::Unsupported));
            if let Some(reason) = bad {
                r.rejected.push(Problem { name: shown, reason });
                continue;
            }
            let name = policy::normalize(&shown, Normalize::Nfc);
            let item = ZipItem {
                name: &name,
                mode: e.mode.unwrap_or(if e.kind == Kind::Dir { 0o040755 } else { 0o100644 }),
                mtime: e.mtime.unwrap_or(0),
                size: e.size.unwrap_or(0),
                is_dir: e.kind == Kind::Dir,
                level: 6,
            };
            self.ctl.current(&name);
            let mut body = z.reader(i)?;
            match w.add(&item, &mut body)? {
                Ok(n) => {
                    r.entries += 1;
                    r.bytes += n;
                    self.ctl.entries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    self.ctl.bytes.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                }
                Err(_) => r.rejected.push(Problem { name: shown, reason: Reason::Unreadable }),
            }
        }
        r.files = w.finish()?.0.finish()?;
        if r.entries == 0 {
            return Err(Stop::Failure(Failure::Corrupt));
        }
        Ok(r)
    }
}

/// 내용은 버리고 실패한 항목만 적는다.
struct Checked<'a> {
    bad: std::collections::HashMap<usize, Reason>,
    /// 풀 때와 같은 한도를 둔다 (FR-ARC-074).
    written: u64,
    limits: Limits,
    archive_bytes: u64,
    accepted: bool,
    ask: crate::extract::Ask<'a>,
}

impl Sink for Checked<'_> {
    fn begin(&mut self, _: usize) -> Result<()> {
        Ok(())
    }
    fn data(&mut self, b: &[u8]) -> Result<()> {
        self.written += b.len() as u64;
        if !self.accepted && crate::extract::over(&self.limits, self.archive_bytes, self.written) {
            let q = Question::Limit { archive_bytes: self.archive_bytes, written: self.written, entries: 0 };
            if !(self.ask)(q)? {
                return Err(Error::Limit);
            }
            self.accepted = true;
        }
        Ok(())
    }
    fn end(&mut self, i: usize, e: Option<Error>) -> Result<()> {
        if let Some(e) = e {
            self.bad.insert(i, crate::extract::reason(&e));
        }
        Ok(())
    }
}
