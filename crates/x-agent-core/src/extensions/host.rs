//! `x-exthost` 프로세스 하나를 띄우고, 부르고, 쉬면 끝낸다 (docs/10 §6). 무엇을 허용할지는 `mod.rs`가 정한다.
//!
//! 부른 일은 저마다 떼어 낸 태스크에서 끝까지 돈다. 부른 쪽이 기다리기를 그만둬도(런처의 2초 시한) 여는 일이 중간에
//! 버려져 호스트에 주인 없는 인스턴스가 남지 않는다. 한 확장의 일은 차례로, 서로 다른 확장의 일은 함께 돈다.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use tokio::sync::{oneshot, watch};
use x_ipc::ext::{Answer, Call, Fault, FromHost, Item, Limits, MAX_ASKS, MAX_COMPONENT, ToHost};
use x_ipc::{FrameError, PROTOCOL_VERSION, Receiver, Sender, WorkerProcess};

use super::storage::Storage;
use crate::Agent;

/// 아무 확장도 돌지 않을 때 프로세스를 남겨 두는 시간.
const IDLE: Duration = Duration::from_secs(60);
/// 띄우고 격리하기까지, 컴포넌트를 열기까지의 한도. 컴파일은 중간에 멈출 수 없어서 넘으면 프로세스를 끝낸다.
const START_TIMEOUT: Duration = Duration::from_secs(10);
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
/// 부른 일 하나의 벽시계 한도. 사용자의 확인을 기다린 시간만 뺀다. 계산 시간은 호스트가 따로 잰다([`Limits`]).
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// 멈추라고 한 인스턴스가 끝났다고 답할 때까지. 넘으면 호스트가 고장 난 것이다.
const CLOSE_GRACE: Duration = Duration::from_secs(5);
/// 열지 못한 확장을 검색할 때마다 다시 열어 보지 않는 시간.
const RETRY_AFTER: Duration = Duration::from_secs(60);

pub type Connect = Arc<dyn Fn() -> io::Result<(Option<WorkerProcess>, Sender, Receiver)> + Send + Sync>;

type Reply = Result<Vec<Item>, Fault>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// 호스트를 띄우지 못했거나 도중에 끝났다.
    Host,
    Fault(Fault),
}

/// 부를 확장. 사용자가 동의한 바이트의 해시를 함께 넘긴다.
#[derive(Clone)]
pub struct Target {
    pub ext: String,
    pub file: PathBuf,
    pub sha256: [u8; 32],
    pub digest: String,
}

/// 확장에 맡긴 일 하나. 이 일이 도는 동안에만 확장의 부탁을 받는다.
pub struct Turn {
    /// 사용자가 이 확장의 커맨드를 직접 실행했다. 화면의 이벤트나 검색이 아니다.
    pub explicit: bool,
    /// 이 일에서 사용자가 이미 거절했다.
    pub refused: AtomicBool,
    asks: AtomicU32,
    /// 사용자의 확인을 기다리는 수. 0이 아니면 시한이 흐르지 않는다.
    waiting: watch::Sender<u32>,
    store: Mutex<Option<Storage>>,
}

pub struct Waiting<'a>(&'a Turn);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.waiting.send_modify(|n| *n -= 1);
    }
}

impl Turn {
    fn new(explicit: bool, store: Option<Storage>) -> Self {
        Self {
            explicit,
            refused: AtomicBool::new(false),
            asks: AtomicU32::new(0),
            waiting: watch::Sender::new(0),
            store: Mutex::new(store),
        }
    }

    /// 부탁을 하나 센다. 호스트도 세지만 그 프로세스를 믿지 않는다.
    pub fn count(&self) -> bool {
        self.asks.fetch_add(1, Ordering::Relaxed) < MAX_ASKS
    }

    /// 돌려준 것을 놓을 때까지 시한을 멈춘다.
    pub fn wait_for_user(&self) -> Waiting<'_> {
        self.waiting.send_modify(|n| *n += 1);
        Waiting(self)
    }

    /// 저장소를 쓴다. 파일을 읽으므로 막아도 되는 스레드에서 부른다. 일이 끝났으면 `None`.
    pub fn store<T>(&self, f: impl FnOnce(&mut Storage) -> T) -> Option<T> {
        self.store.lock().as_mut().map(f)
    }

    /// 저장소를 닫고 바뀐 것을 쓴다.
    fn finish(&self) {
        if let Some(mut s) = self.store.lock().take()
            && let Err(e) = s.save()
        {
            tracing::warn!(kind = ?e.kind(), "확장 저장소를 쓰지 못함");
        }
    }

    /// `rx`의 답을 기다린다. 시한을 넘기면 `None`.
    async fn within<T>(&self, limit: Duration, rx: &mut oneshot::Receiver<T>) -> Option<Result<T, Failure>> {
        let mut waiting = self.waiting.subscribe();
        let mut left = limit;
        loop {
            let paused = *waiting.borrow_and_update() > 0;
            let since = Instant::now();
            tokio::select! {
                r = &mut *rx => return Some(r.map_err(|_| Failure::Host)),
                _ = waiting.changed() => {}
                () = tokio::time::sleep(left), if !paused => return None,
            }
            if !paused {
                left = left.saturating_sub(since.elapsed());
            }
        }
    }
}

struct Live {
    epoch: u64,
    /// 버리면 끝난다. 시험에서는 없다.
    process: Option<WorkerProcess>,
    tx: Sender,
    open: HashMap<String, u32>,
    /// 호스트 안의 번호 → 확장. 닫은 번호의 메시지는 버린다.
    names: HashMap<u32, String>,
    pending: HashMap<u32, oneshot::Sender<Reply>>,
    next: u32,
    opens: u32,
}

impl Live {
    fn number(&mut self) -> u32 {
        self.next += 1;
        self.next
    }
}

#[derive(Default)]
struct State {
    live: Option<Live>,
    epochs: u64,
    /// 부를 때마다 는다. 쉬는 동안 그대로인지 본다.
    activity: u64,
    busy: HashMap<String, u32>,
    /// 확장마다 한 번에 한 일만 한다. 함께 온 호출은 같은 열기를 기다린다.
    gates: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
    turns: HashMap<String, Arc<Turn>>,
    /// 확장마다 마지막 검색의 번호. 기다리는 동안 새 검색이 왔으면 앞의 것은 하지 않는다.
    searches: HashMap<String, u64>,
    /// 열지 못한 확장과 이유.
    broken: HashMap<String, (Fault, Instant)>,
    /// 앱이 끝나는 중이다. 다시 띄우지 않는다.
    down: bool,
}

#[derive(Default)]
pub struct Host {
    st: Arc<Mutex<State>>,
    starting: tokio::sync::Mutex<()>,
    connect: RwLock<Option<Connect>>,
    idle: RwLock<Option<Duration>>,
    call_limit: RwLock<Option<Duration>>,
}

fn spawn_process() -> io::Result<(Option<WorkerProcess>, Sender, Receiver)> {
    let name = if cfg!(windows) { "x-exthost.exe" } else { "x-exthost" };
    let (p, tx, rx) = WorkerProcess::spawn(&std::env::current_exe()?.with_file_name(name), false, false)?;
    Ok((Some(p), tx, rx))
}

/// 부르는 동안 그 확장을 닫지 않게 한다.
struct Busy {
    st: Arc<Mutex<State>>,
    agent: Weak<Agent>,
    ext: String,
}

impl Busy {
    fn new(st: &Arc<Mutex<State>>, a: &Arc<Agent>, ext: &str) -> Self {
        *st.lock().busy.entry(ext.into()).or_default() += 1;
        Self { st: st.clone(), agent: Arc::downgrade(a), ext: ext.into() }
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        {
            let mut st = self.st.lock();
            if let Some(n) = st.busy.get_mut(&self.ext) {
                *n -= 1;
                if *n == 0 {
                    st.busy.remove(&self.ext);
                }
            }
        }
        if let Some(a) = self.agent.upgrade() {
            a.extensions.release(&self.ext);
            a.extensions.host.arm_idle(&a);
        }
    }
}

/// 호스트를 끝낸다. 상대가 읽지 않아 쓰기가 막혀 있어도 풀리게 프로세스를 먼저 끝낸다.
fn end(live: Option<Live>) {
    if let Some(mut l) = live {
        drop(l.process.take());
        l.tx.shutdown();
    }
}

impl Host {
    pub fn set_for_test(&self, connect: Connect, idle: Duration) {
        *self.connect.write() = Some(connect);
        *self.idle.write() = Some(idle);
    }

    pub fn set_call_limit_for_test(&self, limit: Duration) {
        *self.call_limit.write() = Some(limit);
    }

    pub fn running(&self) -> bool {
        self.st.lock().live.is_some()
    }

    pub fn opens(&self) -> u32 {
        self.st.lock().live.as_ref().map_or(0, |l| l.opens)
    }

    /// 프로세스를 끝낸다. 기다리던 호출은 모두 실패한다.
    pub fn stop(&self) {
        let live = self.st.lock().live.take();
        end(live);
    }

    /// 확장을 다시 읽었다. 바뀌었을 수 있는 코드를 계속 돌리지 않고, 열지 못한 기록도 잊는다.
    pub fn reset(&self) {
        self.st.lock().broken.clear();
        self.stop();
    }

    /// 앱이 끝난다. 돌던 일이 저장한 것을 쓰고 다시 띄우지 않는다.
    pub fn shut_down(&self) {
        let turns: Vec<_> = {
            let mut st = self.st.lock();
            st.down = true;
            st.turns.values().cloned().collect()
        };
        self.stop();
        turns.iter().for_each(|t| t.finish());
    }

    /// 쉬기 시작했다. 정한 시간 뒤에도 그대로면 끝낸다.
    pub fn arm_idle(&self, a: &Arc<Agent>) {
        let mark = {
            let mut st = self.st.lock();
            st.activity += 1;
            if st.live.is_none() || !st.busy.is_empty() {
                return;
            }
            st.activity
        };
        let wait = self.idle.read().unwrap_or(IDLE);
        let me = Arc::downgrade(a);
        a.handle.spawn(async move {
            tokio::time::sleep(wait).await;
            let Some(a) = me.upgrade() else { return };
            // 화면은 부른 일이 도는 동안에만 새로 뜬다. 아래에서 그사이 일이 없었음을 확인한다.
            if a.extensions.showing() {
                return;
            }
            let live = {
                let mut st = a.extensions.host.st.lock();
                // 확인과 거두기를 한 잠금에서 한다. 그사이 온 호출이 끝나는 호스트를 잡지 않는다.
                if st.activity == mark && st.busy.is_empty() { st.live.take() } else { None }
            };
            end(live);
        });
    }

    /// 인스턴스를 내린다. 도는 중이면 두고 `false`.
    pub fn close(&self, ext: &str) -> bool {
        if self.st.lock().busy.contains_key(ext) {
            return false;
        }
        self.discard(ext, None);
        true
    }

    /// 인스턴스를 버린다. 도는 중이면 호스트가 멈춘다. `only`가 있으면 그 번호일 때만.
    fn discard(&self, ext: &str, only: Option<u32>) {
        let close = {
            let mut st = self.st.lock();
            let Some(l) = &mut st.live else { return };
            let Some(n) = l.open.get(ext).copied().filter(|n| only.is_none_or(|o| o == *n)) else { return };
            l.open.remove(ext);
            l.names.remove(&n);
            (l.tx.clone(), n)
        };
        let _ = close.0.send(&ToHost::Close { ext: close.1 });
    }

    /// 지금 도는 일.
    pub fn turn(&self, ext: &str) -> Option<Arc<Turn>> {
        self.st.lock().turns.get(ext).cloned()
    }

    /// 확장에 일을 맡긴다. 부른 쪽이 기다리기를 그만둬도 일은 정해진 시한 안에서 끝까지 간다.
    pub async fn call(&self, a: &Arc<Agent>, t: Target, call: Call) -> Result<Vec<Item>, Failure> {
        let busy = Busy::new(&self.st, a, &t.ext);
        let search = matches!(call, Call::Search { .. });
        let (gate, mark) = {
            let mut st = self.st.lock();
            let n = st.searches.entry(t.ext.clone()).or_default();
            *n += u64::from(search);
            let mark = *n;
            (st.gates.entry(t.ext.clone()).or_default().clone(), mark)
        };
        let agent = a.clone();
        let job = a.handle.spawn(async move {
            let _busy = busy;
            let _mine = gate.lock().await;
            let h = &agent.extensions.host;
            if search && h.st.lock().searches.get(&t.ext) != Some(&mark) {
                return Ok(Vec::new());
            }
            // 기다리는 동안 꺼졌거나 다른 것으로 바뀌었다.
            let Some(e) = agent.extensions.get(&t.ext).filter(|e| e.digest == t.digest) else {
                return Err(Failure::Host);
            };
            let turn = Arc::new(Turn::new(matches!(call, Call::Run { .. }), Some(e.storage(&agent))));
            h.st.lock().turns.insert(t.ext.clone(), turn.clone());
            let r = h.run(&agent, &t, call, &turn).await;
            h.st.lock().turns.remove(&t.ext);
            let _ = tokio::task::spawn_blocking(move || turn.finish()).await;
            r
        });
        job.await.unwrap_or(Err(Failure::Host))
    }

    async fn run(&self, a: &Arc<Agent>, t: &Target, call: Call, turn: &Turn) -> Result<Vec<Item>, Failure> {
        let n = self.ensure_open(a, t, turn).await?;
        let mut rx = self.request(|id| ToHost::Call { id, ext: n, call }, None).await?;
        let limit = self.call_limit.read().unwrap_or(CALL_TIMEOUT);
        match turn.within(limit, &mut rx).await {
            Some(Ok(Ok(items))) => Ok(items),
            Some(Ok(Err(f))) => {
                // 멈춘 인스턴스는 버린다. 다음에 부르면 새로 만든다.
                self.discard(&t.ext, Some(n));
                Err(Failure::Fault(f))
            }
            Some(Err(f)) => Err(f),
            None => {
                self.discard(&t.ext, Some(n));
                if tokio::time::timeout(CLOSE_GRACE, rx).await.is_err() {
                    tracing::warn!("확장 호스트가 답하지 않아 끝낸다");
                    self.stop();
                }
                Err(Failure::Fault(Fault::TimedOut))
            }
        }
    }

    /// 확장마다 한 번에 하나만 부른다([`State::gates`]).
    async fn ensure_open(&self, a: &Arc<Agent>, t: &Target, turn: &Turn) -> Result<u32, Failure> {
        {
            let st = self.st.lock();
            if let Some(n) = st.live.as_ref().and_then(|l| l.open.get(&t.ext).copied()) {
                return Ok(n);
            }
            // 사용자가 직접 실행한 것은 다시 해 본다.
            if let Some((f, at)) = st.broken.get(&t.ext).filter(|_| !turn.explicit)
                && at.elapsed() < RETRY_AFTER
            {
                return Err(Failure::Fault(*f));
            }
        }
        let r = self.open(a, t, turn).await;
        let mut st = self.st.lock();
        match r {
            // 바뀐 파일은 부른 쪽이 다시 읽는다.
            Err(Failure::Fault(f)) if f != Fault::Changed => {
                st.broken.insert(t.ext.clone(), (f, Instant::now()));
            }
            Ok(_) => drop(st.broken.remove(&t.ext)),
            Err(_) => {}
        }
        r
    }

    async fn open(&self, a: &Arc<Agent>, t: &Target, turn: &Turn) -> Result<u32, Failure> {
        {
            let _one = self.starting.lock().await;
            if !self.running() {
                self.start(a).await?;
            }
        }
        let path = t.file.clone();
        let f = tokio::task::spawn_blocking(move || {
            let ok = std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX_COMPONENT);
            if ok { File::open(&path).ok() } else { None }
        });
        // 동의할 때는 읽을 수 있던 파일이다.
        let f = f.await.ok().flatten().ok_or(Failure::Fault(Fault::Changed))?;
        let (n, epoch) = {
            let mut st = self.st.lock();
            let l = st.live.as_mut().ok_or(Failure::Host)?;
            let n = l.number();
            l.opens += 1;
            // 여는 동안에도 이름을 알아야 부탁에 답한다. 버릴 때 찾을 수 있게 먼저 적는다.
            l.names.insert(n, t.ext.clone());
            l.open.insert(t.ext.clone(), n);
            (n, l.epoch)
        };
        let open = |id| ToHost::Open { id, ext: n, limits: Limits::default(), sha256: t.sha256 };
        let r = match self.request(open, Some(f)).await {
            Ok(mut rx) => turn.within(OPEN_TIMEOUT, &mut rx).await,
            Err(e) => Some(Err(e)),
        };
        match r {
            Some(Ok(Ok(_))) if self.st.lock().live.as_ref().is_some_and(|l| l.epoch == epoch) => Ok(n),
            Some(Ok(Ok(_))) => Err(Failure::Host),
            Some(Ok(Err(f))) => {
                self.discard(&t.ext, Some(n));
                Err(Failure::Fault(f))
            }
            Some(Err(e)) => {
                self.discard(&t.ext, Some(n));
                Err(e)
            }
            None => {
                self.stop();
                Err(Failure::Fault(Fault::TimedOut))
            }
        }
    }

    /// 호스트에 청하고 답을 받을 곳을 준다. 보내는 동안 상태를 잠그지 않는다.
    async fn request(
        &self,
        m: impl FnOnce(u32) -> ToHost,
        file: Option<File>,
    ) -> Result<oneshot::Receiver<Reply>, Failure> {
        let (id, epoch, tx, rx) = {
            let mut st = self.st.lock();
            let l = st.live.as_mut().ok_or(Failure::Host)?;
            let id = l.number();
            let (done, rx) = oneshot::channel();
            l.pending.insert(id, done);
            (id, l.epoch, l.tx.clone(), rx)
        };
        let m = m(id);
        let sent = tokio::task::spawn_blocking(move || {
            let fds: Vec<_> = file.iter().map(x_ipc::borrow).collect();
            tx.send_with(&m, &fds)
        });
        match tokio::time::timeout(START_TIMEOUT, sent).await {
            Ok(Ok(Ok(()))) => return Ok(rx),
            Ok(_) => {}
            // 읽지 않는 호스트다.
            Err(_) => self.stop(),
        }
        if let Some(l) = self.st.lock().live.as_mut().filter(|l| l.epoch == epoch) {
            l.pending.remove(&id);
        }
        Err(Failure::Host)
    }

    async fn start(&self, a: &Arc<Agent>) -> Result<(), Failure> {
        let connect = self.connect.read().clone();
        let test = connect.is_some();
        let made = tokio::task::spawn_blocking(move || connect.map_or_else(spawn_process, |c| c())).await;
        let (process, tx, mut rx) = made.map_err(|_| Failure::Host)?.map_err(|e| {
            tracing::warn!(kind = ?e.kind(), "확장 호스트를 띄우지 못함");
            Failure::Host
        })?;
        tx.send(&ToHost::Hello { version: PROTOCOL_VERSION }).map_err(|_| Failure::Host)?;
        let hello = tokio::task::spawn_blocking(move || (rx.recv::<FromHost>(), rx));
        // 시한을 넘기면 `process`를 버리면서 끝내고, 읽던 스레드도 연결이 끊겨 끝난다.
        let (hello, mut rx) =
            tokio::time::timeout(START_TIMEOUT, hello).await.map_err(|_| Failure::Host)?.map_err(|_| Failure::Host)?;
        match hello {
            // 격리되지 않은 호스트에는 어느 OS에서도 확장을 넘기지 않는다.
            Ok(FromHost::Hello { version: PROTOCOL_VERSION, sandbox }) if sandbox.is_some() || test => {}
            _ => {
                tracing::warn!("확장 호스트가 격리되지 않았거나 버전이 다르다");
                return Err(Failure::Host);
            }
        }
        let epoch = {
            let mut st = self.st.lock();
            if st.down {
                return Err(Failure::Host);
            }
            st.epochs += 1;
            let epoch = st.epochs;
            let (open, names, pending) = Default::default();
            st.live = Some(Live { epoch, process, tx, open, names, pending, next: 0, opens: 0 });
            epoch
        };
        let me = Arc::downgrade(a);
        let st = self.st.clone();
        std::thread::spawn(move || {
            while let Ok(m) = rx.recv::<FromHost>() {
                let Some(a) = me.upgrade() else { return };
                a.extensions.host.receive(&a, epoch, m);
            }
            let (dead, replaced) = {
                let mut st = st.lock();
                let mine = st.live.as_ref().is_some_and(|l| l.epoch == epoch);
                (if mine { st.live.take() } else { None }, st.live.is_some())
            };
            drop(dead);
            // 이미 새 호스트가 떴으면 그 화면은 건드리지 않는다.
            if let Some(a) = me.upgrade().filter(|_| !replaced) {
                a.extensions.host_gone(&a);
            }
        });
        Ok(())
    }

    fn receive(&self, a: &Arc<Agent>, epoch: u64, m: FromHost) {
        let ext = {
            let mut st = self.st.lock();
            let Some(l) = st.live.as_mut().filter(|l| l.epoch == epoch) else { return };
            let n = match &m {
                FromHost::Hello { .. } => return,
                FromHost::Done { id, .. } => {
                    let w = l.pending.remove(id);
                    if let (Some(w), FromHost::Done { result, .. }) = (w, m) {
                        let _ = w.send(result);
                    }
                    return;
                }
                FromHost::Ask { ext, .. }
                | FromHost::Render { ext, .. }
                | FromHost::Hud { ext, .. }
                | FromHost::CloseView { ext }
                | FromHost::Log { ext, .. } => ext,
            };
            // 버린 인스턴스가 하던 부탁은 호스트가 이미 실패로 끝냈다.
            let Some(ext) = l.names.get(n) else { return };
            ext.clone()
        };
        a.extensions.on_message(a, epoch, &ext, m);
    }

    /// 부탁에 답한다. 보낼 수 없을 만큼 큰 답은 오류로 바꾼다. 답이 없으면 확장이 시한까지 멈춘다.
    pub async fn answer(&self, epoch: u64, id: u32, answer: Result<Answer, String>) {
        let tx = self.st.lock().live.as_ref().filter(|l| l.epoch == epoch).map(|l| l.tx.clone());
        let Some(tx) = tx else { return };
        let send = move || {
            if let Err(FrameError::TooLarge(_)) = tx.send(&ToHost::Answer { id, answer }) {
                let _ = tx.send(&ToHost::Answer { id, answer: Err("too-large".into()) });
            }
        };
        let _ = tokio::task::spawn_blocking(send).await;
    }
}
