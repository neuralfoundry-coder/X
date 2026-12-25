//! 공유 샘플러 (07 §6, FR-MON-020). 지표를 쓰는 쪽(모니터, 전원, 컨텍스트 엔진)은 OS를 직접 읽지 않고
//! 여기에 "어느 그룹을 어떤 주기로"만 등록한다. 같은 주기에 같은 값을 두 번 읽지 않는다.
//!
//! - 그룹마다 구독자들이 원하는 주기의 최솟값으로 한 번 읽어 모두에게 같은 [`Batch`]를 준다.
//! - 수요가 하나도 없으면 타이머가 없고 깨어나지 않는다 (FR-MON-021).
//! - 원시 값만 나른다. 속도 계산과 표시는 구독자의 몫이다.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;
use tokio::time::Instant;
use x_pal::{
    BatteryState, CpuSample, DiskIoCounters, GpuSample, MemorySample, NetCounters, PalResult, Platform, ProcessSample,
    SensorReading, VolumeSample,
};

use crate::accounting::ModuleAccount;
use crate::scheduler::{Scheduler, TimerId};
use crate::tasks::TaskSet;

/// 구독 단위 (specs/05 §8.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Group {
    Cpu,
    Memory,
    Network,
    DiskIo,
    DiskSpace,
    Battery,
    Gpu,
    Thermal,
    Processes,
}

impl Group {
    /// 이보다 자주 읽지 않는다 (FR-MON-025). 배터리 화면만 5초까지 내려간다 (FR-PWR-034).
    pub fn floor(self) -> Duration {
        match self {
            Group::DiskSpace => Duration::from_secs(30),
            Group::Battery => Duration::from_secs(5),
            Group::Gpu | Group::Thermal | Group::Processes => Duration::from_secs(2),
            _ => Duration::from_secs(1),
        }
    }
}

pub type Groups = BTreeSet<Group>;
/// 그룹별로 원하는 주기.
pub type Demand = BTreeMap<Group, Duration>;

/// 한 번에 읽은 원본. `None`은 읽지 않음, `Some(Err)`는 읽기 실패(값 없음, FR-MON-018).
#[derive(Clone, Debug)]
pub struct Batch {
    pub at: Instant,
    pub cpu: Option<PalResult<CpuSample>>,
    pub memory: Option<PalResult<MemorySample>>,
    pub network: Option<PalResult<Vec<NetCounters>>>,
    pub disk_io: Option<PalResult<DiskIoCounters>>,
    pub volumes: Option<PalResult<Vec<VolumeSample>>>,
    pub battery: Option<PalResult<BatteryState>>,
    pub gpu: Option<PalResult<Vec<GpuSample>>>,
    pub thermal: Option<PalResult<Vec<SensorReading>>>,
    pub processes: Option<PalResult<Vec<ProcessSample>>>,
}

fn read(p: &Platform, groups: &Groups, at: Instant) -> Batch {
    let has = |g| groups.contains(&g);
    Batch {
        at,
        cpu: has(Group::Cpu).then(|| p.sensors.cpu()),
        memory: has(Group::Memory).then(|| p.sensors.memory()),
        network: has(Group::Network).then(|| p.sensors.network()),
        disk_io: has(Group::DiskIo).then(|| p.sensors.disk_io()),
        volumes: has(Group::DiskSpace).then(|| p.sensors.volumes()),
        battery: has(Group::Battery).then(|| {
            p.battery.capabilities().require()?;
            p.battery.read()
        }),
        gpu: has(Group::Gpu).then(|| p.sensors.gpu()),
        thermal: has(Group::Thermal).then(|| p.sensors.thermal()),
        processes: has(Group::Processes).then(|| {
            p.processes.capabilities().require()?;
            p.processes.list()
        }),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SubscriptionId(u64);

pub type BatchFn = Arc<dyn Fn(Arc<Batch>) + Send + Sync>;

struct Sub {
    demand: Demand,
    tasks: TaskSet,
    account: ModuleAccount,
    f: BatchFn,
}

#[derive(Default)]
struct State {
    subs: BTreeMap<SubscriptionId, Sub>,
    /// 마지막으로 읽기 시작한 시각.
    last: BTreeMap<Group, Instant>,
    reads: BTreeMap<Group, u64>,
    latest_battery: Option<BatteryState>,
    timer: Option<(TimerId, Duration)>,
}

impl State {
    /// 그룹별 유효 주기: 구독자들의 최솟값, 그룹 하한 이상.
    fn effective(&self) -> Demand {
        let mut out = Demand::new();
        for (g, p) in self.subs.values().flat_map(|s| &s.demand) {
            let p = (*p).max(g.floor());
            out.entry(*g).and_modify(|x| *x = p.min(*x)).or_insert(p);
        }
        out
    }

    /// 지금 읽을 그룹. 스케줄러가 타이머를 묶으며 주기의 10%까지 일찍 깨울 수 있다.
    fn due(&self, now: Instant) -> Groups {
        self.effective()
            .into_iter()
            .filter(|(g, p)| {
                let slack = (*p / 10).min(Duration::from_secs(1));
                self.last.get(g).is_none_or(|t| now.duration_since(*t) + slack >= *p)
            })
            .map(|(g, _)| g)
            .collect()
    }
}

struct Inner {
    platform: Platform,
    scheduler: Scheduler,
    runtime: tokio::runtime::Handle,
    next: AtomicU64,
    st: Mutex<State>,
}

/// 에이전트에 하나 있는 공유 샘플러. [`crate::ModuleEnv::sampler`]로 얻는다.
#[derive(Clone)]
pub struct SharedSampler {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SharedSampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedSampler").field("demand", &self.inner.st.lock().effective()).finish_non_exhaustive()
    }
}

impl SharedSampler {
    pub(crate) fn new(platform: Platform, scheduler: Scheduler, runtime: tokio::runtime::Handle) -> Self {
        Self { inner: Arc::new(Inner { platform, scheduler, runtime, next: AtomicU64::new(1), st: Mutex::default() }) }
    }

    /// 구독을 만든다. 수요는 [`SharedSampler::set_demand`]로 정한다. 콜백은 모듈 작업 집합에서 돈다.
    pub fn subscribe(&self, tasks: TaskSet, account: ModuleAccount, f: BatchFn) -> SubscriptionId {
        let id = SubscriptionId(self.inner.next.fetch_add(1, Ordering::Relaxed));
        self.inner.st.lock().subs.insert(id, Sub { demand: Demand::new(), tasks, account, f });
        id
    }

    /// 수요를 바꾼다. 새로 필요해졌거나 새 주기보다 오래된 그룹은 곧바로 읽어 **돌려준다**(이 구독의 콜백은
    /// 부르지 않는다). 다른 구독자는 콜백으로 받는다.
    pub async fn set_demand(&self, id: SubscriptionId, demand: Demand) -> Option<Arc<Batch>> {
        let due = {
            let mut st = self.inner.st.lock();
            let s = st.subs.get_mut(&id)?;
            if s.demand == demand {
                return None;
            }
            s.demand = demand.clone();
            self.retime(&mut st);
            let mine: Groups = demand.keys().copied().collect();
            st.due(Instant::now()).intersection(&mine).copied().collect::<Groups>()
        };
        if due.is_empty() {
            return None;
        }
        Some(self.read_shared(due, Some(id)).await)
    }

    pub fn unsubscribe(&self, id: SubscriptionId) {
        let mut st = self.inner.st.lock();
        st.subs.remove(&id);
        self.retime(&mut st);
    }

    /// OS가 변화를 알렸을 때 주기를 기다리지 않고 읽는다(전원 연결 등). 수요가 없는 그룹은 읽지 않고,
    /// 방금 읽었으면 다시 읽지 않는다.
    pub async fn refresh(&self, group: Group) {
        let due = {
            let st = self.inner.st.lock();
            st.effective().contains_key(&group)
                && st.last.get(&group).is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
        };
        if due {
            self.read_shared(Groups::from([group]), None).await;
        }
    }

    /// 구독 없이 한 번 읽는다 (`monitor.snapshot.get`).
    pub async fn read_once(&self, groups: Groups) -> Arc<Batch> {
        self.note(&groups, false);
        Arc::new(self.read_blocking(groups).await)
    }

    /// 가장 최근에 나눠 준 배터리 표본.
    pub fn latest_battery(&self) -> Option<BatteryState> {
        self.inner.st.lock().latest_battery.clone()
    }

    /// 그룹별 누적 읽기 횟수 (성능 계측, specs/05 §13).
    pub fn reads(&self) -> BTreeMap<Group, u64> {
        self.inner.st.lock().reads.clone()
    }

    /// 지금 적용 중인 그룹별 주기.
    pub fn effective(&self) -> Demand {
        self.inner.st.lock().effective()
    }

    fn note(&self, groups: &Groups, shared: bool) {
        let now = Instant::now();
        let mut st = self.inner.st.lock();
        for g in groups {
            *st.reads.entry(*g).or_default() += 1;
            if shared {
                st.last.insert(*g, now);
            }
        }
    }

    async fn read_blocking(&self, groups: Groups) -> Batch {
        let p = self.inner.platform.clone();
        let at = Instant::now();
        tokio::task::spawn_blocking(move || read(&p, &groups, at)).await.expect("샘플 읽기가 패닉했다")
    }

    async fn read_shared(&self, groups: Groups, except: Option<SubscriptionId>) -> Arc<Batch> {
        self.note(&groups, true);
        let batch = Arc::new(self.read_blocking(groups.clone()).await);
        let mut st = self.inner.st.lock();
        if let Some(Ok(b)) = &batch.battery {
            st.latest_battery = Some(b.clone());
        }
        for (id, s) in &st.subs {
            if Some(*id) == except || !s.demand.keys().any(|g| groups.contains(g)) {
                continue;
            }
            let (f, b) = (s.f.clone(), batch.clone());
            s.tasks.spawn(async move { f(b) });
        }
        drop(st);
        batch
    }

    /// 타이머 하나를 가장 짧은 유효 주기에 맞춘다. 수요가 없으면 없앤다.
    fn retime(&self, st: &mut State) {
        let want = st.effective().values().min().copied();
        if st.timer.map(|(_, p)| p) == want {
            return;
        }
        if let Some((t, _)) = st.timer.take() {
            self.inner.scheduler.cancel(t);
        }
        if let Some(p) = want {
            let weak = Arc::downgrade(&self.inner);
            let f = Arc::new(move || {
                if let Some(inner) = weak.upgrade() {
                    let s = SharedSampler { inner };
                    s.inner.runtime.clone().spawn(async move { s.tick().await });
                }
            });
            st.timer = Some((self.inner.scheduler.every(p, None, f), p));
        }
    }

    async fn tick(&self) {
        let due = {
            let st = self.inner.st.lock();
            let due = st.due(Instant::now());
            // 깨어난 비용은 그 값을 원한 구독자에게 단다.
            for s in st.subs.values().filter(|s| s.demand.keys().any(|g| due.contains(g))) {
                s.account.wakeup();
                s.account.pal_call();
            }
            due
        };
        if !due.is_empty() {
            self.read_shared(due, None).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounting::Accounting;
    use x_pal_fake::{Fake, Profile};

    struct Rig {
        s: SharedSampler,
        sched: Scheduler,
        acc: Arc<Accounting>,
        fake: Fake,
    }

    fn rig() -> Rig {
        let rt = tokio::runtime::Handle::current();
        let fake = Fake::new(Profile::Macos);
        let sched = Scheduler::start(&rt);
        Rig { s: sched.sampler(&fake.platform(), &rt), sched, acc: Accounting::new(), fake }
    }

    impl Rig {
        fn sub(&self, name: &'static str) -> (SubscriptionId, Arc<Mutex<Vec<Arc<Batch>>>>) {
            let got: Arc<Mutex<Vec<Arc<Batch>>>> = Arc::default();
            let g = got.clone();
            let a = self.acc.account(name);
            let tasks = TaskSet::new(name, Arc::new(|_, _| {}), a.clone(), tokio::runtime::Handle::current());
            (self.s.subscribe(tasks, a, Arc::new(move |b| g.lock().push(b))), got)
        }
    }

    fn demand(d: &[(Group, u64)]) -> Demand {
        d.iter().map(|(g, s)| (*g, Duration::from_secs(*s))).collect()
    }

    /// 두 모듈이 배터리를 함께 써도 주기당 한 번만 읽고 같은 표본을 받는다.
    #[tokio::test(start_paused = true)]
    async fn fr_mon_020_shared_group_is_read_once_per_period() {
        let r = rig();
        let (a, ga) = r.sub("monitor");
        let (b, gb) = r.sub("power");
        let first = r.s.set_demand(a, demand(&[(Group::Battery, 30)])).await;
        assert!(first.unwrap().battery.is_some());
        assert!(r.s.set_demand(b, demand(&[(Group::Battery, 60)])).await.is_none(), "방금 읽은 값을 다시 읽지 않는다");
        tokio::time::sleep(Duration::from_secs(301)).await;
        assert_eq!(r.s.reads()[&Group::Battery], 11);
        assert_eq!(ga.lock().len(), 10);
        assert!(Arc::ptr_eq(&ga.lock()[3], &gb.lock()[3]));
        assert_eq!(r.sched.active(), 1);
        assert_eq!(r.s.latest_battery().unwrap().percent, Some(76.0));
    }

    #[tokio::test(start_paused = true)]
    async fn fr_mon_021_no_demand_no_timer() {
        let r = rig();
        let (a, _) = r.sub("monitor");
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert!(r.s.reads().is_empty());
        r.s.set_demand(a, demand(&[(Group::Cpu, 2)])).await;
        assert_eq!(r.sched.active(), 1);
        r.s.set_demand(a, Demand::new()).await;
        assert_eq!(r.sched.active(), 0);
        let before = r.s.reads();
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(r.s.reads(), before);
        assert_eq!(r.acc.get("monitor").wakeups, 0);
    }

    /// 비싼 그룹은 짧은 주기를 요청해도 하한보다 자주 읽지 않는다.
    #[tokio::test(start_paused = true)]
    async fn fr_mon_025_expensive_groups_have_floors() {
        let r = rig();
        let (a, _) = r.sub("monitor");
        r.s.set_demand(a, demand(&[(Group::Cpu, 1), (Group::DiskSpace, 1), (Group::Processes, 1)])).await;
        tokio::time::sleep(Duration::from_millis(60_500)).await;
        let n = r.s.reads();
        assert_eq!(n[&Group::Cpu], 61);
        assert_eq!(n[&Group::DiskSpace], 3);
        assert_eq!(n[&Group::Processes], 31);
    }

    #[tokio::test(start_paused = true)]
    async fn refresh_delivers_but_only_with_demand() {
        let r = rig();
        let (a, got) = r.sub("power");
        r.s.refresh(Group::Battery).await;
        assert!(r.s.reads().is_empty());
        r.s.set_demand(a, demand(&[(Group::Battery, 60)])).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        r.fake.with(|w| w.battery.percent = Some(50.0));
        r.s.refresh(Group::Battery).await;
        r.s.refresh(Group::Battery).await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(got.lock().len(), 1);
        assert_eq!(r.s.latest_battery().unwrap().percent, Some(50.0));
    }

    #[tokio::test(start_paused = true)]
    async fn unsubscribed_gets_nothing() {
        let r = rig();
        let (a, ga) = r.sub("a");
        let (b, gb) = r.sub("b");
        r.s.set_demand(a, demand(&[(Group::Cpu, 1)])).await;
        r.s.set_demand(b, demand(&[(Group::Cpu, 1)])).await;
        r.s.unsubscribe(a);
        tokio::time::sleep(Duration::from_millis(3_100)).await;
        assert!(ga.lock().is_empty());
        assert_eq!(gb.lock().len(), 3);
    }
}
