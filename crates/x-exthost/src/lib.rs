//! 확장 호스트 (ADR-005, docs/10 §6). `x-exthost` 프로세스에서만 링크한다.
//!
//! - 확장은 WASM 컴포넌트다. 이 크레이트가 연결해 주는 함수(`wit/x-host.wit`) 말고는 아무것도 할 수 없다.
//!   WASI도 연결하지 않으므로 파일, 환경 변수, 시계, 네트워크가 없다.
//! - 실행은 Pulley 해석기로 한다. 실행 가능한 메모리를 만들지 않아 샌드박스와 강화 런타임을 그대로 둘 수 있다.
//! - 부른 일마다 시한과 호스트 함수를 부를 수 있는 횟수가 있고, 확장마다 메모리 합계의 한도가 있다. 넘거나 트랩이 나면
//!   그 확장만 끝난다.
//! - 받은 파일의 해시가 에이전트가 말한 것과 같을 때만 실행한다. 검사한 바이트가 곧 실행하는 바이트다.
//! - X에 바라는 일은 에이전트에 묻는다([`Ask`]). 허용 여부는 에이전트가 정한다.
//!
//! 확장마다 스레드 하나를 쓴다. 한 확장이 오래 돌아도 다른 확장은 기다리지 않는다.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use sha2::{Digest, Sha256};
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Config, Engine, ResourceLimiter, Store, Trap, UpdateDeadline};
use x_ipc::ext::{
    Answer, Ask, Call, Event, Fault, FromHost, Item, Limits, MAX_ARGS, MAX_ASKS, MAX_COMPONENT, MAX_VALUE, ToHost, View,
};
use x_ipc::{FrameError, Handle, PROTOCOL_VERSION, Receiver, Sender};

mod bindings {
    wasmtime::component::bindgen!({ world: "extension", path: "wit" });
}

use bindings::Extension;
use bindings::x::host as api;

/// 시한을 재는 단위. 일이 도는 동안에만 센다.
const TICK: Duration = Duration::from_millis(10);
const MAX_EXTENSIONS: usize = 64;
/// 확장 하나의 표 원소를 모두 더한 한도.
const MAX_TABLE: usize = 100_000;
/// 확장 하나가 만들 수 있는 코어 인스턴스, 메모리, 표의 수. 컴포넌트 도구가 덧붙이는 어댑터까지 넉넉하다.
const MAX_INSTANCES: usize = 64;
const MAX_MEMORIES: usize = 8;
const MAX_TABLES: usize = 32;
/// 호스트 함수를 한 번 부를 때 넘길 수 있는 자료의 크기.
const MAX_TRANSFER: usize = 32 << 20;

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
    /// 답을 기다리는 부탁: 번호 → (확장, 받을 곳).
    asks: Mutex<HashMap<u32, (u32, mpsc::Sender<Reply>)>>,
    next_ask: AtomicU32,
    /// 살아 있는 인스턴스. 끝난 스레드는 스스로 빠진다.
    open: Mutex<HashMap<u32, Instance>>,
}

struct Instance {
    jobs: mpsc::Sender<(u32, Call)>,
    closed: Arc<AtomicBool>,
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

    /// 인스턴스를 버린다. 계산 중이면 다음 눈금에 멈추고, 답을 기다리는 중이면 바로 깨운다.
    fn close(&self, ext: u32) {
        if let Some(i) = lock(&self.open).remove(&ext) {
            i.closed.store(true, Ordering::SeqCst);
        }
        lock(&self.asks).retain(|_, (e, _)| *e != ext);
    }
}

struct State {
    shared: Arc<Shared>,
    ext: u32,
    limits: Limits,
    /// 이 눈금을 넘기면 멈춘다.
    deadline: u64,
    over_memory: bool,
    closed: Arc<AtomicBool>,
    /// 이번 일에서 호스트 함수를 부른 수.
    asked: u32,
    /// 지금까지 허락한 메모리(바이트)와 표 원소의 합, 마지막에 허락한 양.
    memory: Grown,
    table: Grown,
}

/// 여러 메모리(또는 표)를 더해 한도와 견준다.
#[derive(Default)]
struct Grown {
    total: u64,
    last: u64,
}

impl Grown {
    fn grow(&mut self, now: usize, want: usize, limit: u64) -> bool {
        let more = want.saturating_sub(now) as u64;
        let ok = self.total.saturating_add(more) <= limit;
        self.last = if ok { more } else { 0 };
        self.total += self.last;
        ok
    }
    /// 허락했지만 실제로는 늘리지 못했다.
    fn failed(&mut self) {
        self.total -= std::mem::take(&mut self.last);
    }
}

impl State {
    /// 이번 일에서 호스트 함수를 더 부를 수 있는가. 에이전트로 가는 메시지의 수를 묶는다.
    fn may_ask(&mut self) -> bool {
        self.asked = self.asked.saturating_add(1);
        self.asked <= MAX_ASKS && !self.closed.load(Ordering::SeqCst)
    }

    /// 답이 없는 알림. 횟수를 넘으면 버린다.
    fn send(&mut self, m: &FromHost) {
        if self.may_ask() {
            // 보낼 수 없으면 에이전트가 없는 것이고, 읽는 쪽이 곧 프로세스를 끝낸다.
            let _ = self.shared.tx.send(m);
        }
    }

    /// 에이전트에 묻고 기다린다. 기다린 시간은 확장의 시한에서 뺀다.
    fn ask(&mut self, ask: Ask) -> Reply {
        if !self.may_ask() {
            return Err("limit".into());
        }
        let started = self.shared.ticks.load(Ordering::Relaxed);
        let id = self.shared.next_ask.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        lock(&self.shared.asks).insert(id, (self.ext, tx));
        let sent = self.shared.tx.send(&FromHost::Ask { id, ext: self.ext, ask });
        // 보내지 못한 부탁에는 답이 오지 않는다. 넣는 사이 닫혔으면 깨워 줄 쪽이 이미 지나갔다.
        if sent.is_err() || self.closed.load(Ordering::SeqCst) {
            lock(&self.shared.asks).remove(&id);
            return Err(if matches!(sent, Err(FrameError::TooLarge(_))) { "too-large" } else { "closed" }.into());
        }
        let r = rx.recv().unwrap_or_else(|_| Err("closed".into()));
        self.deadline += self.shared.ticks.load(Ordering::Relaxed) - started;
        r
    }
}

impl ResourceLimiter for State {
    fn memory_growing(&mut self, now: usize, want: usize, _: Option<usize>) -> wasmtime::Result<bool> {
        if !self.memory.grow(now, want, self.limits.memory) {
            self.over_memory = true;
            return Err(wasmtime::Error::msg("memory limit"));
        }
        Ok(true)
    }
    fn memory_grow_failed(&mut self, _: wasmtime::Error) -> wasmtime::Result<()> {
        self.memory.failed();
        Ok(())
    }
    fn table_growing(&mut self, now: usize, want: usize, _: Option<usize>) -> wasmtime::Result<bool> {
        Ok(self.table.grow(now, want, MAX_TABLE as u64))
    }
    fn table_grow_failed(&mut self, _: wasmtime::Error) -> wasmtime::Result<()> {
        self.table.failed();
        Ok(())
    }
    fn instances(&self) -> usize {
        MAX_INSTANCES
    }
    fn memories(&self) -> usize {
        MAX_MEMORIES
    }
    fn tables(&self) -> usize {
        MAX_TABLES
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
        if value.len() > MAX_VALUE {
            return Err("too-large".into());
        }
        self.ask(Ask::StorageSet(key, value)).map(drop)
    }
    fn remove(&mut self, key: String) {
        let _ = self.ask(Ask::StorageRemove(key));
    }
}

impl api::commands::Host for State {
    fn run(&mut self, id: String, args: Vec<(String, String)>) -> Result<String, String> {
        if args.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() > MAX_ARGS {
            return Err("too-large".into());
        }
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
    fn open(shared: Arc<Shared>, o: Open, closed: Arc<AtomicBool>) -> Result<Self, Fault> {
        let Open { ext, limits, sha256, file, .. } = o;
        let mut bytes = Vec::new();
        File::from(file).take(MAX_COMPONENT + 1).read_to_end(&mut bytes).map_err(|_| Fault::BadComponent)?;
        if bytes.len() as u64 > MAX_COMPONENT {
            return Err(Fault::BadComponent);
        }
        // 여기서 읽은 바이트를 검사하고 바로 그 바이트를 컴파일한다. 파일을 다시 읽지 않는다.
        if Sha256::digest(&bytes)[..] != sha256 {
            return Err(Fault::Changed);
        }
        // `new`는 텍스트 형식도 받는다. 배포 형식은 바이너리뿐이다.
        let component = Component::from_binary(&shared.engine, &bytes).map_err(|_| Fault::BadComponent)?;
        drop(bytes);
        let engine = shared.engine.clone();
        let mut linker: Linker<State> = Linker::new(&engine);
        Extension::add_to_linker::<_, HasSelf<_>>(&mut linker, |s| s).map_err(|_| Fault::BadComponent)?;
        let pre = linker.instantiate_pre(&component).map_err(|_| Fault::MissingImport)?;
        let pre = bindings::ExtensionPre::new(pre).map_err(|_| Fault::BadComponent)?;
        let state = State {
            shared,
            ext,
            limits,
            deadline: 0,
            over_memory: false,
            closed,
            asked: 0,
            memory: Grown::default(),
            table: Grown::default(),
        };
        let mut store = Store::new(&engine, state);
        store.limiter(|s| s);
        store.set_hostcall_fuel(MAX_TRANSFER);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|cx| {
            let s = cx.data();
            if s.shared.ticks.load(Ordering::Relaxed) > s.deadline || s.closed.load(Ordering::SeqCst) {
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
        store.data_mut().asked = 0;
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

/// 여는 데 필요한 것.
struct Open {
    id: u32,
    ext: u32,
    limits: Limits,
    sha256: [u8; 32],
    file: Handle,
}

fn run_extension(shared: Arc<Shared>, open: Open, jobs: mpsc::Receiver<(u32, Call)>, closed: Arc<AtomicBool>) {
    let ext = open.ext;
    work(&shared, open, &jobs, closed);
    // 목록에서 빠진 뒤에는 새 일이 오지 않는다. 그 전에 온 일은 부른 쪽이 실패로 받는다.
    lock(&shared.open).remove(&ext);
    for (id, _) in jobs.try_iter() {
        let _ = shared.tx.send(&FromHost::Done { id, result: Err(Fault::Crashed) });
    }
}

fn work(shared: &Arc<Shared>, open: Open, jobs: &mpsc::Receiver<(u32, Call)>, closed: Arc<AtomicBool>) {
    let done = |id, result| shared.tx.send(&FromHost::Done { id, result }).is_ok();
    let id = open.id;
    let mut running = match Running::open(shared.clone(), open, closed) {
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
        // 트랩이 난 인스턴스는 다시 쓰지 않는다.
        if !done(id, r) || failed {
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
        open: Mutex::default(),
    });
    let s = shared.clone();
    std::thread::spawn(move || s.clock());
    tx.send(&FromHost::Hello { version: PROTOCOL_VERSION, sandbox })?;
    let r = listen(&shared, &tx, &mut rx);
    // 답을 기다리는 확장을 모두 깨우고 끝낸다.
    let left: Vec<u32> = lock(&shared.open).keys().copied().collect();
    left.into_iter().for_each(|ext| shared.close(ext));
    lock(&shared.asks).clear();
    if matches!(r, FrameError::Closed) { Ok(()) } else { Err(r) }
}

fn listen(shared: &Arc<Shared>, tx: &Sender, rx: &mut Receiver) -> FrameError {
    loop {
        if let Err(e) = rx.recv().and_then(|m| handle(shared, tx, rx, m)) {
            return e;
        }
    }
}

fn handle(shared: &Arc<Shared>, tx: &Sender, rx: &mut Receiver, m: ToHost) -> Result<(), FrameError> {
    let refuse = |id| tx.send(&FromHost::Done { id, result: Err(Fault::Crashed) });
    match m {
        ToHost::Hello { .. } => return Err(FrameError::Malformed),
        ToHost::Open { id, ext, limits, sha256 } => {
            let file = rx.take_fds(1)?.remove(0);
            let (jobs, inbox) = mpsc::channel();
            let closed = Arc::new(AtomicBool::new(false));
            {
                let mut open = lock(&shared.open);
                if open.len() >= MAX_EXTENSIONS {
                    drop(open);
                    return refuse(id);
                }
                open.insert(ext, Instance { jobs, closed: closed.clone() });
            }
            let s = shared.clone();
            let o = Open { id, ext, limits, sha256, file };
            let spawned =
                std::thread::Builder::new().stack_size(8 << 20).spawn(move || run_extension(s, o, inbox, closed));
            if spawned.is_err() {
                shared.close(ext);
                return refuse(id);
            }
        }
        ToHost::Close { ext } => shared.close(ext),
        ToHost::Call { id, ext, call } => {
            // 목록을 쥔 채 보낸다. 끝나는 스레드는 목록에서 빠진 뒤에 남은 일을 정리한다.
            let sent = lock(&shared.open).get(&ext).is_some_and(|i| i.jobs.send((id, call)).is_ok());
            if !sent {
                return refuse(id);
            }
        }
        ToHost::Answer { id, answer } => {
            if let Some((_, w)) = lock(&shared.asks).remove(&id) {
                let _ = w.send(answer);
            }
        }
    }
    Ok(())
}
