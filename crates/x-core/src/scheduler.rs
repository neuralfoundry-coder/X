//! 스케줄러 (07 §6). 주기 작업의 타이머를 묶어 한 번에 깨운다(타이머 코얼레싱).
//! 저전력 상태에서는 주기를 늘린다. 폴링은 모두 여기를 거친다 (18 §4 규칙 9).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::accounting::ModuleAccount;

pub type TimerFn = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TimerId(u64);

struct Timer {
    period: Option<Duration>,
    /// 저전력 시 주기에 곱하는 값을 받는가.
    stretch: bool,
    deadline: Instant,
    f: TimerFn,
    account: Option<ModuleAccount>,
}

struct Inner {
    timers: BTreeMap<TimerId, Timer>,
    low_power_factor: u32,
}

#[derive(Clone)]
pub struct Scheduler {
    inner: Arc<Mutex<Inner>>,
    notify: Arc<Notify>,
    next: Arc<AtomicU64>,
    /// 공유 샘플러. 스케줄러와 수명이 같고 처음 쓸 때 만든다.
    sampler: Arc<std::sync::OnceLock<crate::sampler::SharedSampler>>,
}

impl std::fmt::Debug for Scheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scheduler").field("timers", &self.inner.lock().timers.len()).finish()
    }
}

/// 마감을 묶을 여유. 주기의 10%, 최대 1초. 같은 여유 칸에 든 타이머는 한 번에 깬다.
fn slack(period: Duration) -> Duration {
    (period / 10).clamp(Duration::from_millis(1), Duration::from_secs(1))
}

impl Scheduler {
    /// 스케줄러를 만들고 구동 태스크를 띄운다.
    pub fn start(runtime: &tokio::runtime::Handle) -> Self {
        let s = Self {
            inner: Arc::new(Mutex::new(Inner { timers: BTreeMap::new(), low_power_factor: 1 })),
            notify: Arc::new(Notify::new()),
            next: Arc::new(AtomicU64::new(1)),
            sampler: Arc::default(),
        };
        let me = s.clone();
        runtime.spawn(async move { me.run().await });
        s
    }

    /// 이 스케줄러 위에서 도는 공유 샘플러. 몇 번을 불러도 같은 것이다.
    pub fn sampler(
        &self,
        platform: &x_pal::Platform,
        runtime: &tokio::runtime::Handle,
    ) -> crate::sampler::SharedSampler {
        self.sampler
            .get_or_init(|| crate::sampler::SharedSampler::new(platform.clone(), self.clone(), runtime.clone()))
            .clone()
    }

    /// 주기 작업. 첫 실행은 한 주기 뒤.
    pub fn every(&self, period: Duration, account: Option<ModuleAccount>, f: TimerFn) -> TimerId {
        self.add(Some(period), period, true, account, f)
    }

    /// 한 번 실행.
    pub fn after(&self, delay: Duration, account: Option<ModuleAccount>, f: TimerFn) -> TimerId {
        self.add(None, delay, false, account, f)
    }

    pub fn cancel(&self, id: TimerId) {
        self.inner.lock().timers.remove(&id);
    }

    /// 주기 변경.
    pub fn reschedule(&self, id: TimerId, period: Duration) {
        if let Some(t) = self.inner.lock().timers.get_mut(&id) {
            t.period = Some(period);
            t.deadline = Instant::now() + period;
        }
        self.notify.notify_one();
    }

    /// 저전력 배수 (1이면 정상). 배터리 사용 시 2배 등 (FR-MON-023).
    pub fn set_low_power_factor(&self, factor: u32) {
        self.inner.lock().low_power_factor = factor.max(1);
        self.notify.notify_one();
    }

    pub fn active(&self) -> usize {
        self.inner.lock().timers.len()
    }

    fn add(
        &self,
        period: Option<Duration>,
        first: Duration,
        stretch: bool,
        account: Option<ModuleAccount>,
        f: TimerFn,
    ) -> TimerId {
        let id = TimerId(self.next.fetch_add(1, Ordering::Relaxed));
        let factor = self.inner.lock().low_power_factor;
        let first = if stretch { first * factor } else { first };
        self.inner.lock().timers.insert(id, Timer { period, stretch, deadline: Instant::now() + first, f, account });
        self.notify.notify_one();
        id
    }

    async fn run(self) {
        loop {
            let next = {
                let inner = self.inner.lock();
                inner.timers.values().map(|t| t.deadline).min()
            };
            match next {
                // 타이머가 없으면 깨어나지 않는다.
                None => self.notify.notified().await,
                Some(deadline) => {
                    tokio::select! {
                        _ = tokio::time::sleep_until(deadline) => {}
                        _ = self.notify.notified() => continue,
                    }
                }
            }
            self.fire_due();
        }
    }

    fn fire_due(&self) {
        let now = Instant::now();
        let mut due: Vec<(TimerFn, Option<ModuleAccount>)> = Vec::new();
        {
            let mut inner = self.inner.lock();
            let factor = inner.low_power_factor;
            let mut done = Vec::new();
            for (id, t) in inner.timers.iter_mut() {
                // 여유 칸 안에 든 타이머는 함께 깬다.
                let s = slack(t.period.unwrap_or(Duration::from_millis(10)));
                if t.deadline <= now + s {
                    due.push((t.f.clone(), t.account.clone()));
                    match t.period {
                        Some(p) => {
                            let p = if t.stretch { p * factor } else { p };
                            t.deadline = now + p;
                        }
                        None => done.push(*id),
                    }
                }
            }
            for id in done {
                inner.timers.remove(&id);
            }
        }
        for (f, acc) in due {
            if let Some(a) = acc {
                a.wakeup();
            }
            f();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[tokio::test(start_paused = true)]
    async fn periodic_and_oneshot() {
        let s = Scheduler::start(&tokio::runtime::Handle::current());
        let n = Arc::new(AtomicUsize::new(0));
        let m = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let m2 = m.clone();
        let id = s.every(
            Duration::from_secs(2),
            None,
            Arc::new(move || {
                n2.fetch_add(1, Ordering::SeqCst);
            }),
        );
        s.after(
            Duration::from_secs(1),
            None,
            Arc::new(move || {
                m2.fetch_add(1, Ordering::SeqCst);
            }),
        );
        tokio::time::sleep(Duration::from_millis(6100)).await;
        assert_eq!(n.load(Ordering::SeqCst), 3);
        assert_eq!(m.load(Ordering::SeqCst), 1);
        s.cancel(id);
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(n.load(Ordering::SeqCst), 3);
        assert_eq!(s.active(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn low_power_stretches_period() {
        let s = Scheduler::start(&tokio::runtime::Handle::current());
        s.set_low_power_factor(2);
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        s.every(
            Duration::from_secs(1),
            None,
            Arc::new(move || {
                n2.fetch_add(1, Ordering::SeqCst);
            }),
        );
        tokio::time::sleep(Duration::from_millis(4100)).await;
        assert_eq!(n.load(Ordering::SeqCst), 2);
    }
}
