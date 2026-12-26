//! 엔진이 바깥에 바라는 것. 조립 크레이트가 디스패처·설정·저장소를 이 트레이트로 잇는다.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use x_core::command::{ArgValues, CommandError, CommandSpec, Invocation, Undo};
use x_i18n::LocalizedText;
use x_pal::Permission;

/// 커맨드의 정의와 지금 쓸 수 없는 이유.
#[derive(Clone, Debug)]
pub struct CommandInfo {
    pub spec: CommandSpec,
    pub error: Option<CommandError>,
}

/// 적용할 프로필 하나의 설정.
#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub id: String,
    pub name: String,
    pub set: toml::Table,
}

/// 사용자에게 알릴 일.
#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    /// `notify`를 켠 규칙이 실행됨 (FR-CTX-035).
    Ran { name: String },
    /// 액션 실패. 같은 규칙의 반복 실패는 한 번만 온다 (FR-CTX-075).
    Failed { rule: String, name: String, reason: LocalizedText },
    /// 루프 보호로 멈춤. 사슬에 든 규칙의 이름을 모두 담는다 (FR-CTX-062, 063).
    LoopPaused { names: Vec<String> },
    /// 위험 커맨드를 쓰는 규칙이 승인을 기다림.
    NeedsApproval { rule: String, name: String },
}

#[async_trait]
pub trait Host: Send + Sync + 'static {
    /// 디스패처로 실행하고 되돌리기 정보를 받는다. 사용자 되돌리기 스택에는 넣지 않는다.
    async fn run(&self, inv: Invocation) -> Result<Option<Undo>, CommandError>;
    fn command(&self, id: &str) -> Option<CommandInfo>;
    /// 이 규칙의 이 액션에서 아직 승인되지 않은 위험 커맨드 (FR-CTX-024).
    fn unapproved(&self, rule: &str, run: &str, args: &ArgValues) -> Vec<String>;
    fn module_available(&self, module: &str) -> bool;
    fn pro(&self) -> bool;
    /// 적용할 프로필. 낮은 우선순위부터.
    fn apply_profiles(&self, layers: Vec<Layer>);
    /// 활동 기록. 평가를 막지 않아야 한다.
    fn log(&self, record: Record);
    fn notify(&self, notice: Notice);
    fn save(&self, key: &str, value: Json);
    fn request_permission(&self, permission: Permission, rule_name: &str);
    /// 규칙 상태나 프로필이 바뀌었다 (화면 갱신).
    fn changed(&self);
}

/// 규칙을 움직인 신호 변화.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cause {
    /// 없으면 시작 시 평가나 직접 실행.
    pub signal: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Fired,
    Entered,
    Exited,
    /// 사용자가 직접 실행함.
    Manual,
    /// 실행하지 않음. `reason`에 이유가 있다 (FR-CTX-071).
    Skipped,
    /// 사용자가 같은 대상을 바꿔 양보함.
    Yielded,
    LoopPaused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionResult {
    Done,
    /// 드라이런: 실행했을 것.
    WouldRun,
    Failed,
    /// 우선순위가 높은 규칙이 같은 대상을 붙잡고 있어 기다림.
    Waiting,
    Reverted,
    RevertFailed,
    Kept,
    /// 그 뒤 다른 실행이 있어 되돌리지 않음.
    Changed,
    Yielded,
    /// 앞 액션이 실패해 실행하지 않음.
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionLog {
    pub command: String,
    pub result: ActionResult,
    #[serde(default)]
    pub detail: Option<LocalizedText>,
}

/// 활동 기록 한 건 (FR-CTX-070).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub ts: i64,
    pub rule: String,
    pub name: String,
    pub event: EventKind,
    #[serde(default)]
    pub reason: Option<LocalizedText>,
    #[serde(default)]
    pub cause: Cause,
    /// 조건에 쓰인 신호의 그때 값.
    #[serde(default)]
    pub values: Vec<(String, Option<String>)>,
    #[serde(default)]
    pub actions: Vec<ActionLog>,
}

impl Record {
    pub fn failed(&self) -> bool {
        self.actions.iter().any(|a| matches!(a.result, ActionResult::Failed | ActionResult::RevertFailed))
    }
}
