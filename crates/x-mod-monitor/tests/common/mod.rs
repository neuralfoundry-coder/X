//! 모듈 테스트용 환경 조립.
#![allow(dead_code)]

use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use x_core::accounting::Accounting;
use x_core::bus::SignalBus;
use x_core::manager::InputService;
use x_core::scheduler::Scheduler;
use x_core::store::MemoryStore;
use x_core::tasks::TaskSet;
use x_core::{
    CommandCatalog, CommandEntry, CommandError, Invocation, Invoker, Localizer, ModuleContext, ModuleEnv, Outcome,
};
use x_i18n::{Catalog, Lang};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::{
    HudVm, NullSink, PaletteVm, PanelVm, SafeModeVm, SettingsVm, ShellRequest, ShellSink, StatusItemsVm,
};

pub struct NoInvoker;
#[async_trait]
impl Invoker for NoInvoker {
    async fn invoke(&self, inv: Invocation) -> Result<Outcome, CommandError> {
        Err(CommandError::UnknownCommand(inv.command.0))
    }
}

pub struct NoCatalog;
impl CommandCatalog for NoCatalog {
    fn entries(&self) -> Vec<CommandEntry> {
        Vec::new()
    }
}

/// HUD를 모아 두는 싱크.
#[derive(Default)]
pub struct RecordingSink {
    pub huds: Mutex<Vec<HudVm>>,
    pub views: Mutex<Vec<(String, serde_json::Value)>>,
}
impl ShellSink for RecordingSink {
    fn palette(&self, _: PaletteVm) {}
    fn hud(&self, vm: HudVm) {
        self.huds.lock().push(vm);
    }
    fn status_items(&self, _: StatusItemsVm) {}
    fn panel(&self, _: PanelVm) {}
    fn settings(&self, _: SettingsVm) {}
    fn safe_mode(&self, _: SafeModeVm) {}
    fn request(&self, _: ShellRequest) {}
    fn view(&self, kind: &str, vm: serde_json::Value) {
        self.views.lock().push((kind.into(), vm));
    }
}

pub struct Harness {
    pub fake: Fake,
    pub store: Arc<MemoryStore>,
    pub sink: Arc<RecordingSink>,
    pub env: ModuleEnv,
    pub accounting: Arc<Accounting>,
}

impl Harness {
    pub fn new() -> Self {
        let fake = Fake::new(Profile::Macos);
        // 기본은 전원 연결 (배터리 배수 시험은 따로 한다).
        fake.with(|w| {
            w.on_ac = Some(true);
            w.battery.on_ac = Some(true);
        });
        Self::with(fake, Arc::new(MemoryStore::default()))
    }

    pub fn with(fake: Fake, store: Arc<MemoryStore>) -> Self {
        let platform = fake.platform();
        let rt = tokio::runtime::Handle::current();
        let sink = Arc::new(RecordingSink::default());
        let accounting = Accounting::new();
        let env = ModuleEnv {
            input: InputService::new(platform.input.clone()),
            platform,
            bus: SignalBus::new(),
            scheduler: Scheduler::start(&rt),
            ledger: store.clone(),
            state: store.clone(),
            shell: sink.clone(),
            localizer: Arc::new(Localizer::new(Catalog::builtin(), Lang::Ko)),
            data_dir: std::env::temp_dir(),
            cache_dir: std::env::temp_dir(),
            accounting: accounting.clone(),
            invoker: Arc::new(NoInvoker),
            commands: Arc::new(NoCatalog),
            runtime: rt,
        };
        let _ = NullSink;
        Self { fake, store, sink, env, accounting }
    }

    /// 지표 기록까지 되는 진짜 저장소를 쓴다.
    pub fn with_db(self) -> (Self, Arc<x_store::StateDb>) {
        let db = Arc::new(x_store::StateDb::open_in_memory().unwrap());
        let mut h = self;
        h.env.state = db.clone();
        (h, db)
    }

    /// 마지막으로 보낸 화면.
    pub fn view(&self, kind: &str) -> Option<serde_json::Value> {
        self.sink.views.lock().iter().rev().find(|(k, _)| k == kind).map(|(_, v)| v.clone())
    }

    pub fn pro(&self) {
        self.env.bus.set(x_core::module::SIGNAL_PRO, serde_json::json!(true));
    }

    pub fn ctx(&self, id: &'static str, config: &str) -> ModuleContext {
        let account = self.accounting.account(id);
        let tasks = TaskSet::new(id, Arc::new(|_, _| {}), account.clone(), self.env.runtime.clone());
        ModuleContext { id, env: self.env.clone(), config: toml::from_str(config).unwrap(), tasks, account }
    }
}

/// 블로킹 풀 작업과 생성된 태스크가 끝나도록 잠깐 돌린다 (멈춘 시계에서 1 ms씩).
pub async fn settle() {
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
}

/// 멈춘 시계를 `ms`만큼 진행한다.
pub async fn advance_ms(ms: u64) {
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    settle().await;
}
