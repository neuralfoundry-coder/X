//! 유휴 언로드 (07 §5.2–5.3): 쓰지 않는 모듈은 매니페스트만 남기고 내려가고, 다음 호출이 다시 올린다.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

use async_trait::async_trait;
use x_core::accounting::Accounting;
use x_core::bus::SignalBus;
use x_core::manager::{InputService, ModuleManager, ModuleState, UNLOAD_AFTER};
use x_core::scheduler::Scheduler;
use x_core::store::MemoryStore;
use x_core::*;
use x_i18n::{Catalog, Lang};
use x_pal_fake::{Fake, Profile};

#[derive(Default)]
struct Log {
    starts: AtomicUsize,
    stops: AtomicUsize,
    busy: AtomicBool,
}

struct Lazy {
    id: &'static str,
    unload: bool,
    log: Arc<Log>,
}

struct Inst(Arc<Log>);

#[async_trait]
impl ModuleFactory for Lazy {
    fn manifest(&self) -> ModuleManifest {
        let mut m = ModuleManifest::new(self.id, "i");
        m.unload_when_idle = self.unload;
        m
    }
    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        self.log.starts.fetch_add(1, SeqCst);
        ctx.tasks.spawn(std::future::pending());
        Ok(Arc::new(Inst(self.log.clone())))
    }
}

#[async_trait]
impl ModuleInstance for Inst {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        if inv.command.as_str().ends_with("slow") {
            tokio::time::sleep(UNLOAD_AFTER * 3).await;
            assert_eq!(self.0.stops.load(SeqCst), 0, "호출이 도는 동안 내려갔다");
        }
        Ok(Done::ok())
    }
    fn idle(&self) -> bool {
        !self.0.busy.load(SeqCst)
    }
    async fn stop(&self) {
        self.0.stops.fetch_add(1, SeqCst);
    }
}

struct Nothing;
#[async_trait]
impl Invoker for Nothing {
    async fn invoke(&self, inv: Invocation) -> Result<Outcome, CommandError> {
        Err(CommandError::UnknownCommand(inv.command.0))
    }
}
impl CommandCatalog for Nothing {
    fn entries(&self) -> Vec<CommandEntry> {
        Vec::new()
    }
}

fn rig() -> (Arc<ModuleManager>, Arc<Log>, Arc<Log>) {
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
        shell: Arc::new(x_viewmodel::NullSink),
        localizer: Arc::new(Localizer::new(Catalog::builtin(), Lang::Ko)),
        data_dir: PathBuf::from("/nonexistent/data"),
        cache_dir: PathBuf::from("/nonexistent/cache"),
        accounting: Accounting::new(),
        invoker: Arc::new(Nothing),
        commands: Arc::new(Nothing),
        runtime: rt,
    };
    let (a, b) = (Arc::new(Log::default()), Arc::new(Log::default()));
    let f: Vec<Arc<dyn ModuleFactory>> = vec![
        Arc::new(Lazy { id: "lazy", unload: true, log: a.clone() }),
        Arc::new(Lazy { id: "keep", unload: false, log: b.clone() }),
    ];
    (ModuleManager::new(env, Arc::new(|_| toml::Value::Table(Default::default())), f), a, b)
}

fn inv(id: &str) -> Invocation {
    Invocation::new(id, Origin::Palette)
}

async fn wait(d: Duration) {
    tokio::time::sleep(d + Duration::from_millis(50)).await;
}

#[tokio::test(start_paused = true)]
async fn unloads_after_idle_time_and_reloads_on_use() {
    let (m, lazy, keep) = rig();
    let near = UNLOAD_AFTER - Duration::from_secs(1);
    for id in ["lazy.a.b", "keep.a.b"] {
        m.invoke(inv(id)).await.unwrap();
    }
    wait(near).await;
    m.invoke(inv("lazy.a.b")).await.unwrap();
    wait(near).await;
    assert_eq!(lazy.stops.load(SeqCst), 0, "쓸 때마다 처음부터 잰다");
    wait(Duration::from_secs(2)).await;
    assert_eq!((lazy.stops.load(SeqCst), m.state("lazy")), (1, Some(ModuleState::Enabled)));
    assert!(m.loaded("lazy").is_none() && m.is_available("lazy"));
    assert!(m.loaded("keep").is_some() && keep.stops.load(SeqCst) == 0, "언로드 대상이 아니다");
    assert_eq!(m.env().scheduler.active(), 0, "내려가 있는 동안 타이머가 없다");
    m.invoke(inv("lazy.a.b")).await.unwrap();
    assert_eq!((lazy.starts.load(SeqCst), m.state("lazy")), (2, Some(ModuleState::Active)));
}

#[tokio::test(start_paused = true)]
async fn busy_or_running_module_stays_loaded() {
    let (m, lazy, _) = rig();
    m.invoke(inv("lazy.a.slow")).await.unwrap();
    lazy.busy.store(true, SeqCst);
    wait(UNLOAD_AFTER * 3).await;
    assert_eq!(lazy.stops.load(SeqCst), 0, "창이 떠 있으면 남는다");
    lazy.busy.store(false, SeqCst);
    wait(UNLOAD_AFTER * 2).await;
    assert_eq!(lazy.stops.load(SeqCst), 1);
}

/// 사용자가 끈 뒤에는 남은 타이머가 상태를 되돌리지 않는다.
#[tokio::test(start_paused = true)]
async fn disabling_before_the_timer_wins() {
    let (m, lazy, _) = rig();
    m.invoke(inv("lazy.a.b")).await.unwrap();
    m.set_enabled("lazy", false).await.unwrap();
    wait(UNLOAD_AFTER * 2).await;
    assert_eq!((lazy.stops.load(SeqCst), m.state("lazy")), (1, Some(ModuleState::Disabled)));
    m.set_enabled("lazy", true).await.unwrap();
    m.invoke(inv("lazy.a.b")).await.unwrap();
    wait(UNLOAD_AFTER * 2).await;
    assert_eq!(lazy.stops.load(SeqCst), 2, "다시 켠 뒤에도 유휴 언로드가 걸린다");
}
