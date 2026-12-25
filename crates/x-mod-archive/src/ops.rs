//! 작업의 흐름: 해제, 검사, 압축, 복구 (specs/04 §8.1).
//!
//! 압축 파일의 바이트는 여기서 해석하지 않는다. 워커가 보낸 이름은 화면과 충돌 검사에만 쓰고,
//! 무엇을 옮길지는 스테이징 폴더를 직접 읽어 정한다.

use std::collections::VecDeque;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use x_core::{CommandError, ModuleContext};
use x_i18n::LocalizedText;
use x_ipc::archive::*;
use x_ipc::sources::Sources;

use crate::ask::Asks;
use crate::config::{Config, Conflict};
use crate::jobs::{Job, Jobs, Phase};
use crate::keys::Keys;
use crate::memory::{self, ArchiveMemory, Remembered};
use crate::moves::{self, Id, MoveError};
use crate::parts::{self, PartError};
use crate::publish::{self, Published, Rules};
use crate::session::{End, Session, SharedLauncher};

pub type Res<T> = Result<T, CommandError>;

pub struct Core {
    pub ctx: ModuleContext,
    pub cfg: RwLock<Config>,
    pub launcher: SharedLauncher,
    pub memory: Arc<dyn ArchiveMemory>,
    pub asks: Asks,
    pub jobs: Arc<Jobs>,
    pub low_power: AtomicBool,
    pub browsers: crate::browse::Browsers,
    /// 마지막 결과의 위치 ("폴더 열기").
    pub last: Mutex<Option<PathBuf>>,
    /// 최근 작업의 결과 위치. 알림을 누르면 그 작업의 것을 연다.
    pub results: Mutex<VecDeque<(String, PathBuf)>>,
    /// 이만큼 걸린 작업은 시스템 알림으로도 알린다.
    pub long_after: Duration,
    /// 시스템의 언어. 인코딩 추정의 사전 확률에 쓴다 (FR-ARC-021). 앱의 표시 언어와 다를 수 있다.
    pub locale: String,
}

const RESULTS: usize = 20;

/// 어디에 푸는가.
#[derive(Clone, Debug)]
pub enum Place {
    /// 알아서 풀기 규칙 (FR-ARC-010).
    Smart(PathBuf),
    /// 폴더를 만들지 않는다 (FR-ARC-011).
    Here(PathBuf),
    /// 고른 항목 하나를 정확히 이 경로로 (탐색 창에서 끌어내기, 압축 안의 압축).
    Exact(PathBuf),
}

impl Place {
    fn dir(&self) -> PathBuf {
        match self {
            Place::Smart(d) | Place::Here(d) => d.clone(),
            Place::Exact(p) => p.parent().unwrap_or(Path::new("/")).into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExtractReq {
    pub path: PathBuf,
    pub place: Place,
    pub select: Option<Vec<String>>,
    pub password: Option<Secret>,
    pub encoding: Option<String>,
    pub conflict: Conflict,
    pub strict: bool,
    /// 물을 수 있는 표면인가.
    pub interactive: bool,
    pub background: bool,
    pub delete_source: bool,
}

#[derive(Debug)]
pub struct Extracted {
    pub dest: PathBuf,
    pub report: Report,
    pub encoding: EncodingReport,
    pub published: Published,
    pub source_deleted: bool,
}

#[derive(Clone, Debug)]
pub struct CreateReq {
    pub paths: Vec<PathBuf>,
    pub dest: Option<PathBuf>,
    pub format: CreateFormat,
    pub preset: Preset,
    pub password: Option<Secret>,
    pub encrypt_names: bool,
    pub split_bytes: u64,
    pub exclude: Vec<String>,
    pub follow_symlinks: bool,
    pub background: bool,
}

#[derive(Debug)]
pub struct Created {
    pub files: Vec<PathBuf>,
    pub report: Report,
}

pub fn fail(key: &str, name: &str) -> CommandError {
    CommandError::Failed { reason: LocalizedText::new(format!("archive.error.{key}")).arg("name", name) }
}

pub fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}

pub fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn io_fail(e: &std::io::Error, name: &str) -> CommandError {
    use std::io::ErrorKind::*;
    match e.kind() {
        NotFound => fail("not_found", name),
        PermissionDenied | ReadOnlyFilesystem => fail("no_access", name),
        StorageFull | QuotaExceeded => fail("no_space", name),
        _ => fail("io", name),
    }
}

fn move_fail(e: MoveError, name: &str) -> CommandError {
    match e {
        MoveError::Cancelled => CommandError::Cancelled,
        MoveError::Taken => fail("exists", name),
        MoveError::Io(e) => io_fail(&e, name),
        MoveError::Rollback(e) => {
            tracing::error!(kind = %e.kind(), "게시를 되돌리지 못해 보관본을 남긴다");
            fail("rollback", name)
        }
    }
}

/// 실패를 사용자의 말로 바꾼다.
pub fn explain(e: End, name: &str) -> CommandError {
    let f = match e {
        End::Crashed => return fail("crashed", name),
        End::Stalled => return fail("stalled", name),
        End::Launch => return fail("worker", name),
        End::Source(k) => return io_fail(&k.into(), name),
        End::Failure(f) => f,
    };
    let key = match f {
        Failure::Cancelled => return CommandError::Cancelled,
        Failure::Unsupported(what) => {
            return CommandError::Failed {
                reason: LocalizedText::new("archive.error.unsupported").arg("name", name).arg("what", what),
            };
        }
        Failure::Memory(mb) => {
            return CommandError::Failed {
                reason: LocalizedText::new("archive.error.memory").arg("name", name).arg("mb", mb),
            };
        }
        Failure::Strict { items, total } => {
            // 전체 목록은 작업 창의 메모에 남는다. 여기에는 앞의 몇 개만 적는다 (FR-ARC-079).
            let shown: Vec<_> = items.iter().take(5).map(|p| format!("{} ({})", p.name, p.reason.id())).collect();
            let more = if total > 5 { ", …" } else { "" };
            return CommandError::Failed {
                reason: LocalizedText::new("archive.error.strict")
                    .arg("name", name)
                    .arg("n", total)
                    .arg("items", shown.join(", ") + more),
            };
        }
        Failure::UnknownFormat => "unknown_format",
        Failure::Corrupt => "corrupt",
        Failure::PasswordRequired => "password_required",
        Failure::WrongPassword => "wrong_password",
        Failure::Limit => "limit",
        Failure::NoSpace => "no_space",
        Failure::Empty => "empty",
        Failure::Sandbox => "sandbox",
        Failure::Io => "io",
    };
    fail(key, name)
}

/// 목록과 요약.
pub struct Listing {
    pub opened: Opened,
    pub entries: Vec<EntryInfo>,
}

/// 스테이징 폴더. 저널에 먼저 적고 만든다 (FR-ARC-063, 065).
struct Staging {
    path: PathBuf,
    id: String,
    memory: Arc<dyn ArchiveMemory>,
    done: bool,
}

impl Staging {
    fn create(memory: &Arc<dyn ArchiveMemory>, dest: &Path, id: &str) -> std::io::Result<Self> {
        let path = dest.join(format!("{}{id}", publish::PREFIX));
        memory.journal_add(id, &text(&path)).map_err(std::io::Error::other)?;
        let s = Self { path, id: id.into(), memory: memory.clone(), done: false };
        // 실패하면 `Drop`이 저널을 지운다.
        std::fs::create_dir(&s.path)?;
        Ok(s)
    }

    fn finish(mut self) {
        self.clear();
    }

    fn clear(&mut self) {
        self.done = true;
        publish::clean(&self.path);
        // 되돌리지 못한 보관본이 있으면 저널을 남겨 다음 시작 때 다시 되돌린다.
        let kept = moves::backup_of(&self.path).is_some_and(|b| publish::exists(&b));
        if !kept && !publish::exists(&self.path) {
            self.memory.journal_remove(&self.id);
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.done {
            self.clear();
        }
    }
}

/// 저널에 남은 작업을 정리한다 (FR-ARC-063, 065): 게시하다 끊긴 것은 되돌리고 고아 스테이징은 지운다.
/// 실제로 되돌리거나 지운 것이 있으면 참.
pub fn sweep(ops: &dyn x_pal::FileOps, memory: &dyn ArchiveMemory) -> bool {
    let mut did = false;
    for (id, staging) in memory.journal() {
        let p = Path::new(&staging);
        let backup = moves::backup_of(p).filter(|b| publish::exists(b));
        let mut undone = true;
        if let Some(b) = backup {
            did = true;
            if let Err(e) = moves::recover(ops, &b) {
                tracing::error!(kind = %e.kind(), "끊긴 게시를 되돌리지 못했다");
                undone = false;
            }
        }
        did |= publish::clean(p);
        // 볼륨이 연결되지 않은 경우에는 남겨 두고 다음에 다시 지운다.
        if undone && !publish::exists(p) && p.parent().is_some_and(Path::exists) {
            memory.journal_remove(&id);
        }
    }
    did
}

/// 워커가 보낸 경로의 첫 마디. 평범한 상대 경로가 아니면 버린다.
fn top(path: &str) -> Option<&str> {
    let ok = Path::new(path).components().all(|c| matches!(c, Component::Normal(_)));
    ok.then(|| path.split('/').next()).flatten().filter(|s| !s.is_empty())
}

impl Core {
    pub async fn blocking<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> T {
        self.ctx.blocking(move |_| f()).await
    }

    pub fn utc_offset() -> i32 {
        chrono::Local::now().offset().local_minus_utc()
    }

    /// 통한 암호의 사용 시각을 올린다 (FR-ARC-057).
    pub async fn touch_password(&self, used: Secret) {
        self.ctx
            .blocking(move |p| {
                let mut list = memory::passwords(p.secrets.as_ref());
                if let Some(s) = list.iter_mut().find(|s| s.password == used) {
                    s.last_used = x_core::unix_now();
                    let _ = memory::save_passwords(p.secrets.as_ref(), &list);
                }
            })
            .await;
    }

    pub async fn remembered(&self, path: &Path) -> (Option<String>, Remembered) {
        let (p, m) = (path.to_path_buf(), self.memory.clone());
        self.blocking(move || {
            let fp = memory::fingerprint(&p).ok();
            let r = fp.as_deref().and_then(|f| m.get(f)).unwrap_or_default();
            (fp, r)
        })
        .await
    }

    pub async fn remember(&self, fp: Option<String>, r: Remembered) {
        let (Some(fp), m) = (fp, self.memory.clone()) else { return };
        self.ctx
            .blocking(move |p| {
                for gone in m.set(&fp, &r) {
                    memory::forget_file_password(p.secrets.as_ref(), &gone);
                }
            })
            .await;
    }

    pub async fn read_opts(&self, dest: Option<&Path>, encoding: Option<String>, password: Option<Secret>) -> ReadOpts {
        let dest = dest.map(text);
        let vol = self.ctx.blocking(move |p| dest.and_then(|d| p.file_ops.volume(&d).ok())).await;
        let cfg = self.cfg.read();
        ReadOpts {
            encoding: encoding.filter(|e| e != "auto"),
            locale: self.locale.clone(),
            // 저장된 암호는 미리 보내지 않는다. 워커가 물을 때 하나씩 답한다 (`keys`).
            passwords: password.into_iter().collect(),
            ask_password: true,
            limits: cfg.extract.limits.into(),
            normalize: cfg.extract.normalize(),
            rules: vol.map_or_else(NameRules::default, |v| NameRules {
                windows: v.windows_names,
                case_sensitive: v.case_sensitive,
                max_bytes: v.max_name_bytes,
            }),
            utc_offset: Self::utc_offset(),
        }
    }

    pub async fn open_session(
        &self,
        kind: JobKind,
        sources: Arc<Sources>,
        staging: Option<PathBuf>,
        background: bool,
    ) -> Result<Session, End> {
        let l = self.launcher.clone();
        self.blocking(move || Session::open(l.as_ref(), kind, sources, staging.as_deref(), background)).await
    }

    pub async fn parts(&self, path: &Path) -> Res<Vec<PathBuf>> {
        let p = path.to_path_buf();
        let r = self
            .blocking(move || {
                std::fs::metadata(&p)?;
                Ok::<_, std::io::Error>(parts::find(&p))
            })
            .await;
        match r {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(PartError::List(e))) => Err(io_fail(&e, &file_name(path))),
            Ok(Err(PartError::Missing(missing))) => Err(CommandError::Failed {
                reason: LocalizedText::new("archive.error.missing_part")
                    .arg("name", file_name(path))
                    .arg("part", missing),
            }),
            Err(e) => Err(io_fail(&e, &file_name(path))),
        }
    }

    /// 워커의 질문에 답한다. 답을 기다리는 동안은 멈춤으로 세지 않는다.
    async fn answer(&self, job: &Job, q: Question, name: &str, keys: &mut Keys, interactive: bool) -> Res<Answer> {
        self.jobs.set_phase(job, Phase::Asking);
        let r = match q {
            Question::Password { wrong, tried } => {
                keys.next(self, name, (wrong, tried), interactive).await.map(Answer::Password)
            }
            Question::Limit { .. } if !interactive => Ok(Answer::Stop),
            Question::Limit { archive_bytes, written, entries } => {
                Ok(if self.asks.limit(archive_bytes, written, entries).await { Answer::Continue } else { Answer::Stop })
            }
        };
        self.jobs.set_phase(job, Phase::Running);
        r
    }

    /// 목록이 다 올 때까지 받는다.
    async fn listing(
        &self,
        job: &Job,
        s: &mut Session,
        name: &str,
        keys: &mut Keys,
        interactive: bool,
    ) -> Res<Listing> {
        let mut opened = None;
        let mut entries = Vec::new();
        loop {
            match s.next(|| job.is_paused()).await.map_err(|e| self.stopped(job, e, name))? {
                FromWorker::Opened(o) => opened = Some(*o),
                FromWorker::Entries { items, last } => {
                    entries.extend(items);
                    if last {
                        // 이름까지 암호화한 파일은 목록이 왔으면 암호가 맞은 것이다.
                        keys.confirm();
                        let opened = opened.ok_or_else(|| fail("crashed", name))?;
                        return Ok(Listing { opened, entries });
                    }
                }
                FromWorker::Question(q) => {
                    let ans = self.answer(job, q, name, keys, interactive).await?;
                    s.send(&ToWorker::Answer(ans)).map_err(|e| self.crash(e, name))?;
                }
                FromWorker::Progress(p) => self.jobs.progress(job, p),
                _ => {}
            }
        }
    }

    async fn run_to_end(
        &self,
        job: &Job,
        s: &mut Session,
        name: &str,
        keys: &mut Keys,
        interactive: bool,
    ) -> Res<Report> {
        loop {
            match s.next(|| job.is_paused()).await.map_err(|e| self.stopped(job, e, name))? {
                FromWorker::Done(r) => {
                    keys.confirm();
                    return Ok(*r);
                }
                FromWorker::Progress(p) => self.jobs.progress(job, p),
                FromWorker::Question(q) => {
                    let ans = self.answer(job, q, name, keys, interactive).await?;
                    s.send(&ToWorker::Answer(ans)).map_err(|e| self.crash(e, name))?;
                }
                _ => {}
            }
        }
    }

    fn crash(&self, e: End, name: &str) -> CommandError {
        if e == End::Crashed {
            tracing::warn!("작업 프로세스가 비정상 종료했다");
        }
        explain(e, name)
    }

    /// 작업이 실패로 끝났다. 거부된 항목이 이유면 어떤 항목이 왜 거부됐는지 작업에 적어 둔다 (FR-ARC-079).
    fn stopped(&self, job: &Job, e: End, name: &str) -> CommandError {
        if let End::Failure(Failure::Strict { items, .. }) = &e {
            job.note(items.iter().map(|p| self.refusal(p)).take(500).collect());
        }
        self.crash(e, name)
    }

    fn refusal(&self, p: &Problem) -> String {
        let reason = self.ctx.env.localizer.text(&format!("archive.reason.{}", p.reason.id()));
        if p.name.is_empty() { reason } else { format!("{} — {reason}", p.name) }
    }

    /// 취소할 수 있는 구간. 취소하면 안의 것이 모두 버려진다(워커 종료 포함).
    async fn until_cancelled<T>(&self, job: &Job, f: impl Future<Output = Res<T>>) -> Res<T> {
        tokio::select! {
            biased;
            _ = job.cancelled() => Err(CommandError::Cancelled),
            r = f => r,
        }
    }

    /// 작업의 끝을 목록에 적는다.
    fn settle<T>(
        &self,
        job: &Job,
        r: &Res<T>,
        done: impl FnOnce(&T) -> (LocalizedText, Vec<String>, Option<&PathBuf>),
    ) {
        let l = &self.ctx.env.localizer;
        match r {
            Ok(v) => {
                let (t, notes, made) = done(v);
                self.jobs.finish(job, Phase::Done, l.render(&t), notes);
                if let Some(p) = made {
                    let mut l = self.results.lock();
                    if l.len() == RESULTS {
                        l.pop_front();
                    }
                    l.push_back((job.id.clone(), p.clone()));
                }
                self.tell(job, made.is_some());
            }
            Err(CommandError::Cancelled) => {
                self.jobs.finish(job, Phase::Cancelled, l.text("archive.phase.cancelled"), vec![]);
            }
            Err(e) => {
                self.jobs.finish(job, Phase::Failed, l.render(&e.message()), job.notes());
                self.tell(job, false);
            }
        }
    }

    /// 오래 걸린 작업은 자리를 비웠을 수 있으니 시스템 알림으로도 알린다 (FR-ARC-066).
    /// HUD는 커맨드의 결과가 따로 띄운다. 알림을 보낼 수 없어도 작업의 결과는 바뀌지 않는다.
    fn tell(&self, job: &Job, reveal: bool) {
        if job.active() < self.long_after {
            return;
        }
        let (command, args) = if reveal {
            ("archive.job.reveal", serde_json::json!({ "id": job.id }).to_string())
        } else {
            ("archive.job.show", String::new())
        };
        let n = x_pal::Notification {
            id: format!("archive.job.{}", job.id),
            title: job.title.clone(),
            body: job.detail_text(),
            command: command.into(),
            args_json: args,
        };
        let ctx = self.ctx.clone();
        self.ctx.tasks.spawn(async move {
            if ctx.blocking(move |p| p.notifications.post(&n)).await.is_err() {
                tracing::info!("시스템 알림을 보내지 못해 HUD만 띄운다");
            }
        });
    }

    // ───────────────────────────── 해제 ─────────────────────────────

    pub async fn extract(&self, req: ExtractReq) -> Res<Extracted> {
        let name = file_name(&req.path);
        let job = self.jobs.add(name.clone(), "icon.archive.extract");
        let r = self.extract_job(&job, &name, req).await;
        self.settle(&job, &r, |x| (self.extracted_text(x), self.notes(&x.report, &x.published), Some(&x.dest)));
        r
    }

    async fn extract_job(&self, job: &Arc<Job>, name: &str, req: ExtractReq) -> Res<Extracted> {
        let sources = Arc::new(Sources::reading(self.parts(&req.path).await?));
        let (fp, mut mem) = self.remembered(&sources.paths()[0]).await;
        let before = mem.clone();
        let slot = self.until_cancelled(job, async { Ok(self.jobs.slot().await) }).await?;
        self.jobs.set_phase(job, Phase::Running);

        let dest = req.place.dir();
        let staging = {
            let (m, d, id) = (self.memory.clone(), dest.clone(), job.id.clone());
            self.blocking(move || Staging::create(&m, &d, &id)).await.map_err(|e| match io_fail(&e, name) {
                CommandError::Failed { reason } if reason.key == "archive.error.io" => fail("dest", &text(&dest)),
                _ if e.kind() == std::io::ErrorKind::StorageFull => fail("no_space", name),
                _ => fail("dest", &text(&dest)),
            })?
        };

        let mut keys = Keys::new(fp.clone(), &mem);
        let work = self.until_cancelled(job, self.unpack(job, name, &req, &sources, &staging, &mut mem, &mut keys));
        let r = match work.await {
            Ok((report, listing, target, per_item)) => {
                self.jobs.set_phase(job, Phase::Publishing);
                self.publish(job, name, &req, &sources, &staging, target, per_item, report, listing.opened.encoding)
                    .await
            }
            Err(e) => Err(e),
        };
        self.blocking(move || staging.finish()).await;
        drop(slot);

        // 연달아 죽는 파일을 기억한다 (specs/04 §11).
        let crashed = matches!(&r, Err(CommandError::Failed { reason }) if reason.key == "archive.error.crashed");
        match &r {
            Ok(_) => {
                mem.crashes = 0;
                mem.has_secret |= keys.settle(self).await;
            }
            Err(_) if crashed => mem.crashes += 1,
            Err(_) => {}
        }
        let again = crashed && mem.crashes >= 2;
        // 고른 것도 죽은 적도 없는 파일은 기록을 남기지 않는다.
        if mem != before {
            self.remember(fp, mem).await;
        }
        if again { Err(fail("cannot_open", name)) } else { r }
    }

    pub async fn save_password(&self, fp: Option<String>, pw: Secret) -> bool {
        let Some(fp) = fp else { return false };
        self.ctx.blocking(move |p| memory::save_file_password(p.secrets.as_ref(), &fp, &pw).is_ok()).await
    }

    /// 워커가 스테이징에 다 쓸 때까지. 돌려주는 것: 보고, 목록, 게시할 위치, 항목별 충돌 정책.
    #[allow(clippy::too_many_arguments)]
    async fn unpack(
        &self,
        job: &Job,
        name: &str,
        req: &ExtractReq,
        sources: &Arc<Sources>,
        staging: &Staging,
        mem: &mut Remembered,
        keys: &mut Keys,
    ) -> Res<(Report, Listing, Target, HashMap<String, Conflict>)> {
        let dest = req.place.dir();
        let encoding = req.encoding.clone().filter(|e| e != "auto").or_else(|| mem.encoding.clone());
        let read = self.read_opts(Some(&dest), encoding, req.password.clone()).await;
        let opts = ExtractOpts {
            read,
            select: req.select.clone(),
            collision: match req.conflict {
                Conflict::Overwrite => Collision::Overwrite,
                Conflict::Skip => Collision::Skip,
                _ => Collision::Rename,
            },
            strict: req.strict,
        };
        let mut s = self
            .open_session(JobKind::Extract(opts), sources.clone(), Some(staging.path.clone()), req.background)
            .await
            .map_err(|e| explain(e, name))?;
        job.attach(s.sender());
        let mut listing = self.listing(job, &mut s, name, keys, req.interactive).await?;

        if listing.opened.encoding.ambiguous && req.interactive {
            self.jobs.set_phase(job, Phase::Asking);
            let mut d = self.asks.encoding(&listing.opened.encoding);
            loop {
                let r = d.next().await?;
                let now = listing.opened.encoding.encoding.clone();
                // 전체 목록에서 고른 것이 후보보다 먼저다.
                let want = [r.get("other"), r.get("encoding")].into_iter().find(|e| !e.is_empty()).unwrap_or(&now);
                if want != now {
                    s.send(&ToWorker::Reencode(want.into())).map_err(|e| self.crash(e, name))?;
                    listing = self.listing(job, &mut s, name, keys, true).await?;
                    if r.button.is_empty() {
                        let shown: Vec<String> = listing.entries.iter().take(3).map(|e| e.path.clone()).collect();
                        let label = self.asks.encoding_label(want);
                        d.update(|vm| vm.message = format!("{label}\n{}", shown.join("\n")));
                    }
                }
                if !r.button.is_empty() {
                    if r.on("remember") {
                        mem.encoding = Some(want.to_string());
                    }
                    break;
                }
            }
            self.jobs.set_phase(job, Phase::Running);
        }

        // 여유 공간 (FR-ARC-075). 선언된 크기는 믿을 수 없지만 시작 전에 알릴 근거로는 충분하다.
        let need = listing.opened.total_bytes;
        let d = text(&dest);
        if let Ok(v) = self.ctx.blocking(move |p| p.file_ops.volume(&d)).await
            && v.free_bytes < need
        {
            return Err(CommandError::Failed {
                reason: LocalizedText::new("archive.error.space")
                    .arg("name", name)
                    .arg("need", crate::ask::size(need))
                    .arg("free", crate::ask::size(v.free_bytes)),
            });
        }

        let target = match &req.place {
            Place::Exact(p) => Target::Exact(p.clone()),
            Place::Smart(d) if listing.opened.top.len() > 1 => Target::Folder(d.join(parts::folder_name(name))),
            Place::Smart(d) | Place::Here(d) => Target::Into(d.clone()),
        };
        let (per_item, skip) = self.collisions(job, req, &target, &listing.entries).await?;
        // 뺄 항목이 아주 많으면 나눠 보낸다. 한 메시지의 크기에는 한도가 있다.
        let mut skip = skip.chunks(1_000_000).peekable();
        while let Some(part) = skip.next_if(|p| p.len() == 1_000_000) {
            s.send(&ToWorker::Skip(part.to_vec())).map_err(|e| self.crash(e, name))?;
        }
        let skip = skip.next().unwrap_or_default().to_vec();
        s.send(&ToWorker::Proceed { skip }).map_err(|e| self.crash(e, name))?;
        let report = self.run_to_end(job, &mut s, name, keys, req.interactive).await?;
        if let Some(p) = req.password.clone().filter(|_| report.password_index.is_some()) {
            self.touch_password(p).await;
        }
        Ok((report, listing, target, per_item))
    }

    /// 풀기 전 충돌 검사 (FR-ARC-015). 최상위 항목마다 정책을 정하고, 풀 필요가 없는 항목을 고른다.
    async fn collisions(
        &self,
        job: &Job,
        req: &ExtractReq,
        target: &Target,
        entries: &[EntryInfo],
    ) -> Res<(HashMap<String, Conflict>, Vec<u32>)> {
        let mut per = HashMap::new();
        let (root, tops): (PathBuf, Vec<String>) = match target {
            Target::Exact(_) => return Ok((per, vec![])),
            Target::Folder(f) => (f.parent().unwrap_or(Path::new("/")).into(), vec![file_name(f)]),
            Target::Into(d) => {
                let mut seen = HashSet::new();
                let tops = entries.iter().filter(|e| e.rejected.is_none()).filter_map(|e| top(&e.path));
                (d.clone(), tops.filter(|t| seen.insert(*t)).map(String::from).collect())
            }
        };
        let r = root.clone();
        let taken: Vec<String> =
            self.blocking(move || tops.into_iter().filter(|t| publish::exists(&r.join(t))).collect()).await;
        if taken.is_empty() {
            return Ok((per, vec![]));
        }
        let mut all = (req.conflict != Conflict::Ask).then_some(req.conflict);
        for (i, t) in taken.iter().enumerate() {
            let c = match all {
                Some(c) => c,
                None => {
                    self.jobs.set_phase(job, Phase::Asking);
                    let (c, rest) = self.asks.conflict(t, taken.len() - i - 1).await?;
                    self.jobs.set_phase(job, Phase::Running);
                    all = rest.then_some(c);
                    c
                }
            };
            per.insert(t.clone(), c);
        }
        // 건너뛸 파일은 풀지도 않는다.
        let folder = matches!(target, Target::Folder(_));
        let base = match target {
            Target::Folder(f) => f.clone(),
            _ => root,
        };
        let candidates: Vec<(u32, PathBuf)> = entries
            .iter()
            .filter(|e| e.kind != EntryKind::Dir && e.rejected.is_none())
            .filter(|e| match top(&e.path) {
                Some(_) if folder => per.values().all(|c| *c == Conflict::Skip),
                Some(t) => per.get(t) == Some(&Conflict::Skip),
                None => false,
            })
            .map(|e| (e.index, base.join(&e.path)))
            .collect();
        let skip = self
            .blocking(move || candidates.into_iter().filter(|(_, p)| publish::exists(p)).map(|(i, _)| i).collect())
            .await;
        Ok((per, skip))
    }

    #[allow(clippy::too_many_arguments)]
    async fn publish(
        &self,
        job: &Arc<Job>,
        name: &str,
        req: &ExtractReq,
        sources: &Arc<Sources>,
        staging: &Staging,
        target: Target,
        per: HashMap<String, Conflict>,
        report: Report,
        encoding: EncodingReport,
    ) -> Res<Extracted> {
        let (staging, sources, job) = (staging.path.clone(), sources.clone(), job.clone());
        // 물어서 정한 답은 `per`에 있다. 그 사이에 생긴 파일은 지우지 않고 번호를 붙인다.
        let policy = if req.conflict == Conflict::Ask { Conflict::Rename } else { req.conflict };
        let delete = req.delete_source && req.select.is_none();
        let name = name.to_string();
        self.ctx
            .blocking(move |p| {
                let ops = p.file_ops.as_ref();
                let fail_io = |e: std::io::Error| io_fail(&e, &name);
                let moved = |e: MoveError| move_fail(e, &name);
                let cancel = || job.is_cancelled();
                approve(ops, &staging, &sources.paths()[0], &name)?;
                // 원본은 어떤 정책에서도 덮어쓰지 않는다. 링크로 열었으면 링크와 그 대상 모두 원본이다.
                let keep: Vec<Id> =
                    sources.paths().iter().flat_map(|p| [Id::of(p), Id::followed(p)]).flatten().collect();
                let rules = |policy| Rules { policy, per_item: &per, keep: &keep, cancel: &cancel };
                let (published, dest) = match target {
                    Target::Folder(f) => {
                        let c = per.values().next().copied().unwrap_or(policy);
                        // 물은 것은 폴더 이름이다. 안의 항목에는 같은 답을 적용한다.
                        let inside = Rules { per_item: &HashMap::new(), ..rules(c) };
                        publish::publish_folder(ops, &staging, &f, &inside).map_err(moved)?
                    }
                    Target::Into(d) => {
                        let r = publish::publish(ops, &staging, &d, &rules(policy)).map_err(moved)?;
                        let dest = match &r.created[..] {
                            [one] if r.overwritten == 0 && r.skipped.is_empty() => one.clone(),
                            _ => d,
                        };
                        (r, dest)
                    }
                    Target::Exact(to) => {
                        let mut names = publish::children(&staging).map_err(fail_io)?;
                        let (Some(n), true) = (names.pop(), names.is_empty()) else { return Err(fail("empty", &name)) };
                        let step = moves::Step { from: staging.join(n), to: to.clone(), over: false };
                        moves::run(ops, &staging, &[step], true, &cancel).map_err(moved)?;
                        (Published { created: vec![to.clone()], ..Published::default() }, to)
                    }
                };
                let clean = report.rejected.is_empty() && report.skipped.is_empty() && published.skipped.is_empty();
                let paths: Vec<String> = sources.paths().iter().map(|s| text(s)).collect();
                // 끝 표시가 없으면 뒤가 잘렸을 수 있다. 푸는 사이에 바뀐 파일은 우리가 푼 원본이 아니다.
                let whole = clean && !report.unterminated;
                let source_deleted = delete && whole && sources.unchanged() && ops.trash(&paths).is_ok();
                Ok(Extracted { dest, report, encoding, published, source_deleted })
            })
            .await
    }

    pub fn extracted_text(&self, x: &Extracted) -> LocalizedText {
        LocalizedText::new("archive.done.extract").arg("name", file_name(&x.dest)).arg("n", x.report.entries)
    }

    fn notes(&self, r: &Report, p: &Published) -> Vec<String> {
        let l = &self.ctx.env.localizer;
        let skipped = l.text("archive.note.skipped");
        let warn = r.unterminated.then(|| l.text("archive.note.unterminated"));
        warn.into_iter()
            .chain(r.rejected.iter().map(|x| self.refusal(x)))
            .chain(r.renamed.iter().chain(&p.renamed).map(|(a, b)| format!("{a} → {b}")))
            .chain(r.skipped.iter().chain(&p.skipped).map(|s| format!("{s} — {skipped}")))
            .take(500)
            .collect()
    }

    // ───────────────────────────── 검사·목록 ─────────────────────────────

    /// 무결성 검사 (FR-ARC-018).
    pub async fn verify(
        &self,
        path: PathBuf,
        password: Option<Secret>,
        interactive: bool,
        background: bool,
    ) -> Res<Report> {
        let name = file_name(&path);
        let job = self.jobs.add(name.clone(), "icon.archive");
        let work = async {
            let sources = Arc::new(Sources::reading(self.parts(&path).await?));
            let (fp, mut mem) = self.remembered(&sources.paths()[0]).await;
            let _slot = self.jobs.slot().await;
            self.jobs.set_phase(&job, Phase::Running);
            let read = self.read_opts(None, mem.encoding.clone(), password.clone()).await;
            let mut keys = Keys::new(fp.clone(), &mem);
            let mut s = self
                .open_session(JobKind::Verify(read), sources, None, background)
                .await
                .map_err(|e| explain(e, &name))?;
            job.attach(s.sender());
            let r = self.run_to_end(&job, &mut s, &name, &mut keys, interactive).await?;
            if let Some(p) = password.filter(|_| r.password_index.is_some()) {
                self.touch_password(p).await;
            }
            if keys.settle(self).await && !mem.has_secret {
                mem.has_secret = true;
                self.remember(fp, mem).await;
            }
            Ok(r)
        };
        let r = self.until_cancelled(&job, work).await;
        self.settle(&job, &r, |r| (Self::verified_text(&name, r), self.notes(r, &Published::default()), None));
        r
    }

    pub fn verified_text(name: &str, r: &Report) -> LocalizedText {
        let key = match r.rejected.is_empty() {
            true if r.unterminated => "archive.done.unterminated",
            true => "archive.done.verify",
            false => "archive.done.damaged",
        };
        LocalizedText::new(key).arg("name", name).arg("n", r.entries).arg("bad", r.rejected.len())
    }

    /// 목록만 (`archive.browse.list`).
    pub async fn list(&self, path: PathBuf, password: Option<Secret>, encoding: Option<String>) -> Res<Listing> {
        let name = file_name(&path);
        let sources = Arc::new(Sources::reading(self.parts(&path).await?));
        let (fp, mem) = self.remembered(&sources.paths()[0]).await;
        let mut keys = Keys::new(fp, &mem);
        let read = self.read_opts(None, encoding.or(mem.encoding), password).await;
        let mut s =
            self.open_session(JobKind::Browse(read), sources, None, false).await.map_err(|e| explain(e, &name))?;
        let (mut opened, mut entries) = (None, Vec::new());
        loop {
            match s.next(|| false).await.map_err(|e| self.crash(e, &name))? {
                FromWorker::Opened(o) => opened = Some(*o),
                FromWorker::Entries { items, last } => {
                    entries.extend(items);
                    if last {
                        keys.confirm();
                        keys.settle(self).await;
                        return Ok(Listing { opened: opened.ok_or_else(|| fail("crashed", &name))?, entries });
                    }
                }
                FromWorker::Question(q) => {
                    let a = match q {
                        Question::Password { wrong, tried } => {
                            Answer::Password(keys.next(self, &name, (wrong, tried), false).await?)
                        }
                        Question::Limit { .. } => Answer::Stop,
                    };
                    s.send(&ToWorker::Answer(a)).map_err(|e| self.crash(e, &name))?;
                }
                _ => {}
            }
        }
    }

    // ───────────────────────────── 압축·복구 ─────────────────────────────

    /// 만들 파일의 이름 (FR-ARC-040): 하나면 그 이름, 여럿이면 상위 폴더 이름.
    fn archive_stem(&self, paths: &[PathBuf]) -> String {
        match paths {
            [one] => file_name(one),
            many => many
                .first()
                .and_then(|p| p.parent())
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.ctx.env.localizer.text("archive.default_name")),
        }
    }

    pub async fn create(&self, req: CreateReq) -> Res<Created> {
        let mut format = req.format;
        // 압축하지 않는 tar 조합은 그냥 tar다 (§8.5). 이름도 거기에 맞춘다.
        if req.preset == Preset::Store && !format.supports_password() {
            format = CreateFormat::Tar;
        }
        let wanted = format!("{}.{}", self.archive_stem(&req.paths), format.id());
        let job = self.jobs.add(wanted.clone(), "icon.archive.create");
        let r = self.create_job(&job, format, &wanted, req).await;
        self.settle(&job, &r, |c| {
            (Self::created_text(c), self.notes(&c.report, &Published::default()), c.files.first())
        });
        r
    }

    pub fn created_text(c: &Created) -> LocalizedText {
        LocalizedText::new("archive.done.create")
            .arg("name", c.files.first().map(|f| file_name(f)).unwrap_or_default())
            .arg("n", c.report.entries)
    }

    async fn create_job(&self, job: &Arc<Job>, format: CreateFormat, wanted: &str, req: CreateReq) -> Res<Created> {
        if !format.supports_password() && (req.password.is_some() || req.split_bytes > 0) {
            return Err(CommandError::Failed {
                reason: LocalizedText::new("archive.error.format_option").arg("format", format.id()),
            });
        }
        let first = req.paths.first().ok_or_else(|| fail("empty", wanted))?;
        let dest = req.dest.clone().or_else(|| first.parent().map(PathBuf::from)).unwrap_or_else(|| "/".into());
        let opts = {
            let cfg = self.cfg.read();
            let mut exclude = req.exclude.clone();
            // 만들고 있는 파일 자신은 넣지 않는다 (specs/04 §11).
            exclude.extend([format!("{}*", publish::PREFIX), format!("{}*", moves::BACKUP)]);
            CreateOpts {
                format,
                preset: req.preset,
                file_name: wanted.into(),
                password: req.password.clone(),
                encrypt_names: req.encrypt_names,
                split_bytes: req.split_bytes,
                threads: cfg.create.threads(self.low_power.load(Ordering::SeqCst)),
                normalize: cfg.create.normalize(),
                exclude,
                store_compressed: cfg.create.store_compressed,
                solid: cfg.create.solid,
                follow_symlinks: req.follow_symlinks,
                utc_offset: Self::utc_offset(),
            }
        };
        let sources = Sources::packing(req.paths.clone(), req.follow_symlinks);
        self.produce(job, JobKind::Create(opts), sources, &dest, wanted, false, req.background).await
    }

    /// 파일을 만드는 작업의 공통 부분: 스테이징, 실행, 겹치지 않는 이름으로 게시.
    #[allow(clippy::too_many_arguments)]
    async fn produce(
        &self,
        job: &Arc<Job>,
        kind: JobKind,
        sources: Sources,
        dest: &Path,
        wanted: &str,
        interactive: bool,
        background: bool,
    ) -> Res<Created> {
        let slot = self.until_cancelled(job, async { Ok(self.jobs.slot().await) }).await?;
        self.jobs.set_phase(job, Phase::Running);
        let staging = {
            let (m, d, id) = (self.memory.clone(), dest.to_path_buf(), job.id.clone());
            self.blocking(move || Staging::create(&m, &d, &id)).await.map_err(|_| fail("dest", &text(dest)))?
        };
        let sources = Arc::new(sources);
        // 고친 파일은 원본에서 나온 것이므로 푼 파일과 같은 검사와 출처 표식을 거친다 (FR-ARC-077).
        let from = matches!(kind, JobKind::Repair(..)).then(|| sources.paths()[0].clone());
        let work = async {
            let mut s = self
                .open_session(kind, sources, Some(staging.path.clone()), background)
                .await
                .map_err(|e| explain(e, wanted))?;
            job.attach(s.sender());
            self.run_to_end(job, &mut s, wanted, &mut Keys::default(), interactive).await
        };
        let r = match self.until_cancelled(job, work).await {
            Ok(report) => {
                self.jobs.set_phase(job, Phase::Publishing);
                let (st, d, w, j) = (staging.path.clone(), dest.to_path_buf(), wanted.to_string(), job.clone());
                self.ctx
                    .blocking(move |p| {
                        let ops = p.file_ops.as_ref();
                        if let Some(from) = from {
                            approve(ops, &st, &from, &w)?;
                        }
                        let files = place_archive(ops, &st, &d, &w, &report.files, &|| j.is_cancelled())
                            .map_err(|e| move_fail(e, &w))?;
                        Ok(Created { files, report })
                    })
                    .await
            }
            Err(e) => Err(e),
        };
        self.blocking(move || staging.finish()).await;
        drop(slot);
        r
    }

    /// 손상된 ZIP의 중앙 디렉터리를 다시 만든다 (FR-ARC-086).
    pub async fn repair(&self, path: PathBuf, dest: Option<PathBuf>, interactive: bool) -> Res<Created> {
        let suffix = self.ctx.env.localizer.text("archive.repaired_suffix");
        let wanted = format!("{} {suffix}.zip", parts::folder_name(&file_name(&path)));
        let job = self.jobs.add(file_name(&path), "icon.archive");
        let r = async {
            let sources = Sources::reading(self.parts(&path).await?);
            let dest = dest.or_else(|| path.parent().map(PathBuf::from)).unwrap_or_else(|| "/".into());
            let read = self.read_opts(None, None, None).await;
            let kind = JobKind::Repair(read, wanted.clone());
            self.produce(&job, kind, sources, &dest, &wanted, interactive, false).await
        }
        .await;
        self.settle(&job, &r, |c| {
            (Self::created_text(c), self.notes(&c.report, &Published::default()), c.files.first())
        });
        r
    }
}

/// 게시할 위치.
enum Target {
    /// 스테이징 폴더가 이 폴더가 된다.
    Folder(PathBuf),
    /// 안의 것들을 이 폴더에 놓는다.
    Into(PathBuf),
    Exact(PathBuf),
}

/// 게시 전 검사와 출처 표식. 표식은 보이는 자리로 옮기기 전에 붙인다 (FR-ARC-077).
fn approve(ops: &dyn x_pal::FileOps, staging: &Path, source: &Path, name: &str) -> Res<()> {
    if !publish::inspect(staging).map_err(|e| io_fail(&e, name))? {
        tracing::error!("작업 프로세스의 출력이 정책을 어겨 버린다");
        return Err(fail("unsafe", name));
    }
    match ops.origin_mark(&text(source)) {
        Ok(Some(mark)) => ops.set_origin_mark(&text(staging), &mark).map_err(|_| fail("mark", name)),
        Ok(None) | Err(x_pal::PalError::Unsupported { .. }) => Ok(()),
        Err(_) => Err(fail("mark", name)),
    }
}

/// 만든 파일(분할이면 여러 개)을 겹치지 않는 번호로 함께 옮긴다.
fn place_archive(
    ops: &dyn x_pal::FileOps,
    staging: &Path,
    dest: &Path,
    wanted: &str,
    files: &[String],
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<PathBuf>, MoveError> {
    for n in 1..100_000 {
        let base = if n == 1 { wanted.to_string() } else { numbered_name(wanted, n) };
        // 분할이면 `.001`이 붙어 있다. 워커가 준 이름은 뒤의 조각 번호만 쓴다.
        let steps: Vec<moves::Step> = files
            .iter()
            .map(|f| {
                let tail = f.strip_prefix(wanted).filter(|t| t.bytes().all(|b| b == b'.' || b.is_ascii_digit()));
                moves::Step {
                    from: staging.join(Path::new(f).file_name().unwrap_or_default()),
                    to: dest.join(format!("{base}{}", tail.unwrap_or_default())),
                    over: false,
                }
            })
            .collect();
        // 나눈 파일과 나누지 않은 파일이 섞여 보이지 않게 둘 다 본다.
        if publish::exists(&dest.join(&base)) || steps.iter().any(|s| publish::exists(&s.to)) {
            continue;
        }
        match moves::run(ops, staging, &steps, true, cancel) {
            // 그 사이에 누가 같은 이름을 만들었다. 모두 되돌렸으니 옮길 것을 제자리로 돌리고 다음 번호로 간다.
            Err(MoveError::Taken) => moves::unback(staging, &steps)?,
            r => return r.map(|m| m.into_iter().map(|m| m.to).collect()),
        }
    }
    Err(MoveError::Taken)
}
