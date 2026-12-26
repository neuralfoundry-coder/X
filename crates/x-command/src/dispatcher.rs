//! 디스패처 (specs/10 §8.1, 07 §7). 모든 표면의 호출이 여기를 지난다.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use x_core::bus::CoreEvent;
use x_core::manager::ModuleManager;
use x_core::*;
use x_i18n::LocalizedText;
use x_pal::{Capability, OsKind, Permission};

use crate::registry::Registry;
use crate::undo::{RuleUndo, UndoStack};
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
    /// 오래 걸리는 커맨드의 진행률 (FR-CMD-034). 너무 자주 부르지 않는다.
    fn progress(&self, run: u64, inv: &Invocation, update: &ProgressUpdate) {
        let _ = (run, inv, update);
    }
}

/// 진행률을 이 간격보다 자주 알리지 않는다.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// 취소를 부탁한 뒤 핸들러가 스스로 끝내기를 기다리는 시간. 넘으면 실행을 버린다.
const CANCEL_GRACE: Duration = Duration::from_secs(2);

/// 실행 중인 호출 (진행률·취소).
#[derive(Clone, Debug)]
pub struct ActiveRun {
    pub run: u64,
    pub command: CommandId,
    pub origin: Origin,
    pub progress: Progress,
}

/// 실행 하나의 진행률을 호출한 쪽에도 돌려준다 (제어 API).
pub type RunProgressFn = Arc<dyn Fn(u64, &ProgressUpdate) + Send + Sync>;

/// 확장이 이 커맨드를 부르겠다고 매니페스트에 선언했는가: (확장 ID, 커맨드).
pub type ExtDeclaredFn = Arc<dyn Fn(&str, &CommandId) -> bool + Send + Sync>;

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

/// 규칙 승인의 출처 이름. 승인은 (규칙, 커맨드, 인자)에 묶이므로 인자의 지문을 붙인다 (FR-CTX-024).
/// 인자는 검증을 거친 정규형이어야 한다.
pub fn rule_trust_source(rule: &str, args: &ArgValues) -> String {
    use sha2::{Digest, Sha256};
    let json = serde_json::to_string(args).unwrap_or_default();
    let hash: String = Sha256::digest(json.as_bytes()).iter().take(16).map(|b| format!("{b:02x}")).collect();
    format!("{rule}#{hash}")
}

#[derive(Default)]
struct RunState {
    queues: HashMap<CommandId, Arc<tokio::sync::Mutex<()>>>,
    running: HashSet<CommandId>,
    aborts: HashMap<CommandId, tokio::task::AbortHandle>,
}

/// 막힌 이유와, 사용자가 무언가 하려 했을 때 부를 것.
pub type Lock = (LocalizedText, Arc<dyn Fn() + Send + Sync>);

pub struct Dispatcher {
    os: OsKind,
    registry: RwLock<Registry>,
    manager: Arc<ModuleManager>,
    core: RwLock<HashMap<String, Arc<dyn CoreHandler>>>,
    /// 담당 모듈이 꺼져 있어도 동작해야 하는 커맨드 (비상 해제 풀기).
    fallback: RwLock<HashMap<CommandId, Arc<dyn CoreHandler>>>,
    undo: UndoStack,
    policy: RwLock<Policy>,
    /// 있으면 끝내기 말고는 아무 커맨드도 실행하지 않는다 (이용약관 동의 전).
    locked: RwLock<Option<Lock>>,
    user: RwLock<HashMap<CommandId, UserCommand>>,
    trust: RwLock<Option<TrustFn>>,
    ext_declared: RwLock<Option<ExtDeclaredFn>>,
    next_run: AtomicU64,
    active: Mutex<BTreeMap<u64, ActiveRun>>,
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
            locked: RwLock::default(),
            user: RwLock::default(),
            trust: RwLock::new(None),
            ext_declared: RwLock::new(None),
            next_run: AtomicU64::new(1),
            active: Mutex::default(),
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

    pub fn is_pro(&self) -> bool {
        self.policy.read().pro
    }

    pub fn set_locked(&self, reason: Option<Lock>) {
        *self.locked.write() = reason;
    }

    pub fn set_policy(&self, p: Policy) {
        *self.policy.write() = p;
    }

    /// 커맨드를 거치지 않고 한 사용자 동작의 되돌리기를 쌓는다.
    pub fn push_undo(&self, command: CommandId, u: Undo) {
        self.undo.push(command, u);
    }

    pub fn policy(&self) -> Policy {
        self.policy.read().clone()
    }

    pub fn set_trust(&self, f: TrustFn) {
        *self.trust.write() = Some(f);
    }

    pub fn set_ext_declared(&self, f: ExtDeclaredFn) {
        *self.ext_declared.write() = Some(f);
    }

    pub fn active_runs(&self) -> Vec<ActiveRun> {
        self.active.lock().values().cloned().collect()
    }

    /// 실행을 취소한다. 이미 끝났으면 false.
    pub fn cancel(&self, run: u64) -> bool {
        let r = self.active.lock().get(&run).cloned();
        r.inspect(|r| r.progress.cancel()).is_some()
    }

    /// `commands.toml`의 프리셋·매크로를 다시 읽는다.
    pub fn set_user_commands(&self, file: &toml::Table) -> Vec<UserIssue> {
        let parsed = UserCommands::parse(file, &self.registry.read_recursive());
        let mut reg = self.registry.write();
        reg.set_user(parsed.items.iter().map(|(s, _)| s.clone()).collect());
        *self.user.write() = parsed.items.into_iter().map(|(s, u)| (s.id, u)).collect();
        parsed.issues
    }

    /// 스크립트 커맨드를 바꾼다. 실행은 `user`로 등록한 코어 처리기가 맡는다.
    pub fn set_scripts(&self, specs: Vec<CommandSpec>) {
        self.registry.write().set_scripts(specs);
    }

    /// 확장의 커맨드를 바꾼다. 실행은 `ext`로 등록한 코어 처리기가 맡는다.
    pub fn set_extensions(&self, specs: Vec<CommandSpec>) {
        self.registry.write().set_extensions(specs);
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
        let reg = self.registry.read_recursive();
        out.into_iter().filter_map(|c| reg.get(&c).map(|e| (c, e.spec.risk))).collect()
    }

    /// 이 호출이 실제로 실행할 커맨드와 인자. 프리셋과 매크로를 끝까지 푼다.
    pub fn targets_with_args(&self, id: &CommandId, args: &ArgValues) -> Vec<(CommandId, ArgValues, Risk)> {
        let mut out = Vec::new();
        let mut todo = vec![(id.clone(), args.clone())];
        while let Some((c, args)) = todo.pop() {
            if c.as_str() == "command.macro.run" {
                let name = args.get("name").and_then(ArgValue::as_str).unwrap_or_default();
                todo.push((CommandId::new(format!("user.macro.{name}")), ArgValues::new()));
                continue;
            }
            match self.user.read().get(&c) {
                Some(UserCommand::Preset(s)) => {
                    let mut a = args;
                    a.extend(s.args.clone());
                    todo.push((s.command.clone(), a));
                }
                Some(UserCommand::Macro { steps, .. }) => {
                    todo.extend(steps.iter().rev().map(|s| (s.command.clone(), s.args.clone())));
                }
                None => {
                    let reg = self.registry.read_recursive();
                    if let Some(e) = reg.get(&c) {
                        // 적은 모양(`"80%"`과 80)이 달라도 같은 값이면 같은 승인이다.
                        let mut a = args;
                        let _ = x_core::args::validate(&e.spec.args, &mut a);
                        let risk = e.spec.effective_risk(&a);
                        out.push((c, a, risk));
                    }
                }
            }
        }
        out
    }

    /// 이 잠금을 쥔 채 `availability` 같은 다른 읽기를 불러도 된다. 그래서 이 파일의 읽기는 모두
    /// `read_recursive`다. 보통 `read`면 그 사이 쓰기가 기다리기 시작했을 때 서로 영원히 기다린다.
    pub fn registry(&self) -> parking_lot::RwLockReadGuard<'_, Registry> {
        self.registry.read_recursive()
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
        let reg = self.registry.read_recursive();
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
    pub async fn run(self: &Arc<Self>, inv: Invocation) -> Result<Outcome, CommandError> {
        self.run_with(inv, None).await
    }

    fn progress_for(self: &Arc<Self>, run: u64, inv: &Invocation, watch: Option<RunProgressFn>) -> Progress {
        let (me, inv) = (Arc::downgrade(self), inv.clone());
        let last: Mutex<Option<Instant>> = Mutex::new(None);
        Progress::new(Box::new(move |u| {
            {
                let mut l = last.lock();
                // 마지막 값(100%)은 항상 전한다.
                if u.fraction != Some(1.0) && l.is_some_and(|t| t.elapsed() < PROGRESS_INTERVAL) {
                    return;
                }
                *l = Some(Instant::now());
            }
            if let Some(w) = &watch {
                w(run, &u);
            }
            if let Some(f) = me.upgrade().and_then(|d| d.feedback.read().clone()) {
                f.progress(run, &inv, &u);
            }
        }))
    }

    /// 호출 한 건을 처리하고 진행률을 `watch`로도 알린다.
    pub async fn run_with(
        self: &Arc<Self>,
        mut inv: Invocation,
        watch: Option<RunProgressFn>,
    ) -> Result<Outcome, CommandError> {
        let lock = self.locked.read().clone();
        if let Some((reason, tell)) = lock.filter(|_| inv.command.as_str() != "settings.app.quit") {
            // 사용자가 누른 것이면 왜 안 되는지 화면으로 보인다.
            if inv.origin.is_user_surface() {
                tell();
            }
            return Err(CommandError::Denied { reason });
        }
        let start = Instant::now();
        // 반복은 처음부터 실제로 실행할 커맨드로 바꾼다. 확인 문구, 위험도, 기록이 모두 그 커맨드의 것이 된다.
        let repeated = inv.command.as_str() == "command.history.repeat";
        if repeated && let Some(l) = self.repeat_of(&inv) {
            inv = l;
        }
        let run = self.next_run.fetch_add(1, Ordering::Relaxed);
        let progress = self.progress_for(run, &inv, watch);
        inv.context.progress = progress.clone();
        self.active.lock().insert(
            run,
            ActiveRun { run, command: inv.command.clone(), origin: inv.origin.clone(), progress: progress.clone() },
        );
        struct Active<'a>(&'a Dispatcher, u64);
        impl Drop for Active<'_> {
            fn drop(&mut self) {
                self.0.active.lock().remove(&self.1);
            }
        }
        let active = Active(self, run);
        let r = tokio::select! {
            r = async {
                if repeated {
                    self.check_repeat(&inv)?;
                }
                self.run_inner(&mut inv).await
            } => r,
            _ = async { progress.cancelled().await; tokio::time::sleep(CANCEL_GRACE).await } => {
                Err(CommandError::Cancelled)
            }
        };
        drop(active);
        inv.context.progress = Progress::default();
        let elapsed_us = start.elapsed().as_micros() as u64;
        let fb = self.feedback.read().clone();
        let outcome = match r {
            Ok(done) => {
                let undoable = done.undo.is_some();
                let mut undo_token = None;
                if let Some(f) = &fb {
                    f.done(&inv, done.feedback.as_ref(), undoable);
                }
                // 규칙이 실행한 커맨드는 사용자의 되돌리기 스택에 넣지 않고 그 규칙이 쓸 표로 돌려준다 (FR-CMD-038).
                if let Some(u) = done.undo {
                    let ran = match inv.command.as_str() {
                        "command.macro.run" => {
                            CommandId::new(format!("user.macro.{}", inv.str_arg("name").unwrap_or_default()))
                        }
                        _ => inv.command.clone(),
                    };
                    undo_token = self.keep_undo(&inv.origin, &ran, u);
                }
                Ok(Outcome {
                    status: OutcomeStatus::Done,
                    result: done.result,
                    message: done.feedback.map(|f| self.manager.env().localizer.render(&f.text)),
                    undoable,
                    undo_token,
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
            // 규칙이 뒤에서 실행한 것은 사용자가 "다시" 하려는 것이 아니다 (FR-CMD-036).
            if !matches!(inv.origin, Origin::Rule(_) | Origin::Internal) {
                // 암호 같은 민감한 인자를 메모리에 남기지 않는다 (FR-ARC-058). 다시 실행하면 새로 묻는다.
                if let Some(e) = self.registry.read_recursive().get(&inv.command) {
                    x_core::args::strip_sensitive(&e.spec.args, &mut inv.args);
                }
                *self.last.lock() = Some(inv);
            }
        }
        outcome
    }

    /// 되돌리기를 주인에게 맡긴다. 규칙이면 표를 돌려준다.
    fn keep_undo(&self, origin: &Origin, command: &CommandId, undo: Undo) -> Option<u64> {
        let Origin::Rule(rule) = origin else {
            self.undo.push(command.clone(), undo);
            return None;
        };
        Some(self.undo.hold(rule, command.clone(), &self.target_specs(command), undo))
    }

    fn target_specs(&self, id: &CommandId) -> Vec<CommandSpec> {
        let targets = self.targets(id);
        let reg = self.registry.read_recursive();
        targets.iter().filter_map(|(c, _)| reg.get(c).map(|e| e.spec.clone())).collect()
    }

    /// 규칙이 부른 커맨드를 되돌린다. 사용자가 그 뒤에 같은 대상을 바꿨으면 손대지 않고 `Ok(false)` (FR-CMD-039).
    pub async fn undo_rule(&self, token: u64) -> Result<bool, CommandError> {
        match self.undo.take(token) {
            None => Err(CommandError::NothingToUndo),
            Some(RuleUndo::Superseded) => Ok(false),
            Some(RuleUndo::Run(e)) => {
                let r = (e.undo.run)().await;
                if matches!(r, Err(CommandError::Unavailable { .. })) {
                    self.undo.put_back(token, &self.target_specs(&e.command), e);
                }
                r.map(|()| true)
            }
        }
    }

    pub fn forget_undo(&self, token: u64) {
        self.undo.take(token);
    }

    /// 규칙이 맡겨 둔 되돌리기 수 (진단용).
    pub fn held_undos(&self) -> usize {
        self.undo.held()
    }

    /// 마지막 커맨드를 부른 쪽의 호출로 바꾼 것. 앞의 실행에서는 커맨드와 인자만 가져온다.
    /// 출처, 클라이언트, 확인 여부를 물려받으면 남의 승인으로 실행하게 된다 (FR-CMD-041, 045).
    fn repeat_of(&self, inv: &Invocation) -> Option<Invocation> {
        let last = self.last.lock();
        let l = last.as_ref()?;
        Some(Invocation {
            command: l.command.clone(),
            args: l.args.clone(),
            origin: inv.origin.clone(),
            context: inv.context.clone(),
        })
    }

    /// 사용자의 작업을 다시 하는 것이므로, 안전한 커맨드라도 허용한 적 없는 바깥 호출이면 묻는다.
    fn check_repeat(&self, l: &Invocation) -> Result<(), CommandError> {
        if l.command.as_str() == "command.history.repeat" {
            return Err(CommandError::NothingToUndo);
        }
        for (id, args, _) in self.targets_with_args(&l.command, &l.args) {
            let target = self.registry.read_recursive().get(&id).map(|e| e.spec.clone());
            if let Some(mut t) = target {
                t.uses_os_grants = true;
                self.check_risk(&t, &Invocation { args, ..l.clone() })?;
            }
        }
        Ok(())
    }

    async fn run_inner(self: &Arc<Self>, inv: &mut Invocation) -> CmdResult {
        // 디스패처가 직접 맡는 커맨드
        match inv.command.as_str() {
            "command.history.undo" => {
                // 무엇을 되돌릴지 모르므로 OS 권한을 쓰는 커맨드로 다룬다 (FR-CMD-042, 045).
                let spec = CommandSpec { uses_os_grants: true, ..CommandSpec::new("command.history.undo", "") };
                self.check_risk(&spec, inv)?;
                return self.undo_last().await;
            }
            "command.history.repeat" => {
                let mut l = self.repeat_of(inv).ok_or(CommandError::NothingToUndo)?;
                self.check_repeat(&l)?;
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
            let reg = self.registry.read_recursive();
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
        if let Err(e) = self.check_risk(&spec, inv) {
            if e == CommandError::NeedsConfirmation && !self.core.read().contains_key(module) {
                self.manager.pin(inv).await;
            }
            return Err(e);
        }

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
        let r = match spec.concurrency {
            Concurrency::Ignore => {
                let _running = self.mark_running(&spec.id)?;
                exec.await
            }
            Concurrency::Queue => {
                let q = self.state.lock().queues.entry(spec.id.clone()).or_default().clone();
                let _g = q.lock().await;
                exec.await
            }
            Concurrency::Parallel => exec.await,
            Concurrency::CancelPrevious => {
                let handle = tokio::spawn(exec);
                // 취소로 이 실행을 버릴 때 떼어 낸 태스크도 멈춘다.
                struct AbortOnDrop(tokio::task::AbortHandle);
                impl Drop for AbortOnDrop {
                    fn drop(&mut self) {
                        self.0.abort();
                    }
                }
                let _abort = AbortOnDrop(handle.abort_handle());
                if let Some(prev) = self.state.lock().aborts.insert(spec.id.clone(), handle.abort_handle()) {
                    prev.abort();
                }
                match handle.await {
                    Ok(r) => r,
                    Err(e) if e.is_cancelled() => Err(CommandError::Cancelled),
                    Err(_) => Err(CommandError::ModuleFaulted { module: module.to_string() }),
                }
            }
        };
        if r.is_ok() && !matches!(inv.origin, Origin::Rule(_) | Origin::Internal) {
            self.undo.user_changed(&spec);
            self.manager.env().bus.emit(CoreEvent::UserChanged { command: spec.id.to_string() });
        }
        r
    }

    /// 실행 중 표시. 도중에 취소돼도 남지 않는다.
    fn mark_running<'a>(&'a self, id: &CommandId) -> Result<Running<'a>, CommandError> {
        if !self.state.lock().running.insert(id.clone()) {
            return Err(CommandError::Ignored);
        }
        Ok(Running(self, id.clone()))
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
            for (id, args, _) in self.targets_with_args(&s.command, &s.args) {
                let target = self.registry.read_recursive().get(&id).map(|e| e.spec.clone());
                if let Some(t) = target {
                    let mut step = inv.clone();
                    step.args = args;
                    self.check_risk(&t, &step)?;
                }
            }
        }
        let _running = self.mark_running(&spec.id)?;

        let total = steps.len();
        let mut undos = Vec::new();
        let mut failed: Option<(usize, CommandError)> = None;
        let mut failures = 0;
        for (i, s) in steps.into_iter().enumerate() {
            if inv.context.progress.is_cancelled() {
                failed.get_or_insert((i + 1, CommandError::Cancelled));
                failures += 1;
                break;
            }
            let title = self.registry.read_recursive().get(&s.command).map(|e| e.spec.title.clone());
            inv.context.progress.report(Some(i as f32 / total as f32), title);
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
            Some((n, e)) if stop_on_error || e == CommandError::Cancelled => {
                if let Some(u) = undo {
                    if matches!(inv.origin, Origin::Rule(_)) {
                        // 실패한 실행은 표를 돌려줄 수 없으므로 반쯤 바뀐 상태를 남기지 않고 바로 되돌린다.
                        let _ = (u.run)().await;
                    } else {
                        // 실패로 끝나도 이미 끝난 단계는 되돌릴 수 있어야 한다.
                        self.undo.push(spec.id.clone(), u);
                    }
                }
                if e == CommandError::Cancelled {
                    return Err(e);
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
        let risk = spec.effective_risk(&inv.args);
        // 허용은 커맨드에 묶이고 경로에는 묶이지 않는다. 밖에서 준 경로는 "항상 허용"이 있어도 매번 보여 주고 묻는다.
        let outside = matches!(inv.origin, Origin::Url(_)) || inv.context.client.is_some();
        if outside && !inv.context.confirmed && !given_paths(spec, &inv.args).is_empty() {
            return Err(CommandError::NeedsConfirmation);
        }
        match (risk, &inv.origin) {
            // 확장: 매니페스트에 선언한 것만, 사용자가 허용한 뒤에 (FR-CMD-044). 헬퍼 작업은 부를 수 없다.
            (r, Origin::Extension(ext)) => {
                let declared = self.ext_declared.read().as_ref().is_some_and(|f| f(ext, &spec.id));
                if !declared || r == Risk::Privileged {
                    Err(CommandError::Denied { reason: "error.command.extension".into() })
                } else if inv.context.confirmed {
                    Ok(())
                } else if r == Risk::Safe
                    && !spec.guarded
                    && !gives_target(spec, &inv.args)
                    && self.trusted("ext", ext, &spec.id)
                {
                    // 허용은 커맨드에 묶인다. 위험한 커맨드와 밖에서 준 경로·주소는 매번 보여 주고 묻는다.
                    Ok(())
                } else {
                    Err(CommandError::NeedsConfirmation)
                }
            }
            // `xctl`이 아닌 제어 API 클라이언트: 위험한 것은 매번, OS 권한을 쓰는 것은 클라이언트별로 (FR-CMD-045).
            (r, Origin::Cli) if inv.context.client.is_some() => {
                let client = inv.context.client.as_deref().unwrap_or_default();
                let free = r == Risk::Safe && (!spec.uses_os_grants || self.trusted("client", client, &spec.id));
                if free || inv.context.confirmed { Ok(()) } else { Err(CommandError::NeedsConfirmation) }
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
                if self.trusted("rule", &rule_trust_source(rule, &inv.args), &spec.id) {
                    Ok(())
                } else {
                    Err(CommandError::Denied { reason: "error.command.rule_not_allowed".into() })
                }
            }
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

/// 호출에 들어 있는 파일 경로 인자의 값.
pub fn given_paths(spec: &CommandSpec, args: &ArgValues) -> Vec<String> {
    let is_path = |k: &ArgKind| match k {
        ArgKind::Path => true,
        ArgKind::List { item } => matches!(**item, ArgKind::Path),
        _ => false,
    };
    let mut out = Vec::new();
    for v in spec.args.iter().filter(|a| is_path(&a.kind)).filter_map(|a| args.get(&a.name)) {
        match v {
            ArgValue::List(l) => out.extend(l.iter().filter_map(|v| v.as_str().map(String::from))),
            v => out.extend(v.as_str().map(String::from)),
        }
    }
    out
}

/// 파일 경로나 주소를 넘기는 호출인가. 경로로 선언하지 않은 글 인자(퀵링크 주소, 질의)의 값도 본다.
pub fn gives_target(spec: &CommandSpec, args: &ArgValues) -> bool {
    fn any(v: &ArgValue) -> bool {
        match v {
            ArgValue::Str(s) => target_like(s),
            ArgValue::List(l) => l.iter().any(any),
            _ => false,
        }
    }
    !given_paths(spec, args).is_empty() || args.contains_key("url") || args.values().any(any)
}

/// 경로나 주소로 읽힐 수 있는 글. 애매하면 그렇다고 본다: 한 번 더 물을 뿐이다.
fn target_like(s: &str) -> bool {
    let s = s.trim();
    let scheme = s.split_once(':').is_some_and(|(k, rest)| {
        k.starts_with(|c: char| c.is_ascii_alphabetic())
            && k.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
            && rest.starts_with(|c: char| !c.is_whitespace())
    });
    scheme || s.contains("://") || s.starts_with(['/', '~', '\\']) || s.starts_with("./") || s.starts_with("../")
}

/// 실행 중 표시 (중복 실행 "무시" 정책).
struct Running<'a>(&'a Dispatcher, CommandId);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.state.lock().running.remove(&self.1);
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

    async fn undo(&self, token: u64) -> Result<bool, CommandError> {
        let d = self.inner.read().as_ref().and_then(|w| w.upgrade());
        match d {
            Some(d) => d.undo_rule(token).await,
            None => Err(CommandError::failed("error.command.not_ready")),
        }
    }

    fn forget_undo(&self, token: u64) {
        if let Some(d) = self.inner.read().as_ref().and_then(|w| w.upgrade()) {
            d.forget_undo(token);
        }
    }
}
