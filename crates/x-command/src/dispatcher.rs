//! 디스패처 (specs/10 §8.1, 07 §7). 모든 표면의 호출이 여기를 지난다.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use x_core::bus::CoreEvent;
use x_core::manager::ModuleManager;
use x_core::*;
use x_i18n::LocalizedText;
use x_pal::{Capability, OsKind, Permission};

use crate::registry::Registry;
use crate::undo::UndoStack;
use crate::user::{UserCommand, UserCommands, UserIssue};

/// 코어 수준 커맨드 처리기 (`command.*`, `settings.*`처럼 모듈이 아닌 코어가 맡는 것).
#[async_trait]
pub trait CoreHandler: Send + Sync {
    async fn handle(&self, inv: Invocation) -> CmdResult;
}

/// 결과를 표면에 맞게 알린다 (specs/10 §7.2). 구현은 HUD를 띄우는 쪽.
pub trait FeedbackSink: Send + Sync {
    fn done(&self, inv: &Invocation, feedback: Option<&Feedback>, undoable: bool);
    fn failed(&self, inv: &Invocation, error: &CommandError);
}

/// 활동 기록 (FR-CMD-037). 커맨드 ID, 표면, 결과만 남긴다. 인자는 남기지 않는다.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityEvent {
    pub command: String,
    pub origin: String,
    pub ok: bool,
    pub error: Option<String>,
    pub elapsed_us: u64,
}

pub type ActivityFn = Arc<dyn Fn(ActivityEvent) + Send + Sync>;

/// 실행 정책.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    /// Pro 라이선스. M1에는 라이선스가 없으므로 false.
    pub pro: bool,
}

/// 사용자가 미리 허용한 호출인가: (종류 `url`·`cli`·`rule`, 출처, 커맨드). 기록은 기기별 `state.db`에 있다.
pub type TrustFn = Arc<dyn Fn(&str, &str, &CommandId) -> bool + Send + Sync>;

#[derive(Default)]
struct RunState {
    queues: HashMap<CommandId, Arc<tokio::sync::Mutex<()>>>,
    running: HashSet<CommandId>,
    aborts: HashMap<CommandId, tokio::task::AbortHandle>,
}

pub struct Dispatcher {
    os: OsKind,
    registry: RwLock<Registry>,
    manager: Arc<ModuleManager>,
    core: RwLock<HashMap<String, Arc<dyn CoreHandler>>>,
    /// 담당 모듈이 꺼져 있어도 동작해야 하는 커맨드 (비상 해제 풀기).
    fallback: RwLock<HashMap<CommandId, Arc<dyn CoreHandler>>>,
    undo: UndoStack,
    policy: RwLock<Policy>,
    user: RwLock<HashMap<CommandId, UserCommand>>,
    trust: RwLock<Option<TrustFn>>,
    state: Mutex<RunState>,
    last: Mutex<Option<Invocation>>,
    feedback: RwLock<Option<Arc<dyn FeedbackSink>>>,
    activity: RwLock<Option<ActivityFn>>,
}

impl std::fmt::Debug for Dispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dispatcher").finish_non_exhaustive()
    }
}

impl Dispatcher {
    pub fn new(os: OsKind, registry: Registry, manager: Arc<ModuleManager>) -> Arc<Self> {
        Arc::new(Self {
            os,
            registry: RwLock::new(registry),
            manager,
            core: RwLock::default(),
            fallback: RwLock::default(),
            undo: UndoStack::default(),
            policy: RwLock::default(),
            user: RwLock::default(),
            trust: RwLock::new(None),
            state: Mutex::default(),
            last: Mutex::new(None),
            feedback: RwLock::new(None),
            activity: RwLock::new(None),
        })
    }

    pub fn register_core(&self, module: &str, h: Arc<dyn CoreHandler>) {
        self.core.write().insert(module.to_string(), h);
    }

    pub fn register_fallback(&self, command: &str, h: Arc<dyn CoreHandler>) {
        self.fallback.write().insert(CommandId::new(command), h);
    }

    pub fn set_feedback(&self, f: Arc<dyn FeedbackSink>) {
        *self.feedback.write() = Some(f);
    }

    pub fn set_activity(&self, f: ActivityFn) {
        *self.activity.write() = Some(f);
    }

    pub fn set_policy(&self, p: Policy) {
        *self.policy.write() = p;
    }

    pub fn set_trust(&self, f: TrustFn) {
        *self.trust.write() = Some(f);
    }

    /// `commands.toml`의 프리셋·매크로를 다시 읽는다.
    pub fn set_user_commands(&self, file: &toml::Table) -> Vec<UserIssue> {
        let parsed = UserCommands::parse(file, &self.registry.read());
        let mut reg = self.registry.write();
        reg.set_user(parsed.items.iter().map(|(s, _)| s.clone()).collect());
        *self.user.write() = parsed.items.into_iter().map(|(s, u)| (s.id, u)).collect();
        parsed.issues
    }

    /// 실제로 실행될 커맨드들과 그 위험도. 신뢰 기록은 언제나 이 단위로 남긴다.
    /// 프리셋 이름에 남기면 나중에 내용만 바꿔 확인을 건너뛸 수 있다.
    pub fn targets(&self, id: &CommandId) -> Vec<(CommandId, Risk)> {
        let mut out: Vec<CommandId> = Vec::new();
        let mut todo = vec![id.clone()];
        while let Some(c) = todo.pop() {
            match self.user.read().get(&c) {
                Some(u) => todo.extend(u.targets()),
                None => out.push(c),
            }
        }
        let reg = self.registry.read();
        out.into_iter().filter_map(|c| reg.get(&c).map(|e| (c, e.spec.risk))).collect()
    }

    pub fn registry(&self) -> parking_lot::RwLockReadGuard<'_, Registry> {
        self.registry.read()
    }

    pub fn set_absent(&self, module: &str, ids: Vec<CommandId>) {
        self.registry.write().set_absent(module, ids);
    }

    pub fn manager(&self) -> &Arc<ModuleManager> {
        &self.manager
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    /// 실행 전 검사만 한다 (팔레트의 비활성 표시, `command.describe`).
    pub fn availability(&self, id: &CommandId) -> Result<(), CommandError> {
        let user = self.user.read().get(id).cloned();
        match user {
            Some(UserCommand::Preset(s)) => return self.availability(&s.command),
            Some(UserCommand::Macro { steps, stop_on_error }) => {
                if stop_on_error {
                    steps.iter().try_for_each(|s| self.availability(&s.command))?;
                }
                return Ok(());
            }
            None => {}
        }
        let reg = self.registry.read();
        let e = reg.get(id).ok_or_else(|| CommandError::UnknownCommand(id.to_string()))?;
        if e.spec.availability.grade(self.os) == Grade::X {
            return Err(CommandError::Unavailable {
                reason: LocalizedText::new("pal.common.unsupported"),
                capability: Capability::unsupported("pal.common.unsupported"),
            });
        }
        if !self.core.read().contains_key(e.module)
            && !self.manager.is_available(e.module)
            && !self.fallback.read().contains_key(id)
        {
            return Err(CommandError::ModuleDisabled { module: e.module.to_string() });
        }
        if e.spec.planned {
            return Err(CommandError::Unavailable {
                reason: LocalizedText::new("command.not_in_this_version"),
                capability: Capability::unsupported("command.not_in_this_version"),
            });
        }
        // 창을 다룰 수 없는 환경이면 배치 커맨드를 이유와 함께 비활성으로 보인다 (FR-WIN-083).
        // 권한이 없는 경우(Blocked)는 실행해 보고 안내해야 하므로 막지 않는다.
        if e.module == "window"
            && e.spec.permissions.contains(&Permission::Accessibility)
            && let Capability::Unsupported { reason } = self.manager.env().platform.windows.capabilities()
        {
            return Err(CommandError::Unavailable {
                reason: reason.clone(),
                capability: Capability::Unsupported { reason },
            });
        }
        Ok(())
    }

    /// 호출 한 건을 처리한다.
    pub async fn run(self: &Arc<Self>, mut inv: Invocation) -> Result<Outcome, CommandError> {
        let start = Instant::now();
        let r = self.run_inner(&mut inv).await;
        let elapsed_us = start.elapsed().as_micros() as u64;
        let fb = self.feedback.read().clone();
        let outcome = match r {
            Ok(done) => {
                let undoable = done.undo.is_some();
                if let Some(f) = &fb {
                    f.done(&inv, done.feedback.as_ref(), undoable);
                }
                // 규칙이 실행한 커맨드는 사용자의 되돌리기 스택에 넣지 않는다 (FR-CMD-038).
                if let Some(u) = done.undo
                    && !matches!(inv.origin, Origin::Rule(_))
                {
                    self.undo.push(inv.command.clone(), u);
                }
                Ok(Outcome {
                    status: OutcomeStatus::Done,
                    result: done.result,
                    message: done.feedback.map(|f| self.manager.env().localizer.render(&f.text)),
                    undoable,
                })
            }
            Err(e) => {
                if let Some(f) = &fb {
                    f.failed(&inv, &e);
                }
                Err(e)
            }
        };
        let ok = outcome.is_ok();
        // 화면 의도용 숨은 커맨드는 활동 기록에 남기지 않는다 (검색 글자마다 한 줄씩 쌓인다).
        if self.registry().get(&inv.command).is_some_and(|e| e.spec.hidden) {
            return outcome;
        }
        if let Some(a) = self.activity.read().clone() {
            a(ActivityEvent {
                command: inv.command.to_string(),
                origin: inv.origin.label().to_string(),
                ok,
                // 인자 값(파일 이름, 앱 이름)이 섞이지 않게 사유의 사전 키만 남긴다.
                error: outcome.as_ref().err().map(|e| e.message().key),
                elapsed_us,
            });
        }
        self.manager.env().bus.emit(CoreEvent::CommandRun {
            command: inv.command.to_string(),
            origin: inv.origin.label().to_string(),
            ok,
        });
        if ok && !inv.command.as_str().starts_with("command.history.") {
            self.manager.env().bus.set("command.last.id", serde_json::Value::String(inv.command.to_string()));
            *self.last.lock() = Some(inv);
        }
        outcome
    }

    async fn run_inner(self: &Arc<Self>, inv: &mut Invocation) -> CmdResult {
        // 디스패처가 직접 맡는 커맨드
        match inv.command.as_str() {
            "command.history.undo" => return self.undo_last().await,
            "command.history.repeat" => {
                let last = self.last.lock().clone();
                let Some(mut l) = last else { return Err(CommandError::NothingToUndo) };
                l.origin = inv.origin.clone();
                // 이전 실행의 확인을 물려받지 않는다 (FR-CMD-041).
                l.context.confirmed = inv.context.confirmed;
                return Box::pin(self.run_inner(&mut l)).await;
            }
            "command.macro.run" => {
                let name = inv.str_arg("name").unwrap_or_default();
                let id = CommandId::new(format!("user.macro.{name}"));
                if !self.user.read().contains_key(&id) {
                    return Err(CommandError::invalid("name", "command.macro.unknown"));
                }
                let mut m = inv.clone();
                m.command = id;
                m.args.clear();
                return Box::pin(self.run_inner(&mut m)).await;
            }
            _ => {}
        }
        let (spec, module) = {
            let reg = self.registry.read();
            let e = reg.get(&inv.command).ok_or_else(|| CommandError::UnknownCommand(inv.command.to_string()))?;
            (e.spec.clone(), e.module)
        };
        self.availability(&inv.command)?;
        x_core::args::validate(&spec.args, &mut inv.args)?;
        if spec.effective_tier(&inv.origin) == Tier::Pro && !self.policy.read().pro {
            return Err(CommandError::ProRequired);
        }
        let user = self.user.read().get(&spec.id).cloned();
        match user {
            // 티어·위험도·중복 정책은 대상 커맨드의 것을 그대로 쓴다.
            Some(UserCommand::Preset(s)) => {
                let mut t = inv.clone();
                t.command = s.command;
                t.args.extend(s.args);
                return Box::pin(self.run_inner(&mut t)).await;
            }
            Some(UserCommand::Macro { steps, stop_on_error }) => {
                return self.run_macro(&spec, inv, steps, stop_on_error).await;
            }
            None => {}
        }
        self.check_risk(&spec, inv)?;

        let core = self.core.read().get(module).cloned().or_else(|| {
            (!self.manager.is_available(module)).then(|| self.fallback.read().get(&spec.id).cloned()).flatten()
        });
        let manager = self.manager.clone();
        let exec = {
            let inv = inv.clone();
            async move {
                match core {
                    Some(h) => h.handle(inv).await,
                    None => manager.invoke(inv).await,
                }
            }
        };
        match spec.concurrency {
            Concurrency::Ignore => {
                if !self.state.lock().running.insert(spec.id.clone()) {
                    return Err(CommandError::Ignored);
                }
                let r = exec.await;
                self.state.lock().running.remove(&spec.id);
                r
            }
            Concurrency::Queue => {
                let q = self.state.lock().queues.entry(spec.id.clone()).or_default().clone();
                let _g = q.lock().await;
                exec.await
            }
            Concurrency::CancelPrevious => {
                let handle = tokio::spawn(exec);
                if let Some(prev) = self.state.lock().aborts.insert(spec.id.clone(), handle.abort_handle()) {
                    prev.abort();
                }
                match handle.await {
                    Ok(r) => r,
                    Err(e) if e.is_cancelled() => Err(CommandError::Cancelled),
                    Err(_) => Err(CommandError::ModuleFaulted { module: module.to_string() }),
                }
            }
        }
    }

    /// 단계를 차례로 실행한다 (FR-CMD-007). 되돌리기는 끝난 단계를 거꾸로 되돌리는 한 단위다.
    async fn run_macro(
        self: &Arc<Self>,
        spec: &CommandSpec,
        inv: &Invocation,
        steps: Vec<crate::user::Step>,
        stop_on_error: bool,
    ) -> CmdResult {
        // 반쯤 실행한 뒤 확인을 요구하지 않도록 허용 여부를 먼저 모두 본다.
        for s in &steps {
            for (id, _) in self.targets(&s.command) {
                let target = self.registry.read().get(&id).map(|e| e.spec.clone());
                if let Some(t) = target {
                    self.check_risk(&t, inv)?;
                }
            }
        }
        if !self.state.lock().running.insert(spec.id.clone()) {
            return Err(CommandError::Ignored);
        }
        // 도중에 취소돼도 실행 중 표시가 남지 않게 한다.
        struct Running<'a>(&'a Dispatcher, CommandId);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.state.lock().running.remove(&self.1);
            }
        }
        let _running = Running(self, spec.id.clone());

        let total = steps.len();
        let mut undos = Vec::new();
        let mut failed: Option<(usize, CommandError)> = None;
        let mut failures = 0;
        for (i, s) in steps.into_iter().enumerate() {
            let mut step = inv.clone();
            step.command = s.command;
            step.args = s.args;
            match Box::pin(self.run_inner(&mut step)).await {
                Ok(done) => undos.extend(done.undo),
                Err(e) => {
                    failures += 1;
                    failed.get_or_insert((i + 1, e));
                    if stop_on_error {
                        break;
                    }
                }
            }
        }
        let undo = (!undos.is_empty()).then(|| {
            let left = Arc::new(tokio::sync::Mutex::new(undos));
            Undo::new(spec.title.clone(), move || async move {
                let mut left = left.lock().await;
                // 되돌린 것부터 빼므로, 실패해서 다시 시도하면 남은 것만 되돌린다.
                while let Some(u) = left.last() {
                    (u.run)().await?;
                    left.pop();
                }
                Ok(())
            })
        });
        let mut done = Done::ok().result(serde_json::json!({ "steps": total, "failed": failures }));
        match failed {
            Some((n, e)) if stop_on_error => {
                // 실패로 끝나도 이미 끝난 단계는 되돌릴 수 있어야 한다.
                if let Some(u) = undo
                    && !matches!(inv.origin, Origin::Rule(_))
                {
                    self.undo.push(spec.id.clone(), u);
                }
                let reason = self.manager.env().localizer.render(&e.message());
                return Err(CommandError::Failed {
                    reason: LocalizedText::new("command.macro.step_failed").arg("step", n).arg("reason", reason),
                });
            }
            Some(_) => {
                done = done.feedback(Feedback::warning(
                    "icon.warning",
                    LocalizedText::new("command.macro.partial").arg("failed", failures).arg("total", total),
                ));
            }
            None => {
                done = done.feedback(Feedback::success("icon.command", LocalizedText::new("command.macro.done")));
            }
        }
        done.undo = undo;
        Ok(done)
    }

    fn trusted(&self, kind: &str, source: &str, id: &CommandId) -> bool {
        self.trust.read().as_ref().is_some_and(|f| f(kind, source, id))
    }

    /// 위험도 × 표면 규칙 (specs/10 §4.5 표).
    fn check_risk(&self, spec: &CommandSpec, inv: &Invocation) -> Result<(), CommandError> {
        match (spec.risk, &inv.origin) {
            (Risk::Safe, Origin::Extension(_)) => {
                Err(CommandError::Denied { reason: "error.command.extension".into() })
            }
            (Risk::Safe, Origin::Url(src)) if !inv.context.confirmed && !self.trusted("url", src, &spec.id) => {
                Err(CommandError::NeedsConfirmation)
            }
            (Risk::Safe, _) => Ok(()),
            (Risk::Confirm, o) if o.is_user_surface() => {
                if inv.context.confirmed {
                    Ok(())
                } else {
                    Err(CommandError::NeedsConfirmation)
                }
            }
            (Risk::Confirm, Origin::Cli) | (Risk::Privileged, Origin::Cli) => {
                if self.trusted("cli", "", &spec.id) {
                    Ok(())
                } else {
                    Err(CommandError::Denied { reason: "error.command.cli_not_allowed".into() })
                }
            }
            (Risk::Confirm | Risk::Privileged, Origin::Url(_)) => {
                if inv.context.confirmed {
                    Ok(())
                } else {
                    Err(CommandError::NeedsConfirmation)
                }
            }
            (Risk::Privileged, o) if o.is_user_surface() => Ok(()),
            (_, Origin::Internal) => Ok(()),
            (_, Origin::Rule(rule)) => {
                if self.trusted("rule", rule, &spec.id) {
                    Ok(())
                } else {
                    Err(CommandError::Denied { reason: "error.command.rule_not_allowed".into() })
                }
            }
            (_, Origin::Extension(_)) => Err(CommandError::Denied { reason: "error.command.extension".into() }),
            _ => Err(CommandError::NeedsConfirmation),
        }
    }

    async fn undo_last(&self) -> CmdResult {
        let Some(entry) = self.undo.pop() else { return Err(CommandError::NothingToUndo) };
        let label = entry.undo.label.clone();
        if let Err(e) = (entry.undo.run)().await {
            // 권한처럼 나중에 풀릴 수 있는 실패면 남겨 둔다. 창이 닫힌 경우처럼 영영 실패할 항목은
            // 남기면 그 아래 항목을 막으므로 버린다.
            if matches!(e, CommandError::Unavailable { .. }) {
                self.undo.restore(entry);
            }
            return Err(e);
        }
        Ok(Done::ok().feedback(Feedback::success(
            "icon.command.undo",
            LocalizedText::new("command.history.undone").arg("what", label.key),
        )))
    }
}

/// 늦게 묶이는 Invoker. 모듈 환경을 만들 때는 디스패처가 아직 없으므로 이것을 넣고 나중에 채운다.
#[derive(Default)]
pub struct LateInvoker {
    inner: RwLock<Option<std::sync::Weak<Dispatcher>>>,
}

impl LateInvoker {
    pub fn bind(&self, d: &Arc<Dispatcher>) {
        *self.inner.write() = Some(Arc::downgrade(d));
    }
}

#[async_trait]
impl Invoker for LateInvoker {
    async fn invoke(&self, inv: Invocation) -> Result<Outcome, CommandError> {
        let d = self.inner.read().as_ref().and_then(|w| w.upgrade());
        match d {
            Some(d) => d.run(inv).await,
            None => Err(CommandError::failed("error.command.not_ready")),
        }
    }
}
