//! 모듈 관리자와 훅 서비스의 잠금 규칙.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use x_core::accounting::Accounting;
use x_core::bus::SignalBus;
use x_core::manager::{DragSpec, InputService, ModuleManager};
use x_core::scheduler::Scheduler;
use x_core::store::MemoryStore;
use x_core::*;
use x_i18n::{Catalog, Lang};
use x_pal::input::{HookCore, InputHub};
use x_pal::{Capability, PalResult};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::NullSink;

struct Stub;

impl CommandCatalog for Stub {
    fn entries(&self) -> Vec<CommandEntry> {
        Vec::new()
    }
}

#[async_trait]
impl Invoker for Stub {
    async fn invoke(&self, _: Invocation) -> Result<Outcome, CommandError> {
        Err(CommandError::Cancelled)
    }
}

/// `status()`에서 관리자를 다시 부르는 모듈.
struct Nosy(Arc<OnceLock<Arc<ModuleManager>>>);

#[async_trait]
impl ModuleFactory for Nosy {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new("nosy", "i")
    }
    async fn start(&self, _: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        Ok(Arc::new(Self(self.0.clone())))
    }
}

#[async_trait]
impl ModuleInstance for Nosy {
    async fn handle(&self, _: Invocation) -> CmdResult {
        Ok(Done::ok())
    }
    fn status(&self) -> Value {
        json!(self.0.get().is_some_and(|m| m.is_enabled("nosy")))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn statuses_do_not_hold_the_slots_lock() {
    let rt = tokio::runtime::Handle::current();
    let store = Arc::new(MemoryStore::default());
    let platform = Fake::new(Profile::Macos).platform();
    let env = ModuleEnv {
        input: InputService::new(platform.input.clone()),
        platform,
        bus: SignalBus::new(),
        scheduler: Scheduler::start(&rt),
        ledger: store.clone(),
        state: store,
        shell: Arc::new(NullSink),
        localizer: Arc::new(Localizer::new(Catalog::builtin(), Lang::Ko)),
        data_dir: PathBuf::from("/nonexistent/data"),
        cache_dir: PathBuf::from("/nonexistent/cache"),
        accounting: Accounting::new(),
        invoker: Arc::new(Stub),
        commands: Arc::new(Stub),
        runtime: rt,
    };
    let cell = Arc::new(OnceLock::new());
    let config = Arc::new(|_: &str| toml::Value::Table(toml::Table::from_iter([("enabled".to_string(), true.into())])));
    let m = ModuleManager::new(env, config, vec![Arc::new(Nosy(cell.clone()))]);
    let _ = cell.set(m.clone());
    assert!(m.ensure_loaded("nosy").await.is_ok());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || tx.send(m.statuses()));
    let all = rx.recv_timeout(Duration::from_secs(5)).expect("status()가 관리자를 부르면 멈춘다");
    assert_eq!(all[0].detail, json!(true));
}

/// 첫 설치 직전에 멈춰 다른 호출이 끼어들 틈을 주는 훅.
struct SlowHub {
    fake: Fake,
    entered: Mutex<Option<mpsc::Sender<()>>>,
}

impl InputHub for SlowHub {
    fn capabilities(&self) -> Capability {
        let first = self.entered.lock().take();
        if let Some(tx) = first {
            let _ = tx.send(());
            std::thread::sleep(Duration::from_millis(200));
        }
        Capability::available()
    }
    fn install(&self, core: HookCore) -> PalResult<()> {
        InputHub::install(&self.fake, core)
    }
    fn uninstall(&self) {
        InputHub::uninstall(&self.fake)
    }
    fn installed(&self) -> bool {
        InputHub::installed(&self.fake)
    }
    fn synthesize_scroll(&self, x: f64, y: f64) -> PalResult<()> {
        InputHub::synthesize_scroll(&self.fake, x, y)
    }
    fn release_synthesized(&self) {
        InputHub::release_synthesized(&self.fake)
    }
}

#[test]
fn fr_inp_061_hook_install_and_uninstall_are_serialized() {
    let (tx, rx) = mpsc::channel();
    let hub = Arc::new(SlowHub { fake: Fake::new(Profile::Macos), entered: Mutex::new(Some(tx)) });
    let input = InputService::new(hub.clone());
    let i = input.clone();
    let on = std::thread::spawn(move || i.set_drag(DragSpec { candidate: true, ..Default::default() }));
    rx.recv().unwrap();
    input.set_drag(DragSpec::default()).unwrap();
    on.join().unwrap().unwrap();
    assert!(!hub.installed(), "구독이 없는데 훅이 남았다");
    assert!(!input.shared().table.load().needs_hook());
}
