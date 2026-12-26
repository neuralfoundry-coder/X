//! 모듈 계약 (07 §5.1).
//!
//! 계약을 두 트레이트로 나눴다.
//! - [`ModuleFactory`]: 로드하지 않고도 쓸 수 있는 부분. `manifest()`와 `recover()`.
//! - [`ModuleInstance`]: `start()`가 돌려주는 동작 중인 모듈.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::RwLock;
use x_i18n::{Catalog, Lang, LocalizedText};
use x_pal::{Permission, Platform};
use x_viewmodel::{ShellSink, TileUpdate, TileVm};

use crate::accounting::ModuleAccount;
use crate::bus::SignalBus;
use crate::command::{CmdResult, CommandError, CommandSpec, Invocation, Outcome};
use crate::scheduler::Scheduler;
use crate::store::{Ledger, StateStore};
use crate::tasks::TaskSet;

/// 모듈을 언제 로드하는가 (07 §5.3).
#[derive(Clone, Copy)]
pub enum LoadPolicy {
    /// 시작 시 즉시.
    Eager,
    /// 첫 호출 시.
    OnDemand,
    /// 설정 값에 따라 즉시 로드 (예: 드래그 스냅이 켜진 `window`).
    EagerIf(fn(&toml::Value) -> bool),
}

impl std::fmt::Debug for LoadPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadPolicy::Eager => f.write_str("Eager"),
            LoadPolicy::OnDemand => f.write_str("OnDemand"),
            LoadPolicy::EagerIf(_) => f.write_str("EagerIf"),
        }
    }
}

/// X 패널에 내놓는 타일의 정적 선언 (FR-CMD-061). 실행 중에는 상태([`TileUpdate`])만 신호로 온다.
#[derive(Clone, Debug, PartialEq)]
pub struct TileSpec {
    pub id: String,
    pub title: LocalizedText,
    pub icon: String,
    /// 1×1, 2×1, 2×2
    pub size: (u8, u8),
    /// 누를 때 실행할 커맨드. 상태에 따라 달라지면 모두 적고 첫 번째가 기본이다.
    pub commands: Vec<&'static str>,
    pub args_json: String,
    /// 누르면 상세 화면이 열리는가.
    pub detail: bool,
}

impl TileSpec {
    pub fn new(
        id: impl Into<String>,
        title: impl Into<LocalizedText>,
        icon: impl Into<String>,
        command: &'static str,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            icon: icon.into(),
            size: (1, 1),
            commands: vec![command],
            args_json: String::new(),
            detail: false,
        }
    }
    pub fn size(mut self, cols: u8, rows: u8) -> Self {
        self.size = (cols, rows);
        self
    }
    pub fn or_command(mut self, command: &'static str) -> Self {
        self.commands.push(command);
        self
    }
    pub fn args(mut self, args: serde_json::Value) -> Self {
        self.args_json = args.to_string();
        self
    }
    pub fn with_detail(mut self) -> Self {
        self.detail = true;
        self
    }

    /// 선언과 지금 상태를 합친다. 선언하지 않은 커맨드는 쓰지 않는다.
    pub fn compose(&self, u: TileUpdate, loc: &Localizer) -> TileVm {
        let command = self.commands.iter().find(|c| u.command.as_deref() == Some(**c)).unwrap_or(&self.commands[0]);
        TileVm {
            id: self.id.clone(),
            title: u.title.unwrap_or_else(|| loc.render(&self.title)),
            subtitle: u.subtitle,
            icon: u.icon.unwrap_or_else(|| self.icon.clone()),
            state: u.state,
            command: command.to_string(),
            args_json: self.args_json.clone(),
            cols: self.size.0,
            rows: self.size.1,
            metric: u.metric,
            jobs: u.jobs,
            detail: self.detail,
        }
    }
}

/// 정적 정보. 모듈을 로드하지 않고도 읽을 수 있어야 한다.
#[derive(Clone, Debug)]
pub struct ModuleManifest {
    pub id: &'static str,
    pub title: LocalizedText,
    pub icon: &'static str,
    pub commands: Vec<CommandSpec>,
    pub permissions: Vec<Permission>,
    pub signals: Vec<&'static str>,
    pub load: LoadPolicy,
    /// 끌 수 없는 시스템 모듈 (command, settings).
    pub system: bool,
    /// 유휴 시 언로드할 수 있는가.
    pub unload_when_idle: bool,
    /// 기본으로 켜져 있는가.
    pub enabled_by_default: bool,
    /// 팔레트에 결과를 주는 검색 제공자인가 (FR-LAU-047). 참이면 [`ModuleInstance::search`]를 구현한다.
    pub search_provider: bool,
    /// X 패널 타일 (FR-CMD-061).
    pub tiles: Vec<TileSpec>,
}

impl ModuleManifest {
    pub fn new(id: &'static str, icon: &'static str) -> Self {
        Self {
            id,
            title: LocalizedText::new(format!("module.{id}.title")),
            icon,
            commands: Vec::new(),
            permissions: Vec::new(),
            signals: Vec::new(),
            load: LoadPolicy::OnDemand,
            system: false,
            unload_when_idle: false,
            enabled_by_default: true,
            search_provider: false,
            tiles: Vec::new(),
        }
    }

    /// 선언한 신호의 타입·단위·안정화 값 (FR-CTX-003). 등록부에 없는 ID는 빠진다.
    pub fn signal_specs(&self) -> Vec<&'static crate::signal::SignalSpec> {
        self.signals.iter().filter_map(|id| crate::signal::module_signal(id)).collect()
    }
}

/// 저전력 힌트 (07 §5.1 `on_power_hint`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerHint {
    Normal,
    LowPower,
    DisplaysAsleep,
}

/// 다른 커맨드를 부르는 통로. 모듈끼리는 서로 참조하지 않고 이것으로만 엮인다 (18 §4 규칙 2).
#[async_trait]
pub trait Invoker: Send + Sync {
    async fn invoke(&self, inv: Invocation) -> Result<Outcome, CommandError>;

    /// 규칙이 부른 커맨드 하나를 되돌린다 (`Outcome::undo_token`). 그 뒤에 사용자가 같은 대상을 손으로
    /// 바꿨으면 아무것도 바꾸지 않고 `Ok(false)`를 준다 (FR-CMD-039).
    async fn undo(&self, token: u64) -> Result<bool, CommandError> {
        let _ = token;
        Err(CommandError::NothingToUndo)
    }

    /// 되돌리지 않고 표만 버린다 (이탈 시 "그대로 둠").
    fn forget_undo(&self, token: u64) {
        let _ = token;
    }
}

/// 커맨드 목록 조회 (런처의 커맨드 소스, FR-LAU-040). 구현은 `x-command` 레지스트리.
#[async_trait]
pub trait CommandCatalog: Send + Sync {
    /// 현재 OS에서 보이는 커맨드 (`X` 등급과 숨김 제외).
    fn entries(&self) -> Vec<CommandEntry>;

    /// 매니페스트에 검색 제공자를 선언한, 켜져 있는 모듈과 확장 (FR-LAU-047, 048).
    fn providers(&self) -> Vec<ProviderInfo> {
        Vec::new()
    }

    /// 제공자에게 묻는다. 빈 질의는 "제안"을 뜻한다 (FR-LAU-011). 시한은 부르는 쪽이 지킨다.
    async fn search(&self, _provider: &str, _query: &str, _limit: usize) -> Vec<ProviderHit> {
        Vec::new()
    }

    /// Pro 기능을 쓸 수 있는가.
    fn pro(&self) -> bool {
        false
    }

    /// `snippets.toml`, `quicklinks.toml`이 있는 설정 디렉터리.
    fn config_dir(&self) -> Option<PathBuf> {
        None
    }
}

/// 검색 제공자 한 개. 확장은 ID가 `ext.`로 시작한다.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderInfo {
    pub id: String,
    pub title: LocalizedText,
}

/// 검색 제공자의 결과 한 줄. 고르면 `command`를 부른다.
#[derive(Clone, Debug)]
pub struct ProviderHit {
    /// 제공자 안에서 유일하고 실행할 때마다 같은 값 (사용 기록의 키).
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub icon: String,
    /// 제목 말고도 맞춰 볼 말 (다른 언어 이름 등).
    pub keywords: Vec<String>,
    pub command: Invocation,
    /// 보조 액션 (이름, 커맨드).
    pub actions: Vec<(String, Invocation)>,
}

/// 팔레트에 보일 커맨드 한 줄.
#[derive(Clone, Debug)]
pub struct CommandEntry {
    pub spec: crate::command::CommandSpec,
    /// 모듈이 꺼져 있거나 권한이 없으면 이유 (FR-CMD-003, 004).
    pub disabled_reason: Option<LocalizedText>,
    /// 표시용 단축키 (`⌃⌥←`).
    pub shortcut: Option<String>,
    /// 사용자 별칭.
    pub aliases: Vec<String>,
}

/// 사전과 현재 언어.
#[derive(Debug)]
pub struct Localizer {
    pub catalog: Catalog,
    lang: RwLock<Lang>,
}

impl Localizer {
    pub fn new(catalog: Catalog, lang: Lang) -> Self {
        Self { catalog, lang: RwLock::new(lang) }
    }
    pub fn lang(&self) -> Lang {
        *self.lang.read()
    }
    pub fn set_lang(&self, lang: Lang) {
        *self.lang.write() = lang;
    }
    pub fn render(&self, t: &LocalizedText) -> String {
        self.catalog.render(self.lang(), t)
    }
    pub fn text(&self, key: &str) -> String {
        self.catalog.text(self.lang(), key)
    }
    /// 검색 색인에 넣을 이름: 화면 언어와 기본 두 언어 (NFR-I18N-005). 쓰지 않는 언어까지 넣으면 뜻밖의
    /// 결과가 끼어들어 순위가 흐트러지고, 그 사전도 모두 읽게 된다.
    pub fn all_langs(&self, t: &LocalizedText) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for l in [Lang::Ko, Lang::En, self.lang()] {
            let s = self.catalog.render(l, t);
            if !v.contains(&s) {
                v.push(s);
            }
        }
        v
    }
}

/// 모듈에 주는 공유 환경. 모든 모듈이 같은 것을 받는다.
#[derive(Clone)]
pub struct ModuleEnv {
    pub platform: Platform,
    pub bus: SignalBus,
    pub scheduler: Scheduler,
    pub ledger: Arc<dyn Ledger>,
    pub state: Arc<dyn StateStore>,
    pub shell: Arc<dyn ShellSink>,
    pub localizer: Arc<Localizer>,
    pub input: Arc<crate::manager::InputService>,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub accounting: Arc<crate::accounting::Accounting>,
    pub invoker: Arc<dyn Invoker>,
    pub commands: Arc<dyn CommandCatalog>,
    pub runtime: tokio::runtime::Handle,
}

/// 라이선스 상태 신호 (불리언).
pub const SIGNAL_PRO: &str = "core.license.pro";
/// 이 기기에 하드웨어가 없어 숨길 커맨드 ID 목록. 뒤에 모듈 ID를 붙인다 (FR-PWR-036).
pub const SIGNAL_ABSENT: &str = "command.absent.";

/// 팔레트가 지금 후보를 기다리는 인자(`"<모듈>.<인자>"`). 입력 단계가 아니면 null이다.
/// 후보를 살아 있는 값으로 만드는 모듈은 이 동안에만 갱신하고 `ui.args.<모듈>.<인자>`에 올린다 (FR-LAU-007).
pub const SIGNAL_ARGS_WANTED: &str = "ui.args.wanted";

impl ModuleEnv {
    /// 공유 샘플러 (FR-MON-020). 지표가 필요한 모듈은 PAL을 직접 읽지 말고 이것을 구독한다.
    pub fn sampler(&self) -> crate::sampler::SharedSampler {
        self.scheduler.sampler(&self.platform, &self.runtime)
    }

    /// Pro 기능을 쓸 수 있는가. 라이선스를 아는 쪽이 [`SIGNAL_PRO`]를 올린다. 없으면 Free다.
    pub fn pro(&self) -> bool {
        self.bus.get(SIGNAL_PRO) == Some(serde_json::Value::Bool(true))
    }
}

impl std::fmt::Debug for ModuleEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleEnv").field("data_dir", &self.data_dir).finish_non_exhaustive()
    }
}

/// `start()`에 넘기는 문맥.
#[derive(Clone, Debug)]
pub struct ModuleContext {
    pub id: &'static str,
    pub env: ModuleEnv,
    /// 이 모듈의 유효 설정 구획 (`[window]` 등).
    pub config: toml::Value,
    /// 모듈의 비동기 작업 집합. 떠돌이 태스크를 만들지 않는다 (18 §8.1).
    pub tasks: TaskSet,
    pub account: ModuleAccount,
}

impl ModuleContext {
    pub fn platform(&self) -> &Platform {
        &self.env.platform
    }

    /// 블로킹 PAL 호출을 블로킹 풀에서 실행한다 (07 §11).
    pub async fn blocking<T, F>(&self, f: F) -> T
    where
        F: FnOnce(&Platform) -> T + Send + 'static,
        T: Send + 'static,
    {
        self.account.pal_call();
        let p = self.env.platform.clone();
        let a = self.account.clone();
        tokio::task::spawn_blocking(move || a.measure(|| f(&p))).await.expect("블로킹 작업이 패닉했다")
    }
}

/// `recover()`에 넘기는 문맥. 모듈을 로드하지 않은 상태다.
#[derive(Clone)]
pub struct RecoveryContext {
    pub module: &'static str,
    pub platform: Platform,
    pub ledger: Arc<dyn Ledger>,
    pub state: Arc<dyn StateStore>,
}

impl std::fmt::Debug for RecoveryContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryContext").field("module", &self.module).finish_non_exhaustive()
    }
}

/// 왜 복구를 부르는가.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryReason {
    CrashRestart,
    SafeMode,
    Faulted,
    Disabled,
    Uninstall,
    Manual,
}

#[derive(Debug, thiserror::Error)]
pub enum ModuleError {
    #[error("start failed: {0}")]
    Start(String),
    #[error("{0}")]
    Other(String),
}

#[async_trait]
pub trait ModuleFactory: Send + Sync {
    fn manifest(&self) -> ModuleManifest;

    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError>;

    /// 모듈을 로드하지 않고 호출된다. 복구 장부의 기록만으로 시스템 상태를 되돌린다.
    async fn recover(&self, _ctx: RecoveryContext, _reason: RecoveryReason) -> Result<(), ModuleError> {
        Ok(())
    }
}

#[async_trait]
pub trait ModuleInstance: Send + Sync {
    /// 커맨드 처리. 인자는 이미 검증됐다.
    async fn handle(&self, inv: Invocation) -> CmdResult;

    /// 사용자에게 확인을 묻기 직전. 확인 창이 떠 있는 동안 가리키는 것이 달라질 수 있는 인자를 지금의 대상으로
    /// 고정한다. 바뀐 인자가 확인 문구와 승인 뒤의 호출에 쓰인다 (FR-MON-072).
    async fn pin(&self, _inv: &mut Invocation) {}

    /// 설정이 바뀌었을 때. 재시작 없이 반영한다.
    async fn on_config_changed(&self, _config: &toml::Value) -> Result<(), ModuleError> {
        Ok(())
    }

    /// 검색 제공자 (FR-LAU-047). 빈 질의에는 지금 상태에 맞는 제안을 준다.
    /// 거르기와 순위는 런처가 하므로 후보를 넉넉히 돌려줘도 된다.
    async fn search(&self, _query: &str, _limit: usize) -> Vec<ProviderHit> {
        Vec::new()
    }

    async fn on_power_hint(&self, _hint: PowerHint) {}

    /// 지금 언로드해도 잃는 것이 없는가 (07 §5.3). `unload_when_idle`인 모듈만 묻는다. 작업이 돌거나 창이 떠 있으면 거짓이다.
    fn idle(&self) -> bool {
        true
    }

    /// 화면 의도 (팔레트 등). 표면 이름과 JSON 의도.
    async fn on_intent(&self, _surface: &str, _intent: serde_json::Value) {}

    /// 언로드. 잡고 있던 OS 자원을 모두 놓는다.
    async fn stop(&self) {}

    /// 상태 요약 (`xctl status`, 리소스 영수증, 패널 타일).
    fn status(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
}
