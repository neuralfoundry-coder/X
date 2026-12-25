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

/// 부른 커맨드를 적어 두는 호출기.
#[derive(Default)]
pub struct RecordingInvoker {
    pub invoked: Mutex<Vec<Invocation>>,
}
#[async_trait]
impl Invoker for RecordingInvoker {
    async fn invoke(&self, inv: Invocation) -> Result<Outcome, CommandError> {
        self.invoked.lock().push(inv.clone());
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
}

pub struct Harness {
    pub fake: Fake,
    pub store: Arc<MemoryStore>,
    pub sink: Arc<RecordingSink>,
    pub env: ModuleEnv,
    pub accounting: Arc<Accounting>,
    pub invoker: Arc<RecordingInvoker>,
}

impl Harness {
    pub fn new() -> Self {
        Self::with(Fake::new(Profile::Macos), Arc::new(MemoryStore::default()))
    }

    pub fn with(fake: Fake, store: Arc<MemoryStore>) -> Self {
        let platform = fake.platform();
        let rt = tokio::runtime::Handle::current();
        let sink = Arc::new(RecordingSink::default());
        let accounting = Accounting::new();
        let invoker = Arc::new(RecordingInvoker::default());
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
            invoker: invoker.clone(),
            commands: Arc::new(NoCatalog),
            runtime: rt,
        };
        let _ = NullSink;
        // 활성 앱을 입력 서비스에 알리는 일은 코어(에이전트)가 한다. 여기서는 그 역할을 흉내 낸다.
        let input = env.input.clone();
        env.platform.windows.watch(Box::new(move |ev| {
            if let x_pal::WindowEvent::AppActivated(id) = ev {
                input.set_active_app(&id);
            }
        }));
        if let Ok(Some(w)) = env.platform.windows.focused() {
            env.input.set_active_app(&w.app_id);
        }
        Self { fake, store, sink, env, accounting, invoker }
    }

    pub fn ctx(&self, id: &'static str, config: &str) -> ModuleContext {
        let account = self.accounting.account(id);
        let tasks = TaskSet::new(id, Arc::new(|_, _| {}), account.clone(), self.env.runtime.clone());
        ModuleContext { id, env: self.env.clone(), config: toml::from_str(config).unwrap(), tasks, account }
    }
}

/// 조건이 참이 될 때까지 실제 시간으로 기다린다 (훅·합성 스레드는 실제 스레드다).
pub async fn wait_until(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..300 {
        if cond() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    cond()
}
