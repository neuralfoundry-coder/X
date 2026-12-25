//! 확장 호스트 (ADR-005, docs/10 §6). `x-exthost` 프로세스에서만 링크한다.
//!
//! - 확장은 WASM 컴포넌트다. 이 크레이트가 연결해 주는 함수(`wit/x-host.wit`) 말고는 아무것도 할 수 없다.
//!   WASI도 연결하지 않으므로 파일, 환경 변수, 시계, 네트워크가 없다.
//! - 실행은 Pulley 해석기로 한다. 실행 가능한 메모리를 만들지 않아 샌드박스와 강화 런타임을 그대로 둘 수 있다.
//! - 부른 일마다 시한이 있고, 인스턴스마다 메모리 한도가 있다. 넘거나 트랩이 나면 그 확장만 끝난다.
//! - X에 바라는 일은 에이전트에 묻는다([`Ask`]). 허용 여부는 에이전트가 정한다.
//!
//! 확장마다 스레드 하나를 쓴다. 한 확장이 오래 돌아도 다른 확장은 기다리지 않는다.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Config, Engine, ResourceLimiter, Store, Trap, UpdateDeadline};
use x_ipc::ext::{Answer, Ask, Call, Event, Fault, FromHost, Item, Limits, MAX_COMPONENT, ToHost, View};
use x_ipc::{FrameError, PROTOCOL_VERSION, Receiver, Sender};

mod bindings {
    wasmtime::component::bindgen!({ world: "extension", path: "wit" });
}

use bindings::Extension;
use bindings::x::host as api;

/// 시한을 재는 단위. 일이 도는 동안에만 센다.
const TICK: Duration = Duration::from_millis(10);
const MAX_EXTENSIONS: usize = 64;
const MAX_TABLE: usize = 100_000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

type Reply = Result<Answer, String>;

struct Shared {
    engine: Engine,
    tx: Sender,
    ticks: AtomicU64,
    /// 돌고 있는 일의 수. 0이면 시계 스레드가 잔다.
    busy: Mutex<usize>,
    wake: Condvar,
    asks: Mutex<HashMap<u32, mpsc::Sender<Reply>>>,
    next_ask: AtomicU32,
}

impl Shared {
    fn clock(&self) {
        loop {
            let mut n = lock(&self.busy);
            while *n == 0 {
                n = self.wake.wait(n).unwrap_or_else(PoisonError::into_inner);
            }
            drop(n);
            std::thread::sleep(TICK);
            self.ticks.fetch_add(1, Ordering::Relaxed);
            self.engine.increment_epoch();
        }
    }
}

struct State {
    shared: Arc<Shared>,
    ext: u32,
    limits: Limits,
    /// 이 눈금을 넘기면 멈춘다.
    deadline: u64,
    over_memory: bool,
}

impl State {
    fn send(&self, m: &FromHost) {
        // 보낼 수 없으면 에이전트가 없는 것이고, 읽는 쪽이 곧 프로세스를 끝낸다.
        let _ = self.shared.tx.send(m);
    }

    /// 에이전트에 묻고 기다린다. 기다린 시간은 확장의 시한에서 뺀다.
    fn ask(&mut self, ask: Ask) -> Reply {
        let started = self.shared.ticks.load(Ordering::Relaxed);
        let id = self.shared.next_ask.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        lock(&self.shared.asks).insert(id, tx);
        self.send(&FromHost::Ask { id, ext: self.ext, ask });
        let r = rx.recv().unwrap_or_else(|_| Err("closed".into()));
        self.deadline += self.shared.ticks.load(Ordering::Relaxed) - started;
        r
    }
}

impl ResourceLimiter for State {
    fn memory_growing(&mut self, _: usize, want: usize, _: Option<usize>) -> wasmtime::Result<bool> {
        if want as u64 > self.limits.memory {
            self.over_memory = true;
            return Err(wasmtime::Error::msg("memory limit"));
        }
        Ok(true)
    }
    fn table_growing(&mut self, _: usize, want: usize, _: Option<usize>) -> wasmtime::Result<bool> {
        Ok(want <= MAX_TABLE)
    }
}

impl api::types::Host for State {}

impl api::ui::Host for State {
    fn render(&mut self, v: api::types::View) {
        let mut view = match v {
            api::types::View::List(l) => View::List {
                title: l.title,
                placeholder: l.placeholder,
                items: l.items.into_iter().map(item).collect(),
                live: l.live,
            },
            api::types::View::Detail(d) => View::Detail { title: d.title, body: d.body },
        };
        view.clamp();
        self.send(&FromHost::Render { ext: self.ext, view });
    }
    fn show_hud(&mut self, message: String) {
        self.send(&FromHost::Hud { ext: self.ext, message: x_ipc::ext::clamp_line(message) });
    }
    fn close(&mut self) {
        self.send(&FromHost::CloseView { ext: self.ext });
    }
}

impl api::storage::Host for State {
    fn get(&mut self, key: String) -> Option<Vec<u8>> {
        match self.ask(Ask::StorageGet(key)) {
            Ok(Answer::Bytes(b)) => Some(b),
            _ => None,
        }
    }
    fn set(&mut self, key: String, value: Vec<u8>) -> Result<(), String> {
        self.ask(Ask::StorageSet(key, value)).map(drop)
    }
    fn remove(&mut self, key: String) {
        let _ = self.ask(Ask::StorageRemove(key));
    }
}

impl api::commands::Host for State {
    fn run(&mut self, id: String, args: Vec<(String, String)>) -> Result<String, String> {
        self.ask(Ask::Command { id, args }).map(|a| if let Answer::Text(t) = a { t } else { String::new() })
    }
}

impl api::signals::Host for State {
    fn get(&mut self, id: String) -> Option<String> {
        match self.ask(Ask::Signal(id)) {
            Ok(Answer::Text(t)) => Some(t),
            _ => None,
        }
    }
}

impl api::log::Host for State {
    fn write(&mut self, message: String) {
        self.send(&FromHost::Log { ext: self.ext, message: x_ipc::ext::clamp_line(message) });
    }
}

fn item(i: api::types::Item) -> Item {
    Item { id: i.id, title: i.title, subtitle: i.subtitle }
}

fn engine() -> wasmtime::Result<Engine> {
    let mut c = Config::new();
    c.target(if cfg!(target_endian = "little") { "pulley64" } else { "pulley64be" })?;
    c.epoch_interruption(true);
    // 해석기라 신호 처리기와 큰 가상 주소 예약이 필요 없다. 경계는 접근할 때마다 검사한다.
    c.signals_based_traps(false);
    c.memory_reservation(0);
    c.memory_guard_size(0);
    c.memory_init_cow(false);
    c.wasm_component_model(true);
    Engine::new(&c)
}

/// 실행 중인 확장 하나.
struct Running {
    store: Store<State>,
    ext: Extension,
}

impl Running {
    fn open(shared: Arc<Shared>, ext: u32, limits: Limits, file: OwnedFd) -> Result<Self, Fault> {
        let mut bytes = Vec::new();
        File::from(file).take(MAX_COMPONENT + 1).read_to_end(&mut bytes).map_err(|_| Fault::BadComponent)?;
        if bytes.len() as u64 > MAX_COMPONENT {
            return Err(Fault::BadComponent);
        }
        // `new`는 텍스트 형식도 받는다. 배포 형식은 바이너리뿐이다.
        let component = Component::from_binary(&shared.engine, &bytes).map_err(|_| Fault::BadComponent)?;
        drop(bytes);
        let engine = shared.engine.clone();
        let mut linker: Linker<State> = Linker::new(&engine);
        Extension::add_to_linker::<_, HasSelf<_>>(&mut linker, |s| s).map_err(|_| Fault::BadComponent)?;
        let pre = linker.instantiate_pre(&component).map_err(|_| Fault::MissingImport)?;
        let pre = bindings::ExtensionPre::new(pre).map_err(|_| Fault::BadComponent)?;
        let mut store = Store::new(&engine, State { shared, ext, limits, deadline: 0, over_memory: false });
        store.limiter(|s| s);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|cx| {
            let s = cx.data();
            if s.shared.ticks.load(Ordering::Relaxed) > s.deadline {
                return Err(Trap::Interrupt.into());
            }
            Ok(UpdateDeadline::Continue(1))
        });
        let ext = Self::timed(&mut store, |store| pre.instantiate(store))?;
        Ok(Self { store, ext })
    }

    /// 시한을 새로 주고 부른다.
    fn timed<T>(
        store: &mut Store<State>,
        f: impl FnOnce(&mut Store<State>) -> wasmtime::Result<T>,
    ) -> Result<T, Fault> {
        let shared = store.data().shared.clone();
        let limit = u64::from(store.data().limits.time_ms).div_ceil(TICK.as_millis() as u64);
        store.data_mut().deadline = shared.ticks.load(Ordering::Relaxed) + limit;
        store.set_epoch_deadline(1);
        *lock(&shared.busy) += 1;
        shared.wake.notify_one();
        let r = f(store);
        *lock(&shared.busy) -= 1;
        r.map_err(|e| match e.downcast_ref::<Trap>() {
            _ if store.data().over_memory => Fault::OutOfMemory,
            Some(Trap::Interrupt) => Fault::TimedOut,
            _ => Fault::Crashed,
        })
    }

    fn call(&mut self, call: Call) -> Result<Vec<Item>, Fault> {
        let ext = &self.ext;
        Self::timed(&mut self.store, |store| match call {
            Call::Run { command, args } => ext.call_run(store, &command, &args).map(|()| Vec::new()),
            Call::Event(e) => {
                let e = match e {
                    Event::Query(q) => api::types::UiEvent::Query(q),
                    Event::Select(id) => api::types::UiEvent::Select(id),
                };
                ext.call_on_event(store, &e).map(|()| Vec::new())
            }
            Call::Search { query, limit } => {
                let found = ext.call_search(store, &query, limit)?;
                let mut out: Vec<Item> = found.into_iter().take(limit as usize).map(item).collect();
                x_ipc::ext::clamp_items(&mut out);
                Ok(out)
            }
        })
    }
}

fn run_extension(
    shared: Arc<Shared>,
    (id, ext, limits): (u32, u32, Limits),
    file: OwnedFd,
    jobs: mpsc::Receiver<(u32, Call)>,
) {
    let tx = shared.tx.clone();
    let done = |id, result| tx.send(&FromHost::Done { id, result }).is_ok();
    let mut running = match Running::open(shared, ext, limits, file) {
        Ok(r) => r,
        Err(f) => {
            done(id, Err(f));
            return;
        }
    };
    if !done(id, Ok(Vec::new())) {
        return;
    }
    while let Ok((id, call)) = jobs.recv() {
        let r = running.call(call);
        let failed = r.is_err();
        // 트랩이 난 인스턴스는 다시 쓰지 않는다. 남은 일은 부른 쪽이 실패로 받는다.
        if !done(id, r) || failed {
            for (id, _) in jobs.try_iter() {
                done(id, Err(Fault::Crashed));
            }
            return;
        }
    }
}

/// 에이전트의 말을 연결이 끊길 때까지 처리한다. `isolate`는 첫 확장을 받기 전에 이 프로세스를 가둔다.
pub fn serve(
    tx: Sender,
    mut rx: Receiver,
    isolate: &dyn Fn() -> Result<Option<String>, String>,
) -> Result<(), FrameError> {
    let ToHost::Hello { version: PROTOCOL_VERSION } = rx.recv()? else { return Err(FrameError::Malformed) };
    let sandbox = isolate().map_err(|_| FrameError::Malformed)?;
    let shared = Arc::new(Shared {
        engine: engine().map_err(|_| FrameError::Malformed)?,
        tx: tx.clone(),
        ticks: AtomicU64::new(0),
        busy: Mutex::new(0),
        wake: Condvar::new(),
        asks: Mutex::default(),
        next_ask: AtomicU32::new(1),
    });
    let s = shared.clone();
    std::thread::spawn(move || s.clock());
    tx.send(&FromHost::Hello { version: PROTOCOL_VERSION, sandbox })?;

    let mut open: HashMap<u32, mpsc::Sender<(u32, Call)>> = HashMap::new();
    loop {
        let m = match rx.recv() {
            Ok(m) => m,
            Err(e) => {
                // 답을 기다리는 확장을 모두 깨운다.
                lock(&shared.asks).clear();
                return if matches!(e, FrameError::Closed) { Ok(()) } else { Err(e) };
            }
        };
        match m {
            ToHost::Hello { .. } => return Err(FrameError::Malformed),
            ToHost::Open { id, ext, limits } => {
                let file = rx.take_fds(1)?.remove(0);
                if open.len() >= MAX_EXTENSIONS {
                    tx.send(&FromHost::Done { id, result: Err(Fault::Crashed) })?;
                    continue;
                }
                let (jobs, inbox) = mpsc::channel();
                let s = shared.clone();
                let spawned = std::thread::Builder::new()
                    .stack_size(8 << 20)
                    .spawn(move || run_extension(s, (id, ext, limits), file, inbox));
                match spawned {
                    Ok(_) => drop(open.insert(ext, jobs)),
                    Err(_) => tx.send(&FromHost::Done { id, result: Err(Fault::Crashed) })?,
                }
            }
            ToHost::Close { ext } => drop(open.remove(&ext)),
            ToHost::Call { id, ext, call } => {
                let sent = open.get(&ext).is_some_and(|j| j.send((id, call)).is_ok());
                if !sent {
                    open.remove(&ext);
                    tx.send(&FromHost::Done { id, result: Err(Fault::Crashed) })?;
                }
            }
            ToHost::Answer { id, answer } => {
                if let Some(w) = lock(&shared.asks).remove(&id) {
                    let _ = w.send(answer);
                }
            }
        }
    }
}
