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
use x_pal::{Capability, OsKind};

use crate::registry::Registry;
use crate::undo::UndoStack;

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
    /// CLI에서 `confirm`·`privileged`를 실행할 수 있게 사전 허용한 커맨드 (기기별, local.toml).
    pub cli_allowed: HashSet<CommandId>,
}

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

    pub fn registry(&self) -> parking_lot::RwLockReadGuard<'_, Registry> {
        self.registry.read()
    }

    pub fn manager(&self) -> &Arc<ModuleManager> {
        &self.manager
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    /// 실행 전 검사만 한다 (팔레트의 비활성 표시, `command.describe`).
    pub fn availability(&self, id: &CommandId) -> Result<(), CommandError> {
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
        if let Some(a) = self.activity.read().clone() {
            a(ActivityEvent {
                command: inv.command.to_string(),
                origin: inv.origin.label().to_string(),
                ok,
                error: outcome.as_ref().err().map(|e| format!("{e:?}").chars().take(80).collect()),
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

    /// 위험도 × 표면 규칙 (specs/10 §4.5 표).
    fn check_risk(&self, spec: &CommandSpec, inv: &Invocation) -> Result<(), CommandError> {
        let allowed = || self.policy.read().cli_allowed.contains(&spec.id);
        match (spec.risk, &inv.origin) {
            (Risk::Safe, Origin::Extension(_)) => {
                Err(CommandError::Denied { reason: "error.command.extension".into() })
            }
            (Risk::Safe, Origin::Url(_)) if !inv.context.confirmed => Err(CommandError::NeedsConfirmation),
            (Risk::Safe, _) => Ok(()),
            (Risk::Confirm, o) if o.is_user_surface() => {
                if inv.context.confirmed {
                    Ok(())
                } else {
                    Err(CommandError::NeedsConfirmation)
                }
            }
            (Risk::Confirm, Origin::Cli) | (Risk::Privileged, Origin::Cli) => {
                if allowed() {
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
            (_, Origin::Rule(_)) => Ok(()),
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
