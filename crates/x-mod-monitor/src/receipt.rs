//! 리소스 영수증 (specs/05 §4.9). 원천은 코어의 리소스 회계이고 여기서는 표만 만든다.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use tokio::time::Instant;
use x_core::accounting::ModuleUsage;

pub type Snapshot = BTreeMap<String, ModuleUsage>;

const HOUR: Duration = Duration::from_secs(3600);

/// 평균 CPU 예산: 한 코어의 비율(%). 모니터는 specs/05 §10, 나머지는 docs/12의 전체 목표를 상한으로 쓴다.
fn cpu_budget(module: &str) -> f64 {
    if module == "monitor" { 0.3 } else { 0.5 }
}

/// 모듈별 상주 메모리 예산 (MB, docs/12).
pub fn memory_budget_mb(module: &str) -> Option<u64> {
    Some(match module {
        "launcher" => 25,
        "monitor" => 15,
        "menubar" => 8,
        "context" => 5,
        "window" | "input" => 4,
        "command" => 3,
        "power" | "settings" => 2,
        _ => return None,
    })
}

/// 1분 간격으로 남기는 회계 사본. 따로 깨어나지 않고 표본이 올 때 겸사겸사 적는다.
#[derive(Debug, Default)]
pub struct Snapshots {
    ring: VecDeque<(Instant, Snapshot)>,
}

impl Snapshots {
    pub fn note(&mut self, now: Instant, take: impl FnOnce() -> Snapshot) {
        if self.ring.back().is_some_and(|(t, _)| now.duration_since(*t) < Duration::from_secs(60)) {
            return;
        }
        self.ring.push_back((now, take()));
        // 1시간보다 오래된 것은 기준점 하나만 남긴다.
        while self.ring.get(1).is_some_and(|(t, _)| now.duration_since(*t) >= HOUR) {
            self.ring.pop_front();
        }
    }

    /// 1시간 전(없으면 가장 오래된) 사본과 그때부터 지난 시간.
    pub fn hour_ago(&self, now: Instant) -> Option<(&Snapshot, Duration)> {
        self.ring.front().map(|(t, s)| (s, now.duration_since(*t)))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub module: String,
    pub cpu_ns: u64,
    /// 한 코어 기준 평균 %. 기간을 모르면 없다.
    pub cpu_percent: Option<f64>,
    pub memory_bytes: u64,
    pub wakeups: u64,
    pub over_budget: bool,
}

/// 모듈별 표. `base`를 주면 그 뒤에 쓴 양만 센다. 메모리는 늘 현재 값이다.
pub fn rows(now: &Snapshot, base: Option<&Snapshot>, elapsed: Option<Duration>) -> Vec<Row> {
    let mut v: Vec<Row> = now
        .iter()
        .map(|(m, u)| {
            let b = base.and_then(|b| b.get(m)).copied().unwrap_or_default();
            let cpu_ns = u.cpu_ns.saturating_sub(b.cpu_ns);
            let cpu_percent =
                elapsed.filter(|e| *e >= Duration::from_secs(1)).map(|e| cpu_ns as f64 / e.as_nanos() as f64 * 100.0);
            Row {
                over_budget: cpu_percent.is_some_and(|p| p > cpu_budget(m))
                    || memory_budget_mb(m).is_some_and(|mb| u.memory_bytes > mb << 20),
                module: m.clone(),
                cpu_ns,
                cpu_percent,
                memory_bytes: u.memory_bytes,
                wakeups: u.wakeups.saturating_sub(b.wakeups),
            }
        })
        .collect();
    v.sort_by(|a, b| b.cpu_ns.cmp(&a.cpu_ns).then(a.module.cmp(&b.module)));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(cpu_ms: u64, wakeups: u64, mb: u64) -> Snapshot {
        let u = ModuleUsage { cpu_ns: cpu_ms * 1_000_000, wakeups, memory_bytes: mb << 20, ..Default::default() };
        [("monitor".to_string(), u)].into()
    }

    #[test]
    fn fr_mon_091_last_hour_is_a_difference() {
        let t0 = Instant::now();
        let mut s = Snapshots::default();
        for m in 0..180u64 {
            s.note(t0 + Duration::from_secs(m * 60), || snap(m * 10, m, 1));
            // 1분이 안 지났으면 적지 않는다.
            s.note(t0 + Duration::from_secs(m * 60 + 5), || unreachable!());
        }
        let now = t0 + Duration::from_secs(179 * 60);
        let (base, e) = s.hour_ago(now).unwrap();
        assert_eq!(e, HOUR);
        let r = &rows(&snap(1790, 179, 1), Some(base), Some(e))[0];
        assert_eq!((r.cpu_ns, r.wakeups), (600_000_000, 60));
        assert!(!r.over_budget);
    }

    #[test]
    fn fr_mon_092_budget_state() {
        let h = Some(Duration::from_secs(100));
        assert!(!rows(&snap(100, 0, 15), None, h)[0].over_budget);
        assert!(rows(&snap(100, 0, 16), None, h)[0].over_budget, "메모리 초과");
        assert!(rows(&snap(1000, 0, 1), None, h)[0].over_budget, "CPU 1%");
        assert_eq!(rows(&snap(1, 0, 1), None, None)[0].cpu_percent, None);
    }
}
