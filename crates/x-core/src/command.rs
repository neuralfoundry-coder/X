//! 커맨드 정의, 호출, 결과 (specs/10 §8.2).

use std::collections::BTreeMap;
use std::fmt;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use x_i18n::LocalizedText;
use x_pal::{Capability, OsKind, PalError, Permission};

/// `<모듈>.<그룹>.<동작>` (18 §8.3). 소문자, 숫자, 하이픈.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CommandId(pub String);

impl CommandId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    /// 세 마디 규칙을 지키는가. 확장의 커맨드만 `ext.<역방향 도메인>.<이름>`으로 더 길다 (docs/10 §3.1).
    pub fn is_valid(s: &str) -> bool {
        let parts: Vec<_> = s.split('.').collect();
        (parts.len() == 3 || (parts.len() > 3 && parts[0] == "ext"))
            && parts.iter().all(|p| {
                !p.is_empty()
                    && !p.starts_with('-')
                    && !p.ends_with('-')
                    && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            })
    }

    pub fn module(&self) -> &str {
        self.0.split('.').next().unwrap_or("")
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CommandId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for CommandId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

/// 위험도 (FR-CMD-040).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    #[default]
    Safe,
    Confirm,
    Privileged,
}

/// 위험도를 올리는 인자 조건.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskWhen {
    /// 수치가 범위 밖이다. 수가 아닌 값도 밖으로 본다.
    Outside(f64, f64),
    /// 값이 같다.
    Equals(ArgValue),
    /// 값이 주어졌다.
    Given,
}

impl RiskWhen {
    fn matches(&self, v: &ArgValue) -> bool {
        match self {
            RiskWhen::Outside(lo, hi) => !v.as_f64().is_some_and(|x| (*lo..=*hi).contains(&x)),
            RiskWhen::Equals(e) => e == v,
            RiskWhen::Given => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RiskRule {
    pub arg: String,
    pub when: RiskWhen,
    pub risk: Risk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    #[default]
    Free,
    Pro,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UndoSupport {
    #[default]
    None,
    Supported,
    OwnerScoped,
}

/// 중복 실행 정책 (FR-CMD-035).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Concurrency {
    Ignore,
    #[default]
    Queue,
    CancelPrevious,
    /// 디스패처가 줄 세우지 않는다. 모듈이 자기 대기열을 가진다 (specs/04 FR-ARC-064).
    Parallel,
}

/// OS별 지원 등급 (08 §3). `X`면 검색에 나타나지 않는다 (FR-CMD-004).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Grade {
    #[default]
    A,
    B,
    C,
    X,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Availability {
    pub macos: Grade,
    pub windows: Grade,
    pub linux: Grade,
}

impl Availability {
    pub const ALL: Availability = Availability { macos: Grade::A, windows: Grade::A, linux: Grade::A };

    pub fn grade(&self, os: OsKind) -> Grade {
        match os {
            OsKind::Macos => self.macos,
            OsKind::Windows => self.windows,
            OsKind::Linux => self.linux,
        }
    }
}

/// 인자 타입 (specs/10 §8.2의 제한된 집합).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ArgKind {
    Bool,
    Int {
        min: Option<i64>,
        max: Option<i64>,
    },
    Float {
        min: Option<f64>,
        max: Option<f64>,
    },
    String,
    Enum {
        values: Vec<String>,
    },
    /// `2h`, `90s`, `1h30m`
    Duration,
    /// `07:00`, `오후 5시`
    Time,
    /// `80%`
    Percent,
    Path,
    List {
        item: Box<ArgKind>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArgSpec {
    pub name: String,
    pub kind: ArgKind,
    pub required: bool,
    pub default: Option<ArgValue>,
    /// 암호 등. 활동 기록에서 가리고 명령줄로 받지 않는다 (FR-CMD-013, 037).
    pub sensitive: bool,
    pub label: LocalizedText,
}

impl ArgSpec {
    pub fn new(name: &str, kind: ArgKind) -> Self {
        Self {
            name: name.to_string(),
            label: LocalizedText::new(format!("arg.{name}")),
            kind,
            required: false,
            default: None,
            sensitive: false,
        }
    }
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }
    pub fn sensitive(mut self) -> Self {
        self.sensitive = true;
        self
    }
    pub fn default(mut self, v: ArgValue) -> Self {
        self.default = Some(v);
        self
    }
}

/// 인자 값.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<ArgValue>),
}

impl ArgValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            ArgValue::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            ArgValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            ArgValue::Int(i) => Some(*i),
            ArgValue::Float(f) => Some(*f as i64),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            ArgValue::Int(i) => Some(*i as f64),
            ArgValue::Float(f) => Some(*f),
            _ => None,
        }
    }
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

pub type ArgValues = BTreeMap<String, ArgValue>;

/// 호출이 어디서 왔는가.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "origin", content = "id", rename_all = "snake_case")]
pub enum Origin {
    Hotkey,
    Palette,
    Panel,
    Settings,
    Hud,
    Rule(String),
    Cli,
    Url(String),
    Extension(String),
    /// 코어 내부 (복구, 시작 시 복원 등).
    Internal,
}

impl Origin {
    /// 사용자가 직접 조작한 표면인가 (단축키·팔레트·패널 등).
    pub fn is_user_surface(&self) -> bool {
        matches!(self, Origin::Hotkey | Origin::Palette | Origin::Panel | Origin::Settings | Origin::Hud)
    }
    pub fn label(&self) -> &'static str {
        match self {
            Origin::Hotkey => "hotkey",
            Origin::Palette => "palette",
            Origin::Panel => "panel",
            Origin::Settings => "settings",
            Origin::Hud => "hud",
            Origin::Rule(_) => "rule",
            Origin::Cli => "cli",
            Origin::Url(_) => "url",
            Origin::Extension(_) => "extension",
            Origin::Internal => "internal",
        }
    }
}

/// 범용 액션으로 받을 수 있는 선택의 종류 (specs/10 §8.2, FR-LAU-064).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SelectionKind {
    Text,
    Files,
    Image,
    Url,
}

/// 커맨드 정의 (FR-CMD-002).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandSpec {
    pub id: CommandId,
    pub title: LocalizedText,
    pub description: LocalizedText,
    /// 검색용 동의어 (사전 키 또는 그대로 쓸 단어).
    pub keywords: Vec<String>,
    pub icon: String,
    pub args: Vec<ArgSpec>,
    pub risk: Risk,
    pub tier: Tier,
    /// 규칙에서 부를 때의 티어 (FR-CMD-046). 없으면 `tier`.
    pub rule_tier: Option<Tier>,
    pub undo: UndoSupport,
    pub concurrency: Concurrency,
    pub availability: Availability,
    pub permissions: Vec<Permission>,
    pub uses_os_grants: bool,
    pub affects_signals: Vec<String>,
    /// 팔레트에 보이지 않는 내부 커맨드.
    pub hidden: bool,
    /// 인자 값에 따라 위험도가 올라가는 경우 (FR-CMD-040).
    #[serde(default)]
    pub risk_rules: Vec<RiskRule>,
    /// 선언만 하고 아직 구현하지 않았다. 사용할 수 없음으로 답하고 단축키도 가로채지 않는다.
    #[serde(default)]
    pub planned: bool,
    /// 받을 수 있는 선택. 값은 이름과 관계없이 종류에 맞는 첫 인자로 들어간다
    /// (파일은 `Path`·`List`, 글과 URL은 `String`).
    #[serde(default)]
    pub accepts: Vec<SelectionKind>,
    /// 확장이 부르면 위험도나 허용 기록과 상관없이 매번 묻는다 (FR-CMD-044). 이미 있는 파일을 다루거나 지우는 것,
    /// 화면이나 자료를 밖으로 보낼 수 있는 것, 나중에 다른 일을 하게 만드는 것에 단다.
    #[serde(default)]
    pub guarded: bool,
}

impl CommandSpec {
    /// 사전 키 `cmd.<id>.title`, `cmd.<id>.desc`를 쓰는 기본 정의.
    pub fn new(id: &str, icon: &str) -> Self {
        debug_assert!(CommandId::is_valid(id), "잘못된 커맨드 ID: {id}");
        Self {
            id: CommandId::new(id),
            title: LocalizedText::new(format!("cmd.{id}.title")),
            description: LocalizedText::new(format!("cmd.{id}.desc")),
            keywords: Vec::new(),
            icon: icon.to_string(),
            args: Vec::new(),
            risk: Risk::Safe,
            tier: Tier::Free,
            rule_tier: None,
            undo: UndoSupport::None,
            concurrency: Concurrency::Queue,
            availability: Availability::ALL,
            permissions: Vec::new(),
            uses_os_grants: false,
            affects_signals: Vec::new(),
            hidden: false,
            risk_rules: Vec::new(),
            planned: false,
            accepts: Vec::new(),
            guarded: false,
        }
    }
    /// `arg`가 `when`에 맞으면 위험도가 적어도 `risk`가 된다.
    pub fn risk_when(mut self, arg: &str, when: RiskWhen, risk: Risk) -> Self {
        self.risk_rules.push(RiskRule { arg: arg.to_string(), when, risk });
        self
    }
    /// 이 인자로 부를 때의 위험도. 규칙은 위험도를 올리기만 한다.
    pub fn effective_risk(&self, args: &ArgValues) -> Risk {
        self.risk_rules
            .iter()
            .filter(|r| args.get(&r.arg).is_some_and(|v| r.when.matches(v)))
            .map(|r| r.risk)
            .fold(self.risk, Risk::max)
    }
    pub fn arg(mut self, a: ArgSpec) -> Self {
        self.args.push(a);
        self
    }
    pub fn risk(mut self, r: Risk) -> Self {
        self.risk = r;
        self
    }
    pub fn tier(mut self, t: Tier) -> Self {
        self.tier = t;
        self
    }
    pub fn undoable(mut self) -> Self {
        self.undo = UndoSupport::Supported;
        self
    }
    pub fn concurrency(mut self, c: Concurrency) -> Self {
        self.concurrency = c;
        self
    }
    pub fn availability(mut self, a: Availability) -> Self {
        self.availability = a;
        self
    }
    pub fn permission(mut self, p: Permission) -> Self {
        self.permissions.push(p);
        self.uses_os_grants = true;
        self
    }
    pub fn keywords(mut self, k: &[&str]) -> Self {
        self.keywords.extend(k.iter().map(|s| s.to_string()));
        self
    }
    pub fn signals(mut self, s: &[&str]) -> Self {
        self.affects_signals.extend(s.iter().map(|s| s.to_string()));
        self
    }
    pub fn planned(mut self) -> Self {
        self.planned = true;
        self
    }
    pub fn accepts(mut self, k: &[SelectionKind]) -> Self {
        self.accepts.extend_from_slice(k);
        self
    }
    pub fn guarded(mut self) -> Self {
        self.guarded = true;
        self
    }
    pub fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }
    pub fn effective_tier(&self, origin: &Origin) -> Tier {
        match origin {
            Origin::Rule(_) => self.rule_tier.unwrap_or(self.tier),
            _ => self.tier,
        }
    }
}

/// 호출 시점의 문맥.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InvocationContext {
    pub active_app: Option<String>,
    /// 키 자동 반복으로 온 호출 (배치 커맨드는 무시한다, specs/02 §5).
    pub repeat: bool,
    /// 사용자가 확인 창에서 승인했다 (`confirm` 위험도, FR-CMD-041).
    #[serde(default)]
    pub confirmed: bool,
    /// 제어 API로 부른 프로그램의 실행 파일 경로. `xctl`이면 `None` (FR-CMD-045).
    #[serde(default)]
    pub client: Option<String>,
    /// 진행률과 취소 (FR-CMD-034).
    #[serde(skip)]
    pub progress: crate::progress::Progress,
    /// 규칙이 부른 호출이면 그 규칙의 우선순위. 모듈이 겹친 요청의 유효 값을 정할 때 쓴다 (specs/09 §8.4).
    #[serde(default)]
    pub rule_priority: i32,
    /// 부른 화면(팔레트, 패널 타일)이 실패 이유를 스스로 보인다. 버튼이 필요 없는 오류는 HUD로 띄우지 않는다.
    #[serde(skip)]
    pub shows_errors: bool,
}

/// 호출 한 건.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Invocation {
    pub command: CommandId,
    pub args: ArgValues,
    pub origin: Origin,
    pub context: InvocationContext,
}

impl Invocation {
    pub fn new(command: impl Into<CommandId>, origin: Origin) -> Self {
        Self { command: command.into(), args: ArgValues::new(), origin, context: Default::default() }
    }
    pub fn with_arg(mut self, k: &str, v: ArgValue) -> Self {
        self.args.insert(k.to_string(), v);
        self
    }
    pub fn str_arg(&self, k: &str) -> Option<&str> {
        self.args.get(k).and_then(ArgValue::as_str)
    }
    pub fn bool_arg(&self, k: &str) -> Option<bool> {
        self.args.get(k).and_then(ArgValue::as_bool)
    }
    pub fn i64_arg(&self, k: &str) -> Option<i64> {
        self.args.get(k).and_then(ArgValue::as_i64)
    }
    pub fn f64_arg(&self, k: &str) -> Option<f64> {
        self.args.get(k).and_then(ArgValue::as_f64)
    }
}

impl From<String> for CommandId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

/// HUD 피드백.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Feedback {
    pub kind: FeedbackKind,
    pub icon: String,
    pub text: LocalizedText,
    /// HUD 버튼: (라벨, 커맨드 ID)
    pub action: Option<(LocalizedText, CommandId)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FeedbackKind {
    Info,
    Success,
    Warning,
    Error,
}

impl Feedback {
    pub fn success(icon: &str, text: impl Into<LocalizedText>) -> Self {
        Self { kind: FeedbackKind::Success, icon: icon.into(), text: text.into(), action: None }
    }
    pub fn info(icon: &str, text: impl Into<LocalizedText>) -> Self {
        Self { kind: FeedbackKind::Info, icon: icon.into(), text: text.into(), action: None }
    }
    pub fn warning(icon: &str, text: impl Into<LocalizedText>) -> Self {
        Self { kind: FeedbackKind::Warning, icon: icon.into(), text: text.into(), action: None }
    }
    pub fn with_action(mut self, label: impl Into<LocalizedText>, cmd: &str) -> Self {
        self.action = Some((label.into(), CommandId::new(cmd)));
        self
    }
}

/// 되돌리기 동작. 핸들러가 이전 상태를 붙잡아 만든다.
/// 권한이 없어 실패하면 다시 시도할 수 있도록 여러 번 부를 수 있다.
pub type UndoFn = Box<dyn Fn() -> BoxFuture<'static, Result<(), CommandError>> + Send>;

/// 되돌리기 정보 (FR-CMD-032, 039).
pub struct Undo {
    pub label: LocalizedText,
    pub run: UndoFn,
}

impl fmt::Debug for Undo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Undo").field("label", &self.label).finish_non_exhaustive()
    }
}

impl Undo {
    pub fn new<F, Fut>(label: impl Into<LocalizedText>, f: F) -> Self
    where
        F: FnOnce() -> Fut + Clone + Send + 'static,
        Fut: std::future::Future<Output = Result<(), CommandError>> + Send + 'static,
    {
        Self { label: label.into(), run: Box::new(move || Box::pin((f.clone())())) }
    }
}

/// 핸들러의 성공 결과.
#[derive(Debug, Default)]
pub struct Done {
    pub result: Option<serde_json::Value>,
    pub feedback: Option<Feedback>,
    pub undo: Option<Undo>,
}

impl Done {
    pub fn ok() -> Self {
        Self::default()
    }
    pub fn feedback(mut self, f: Feedback) -> Self {
        self.feedback = Some(f);
        self
    }
    pub fn undo(mut self, u: Undo) -> Self {
        self.undo = Some(u);
        self
    }
    pub fn result(mut self, v: serde_json::Value) -> Self {
        self.result = Some(v);
        self
    }
}

/// 커맨드 실패. 사용자에게 보일 문구는 "무슨 일, 왜, 무엇을" 담는다 (04 §6.3).
#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "error", content = "detail", rename_all = "snake_case")]
pub enum CommandError {
    #[error("unknown command: {0}")]
    UnknownCommand(String),
    #[error("invalid argument {name}: {}", reason.key)]
    InvalidArg { name: String, reason: LocalizedText },
    #[error("unavailable: {}", reason.key)]
    Unavailable { reason: LocalizedText, capability: Capability },
    #[error("module disabled: {module}")]
    ModuleDisabled { module: String },
    #[error("module faulted: {module}")]
    ModuleFaulted { module: String },
    #[error("needs confirmation")]
    NeedsConfirmation,
    #[error("denied: {}", reason.key)]
    Denied { reason: LocalizedText },
    #[error("pro required")]
    ProRequired,
    #[error("failed: {}", reason.key)]
    Failed { reason: LocalizedText },
    #[error("cancelled")]
    Cancelled,
    #[error("ignored (already running)")]
    Ignored,
    #[error("nothing to undo")]
    NothingToUndo,
}

impl CommandError {
    pub fn failed(key: &str) -> Self {
        CommandError::Failed { reason: LocalizedText::new(key) }
    }
    pub fn invalid(name: &str, key: &str) -> Self {
        CommandError::InvalidArg { name: name.to_string(), reason: LocalizedText::new(key) }
    }

    /// HUD의 버튼으로 이어지거나 알릴 것이 없는 오류. 부른 화면이 대신 보여 줄 수 없다.
    pub fn needs_hud(&self) -> bool {
        matches!(
            self,
            CommandError::NeedsConfirmation
                | CommandError::ModuleDisabled { .. }
                | CommandError::Cancelled
                | CommandError::Ignored
                | CommandError::Unavailable {
                    capability: Capability::Blocked { remedy: x_pal::Remedy::GrantPermission(_), .. },
                    ..
                }
        )
    }

    /// `xctl` 종료 코드 (sysexits 관례).
    pub fn exit_code(&self) -> i32 {
        match self {
            CommandError::UnknownCommand(_) => 64,
            CommandError::InvalidArg { .. } => 65,
            CommandError::Unavailable { .. } | CommandError::ModuleDisabled { .. } => 69,
            CommandError::ModuleFaulted { .. } => 70,
            CommandError::NeedsConfirmation | CommandError::Denied { .. } | CommandError::ProRequired => 77,
            CommandError::Cancelled | CommandError::Ignored => 75,
            CommandError::NothingToUndo => 1,
            CommandError::Failed { .. } => 1,
        }
    }

    /// HUD·팔레트에 보일 문구 키.
    pub fn message(&self) -> LocalizedText {
        match self {
            CommandError::UnknownCommand(id) => LocalizedText::new("error.command.unknown").arg("id", id),
            CommandError::InvalidArg { reason, .. } => reason.clone(),
            CommandError::Unavailable { reason, .. } => reason.clone(),
            CommandError::ModuleDisabled { module } => {
                LocalizedText::new("error.module.disabled").arg("module", module)
            }
            CommandError::ModuleFaulted { module } => LocalizedText::new("error.module.faulted").arg("module", module),
            CommandError::NeedsConfirmation => LocalizedText::new("error.command.needs_confirmation"),
            CommandError::Denied { reason } => reason.clone(),
            CommandError::ProRequired => LocalizedText::new("error.command.pro_required"),
            CommandError::Failed { reason } => reason.clone(),
            CommandError::Cancelled => LocalizedText::new("error.command.cancelled"),
            CommandError::Ignored => LocalizedText::new("error.command.ignored"),
            CommandError::NothingToUndo => LocalizedText::new("command.history.nothing_to_undo"),
        }
    }
}

impl From<PalError> for CommandError {
    fn from(e: PalError) -> Self {
        match e {
            PalError::Unsupported { reason } => {
                CommandError::Unavailable { capability: Capability::Unsupported { reason: reason.clone() }, reason }
            }
            PalError::Blocked { reason, remedy } => {
                CommandError::Unavailable { capability: Capability::Blocked { reason: reason.clone(), remedy }, reason }
            }
            PalError::NotFound => CommandError::failed("error.pal.not_found"),
            PalError::Timeout => CommandError::failed("error.pal.timeout"),
            PalError::Rejected { reason } => CommandError::Failed { reason },
            PalError::Os(_) => CommandError::failed("error.pal.os"),
        }
    }
}

pub type CmdResult = Result<Done, CommandError>;

/// 결과 요약 (`xctl`과 활동 기록용).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub status: OutcomeStatus,
    pub result: Option<serde_json::Value>,
    pub message: Option<String>,
    pub undoable: bool,
    /// 규칙이 부른 커맨드의 되돌리기 표 (FR-CMD-038). [`crate::Invoker::undo`]에 넘긴다.
    #[serde(default)]
    pub undo_token: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeStatus {
    Done,
    Failed,
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_serialize() {
        for e in [
            CommandError::UnknownCommand("a.b.c".into()),
            CommandError::NothingToUndo,
            CommandError::failed("k"),
            CommandError::from(PalError::Os("x".into())),
        ] {
            serde_json::to_string(&e).unwrap();
        }
    }

    #[test]
    fn fr_cmd_040_risk_depends_on_args() {
        let s = CommandSpec::new("power.charge.set-limit", "i")
            .arg(ArgSpec::new("percent", ArgKind::Percent))
            .risk_when("percent", RiskWhen::Outside(80.0, 100.0), Risk::Privileged)
            .risk_when("force", RiskWhen::Equals(ArgValue::Bool(true)), Risk::Confirm);
        let at = |k: &str, v| s.effective_risk(&ArgValues::from([(k.to_string(), v)]));
        assert_eq!(at("percent", ArgValue::Int(80)), Risk::Safe);
        assert_eq!(at("percent", ArgValue::Int(60)), Risk::Privileged);
        assert_eq!(at("percent", ArgValue::Str("x".into())), Risk::Privileged, "모르는 값은 위험한 쪽으로");
        assert_eq!(at("force", ArgValue::Bool(true)), Risk::Confirm);
        assert_eq!(at("force", ArgValue::Bool(false)), Risk::Safe);
        // 규칙이 선언된 위험도를 낮추지는 못한다.
        let p = CommandSpec::new("a.b.c", "i").risk(Risk::Privileged).risk_when("x", RiskWhen::Given, Risk::Confirm);
        assert_eq!(p.effective_risk(&ArgValues::from([("x".into(), ArgValue::Int(1))])), Risk::Privileged);
    }

    #[test]
    fn command_id_grammar() {
        assert!(CommandId::is_valid("window.snap.left-half"));
        assert!(CommandId::is_valid("user.preset.awake-2h"));
        assert!(!CommandId::is_valid("window.snap"));
        assert!(CommandId::is_valid("ext.dev.example.github.search-repos"));
        assert!(!CommandId::is_valid("window.snap.left.half"));
        assert!(!CommandId::is_valid("Window.snap.left"));
        assert!(!CommandId::is_valid("window.snap.-left"));
        assert!(!CommandId::is_valid("window..left"));
    }
}
