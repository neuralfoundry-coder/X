//! `x-exthost` 프로세스 하나를 띄우고, 부르고, 쉬면 끝낸다 (docs/10 §6). 무엇을 허용할지는 `mod.rs`가 정한다.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use tokio::sync::oneshot;
use x_ipc::ext::{Answer, Call, Fault, FromHost, Item, Limits, MAX_COMPONENT, ToHost};
use x_ipc::{PROTOCOL_VERSION, Receiver, Sender, WorkerProcess};

use crate::Agent;

/// 아무 확장도 돌지 않을 때 프로세스를 남겨 두는 시간.
const IDLE: Duration = Duration::from_secs(60);
/// 띄우고 격리하기까지, 컴포넌트를 열기까지의 한도. 넘으면 프로세스를 끝낸다.
const START_TIMEOUT: Duration = Duration::from_secs(10);
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);

pub type Connect = Arc<dyn Fn() -> io::Result<(Option<WorkerProcess>, Sender, Receiver)> + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// 호스트를 띄우지 못했거나 도중에 끝났다.
    Host,
    Fault(Fault),
}

struct Live {
    epoch: u64,
    /// 버리면 끝난다. 시험에서는 없다.
    _process: Option<WorkerProcess>,
    tx: Sender,
    open: HashMap<String, u32>,
    pending: HashMap<u32, oneshot::Sender<Result<Vec<Item>, Fault>>>,
    next: u32,
}

#[derive(Default)]
struct State {
    live: Option<Live>,
    epochs: u64,
    /// 부를 때마다 는다. 쉬는 동안 그대로인지 본다.
    activity: u64,
    busy: HashMap<String, u32>,
}

#[derive(Default)]
pub struct Host {
    st: Arc<Mutex<State>>,
    opening: tokio::sync::Mutex<()>,
    connect: RwLock<Option<Connect>>,
    idle: RwLock<Option<Duration>>,
}

fn spawn_process() -> io::Result<(Option<WorkerProcess>, Sender, Receiver)> {
    let name = if cfg!(windows) { "x-exthost.exe" } else { "x-exthost" };
    let (p, tx, rx) = WorkerProcess::spawn(&std::env::current_exe()?.with_file_name(name), false)?;
    Ok((Some(p), tx, rx))
}

/// 부르는 동안 그 확장을 닫지 않게 한다.
struct Busy {
    st: Arc<Mutex<State>>,
    agent: Weak<Agent>,
    ext: String,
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
            a.extensions.host.arm_idle(&a);
        }
    }
}

impl Host {
    pub fn set_for_test(&self, connect: Connect, idle: Duration) {
        *self.connect.write() = Some(connect);
        *self.idle.write() = Some(idle);
    }

    pub fn running(&self) -> bool {
        self.st.lock().live.is_some()
    }

    /// 프로세스를 끝낸다. 기다리던 호출은 모두 실패한다.
    pub fn stop(&self) {
        let live = self.st.lock().live.take();
        if let Some(l) = live {
            l.tx.shutdown();
        }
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
            let h = &a.extensions.host;
            let quiet = {
                let st = h.st.lock();
                st.activity == mark && st.busy.is_empty()
            };
            if quiet && !a.extensions.showing() {
                h.stop();
            }
        });
    }

    /// 인스턴스를 내린다. 도는 중이면 두고 `false`.
    pub fn close(&self, ext: &str) -> bool {
        let mut st = self.st.lock();
        if st.busy.contains_key(ext) {
            return false;
        }
        if let Some(l) = &mut st.live
            && let Some(n) = l.open.remove(ext)
        {
            let _ = l.tx.send(&ToHost::Close { ext: n });
        }
        true
    }

    pub async fn call(&self, a: &Arc<Agent>, ext: &str, file: &Path, call: Call) -> Result<Vec<Item>, Failure> {
        *self.st.lock().busy.entry(ext.into()).or_default() += 1;
        let _busy = Busy { st: self.st.clone(), agent: Arc::downgrade(a), ext: ext.into() };
        let n = {
            let _one = self.opening.lock().await;
            self.ensure_open(a, ext, file).await?
        };
        let r = self.request(|id| ToHost::Call { id, ext: n, call }, None).await;
        if matches!(r, Err(Failure::Fault(_)))
            && let Some(l) = &mut self.st.lock().live
            && l.open.get(ext) == Some(&n)
        {
            // 멈춘 인스턴스는 버린다. 다음에 부르면 새로 만든다.
            l.open.remove(ext);
        }
        r
    }

    async fn ensure_open(&self, a: &Arc<Agent>, ext: &str, file: &Path) -> Result<u32, Failure> {
        if let Some(n) = self.st.lock().live.as_ref().and_then(|l| l.open.get(ext).copied()) {
            return Ok(n);
        }
        if !self.running() {
            self.start(a).await?;
        }
        let bad = Failure::Fault(Fault::BadComponent);
        let f = File::open(file).map_err(|_| bad)?;
        if !f.metadata().is_ok_and(|m| m.is_file() && m.len() <= MAX_COMPONENT) {
            return Err(bad);
        }
        let n = {
            let mut st = self.st.lock();
            let l = st.live.as_mut().ok_or(Failure::Host)?;
            l.next += 1;
            l.next
        };
        a.extensions.names.lock().insert(n, ext.into());
        let open = self.request(|id| ToHost::Open { id, ext: n, limits: Limits::default() }, Some(f));
        match tokio::time::timeout(OPEN_TIMEOUT, open).await {
            Ok(r) => drop(r?),
            Err(_) => {
                self.stop();
                return Err(Failure::Fault(Fault::TimedOut));
            }
        }
        let mut st = self.st.lock();
        st.live.as_mut().ok_or(Failure::Host)?.open.insert(ext.into(), n);
        Ok(n)
    }

    async fn request(&self, m: impl FnOnce(u32) -> ToHost, file: Option<File>) -> Result<Vec<Item>, Failure> {
        let rx = {
            let mut st = self.st.lock();
            let l = st.live.as_mut().ok_or(Failure::Host)?;
            l.next += 1;
            let id = l.next;
            let (tx, rx) = oneshot::channel();
            l.pending.insert(id, tx);
            let fds: Vec<_> = file.iter().map(|f| f.as_fd()).collect();
            l.tx.send_with(&m(id), &fds).map_err(|_| Failure::Host)?;
            rx
        };
        rx.await.map_err(|_| Failure::Host)?.map_err(Failure::Fault)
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
            // macOS에서는 격리되지 않은 호스트에 확장을 넘기지 않는다.
            Ok(FromHost::Hello { version: PROTOCOL_VERSION, sandbox })
                if sandbox.is_some() || test || !cfg!(target_os = "macos") => {}
            _ => {
                tracing::warn!("확장 호스트가 격리되지 않았거나 버전이 다르다");
                return Err(Failure::Host);
            }
        }
        let epoch = {
            let mut st = self.st.lock();
            st.epochs += 1;
            let epoch = st.epochs;
            let (open, pending) = (HashMap::new(), HashMap::new());
            st.live = Some(Live { epoch, _process: process, tx, open, pending, next: 0 });
            epoch
        };
        a.extensions.names.lock().clear();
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
        {
            let mut st = self.st.lock();
            let Some(l) = st.live.as_mut().filter(|l| l.epoch == epoch) else { return };
            if let FromHost::Done { id, result } = m {
                if let Some(w) = l.pending.remove(&id) {
                    let _ = w.send(result);
                }
                return;
            }
        }
        a.extensions.on_message(a, epoch, m);
    }

    pub fn answer(&self, epoch: u64, id: u32, answer: Result<Answer, String>) {
        let st = self.st.lock();
        if let Some(l) = st.live.as_ref().filter(|l| l.epoch == epoch) {
            let _ = l.tx.send(&ToHost::Answer { id, answer });
        }
    }
}
