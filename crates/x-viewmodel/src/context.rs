//! 자동화 창의 뷰 모델 (specs/09 §7). 문자열은 모두 지역화돼 있다.
//!
//! 셸은 `op`과 값을 그대로 돌려보낸다. 무엇을 할지는 코어가 정한다.

use serde::{Deserialize, Serialize};

/// 이름표가 붙은 선택지.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChoiceVm {
    pub id: String,
    pub label: String,
    /// 덧붙는 설명 (신호의 지금 값, 쓸 수 없는 이유).
    pub detail: String,
    pub enabled: bool,
}

/// 누르면 `op`을 돌려보내는 버튼.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpVm {
    pub label: String,
    pub op: String,
    pub id: String,
    pub destructive: bool,
    /// 비어 있지 않으면 먼저 이 문장으로 확인을 받는다.
    pub confirm: String,
    /// 비어 있지 않으면 먼저 글자 하나를 받아 `value`로 보낸다.
    pub prompt: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextVm {
    pub visible: bool,
    pub title: String,
    pub tabs: Vec<ChoiceVm>,
    pub tab: String,
    /// 창 위쪽에 고정하는 안내 (가상 값, 일시 정지, 드라이런).
    pub banner: Option<String>,
    pub message: Option<String>,
    pub buttons: Vec<OpVm>,
    /// 확인과 입력을 묻는 창의 취소 단추.
    pub cancel_label: String,
    pub empty: Option<String>,
    pub rules: Vec<RuleRowVm>,
    pub profiles: Vec<ProfileRowVm>,
    pub editor: Option<RuleEditorVm>,
    pub log: Option<RuleLogVm>,
    pub simulator: Option<SimulatorVm>,
    pub gallery: Vec<TemplateVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleRowVm {
    pub id: String,
    pub name: String,
    pub kind: String,
    /// `idle` `applied` `off` `needs_approval` `signal_unavailable` `module_off` `tier_limit` `loop_paused` `error`
    pub state: String,
    pub state_label: String,
    pub reason: Option<String>,
    pub enabled: bool,
    pub condition: String,
    pub actions: Vec<String>,
    pub last_run: String,
    pub buttons: Vec<OpVm>,
    pub accessibility: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileRowVm {
    pub id: String,
    pub name: String,
    pub active: bool,
    pub state_label: String,
    pub reason: Option<String>,
    pub settings: Vec<String>,
    pub buttons: Vec<OpVm>,
}

/// 조건 하나의 편집 칸 (FR-CTX-057).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConditionVm {
    /// 파일의 키: `on` `while` `if`
    pub key: String,
    pub label: String,
    pub text: String,
    /// 글로 편집하는 중인가. 카드로 나타낼 수 없는 식이면 늘 참이다.
    pub as_text: bool,
    pub can_use_cards: bool,
    pub toggle_label: String,
    pub join: String,
    pub joins: Vec<ChoiceVm>,
    pub cards: Vec<CardVm>,
    pub add_label: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CardVm {
    pub signal: String,
    pub signal_label: String,
    /// "지금: 배터리"
    pub current: String,
    pub op: String,
    pub ops: Vec<ChoiceVm>,
    pub value: String,
    /// 불리언처럼 값 칸이 필요 없으면 거짓.
    pub has_value: bool,
    /// 열거의 값, 별칭, 지금 값.
    pub suggestions: Vec<ChoiceVm>,
    pub negated: bool,
    pub negate_label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ActionEditVm {
    pub run: String,
    pub title: String,
    pub reason: Option<String>,
    pub args: Vec<ArgEditVm>,
    /// 상태 규칙의 진입 액션에만 있다.
    pub on_exit: String,
    pub exits: Vec<ChoiceVm>,
    /// "종료 시 되돌려지지 않음", "승인됨" 같은 표시.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ArgEditVm {
    pub name: String,
    pub label: String,
    /// `bool` `choice` `text`
    pub control: String,
    pub value: String,
    pub placeholder: String,
    pub options: Vec<ChoiceVm>,
    pub required: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldVm {
    pub key: String,
    pub label: String,
    /// `text` `toggle` `choice`
    pub control: String,
    pub value: String,
    pub options: Vec<ChoiceVm>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleEditorVm {
    pub title: String,
    pub fields: Vec<FieldVm>,
    pub conditions: Vec<ConditionVm>,
    pub actions_label: String,
    pub actions: Vec<ActionEditVm>,
    pub exits_label: String,
    /// 이벤트 규칙이면 없다.
    pub exits: Option<Vec<ActionEditVm>>,
    pub signals: Vec<ChoiceVm>,
    pub commands: Vec<ChoiceVm>,
    pub add_action_label: String,
    /// "현재 디스플레이 구성에 이름 붙이기" (specs/09 §8.6).
    pub name_layout: OpVm,
    /// 저장을 막지 않는 경고 (순환 가능성).
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    pub can_save: bool,
    pub save_label: String,
    pub cancel_label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleLogVm {
    pub rule: String,
    pub rules: Vec<ChoiceVm>,
    pub event: String,
    pub events: Vec<ChoiceVm>,
    pub items: Vec<LogItemVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogItemVm {
    pub id: String,
    pub time: String,
    pub title: String,
    pub status: String,
    pub summary: String,
    /// 펼쳤을 때의 줄: 원인, 신호 값, 액션 결과.
    pub details: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SimulatorVm {
    pub signals: Vec<SimSignalVm>,
    pub rules: Vec<SimRuleVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SimSignalVm {
    pub id: String,
    pub label: String,
    pub current: String,
    pub available: bool,
    /// 넣어 둔 가상 값. 없으면 빈 문자열.
    pub value: String,
    pub is_virtual: bool,
    pub options: Vec<ChoiceVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SimRuleVm {
    pub id: String,
    pub name: String,
    /// `true` `false` `unknown`
    pub result: String,
    pub result_label: String,
    pub outcome: String,
    pub runs: bool,
    /// 식의 부분들. `depth`로 들여쓴다.
    pub parts: Vec<SimPartVm>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SimPartVm {
    pub depth: usize,
    pub text: String,
    pub result: String,
    pub result_label: String,
    pub current: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TemplateVm {
    pub id: String,
    pub title: String,
    pub description: String,
    pub enabled: bool,
    pub reason: Option<String>,
    pub slots: Vec<FieldVm>,
    pub add_label: String,
}

/// 프로필이 정한 값을 바꾸려 할 때의 선택지 (FR-CTX-047).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OverrideVm {
    pub title: String,
    pub message: String,
    pub key: String,
    pub toml_value: String,
    /// `profile` `session` `config`
    pub choices: Vec<ChoiceVm>,
    pub cancel_label: String,
}
