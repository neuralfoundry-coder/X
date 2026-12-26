//! 모듈별 리소스 회계 (07 §5.5). 리소스 영수증과 성능 회귀 감시의 원천.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::task::{Context, Poll};
use std::time::Instant;

use parking_lot::Mutex;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ModuleUsage {
    pub invocations: u64,
    /// 핸들러 실행 시간 합 (ns).
    pub handler_ns: u64,
    /// 타이머·이벤트로 깨어난 횟수.
    pub wakeups: u64,
    pub pal_calls: u64,
    pub panics: u64,
    pub tasks_spawned: u64,
    /// 모듈 태스크·핸들러·블로킹 호출이 실제로 돈 시간 합 (ns). 기다린 시간은 넣지 않는다.
    pub cpu_ns: u64,
    /// 모듈 태스크가 도는 동안 할당하고 놓은 양의 차이. 할당 추적이 없는 실행 파일에서는 0이다.
    pub memory_bytes: u64,
}

/// 할당 추적 표. 0번은 모듈 밖(코어, 셸)이다.
const SLOTS: usize = 64;
static ALLOCATED: [AtomicI64; SLOTS] = [const { AtomicI64::new(0) }; SLOTS];
static TRACKING: AtomicBool = AtomicBool::new(false);
static NAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());

thread_local! {
    static CURRENT: Cell<u8> = const { Cell::new(0) };
}

/// 전역 할당자가 부른다 (`x-ffi`). 할당이면 양수, 해제면 음수. 할당하지 않고 락도 잡지 않는다.
/// 다른 모듈이 놓은 메모리는 놓은 쪽에서 빠지므로 값은 근사치다.
pub fn note_alloc(delta: i64) {
    let slot = CURRENT.try_with(Cell::get).unwrap_or(0);
    ALLOCATED[slot as usize].fetch_add(delta, Ordering::Relaxed);
}

/// 할당 추적이 켜진 실행 파일임을 알린다.
pub fn enable_memory_tracking() {
    TRACKING.store(true, Ordering::Relaxed);
}

pub fn memory_tracking() -> bool {
    TRACKING.load(Ordering::Relaxed)
}

fn slot_of(module: &str) -> u8 {
    let mut n = NAMES.lock();
    if let Some(i) = n.iter().position(|x| x == module) {
        return (i + 1) as u8;
    }
    if n.len() + 1 >= SLOTS {
        return 0;
    }
    n.push(module.to_string());
    n.len() as u8
}

fn slot_bytes(slot: u8) -> u64 {
    if slot == 0 { 0 } else { ALLOCATED[slot as usize].load(Ordering::Relaxed).max(0) as u64 }
}

struct Enter(u8);

impl Enter {
    fn new(slot: u8) -> Self {
        Enter(CURRENT.with(|c| c.replace(slot)))
    }
}

impl Drop for Enter {
    fn drop(&mut self) {
        CURRENT.with(|c| c.set(self.0));
    }
}

/// 미래를 폴링하는 동안의 시간과 할당을 모듈에 단다.
pub struct Metered<F> {
    fut: Pin<Box<F>>,
    account: ModuleAccount,
}

impl<F: Future> Future for Metered<F> {
    type Output = F::Output;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = &mut *self;
        let (fut, account) = (&mut this.fut, &this.account);
        account.measure(|| fut.as_mut().poll(cx))
    }
}

#[derive(Debug, Default)]
pub struct Accounting {
    modules: Mutex<BTreeMap<String, ModuleUsage>>,
}

impl Accounting {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn account(self: &Arc<Self>, module: &str) -> ModuleAccount {
        ModuleAccount { acc: self.clone(), module: module.to_string(), slot: slot_of(module) }
    }

    pub fn snapshot(&self) -> BTreeMap<String, ModuleUsage> {
        let mut m = self.modules.lock().clone();
        for (name, u) in &mut m {
            u.memory_bytes = slot_bytes(slot_of(name));
        }
        m
    }

    pub fn get(&self, module: &str) -> ModuleUsage {
        self.modules.lock().get(module).copied().unwrap_or_default()
    }

    fn update(&self, module: &str, f: impl FnOnce(&mut ModuleUsage)) {
        f(self.modules.lock().entry(module.to_string()).or_default());
    }
}

/// 모듈 하나의 회계 손잡이.
#[derive(Clone, Debug)]
pub struct ModuleAccount {
    acc: Arc<Accounting>,
    module: String,
    slot: u8,
}

impl ModuleAccount {
    /// 동기 코드 한 토막을 재서 모듈에 단다. 겹쳐 불러도 안쪽 시간은 바깥에 한 번 더 잡힌다.
    pub fn measure<T>(&self, f: impl FnOnce() -> T) -> T {
        let _in = Enter::new(self.slot);
        let start = Instant::now();
        let r = f();
        let ns = start.elapsed().as_nanos() as u64;
        self.acc.update(&self.module, |u| u.cpu_ns += ns);
        r
    }

    pub fn meter<F: Future>(&self, fut: F) -> Metered<F> {
        Metered { fut: Box::pin(fut), account: self.clone() }
    }

    pub fn invocation(&self, ns: u64) {
        self.acc.update(&self.module, |u| {
            u.invocations += 1;
            u.handler_ns += ns;
        });
    }
    pub fn wakeup(&self) {
        self.acc.update(&self.module, |u| u.wakeups += 1);
    }
    pub fn pal_call(&self) {
        self.acc.update(&self.module, |u| u.pal_calls += 1);
    }
    pub fn panic(&self) {
        self.acc.update(&self.module, |u| u.panics += 1);
    }
    pub fn task(&self) {
        self.acc.update(&self.module, |u| u.tasks_spawned += 1);
    }
    pub fn module(&self) -> &str {
        &self.module
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FR-MON-090: 도는 시간만 세고 기다린 시간은 세지 않는다. 할당은 그 순간의 모듈에 단다.
    #[tokio::test(start_paused = true)]
    async fn fr_mon_090_meter_counts_busy_time_and_allocations() {
        let acc = Accounting::new();
        let a = acc.account("meter-test");
        a.meter(async {
            note_alloc(1_000);
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            note_alloc(-400);
            let t = Instant::now();
            while t.elapsed().as_millis() < 5 {}
        })
        .await;
        note_alloc(9_999);
        let u = acc.snapshot()["meter-test"];
        assert!(u.cpu_ns >= 5_000_000 && u.cpu_ns < 1_000_000_000, "{u:?}");
        assert_eq!(u.memory_bytes, 600);
    }
}
