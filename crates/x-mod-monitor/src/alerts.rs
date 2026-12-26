//! 알림 판정 (specs/05 §4.6). 시계와 값만 받는 순수 상태 기계다.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use x_core::sampler::Group;
use x_pal::MemoryPressure;

use crate::config::Metric;
use crate::metrics::Hub;
use crate::sensors::SensorClass;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum When {
    #[default]
    Above,
    Below,
}

/// 알림 정의 (FR-MON-060). 기간은 초다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlertDef {
    pub name: String,
    /// `cpu`, `memory`, `memory.pressure`, `disk.free`, `network.down`, `gpu`, `battery`, `temperature.cpu` …
    pub metric: String,
    pub when: When,
    pub threshold: f64,
    /// 해제 임계값 (FR-MON-061).
    pub clear: f64,
    pub for_s: u64,
    pub cooldown_s: u64,
    pub enabled: bool,
}

pub const DEFAULT_COOLDOWN_S: u64 = 600;

/// 발동 중인 알림을 값 없음 때문에 풀기까지.
const MISSING_GRACE: Duration = Duration::from_secs(60);

/// 해제 임계값을 생략했을 때: 임계값의 5% 안쪽.
pub fn default_clear(when: When, threshold: f64) -> f64 {
    let d = threshold.abs() * 0.05;
    match when {
        When::Above => threshold - d,
        When::Below => threshold + d,
    }
}

/// 바로 쓸 수 있는 템플릿 (FR-MON-066). 모두 꺼져 있다.
pub fn templates() -> Vec<AlertDef> {
    let t = |name: &str, metric: &str, when, threshold: f64, for_s| AlertDef {
        name: name.into(),
        metric: metric.into(),
        when,
        threshold,
        clear: if metric == "memory.pressure" { threshold } else { default_clear(when, threshold) },
        for_s,
        cooldown_s: DEFAULT_COOLDOWN_S,
        enabled: false,
    };
    vec![
        t("cpu-high", "cpu", When::Above, 90.0, 300),
        t("memory-critical", "memory.pressure", When::Above, 2.0, 60),
        t("disk-low", "disk.free", When::Below, 10.0, 0),
        t("cpu-hot", "temperature.cpu", When::Above, 95.0, 120),
    ]
}

/// 알림 지표 이름 → 화면에 여는 지표.
pub fn metric_of(key: &str) -> Option<Metric> {
    Metric::parse(key.split('.').next()?)
}

/// 알림이 고를 수 있는 지표.
pub const KEYS: [&str; 14] = [
    "cpu",
    "memory",
    "memory.pressure",
    "disk.free",
    "network.down",
    "network.up",
    "gpu",
    "battery",
    "temperature.cpu",
    "temperature.gpu",
    "temperature.battery",
    "temperature.storage",
    "fan",
    "power",
];

pub fn known(key: &str) -> bool {
    KEYS.contains(&key)
}

/// 그 지표를 읽는 데 필요한 그룹.
pub fn group(key: &str) -> Group {
    match key.split('.').next().unwrap_or_default() {
        "cpu" => Group::Cpu,
        "memory" => Group::Memory,
        "disk" => Group::DiskSpace,
        "network" => Group::Network,
        "gpu" => Group::Gpu,
        "battery" => Group::Battery,
        _ => Group::Thermal,
    }
}

pub fn value(key: &str, h: &Hub) -> Option<f64> {
    match key {
        "cpu" => h.cpu.as_ref().map(|c| c.total.percent),
        "memory" => h.memory.as_ref()?.used_percent,
        "memory.pressure" => h.memory.as_ref()?.pressure.map(|p| match p {
            MemoryPressure::Normal => 0.0,
            MemoryPressure::Warning => 1.0,
            MemoryPressure::Critical => 2.0,
        }),
        "disk.free" => h.system_volume()?.free_percent,
        "network.down" => h.network.as_ref()?.down,
        "network.up" => h.network.as_ref()?.up,
        "gpu" => h.gpu.as_ref()?.percent,
        "battery" => h.battery.as_ref()?.percent.map(f64::from),
        "temperature.cpu" => h.temperature(SensorClass::Cpu),
        "temperature.gpu" => h.temperature(SensorClass::Gpu),
        "temperature.battery" => h.temperature(SensorClass::Battery),
        "temperature.storage" => h.temperature(SensorClass::Storage),
        "fan" => h.fan(),
        "power" => h.power().first().map(|(_, w)| *w),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Fired,
    Cleared,
}

/// 알림 하나의 상태.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AlertState {
    since: Option<Instant>,
    last_fired: Option<Instant>,
    pub active: bool,
    /// 발동 중에 값이 없어진 때.
    missing: Option<Instant>,
    /// 값을 얻을 수 없어 판정하지 못한다.
    pub undecidable: bool,
}

impl AlertState {
    pub fn update(&mut self, d: &AlertDef, value: Option<f64>, now: Instant) -> Option<Change> {
        self.undecidable = value.is_none();
        // 발동 중에는 잠깐의 값 없음으로 풀지 않는다. 깨어난 직후의 첫 표본은 속도 값이 없는데, 그때 풀면
        // 조건이 이어져도 재알림 간격 동안 다시 알리지 못한다.
        if self.active && value.is_none() {
            let since = *self.missing.get_or_insert(now);
            if now.duration_since(since) < MISSING_GRACE {
                return None;
            }
        } else {
            self.missing = None;
        }
        // 값 없음은 조건 거짓이고 지속 시간을 처음부터 다시 센다.
        let (hit, clear) = match (value, d.when) {
            (None, _) => (false, true),
            (Some(v), When::Above) => (v >= d.threshold, v < d.clear.min(d.threshold)),
            (Some(v), When::Below) => (v <= d.threshold, v > d.clear.max(d.threshold)),
        };
        if self.active {
            if clear {
                self.active = false;
                self.since = None;
                return Some(Change::Cleared);
            }
            return None;
        }
        if !hit {
            self.since = None;
            return None;
        }
        let since = *self.since.get_or_insert(now);
        let cooled = self.last_fired.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(d.cooldown_s));
        if now.duration_since(since) >= Duration::from_secs(d.for_s) && cooled {
            self.active = true;
            self.last_fired = Some(now);
            return Some(Change::Fired);
        }
        None
    }

    /// 잠자기에서 깨어났다: 지속 시간을 처음부터 다시 센다.
    pub fn restart(&mut self) {
        self.since = None;
    }
}

/// 켜진 알림 전부.
#[derive(Debug, Default)]
pub struct Alerts {
    pub states: BTreeMap<String, AlertState>,
}

impl Alerts {
    /// `defs`에 켜져 있는 알림의 상태만 남긴다. 버린 것 중 발동 중이던 이름을 돌려준다.
    pub fn keep(&mut self, defs: &[AlertDef]) -> Vec<String> {
        let mut dropped = Vec::new();
        self.states.retain(|n, s| {
            let on = defs.iter().any(|d| d.enabled && d.name == *n);
            if !on && s.active {
                dropped.push(n.clone());
            }
            on
        });
        dropped
    }

    /// 방금 읽은 그룹의 알림만 판정한다.
    pub fn evaluate(
        &mut self,
        defs: &[AlertDef],
        hub: &Hub,
        read: impl Fn(Group) -> bool,
        now: Instant,
    ) -> Vec<(AlertDef, Change, Option<f64>)> {
        let mut out = Vec::new();
        for d in defs.iter().filter(|d| d.enabled && read(group(&d.metric))) {
            let v = value(&d.metric, hub);
            if let Some(c) = self.states.entry(d.name.clone()).or_default().update(d, v, now) {
                out.push((d.clone(), c, v));
            }
        }
        out
    }

    pub fn active(&self) -> Vec<String> {
        self.states.iter().filter(|(_, s)| s.active).map(|(n, _)| n.clone()).collect()
    }

    pub fn restart(&mut self) {
        self.states.values_mut().for_each(AlertState::restart);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn def(for_s: u64) -> AlertDef {
        AlertDef {
            name: "a".into(),
            metric: "cpu".into(),
            when: When::Above,
            threshold: 90.0,
            clear: 85.0,
            for_s,
            cooldown_s: 600,
            enabled: true,
        }
    }

    /// 1초 간격으로 값을 넣고 (초, 변화)를 모은다.
    fn run(d: &AlertDef, values: impl IntoIterator<Item = Option<f64>>) -> Vec<(usize, Change)> {
        let t0 = Instant::now();
        let mut s = AlertState::default();
        values
            .into_iter()
            .enumerate()
            .filter_map(|(i, v)| s.update(d, v, t0 + Duration::from_secs(i as u64)).map(|c| (i, c)))
            .collect()
    }

    #[test]
    fn fr_mon_060_fires_only_after_holding() {
        let d = def(10);
        assert_eq!(run(&d, vec![Some(95.0); 11]), vec![(10, Change::Fired)]);
        // 중간에 한 번이라도 풀리면 처음부터 센다.
        let mut v = vec![Some(95.0); 8];
        v.push(Some(80.0));
        v.extend(vec![Some(95.0); 9]);
        assert!(run(&d, v).is_empty());
        let below = AlertDef { when: When::Below, threshold: 10.0, clear: 10.5, for_s: 0, ..def(0) };
        assert_eq!(
            run(&below, [Some(11.0), Some(10.0), Some(10.4), Some(10.6)]),
            vec![(1, Change::Fired), (3, Change::Cleared)]
        );
    }

    #[test]
    fn fr_mon_018_missing_value_is_false_and_restarts() {
        let d = def(5);
        let mut v = vec![Some(95.0); 4];
        v.push(None);
        v.extend(vec![Some(95.0); 5]);
        assert!(run(&d, v).is_empty());
        let mut s = AlertState::default();
        s.update(&d, None, Instant::now());
        assert!(s.undecidable);
    }

    #[test]
    fn fr_mon_061_wake_gap_does_not_clear_an_active_alert() {
        let d = def(0);
        // 깨어난 뒤 첫 표본은 값이 없다.
        assert_eq!(run(&d, [Some(95.0), None, Some(95.0), Some(80.0)]), [(0, Change::Fired), (3, Change::Cleared)]);
        // 계속 없으면 조건이 거짓이다 (§4.6).
        let mut v = vec![Some(95.0)];
        v.extend([None; 100]);
        assert_eq!(run(&d, v), [(0, Change::Fired), (61, Change::Cleared)]);
    }

    #[test]
    fn fr_mon_066_templates_are_off_and_valid() {
        let t = templates();
        assert_eq!(t.len(), 4);
        assert!(t.iter().all(|a| !a.enabled && known(&a.metric) && metric_of(&a.metric).is_some()));
        assert_eq!(t[0].clear, 85.5);
    }

    #[test]
    fn every_key_has_a_metric() {
        for k in KEYS {
            assert!(metric_of(k).is_some(), "{k}");
        }
    }

    proptest! {
        /// FR-MON-061: 어떤 값이 와도 재알림 간격 안에 두 번 발동하지 않고, 발동과 해제가 번갈아 온다.
        #[test]
        fn fr_mon_061_never_twice_within_cooldown(
            values in prop::collection::vec(prop::option::weighted(0.95, 80.0f64..100.0), 0..3000),
            for_s in 0u64..20,
        ) {
            let r = run(&def(for_s), values);
            let fired: Vec<usize> = r.iter().filter(|(_, c)| *c == Change::Fired).map(|(i, _)| *i).collect();
            prop_assert!(fired.windows(2).all(|w| w[1] - w[0] >= 600));
            prop_assert!(r.windows(2).all(|w| w[0].1 != w[1].1));
        }
    }
}
