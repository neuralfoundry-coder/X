//! 액션 실행과 보유 표 (specs/09 §8.4). 규칙마다 줄 하나가 있어 진입과 종료의 순서가 섞이지 않는다.

use std::sync::Arc;

use tokio::sync::{mpsc, oneshot};
use x_core::command::{CommandError, Invocation, Origin, Undo, UndoSupport};
use x_i18n::LocalizedText;

use crate::engine::{Core, Effect, Engine, target_group};
use crate::host::*;
use crate::rules::{Action, OnExit, Rule};

/// 규칙마다 자기 요청을 만드는 커맨드 (specs/09 §8.4). 되돌리면 그 요청만 없어지고, 겹침은 모듈이 정한다.
const OWNER_SCOPED: &[&str] = &["power.awake.start", "power.charge.set-limit", "context.profile.activate"];

pub(crate) enum JobKind {
    Enter,
    Exit,
    Fire,
    Manual,
}

/// 실행한 기록과 되돌리기 정보.
pub(crate) type ManualReply = oneshot::Sender<(Record, Vec<Undo>)>;

pub(crate) struct Job {
    pub rule: Arc<Rule>,
    pub kind: JobKind,
    pub record: Record,
    pub chain: Vec<String>,
    pub dry: bool,
    pub reply: Option<ManualReply>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    /// 지금 유효한 값.
    Active,
    /// 실행했지만 뒤의 규칙이 덮었다.
    Covered,
    /// 우선순위가 낮아 아직 실행하지 않았다.
    Waiting,
}

/// 상태 규칙이 붙잡은 대상 하나.
pub(crate) struct Hold {
    rule: String,
    name: String,
    action: Action,
    group: String,
    priority: i32,
    /// 진입한 순서.
    seq: u64,
    /// 실행한 순서.
    ran: u64,
    owner_scoped: bool,
    revert: bool,
    slot: Slot,
    undos: Vec<Undo>,
    yielded: bool,
    /// 진입 뒤 같은 대상에 규칙의 다른 실행이 있었다.
    disturbed: bool,
}

impl Core {
    /// 사용자가 같은 대상을 직접 바꿨다. 그 대상의 보유는 양보한다 (FR-CTX-067).
    pub(crate) fn yield_to_user(&mut self, command: &str, unix: i64, fx: &mut Vec<Effect>) {
        let group = target_group(command);
        for h in self.holds.iter_mut().filter(|h| h.group == group && !h.yielded) {
            h.yielded = true;
            fx.push(Effect::Log(Record {
                ts: unix,
                rule: h.rule.clone(),
                name: h.name.clone(),
                event: EventKind::Yielded,
                reason: Some(LocalizedText::new("context.skip.yielded").arg("command", command)),
                cause: Cause::default(),
                values: vec![],
                actions: vec![log(&h.action, ActionResult::Yielded, None)],
            }));
        }
    }

    /// 상태 규칙 말고 다른 실행이 같은 대상을 건드렸다.
    fn disturb(&mut self, group: &str) {
        self.holds.iter_mut().filter(|h| h.group == group && !h.owner_scoped).for_each(|h| h.disturbed = true);
    }
}

fn log(a: &Action, result: ActionResult, detail: Option<LocalizedText>) -> ActionLog {
    ActionLog { command: a.run.clone(), result, detail }
}

fn outcome(a: &Action, r: &Result<Option<Undo>, CommandError>) -> ActionLog {
    match r {
        Ok(_) => log(a, ActionResult::Done, None),
        Err(e) => log(a, ActionResult::Failed, Some(e.message())),
    }
}

/// 마지막 것부터 되돌린다. 사용자가 그 사이 바꾼 값은 건드리지 않고, 하나라도 그랬으면 `Ignored`를 준다.
async fn revert(mut undos: Vec<Undo>) -> Result<(), CommandError> {
    let mut left = Ok(());
    while let Some(u) = undos.pop() {
        let run = (u.run)();
        match run.await {
            Err(CommandError::Ignored) => left = Err(CommandError::Ignored),
            r => r?,
        }
    }
    left
}

impl Engine {
    /// 규칙의 줄에 넣는다.
    pub(crate) fn submit(self: &Arc<Self>, c: &mut Core, job: Job) {
        let id = job.rule.id.clone();
        let tx = c.queues.entry(id).or_insert_with(|| {
            let (tx, mut rx) = mpsc::unbounded_channel::<Job>();
            let me = Arc::downgrade(self);
            self.runtime.spawn(async move {
                while let Some(job) = rx.recv().await {
                    let Some(e) = me.upgrade() else { return };
                    e.execute(job).await;
                }
            });
            tx
        });
        let _ = tx.send(job);
    }

    /// 조건과 무관하게 액션을 한 번 실행한다 (FR-CTX-033).
    pub async fn run_now(self: &Arc<Self>, id: &str) -> Option<(Record, Vec<Undo>)> {
        let (tx, rx) = oneshot::channel();
        {
            let mut c = self.core.lock();
            let rule = c.rules.iter().find(|r| r.id == id).cloned()?;
            let unix = self.unix();
            let record = Record {
                ts: unix,
                rule: rule.id.clone(),
                name: rule.name.clone(),
                event: EventKind::Manual,
                reason: None,
                cause: Cause::default(),
                values: c.values(&rule),
                actions: vec![],
            };
            if let Some(rt) = c.rt.get_mut(id) {
                rt.last_run = Some(unix);
            }
            let dry = rule.dry_run || c.settings.dry_run;
            let chain = vec![rule.id.clone()];
            self.submit(&mut c, Job { rule, kind: JobKind::Manual, record, chain, dry, reply: Some(tx) });
        }
        rx.await.ok()
    }

    async fn execute(self: &Arc<Self>, mut job: Job) {
        let mut undos = Vec::new();
        match job.kind {
            JobKind::Exit => self.exit(&mut job).await,
            _ => {
                let enter = matches!(job.kind, JobKind::Enter);
                let mut failed = false;
                for i in 0..job.rule.actions.len() {
                    let a = job.rule.actions[i].clone();
                    if failed && job.rule.stop_on_error {
                        job.record.actions.push(log(&a, ActionResult::Skipped, None));
                        continue;
                    }
                    let entry = if job.dry {
                        log(&a, ActionResult::WouldRun, None)
                    } else if enter {
                        self.enter_action(&job, &a).await
                    } else {
                        let r = self.call(&job.rule, &a, &job.chain).await;
                        self.core.lock().disturb(target_group(&a.run));
                        let entry = outcome(&a, &r);
                        undos.extend(r.ok().flatten());
                        entry
                    };
                    failed |= entry.result == ActionResult::Failed;
                    job.record.actions.push(entry);
                }
            }
        }
        self.report(&job.record);
        self.host.log(job.record.clone());
        self.host.changed();
        if let Some(tx) = job.reply {
            let _ = tx.send((job.record, undos));
        }
    }

    /// 실패를 알린다. 같은 규칙이 이어서 실패하면 처음 한 번만 알린다 (FR-CTX-075).
    fn report(&self, rec: &Record) {
        let mut c = self.core.lock();
        if !rec.failed() {
            if rec.actions.iter().any(|a| a.result == ActionResult::Done) {
                c.failing.remove(&rec.rule);
            }
            return;
        }
        let first = c.failing.insert(rec.rule.clone());
        drop(c);
        let detail = rec.actions.iter().find_map(|a| a.detail.clone());
        if first {
            self.host.notify(Notice::Failed {
                rule: rec.rule.clone(),
                name: rec.name.clone(),
                reason: detail.unwrap_or_else(|| LocalizedText::new("context.skip.failed")),
            });
        }
    }

    /// 디스패처를 부른다. 시한이 지나면 실패다. 도중에 끊으면 모듈이 어중간한 상태로 남을 수 있으므로
    /// 실행은 끝까지 두고, 늦게 성공한 것은 되돌린다 (FR-CTX-069).
    async fn call(&self, rule: &Rule, a: &Action, chain: &[String]) -> Result<Option<Undo>, CommandError> {
        let mut inv = Invocation::new(a.run.as_str(), Origin::Rule(rule.id.clone()));
        inv.args = a.args.clone();
        inv.context.rule_priority = rule.priority;
        let (timeout, causal) = {
            let mut c = self.core.lock();
            let s = (c.settings.action_timeout, c.settings.causal_window.as_millis() as u64);
            let until = self.now() + s.0.as_millis() as u64 + s.1;
            c.windows.push_back((until, chain.to_vec()));
            s
        };
        let host = self.host.clone();
        let mut task = self.runtime.spawn(async move { host.run(inv).await });
        let r = match tokio::time::timeout(timeout, &mut task).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(CommandError::failed("context.action.crashed")),
            Err(_) => {
                self.runtime.spawn(async move {
                    if let Ok(Ok(Some(undo))) = task.await {
                        let _ = (undo.run)().await;
                    }
                });
                Err(CommandError::failed("context.action.timeout"))
            }
        };
        let mut c = self.core.lock();
        if let Some(i) = c.windows.iter().rposition(|w| w.1 == chain) {
            c.windows.remove(i);
        }
        c.windows.push_back((self.now() + causal, chain.to_vec()));
        r
    }

    fn group_lock(&self, group: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.group_locks.lock().entry(group.to_string()).or_default().clone()
    }

    async fn enter_action(&self, job: &Job, a: &Action) -> ActionLog {
        let rule = &job.rule;
        let support = self.host.command(&a.run).map(|i| i.spec.undo).unwrap_or_default();
        let owner_scoped = support == UndoSupport::OwnerScoped || OWNER_SCOPED.contains(&a.run.as_str());
        let group = target_group(&a.run).to_string();
        let mut hold = Hold {
            rule: rule.id.clone(),
            name: rule.name.clone(),
            action: a.clone(),
            group: group.clone(),
            priority: rule.priority,
            seq: 0,
            ran: 0,
            owner_scoped,
            revert: a.on_exit != Some(OnExit::Keep),
            slot: Slot::Active,
            undos: vec![],
            yielded: false,
            disturbed: false,
        };
        let lock = self.group_lock(&group);
        let _g = if owner_scoped { None } else { Some(lock.lock().await) };
        if !owner_scoped {
            let mut c = self.core.lock();
            let outranked = c.holds.iter().any(|h| h.rivals(&rule.id, &group) && h.priority > rule.priority);
            if outranked {
                c.seq += 1;
                (hold.seq, hold.slot) = (c.seq, Slot::Waiting);
                c.holds.push(hold);
                return log(a, ActionResult::Waiting, None);
            }
        }
        let r = self.call(rule, a, &job.chain).await;
        let entry = outcome(a, &r);
        if let Ok(undo) = r {
            let mut c = self.core.lock();
            if !owner_scoped {
                let rivals = c.holds.iter_mut().filter(|h| h.rivals(&rule.id, &group) && h.slot == Slot::Active);
                rivals.for_each(|h| h.slot = Slot::Covered);
            }
            c.seq += 1;
            (hold.seq, hold.ran) = (c.seq, c.seq);
            hold.undos.extend(undo);
            c.holds.push(hold);
        }
        entry
    }

    async fn exit(&self, job: &mut Job) {
        let rule = job.rule.clone();
        loop {
            let hold = {
                let mut c = self.core.lock();
                let last = c.holds.iter().rposition(|h| h.rule == rule.id);
                last.map(|i| c.holds.remove(i))
            };
            let Some(h) = hold else { break };
            let entry = self.release(h, &job.chain).await;
            job.record.actions.push(entry);
        }
        let mut failed = false;
        for a in &rule.exits {
            let entry = if failed && rule.stop_on_error {
                log(a, ActionResult::Skipped, None)
            } else if job.dry {
                log(a, ActionResult::WouldRun, None)
            } else {
                let r = self.call(&rule, a, &job.chain).await;
                self.core.lock().disturb(target_group(&a.run));
                outcome(a, &r)
            };
            failed |= entry.result == ActionResult::Failed;
            job.record.actions.push(entry);
        }
    }

    /// 보유 하나를 놓는다. 표에서는 이미 빠져 있다.
    async fn release(&self, mut h: Hold, chain: &[String]) -> ActionLog {
        let undone = |r: Result<(), CommandError>, a: &Action| match r {
            Ok(()) => log(a, ActionResult::Reverted, None),
            Err(CommandError::Ignored) => log(a, ActionResult::Changed, None),
            Err(e) => log(a, ActionResult::RevertFailed, Some(e.message())),
        };
        let revertible = h.revert && !h.undos.is_empty();
        if h.owner_scoped {
            // 이 규칙의 요청만 없앤다. 양보했어도 사용자가 바꾼 것은 그대로 남는다.
            if !revertible {
                return log(&h.action, ActionResult::Kept, None);
            }
            let r = undone(revert(std::mem::take(&mut h.undos)).await, &h.action);
            return if h.yielded { log(&h.action, ActionResult::Yielded, None) } else { r };
        }
        if h.yielded {
            return log(&h.action, ActionResult::Yielded, None);
        }
        let lock = self.group_lock(&h.group);
        let _g = lock.lock().await;
        match h.slot {
            Slot::Waiting => return log(&h.action, ActionResult::Kept, None),
            Slot::Covered => {
                // 내 값은 이미 덮였다. 나를 덮은 보유가 끝날 때 내 이전 상태까지 되돌리게 넘긴다.
                let mut c = self.core.lock();
                let above = c.holds.iter_mut().filter(|o| o.group == h.group && o.ran > h.ran).min_by_key(|o| o.ran);
                if let Some(o) = above
                    && h.revert
                {
                    h.undos.append(&mut o.undos);
                    o.undos = h.undos;
                }
                return log(&h.action, ActionResult::Kept, None);
            }
            Slot::Active => {}
        }
        let mut entry = if h.disturbed {
            log(&h.action, ActionResult::Changed, None)
        } else if revertible {
            undone(revert(std::mem::take(&mut h.undos)).await, &h.action)
        } else {
            log(&h.action, ActionResult::Kept, None)
        };
        // 다음 순위의 값이 다시 유효해진다 (FR-CTX-026).
        let next = {
            let mut c = self.core.lock();
            let below = c.holds.iter().filter(|o| o.rivals(&h.rule, &h.group) && o.slot == Slot::Covered);
            let directly_below = below.max_by_key(|o| o.ran).map(|o| o.ran);
            let reverted = entry.result == ActionResult::Reverted;
            let top = c.holds.iter_mut().filter(|o| o.rivals(&h.rule, &h.group)).max_by_key(|o| (o.priority, o.seq));
            match top {
                Some(o) if reverted && o.slot == Slot::Covered && Some(o.ran) == directly_below => {
                    o.slot = Slot::Active;
                    None
                }
                Some(o) => Some((o.rule.clone(), o.seq, o.action.clone())),
                None => None,
            }
        };
        if let Some((id, seq, action)) = next {
            let rule = self.core.lock().rules.iter().find(|r| r.id == id).cloned();
            if let Some(rule) = rule {
                let r = self.call(&rule, &action, chain).await;
                let mut c = self.core.lock();
                c.seq += 1;
                let ran = c.seq;
                match r {
                    Ok(undo) => {
                        if let Some(o) = c.holds.iter_mut().find(|o| o.rule == id && o.seq == seq) {
                            // 이미 실행한 적이 있으면 처음 상태로 가는 되돌리기를 그대로 쓴다.
                            if o.undos.is_empty() {
                                o.undos.extend(undo);
                            }
                            (o.slot, o.ran) = (Slot::Active, ran);
                        }
                    }
                    Err(e) => entry.detail = Some(e.message()),
                }
            }
        }
        entry
    }
}

impl Hold {
    /// 다른 규칙이 같은 대상을 붙잡고 있는가. 양보한 것은 빠진다.
    fn rivals(&self, rule: &str, group: &str) -> bool {
        self.group == group && self.rule != rule && !self.owner_scoped && !self.yielded
    }
}
