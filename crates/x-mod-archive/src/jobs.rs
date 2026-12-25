//! 작업 목록과 대기열 (FR-ARC-060–064).

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use parking_lot::Mutex;
use serde_json::json;
use tokio::sync::{Notify, watch};
use x_core::ModuleContext;
use x_i18n::LocalizedText;
use x_ipc::Sender;
use x_ipc::archive::{Progress, ToWorker};
use x_viewmodel::archive::{JobVm, JobsVm, VIEW_JOBS};
use x_viewmodel::{ActionVm, TileJobVm, TileState, TileVm};

use crate::ask::size;

/// 패널 타일 아래에 보이는 작업 수.
const MAX_TILE_JOBS: usize = 3;

/// 끝난 작업을 진행 창에 남겨 두는 개수.
const KEEP_DONE: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Queued,
    Running,
    /// 사용자의 답을 기다린다.
    Asking,
    Publishing,
    Done,
    Failed,
    Cancelled,
}

impl Phase {
    pub fn live(self) -> bool {
        !matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug)]
struct State {
    phase: Phase,
    progress: Progress,
    /// 쓰기 시작한 때와, 멈춰 있던 시간.
    began: Option<Instant>,
    idle: std::time::Duration,
    paused_at: Option<Instant>,
    detail: String,
    notes: Vec<String>,
}

pub struct Job {
    pub id: String,
    pub title: String,
    icon: &'static str,
    st: Mutex<State>,
    paused: AtomicBool,
    cancel: watch::Sender<bool>,
    tx: Mutex<Option<Sender>>,
    started: Instant,
}

impl Job {
    pub async fn cancelled(&self) {
        let mut rx = self.cancel.subscribe();
        let _ = rx.wait_for(|c| *c).await;
    }

    /// 취소를 눌렀는가. 게시하는 동안 항목 사이마다 본다 (FR-ARC-062).
    pub fn is_cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    pub fn note(&self, notes: Vec<String>) {
        self.st.lock().notes = notes;
    }

    pub fn notes(&self) -> Vec<String> {
        self.st.lock().notes.clone()
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn detail_text(&self) -> String {
        self.st.lock().detail.clone()
    }

    /// 멈춰 있던 시간을 뺀 실제 작업 시간.
    pub fn active(&self) -> std::time::Duration {
        let s = self.st.lock();
        let idle = s.idle + s.paused_at.map_or_else(Default::default, |p| p.elapsed());
        s.began.map_or_else(Default::default, |b| b.elapsed().saturating_sub(idle))
    }

    pub fn elapsed(&self) -> std::time::Duration {
        self.started.elapsed()
    }

    /// 진행 중인 워커와의 통로. 정지와 취소를 바로 전한다.
    pub fn attach(&self, tx: Sender) {
        if self.is_paused() {
            let _ = tx.send(&ToWorker::Pause(true));
        }
        *self.tx.lock() = Some(tx);
    }

    /// 속도(바이트/초)와 남은 시간(초).
    fn pace(&self) -> Option<(u64, Option<u64>)> {
        let s = self.st.lock();
        let idle = s.idle + s.paused_at.map_or_else(Default::default, |p| p.elapsed());
        let t = s.began?.elapsed().saturating_sub(idle).as_secs_f64();
        if t < 0.5 || s.progress.bytes == 0 {
            return None;
        }
        let rate = (s.progress.bytes as f64 / t) as u64;
        let left = s.progress.total_bytes.checked_sub(s.progress.bytes).filter(|_| s.progress.total_bytes > 0);
        Some((rate, left.and_then(|l| l.checked_div(rate))))
    }
}

pub struct Jobs {
    ctx: ModuleContext,
    list: Mutex<Vec<Arc<Job>>>,
    queue: Mutex<Queue>,
    wake: Notify,
    next: AtomicU64,
    /// 진행 창이 열려 있다. 닫혀 있으면 진행 뷰 모델을 만들지 않는다.
    window: AtomicBool,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<u64>,
    running: usize,
    max: usize,
}

/// 대기열의 자리. 버리면 다음 작업이 시작한다.
pub struct Slot {
    jobs: Arc<Jobs>,
    ticket: u64,
    running: bool,
}

impl Drop for Slot {
    fn drop(&mut self) {
        {
            let mut q = self.jobs.queue.lock();
            if self.running {
                q.running -= 1;
            } else {
                q.waiting.retain(|t| *t != self.ticket);
            }
        }
        self.jobs.wake.notify_waiters();
    }
}

impl Jobs {
    pub fn new(ctx: ModuleContext, max: usize) -> Arc<Self> {
        let j = Arc::new(Self {
            ctx,
            list: Mutex::default(),
            queue: Mutex::new(Queue { max, ..Queue::default() }),
            wake: Notify::new(),
            next: AtomicU64::new(1),
            window: AtomicBool::new(false),
        });
        j.publish();
        j
    }

    pub fn set_max(&self, max: usize) {
        self.queue.lock().max = max;
        self.wake.notify_waiters();
    }

    /// 새 작업. ID는 스테이징 폴더 이름에도 쓰이므로 다시 시작해도 겹치지 않게 시각을 섞는다.
    pub fn add(&self, title: String, icon: &'static str) -> Arc<Job> {
        let n = self.next.fetch_add(1, Ordering::SeqCst);
        let job = Arc::new(Job {
            id: format!("{:x}-{n}", x_core::unix_now()),
            title,
            icon,
            st: Mutex::new(State {
                phase: Phase::Queued,
                progress: Progress::default(),
                began: None,
                idle: Default::default(),
                paused_at: None,
                detail: String::new(),
                notes: Vec::new(),
            }),
            paused: AtomicBool::new(false),
            cancel: watch::Sender::new(false),
            tx: Mutex::new(None),
            started: Instant::now(),
        });
        {
            let mut l = self.list.lock();
            l.push(job.clone());
            let done = l.iter().filter(|j| !j.st.lock().phase.live()).count();
            let mut drop_n = done.saturating_sub(KEEP_DONE);
            l.retain(|j| {
                let gone = drop_n > 0 && !j.st.lock().phase.live();
                drop_n -= usize::from(gone);
                !gone
            });
        }
        self.publish();
        job
    }

    /// 차례를 기다린다. 먼저 온 작업이 먼저 시작한다.
    pub async fn slot(self: &Arc<Self>) -> Slot {
        let ticket = self.next.fetch_add(1, Ordering::SeqCst);
        self.queue.lock().waiting.push_back(ticket);
        let mut slot = Slot { jobs: self.clone(), ticket, running: false };
        loop {
            let woken = self.wake.notified();
            tokio::pin!(woken);
            // 확인하기 전에 등록해 두어야 그 사이의 알림을 놓치지 않는다.
            woken.as_mut().enable();
            {
                let mut q = self.queue.lock();
                if q.waiting.front() == Some(&ticket) && q.running < q.max {
                    q.waiting.pop_front();
                    q.running += 1;
                    slot.running = true;
                }
            }
            if slot.running {
                // 자리가 더 있으면 다음 차례도 시작할 수 있다.
                self.wake.notify_waiters();
                return slot;
            }
            woken.await;
        }
    }

    pub fn set_phase(&self, job: &Job, phase: Phase) {
        {
            let mut s = job.st.lock();
            s.phase = phase;
            if phase == Phase::Running {
                s.began.get_or_insert_with(Instant::now);
            }
        }
        if !phase.live() {
            *job.tx.lock() = None;
        }
        self.publish();
    }

    pub fn progress(&self, job: &Job, p: Progress) {
        job.st.lock().progress = p;
        self.publish();
    }

    /// 끝난 작업의 한 줄과 알릴 항목들.
    pub fn finish(&self, job: &Job, phase: Phase, detail: String, notes: Vec<String>) {
        {
            let mut s = job.st.lock();
            s.detail = detail;
            s.notes = notes;
        }
        self.set_phase(job, phase);
    }

    fn live(&self) -> Vec<Arc<Job>> {
        self.list.lock().iter().filter(|j| j.st.lock().phase.live()).cloned().collect()
    }

    pub fn count(&self) -> usize {
        self.live().len()
    }

    pub fn is_idle(&self) -> bool {
        self.live().is_empty()
    }

    /// 정지와 재개 (FR-ARC-061). `id`가 없으면 전체다. 바뀐 상태를 돌려준다.
    pub fn toggle_pause(&self, id: Option<&str>) -> Option<bool> {
        let jobs: Vec<_> = self.live().into_iter().filter(|j| id.is_none_or(|i| i == j.id)).collect();
        // 하나라도 돌고 있으면 모두 멈춘다.
        let pause = jobs.iter().any(|j| !j.is_paused());
        for j in &jobs {
            if j.paused.swap(pause, Ordering::SeqCst) == pause {
                continue;
            }
            let mut s = j.st.lock();
            if pause {
                s.paused_at = Some(Instant::now());
            } else if let Some(p) = s.paused_at.take() {
                s.idle += p.elapsed();
            }
            drop(s);
            if let Some(tx) = j.tx.lock().as_ref() {
                let _ = tx.send(&ToWorker::Pause(pause));
            }
        }
        self.publish();
        (!jobs.is_empty()).then_some(pause)
    }

    /// 취소 (FR-ARC-062). `id`가 없으면 가장 최근 작업이다.
    pub fn cancel(&self, id: Option<&str>) -> bool {
        let live = self.live();
        let job = match id {
            Some(i) => live.iter().find(|j| j.id == i),
            None => live.last(),
        };
        job.map(|j| j.cancel.send_replace(true)).is_some()
    }

    pub fn cancel_all(&self) {
        for j in self.live() {
            j.cancel.send_replace(true);
        }
    }

    pub fn show(&self) {
        self.window.store(true, Ordering::SeqCst);
        self.send(true);
    }

    pub fn closed(&self) {
        self.window.store(false, Ordering::SeqCst);
    }

    fn text(&self, t: LocalizedText) -> String {
        self.ctx.env.localizer.render(&t)
    }

    fn duration(&self, s: u64) -> String {
        let key = if s < 60 { "archive.job.seconds" } else { "archive.job.minutes" };
        self.text(LocalizedText::new(key).arg("n", if s < 60 { s.max(1) } else { s.div_ceil(60) }))
    }

    fn detail(&self, j: &Job) -> String {
        let (phase, p, done) = {
            let s = j.st.lock();
            (s.phase, s.progress.clone(), s.detail.clone())
        };
        let phase_text = |k: &str| self.ctx.env.localizer.text(&format!("archive.phase.{k}"));
        match phase {
            _ if !phase.live() => return done,
            _ if j.is_paused() => return phase_text("paused"),
            Phase::Queued => return phase_text("queued"),
            Phase::Asking => return phase_text("asking"),
            Phase::Publishing => return phase_text("publishing"),
            _ => {}
        }
        let mut v = vec![if p.total_bytes > 0 {
            format!("{} / {}", size(p.bytes), size(p.total_bytes))
        } else {
            size(p.bytes)
        }];
        if p.total_entries > 0 {
            v.push(
                self.text(LocalizedText::new("archive.job.entries").arg("n", p.entries).arg("total", p.total_entries)),
            );
        }
        if let Some((rate, left)) = j.pace() {
            v.push(format!("{}/s", size(rate)));
            v.extend(left.map(|s| self.text(LocalizedText::new("archive.job.left").arg("time", self.duration(s)))));
        }
        if !p.current.is_empty() {
            v.push(p.current);
        }
        v.join(" · ")
    }

    fn fraction(j: &Job) -> Option<f32> {
        let s = j.st.lock();
        let p = &s.progress;
        (p.total_bytes > 0).then(|| (p.bytes as f64 / p.total_bytes as f64).min(1.0) as f32)
    }

    pub fn vms(&self) -> Vec<JobVm> {
        let action = |key: &str, cmd: &str, id: &str| ActionVm {
            label: self.ctx.env.localizer.text(key),
            command: cmd.into(),
            args_json: json!({ "id": id }).to_string(),
        };
        let list = self.list.lock().clone();
        list.iter()
            .rev()
            .map(|j| {
                let running = j.st.lock().phase.live();
                let pause = if j.is_paused() { "archive.button.resume" } else { "archive.button.pause" };
                JobVm {
                    id: j.id.clone(),
                    icon: j.icon.into(),
                    title: j.title.clone(),
                    detail: self.detail(j),
                    fraction: Self::fraction(j).filter(|_| running),
                    running,
                    buttons: if running {
                        vec![
                            action(pause, "archive.job.pause", &j.id),
                            action("archive.button.cancel", "archive.job.cancel", &j.id),
                        ]
                    } else {
                        vec![]
                    },
                    notes: j.st.lock().notes.clone(),
                }
            })
            .collect()
    }

    fn send(&self, show: bool) {
        let l = &self.ctx.env.localizer;
        let vm =
            JobsVm { show, title: l.text("archive.jobs.title"), empty: l.text("archive.jobs.empty"), jobs: self.vms() };
        if let Ok(v) = serde_json::to_value(vm) {
            self.ctx.env.shell.view(VIEW_JOBS, v);
        }
    }

    fn publish(&self) {
        let live = self.live();
        let (bus, l) = (&self.ctx.env.bus, &self.ctx.env.localizer);
        bus.set("archive.job.active", json!(!live.is_empty()));
        bus.set("archive.job.count", json!(live.len()));
        let subtitle = match &live[..] {
            [] => l.text("archive.tile.drop"),
            [one] => match Self::fraction(one) {
                Some(f) => format!("{:.0}%", f * 100.0),
                None => self.detail(one),
            },
            many => self.text(LocalizedText::new("archive.tile.jobs").arg("n", many.len())),
        };
        // 패널에는 몇 개만 보인다. 나머지는 진행 창에 있다.
        let running = self.vms().into_iter().filter(|j| j.running).take(MAX_TILE_JOBS);
        let jobs = running
            .map(|j| TileJobVm { id: j.id, title: j.title, detail: j.detail, fraction: j.fraction, buttons: j.buttons })
            .collect();
        let tile = TileVm {
            id: "archive".into(),
            title: l.text("module.archive.title"),
            subtitle,
            icon: "icon.archive".into(),
            state: if live.is_empty() { TileState::Off } else { TileState::Busy },
            command: "archive.job.show".into(),
            args_json: String::new(),
            cols: 1,
            rows: 1,
            jobs,
        };
        bus.set("ui.tiles.archive", json!([tile]));
        if self.window.load(Ordering::SeqCst) {
            self.send(false);
        }
    }

    /// 언로드: 신호를 쉬는 상태로 되돌린다 (specs/04 §9).
    pub fn retire(&self) {
        let bus = &self.ctx.env.bus;
        bus.set("archive.job.active", json!(false));
        bus.set("archive.job.count", json!(0));
    }
}
