//! 모듈 시험용 조립: 가짜 플랫폼, 스레드 워커, 묻는 창에 답하는 셸.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use x_core::accounting::Accounting;
use x_core::bus::SignalBus;
use x_core::manager::InputService;
use x_core::scheduler::Scheduler;
use x_core::store::MemoryStore;
use x_core::tasks::TaskSet;
use x_core::*;
use x_i18n::{Catalog, Lang};
use x_ipc::archive::FromWorker;
use x_mod_archive::ArchiveModule;
use x_mod_archive::memory::Volatile;
use x_mod_archive::session::{Launcher, Link, Worker};
use x_pal_fake::{Fake, Profile};
use x_viewmodel::{HudVm, PaletteVm, PanelVm, SafeModeVm, SettingsVm, ShellRequest, ShellSink, StatusItemsVm};

#[derive(Default)]
pub struct Sink {
    pub huds: Mutex<Vec<HudVm>>,
    pub views: Mutex<Vec<(String, Value)>>,
    requests: Mutex<Vec<ShellRequest>>,
    up: Mutex<Option<tokio::sync::mpsc::UnboundedSender<(String, Value)>>>,
}

impl Sink {
    pub fn last(&self, kind: &str) -> Option<Value> {
        self.views.lock().iter().rev().find(|(k, _)| k == kind).map(|(_, v)| v.clone())
    }
    pub fn count(&self, kind: &str) -> usize {
        self.views.lock().iter().filter(|(k, _)| k == kind).count()
    }
    pub fn revealed(&self) -> Vec<String> {
        self.requests
            .lock()
            .iter()
            .filter_map(|r| if let ShellRequest::RevealFile { path } = r { Some(path.clone()) } else { None })
            .collect()
    }
}

impl ShellSink for Sink {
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
    fn view(&self, kind: &str, vm: Value) {
        self.views.lock().push((kind.into(), vm.clone()));
        if let Some(up) = self.up.lock().as_ref() {
            let _ = up.send((kind.into(), vm));
        }
    }
}

/// 워커를 스레드로 돌린다.
#[derive(Default)]
pub struct Threads {
    pub live: Arc<AtomicU32>,
    pub started: AtomicU32,
    /// 인사만 하고 죽는 워커.
    pub crash: AtomicBool,
}

struct Thread(Arc<AtomicU32>);

impl Worker for Thread {
    fn kill(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Launcher for Threads {
    fn launch(&self, _: bool) -> std::io::Result<Link> {
        let (a, b) = std::os::unix::net::UnixStream::pair()?;
        self.live.fetch_add(1, Ordering::SeqCst);
        self.started.fetch_add(1, Ordering::SeqCst);
        let crash = self.crash.load(Ordering::SeqCst);
        std::thread::spawn(move || {
            let (tx, mut rx) = x_ipc::channel(b).unwrap();
            if crash {
                let _ = rx.recv::<x_ipc::archive::ToWorker>();
                let _ = tx.send(&FromWorker::Hello { version: x_ipc::PROTOCOL_VERSION });
                let _ = rx.recv::<x_ipc::archive::ToWorker>();
            } else {
                let _ = x_archive::worker::run(tx.clone(), rx, &|_| Ok(None), &x_archive::media::decode_portable);
            }
            tx.shutdown();
        });
        let (tx, rx) = x_ipc::channel(a)?;
        Ok(Link { tx, rx, worker: Box::new(Thread(self.live.clone())) })
    }
}

struct Recorder(Arc<Mutex<Vec<Invocation>>>);

#[async_trait]
impl Invoker for Recorder {
    async fn invoke(&self, inv: Invocation) -> Result<Outcome, CommandError> {
        self.0.lock().push(inv);
        Err(CommandError::Ignored)
    }
}

struct NoCatalog;

impl CommandCatalog for NoCatalog {
    fn entries(&self) -> Vec<CommandEntry> {
        Vec::new()
    }
}

type Answer = Box<dyn FnMut(&str, &Value) -> Option<Value> + Send>;

#[derive(Clone)]
pub struct Rig {
    pub module: Arc<dyn ModuleInstance>,
    pub fake: Fake,
    pub sink: Arc<Sink>,
    pub memory: Arc<Volatile>,
    pub launcher: Arc<Threads>,
    pub calls: Arc<Mutex<Vec<Invocation>>>,
    pub cache: Arc<tempfile::TempDir>,
    bus: SignalBus,
    answer: Arc<Mutex<Answer>>,
}

impl Rig {
    pub async fn new() -> Self {
        Self::with(Arc::default()).await
    }

    pub async fn with(memory: Arc<Volatile>) -> Self {
        Self::build(memory, Duration::from_secs(10)).await
    }

    /// `long_after`가 지난 작업은 시스템 알림을 보낸다.
    pub async fn build(memory: Arc<Volatile>, long_after: Duration) -> Self {
        Self::speaking(memory, long_after, "").await
    }

    /// `locale`은 시스템의 언어다. 앱의 표시 언어는 언제나 한국어다.
    pub async fn speaking(memory: Arc<Volatile>, long_after: Duration, locale: &str) -> Self {
        let rt = tokio::runtime::Handle::current();
        let fake = Fake::new(Profile::Macos);
        let platform = fake.platform();
        let store = Arc::new(MemoryStore::default());
        let (sink, calls): (Arc<Sink>, Arc<Mutex<Vec<_>>>) = Default::default();
        let (launcher, bus): (Arc<Threads>, _) = (Arc::default(), SignalBus::new());
        let cache = Arc::new(tempfile::tempdir().unwrap());
        let env = ModuleEnv {
            input: InputService::new(platform.input.clone()),
            platform,
            bus: bus.clone(),
            scheduler: Scheduler::start(&rt),
            ledger: store.clone(),
            state: store,
            shell: sink.clone(),
            localizer: Arc::new(Localizer::new(Catalog::builtin(), Lang::Ko)),
            data_dir: cache.path().join("data"),
            cache_dir: cache.path().into(),
            accounting: Accounting::new(),
            invoker: Arc::new(Recorder(calls.clone())),
            commands: Arc::new(NoCatalog),
            runtime: rt.clone(),
        };
        let account = env.accounting.account("archive");
        let ctx = ModuleContext {
            id: "archive",
            env,
            config: toml::Value::Table(Default::default()),
            tasks: TaskSet::new("archive", Arc::new(|m, p| panic!("{m} 모듈 패닉: {p}")), account.clone(), rt),
            account,
        };
        let factory =
            ArchiveModule { memory: memory.clone(), launcher: launcher.clone(), long_after, locale: locale.into() };
        let module = factory.start(ctx).await.unwrap();
        let answer: Arc<Mutex<Answer>> = Arc::new(Mutex::new(Box::new(|_, _| None)));
        let (up, mut down) = tokio::sync::mpsc::unbounded_channel();
        *sink.up.lock() = Some(up);
        let (m, a) = (module.clone(), answer.clone());
        tokio::spawn(async move {
            while let Some((kind, vm)) = down.recv().await {
                let reply = (a.lock())(&kind, &vm);
                if let Some(mut r) = reply {
                    r["id"] = vm["id"].clone();
                    m.on_intent(kind.strip_prefix("archive_").unwrap(), r).await;
                }
            }
        });
        Self { module, fake, sink, memory, launcher, calls, cache, bus, answer }
    }

    /// 뷰마다 불러, 돌려준 값을 그 창의 답으로 보낸다.
    pub fn answer(&self, f: impl FnMut(&str, &Value) -> Option<Value> + Send + 'static) {
        *self.answer.lock() = Box::new(f);
    }

    pub fn pick(&self, dir: &Path) {
        let d = dir.to_path_buf();
        self.answer(move |k, _| (k == "archive_pick").then(|| json!({ "paths": [d] })));
    }

    pub async fn config(&self, toml: &str) {
        self.module.on_config_changed(&toml.parse::<toml::Table>().unwrap().into()).await.unwrap();
    }

    pub async fn handle(&self, inv: Invocation) -> CmdResult {
        tokio::time::timeout(Duration::from_secs(60), self.module.handle(inv)).await.expect("끝나지 않는다")
    }

    pub async fn run(&self, id: &str, paths: &[impl AsRef<Path>], origin: Origin) -> CmdResult {
        self.handle(inv(id, paths, origin)).await
    }

    pub async fn until(&self, f: impl Fn() -> bool) {
        for _ in 0..2000 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("기다리던 일이 일어나지 않았다");
    }

    pub fn specs(&self) -> Vec<CommandSpec> {
        ArchiveModule::default().manifest().commands
    }

    pub fn signal(&self, id: &str) -> Value {
        self.bus.get(id).unwrap_or_default()
    }

    pub fn opened(&self) -> Vec<String> {
        self.fake
            .calls()
            .into_iter()
            .filter_map(|c| if let x_pal_fake::Call::Open(p) = c { Some(p) } else { None })
            .collect()
    }

    pub fn trashed(&self) -> Vec<String> {
        self.fake.with(|w| w.file_ops.trashed.clone())
    }

    pub fn invoked(&self) -> Vec<String> {
        self.calls.lock().iter().map(|i| i.command.to_string()).collect()
    }
}

pub fn inv(id: &str, paths: &[impl AsRef<Path>], origin: Origin) -> Invocation {
    let i = Invocation::new(id, origin);
    if paths.is_empty() {
        return i;
    }
    let v = paths.iter().map(|p| ArgValue::Str(p.as_ref().to_str().unwrap().into())).collect();
    i.with_arg("path", ArgValue::List(v))
}

pub fn true_() -> ArgValue {
    ArgValue::Bool(true)
}

/// 빈 경로 목록의 타입을 정해 준다.
#[allow(dead_code)]
pub const NONE: &[PathBuf] = &[];
