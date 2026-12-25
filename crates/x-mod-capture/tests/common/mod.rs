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
use x_pal::Platform;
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

/// HUD를 모으는 싱크.
#[derive(Default)]
pub struct RecSink {
    pub huds: Mutex<Vec<HudVm>>,
    pub views: Mutex<Vec<(String, serde_json::Value)>>,
    pub requests: Mutex<Vec<ShellRequest>>,
}

impl ShellSink for RecSink {
    fn palette(&self, _: PaletteVm) {}
    fn hud(&self, vm: HudVm) {
        self.huds.lock().push(vm);
    }
    fn status_items(&self, _: StatusItemsVm) {}
    fn panel(&self, _: PanelVm) {}
    fn settings(&self, _: SettingsVm) {}
    fn safe_mode(&self, _: SafeModeVm) {}
    fn request(&self, r: ShellRequest) {
        self.requests.lock().push(r);
    }
    fn view(&self, kind: &str, vm: serde_json::Value) {
        self.views.lock().push((kind.into(), vm));
    }
}

pub struct TestEnv {
    pub env: ModuleEnv,
    pub store: Arc<MemoryStore>,
    pub sink: Arc<RecSink>,
}

pub fn env(platform: Platform, store: Option<Arc<MemoryStore>>, dir: &std::path::Path) -> TestEnv {
    let rt = tokio::runtime::Handle::current();
    let store = store.unwrap_or_default();
    let sink = Arc::new(RecSink::default());
    let _ = NullSink;
    let env = ModuleEnv {
        input: InputService::new(platform.input.clone()),
        platform,
        bus: SignalBus::new(),
        scheduler: Scheduler::start(&rt),
        ledger: store.clone(),
        state: store.clone(),
        shell: sink.clone(),
        localizer: Arc::new(Localizer::new(Catalog::builtin(), Lang::Ko)),
        data_dir: dir.join("data"),
        cache_dir: dir.join("cache"),
        accounting: Accounting::new(),
        invoker: Arc::new(NoInvoker),
        commands: Arc::new(NoCatalog),
        runtime: rt,
    };
    TestEnv { env, store, sink }
}

pub fn ctx(id: &'static str, env: &ModuleEnv, config: toml::Value) -> ModuleContext {
    let account = env.accounting.account(id);
    ModuleContext {
        id,
        env: env.clone(),
        config,
        tasks: TaskSet::new(id, Arc::new(|m, p| panic!("{m} 모듈 패닉: {p}")), account.clone(), env.runtime.clone()),
        account,
    }
}

/// 워커를 스레드로 돌린다. 이미지 해독은 `capture.decoded`에 정해 둔 그림을 준다.
struct Threads(x_pal_fake::Fake);

struct Nothing;

impl x_ipc::launch::Worker for Nothing {
    fn kill(&mut self) {}
}

impl x_ipc::launch::Launcher for Threads {
    fn launch(&self, _: bool) -> std::io::Result<x_ipc::launch::Link> {
        let (a, b) = std::os::unix::net::UnixStream::pair()?;
        let fake = self.0.clone();
        std::thread::spawn(move || {
            let (tx, rx) = x_ipc::channel(b).unwrap();
            let decode = |_: &[u8]| {
                let p = fake.with(|w| w.capture.decoded.clone())?;
                Some(x_ipc::media::Picture { w: p.w, h: p.h, hidpi: p.scale > 1.0, rgba: p.rgba })
            };
            let _ = x_archive::worker::run(tx.clone(), rx, &|_| Ok(None), &decode);
            tx.shutdown();
        });
        let (tx, rx) = x_ipc::channel(a)?;
        Ok(x_ipc::launch::Link { tx, rx, worker: Box::new(Nothing) })
    }
}

pub fn module(fake: &x_pal_fake::Fake) -> x_mod_capture::CaptureModule {
    x_mod_capture::CaptureModule { worker: Arc::new(Threads(fake.clone())) }
}
