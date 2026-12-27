//! 지표 계산 (specs/05 §4.1, §4.2). 순수 계산과 표본 상태만 둔다. PAL 호출은 없다.
//!
//! - 속도 값은 단조 시계의 실제 경과 시간으로 나눈다. 첫 표본과 카운터가 줄어든 표본은 버린다 (FR-MON-026).
//! - 읽지 못한 값은 0이 아닌 `None`이다 (FR-MON-018).

use std::collections::{BTreeSet, HashMap};

use serde::Serialize;
use tokio::time::Instant;
use x_core::sampler::{Batch, Group};
use x_pal::{
    BatteryState, CoreKind, CpuSample, CpuTicks, GpuSample, MemoryPressure, MemorySample, NetCounters, ProcessOwner,
    ProcessSample, SensorKind, SensorReading,
};

use crate::sensors::{SensorClass, classify};

/// `*`와 `?`만 아는 글롭.
pub fn glob_match(pattern: &str, s: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = s.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn excluded(name: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| glob_match(p, name))
}

/// CPU 사용률 (FR-MON-001).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CpuUsage {
    pub percent: f64,
    pub user: f64,
    pub system: f64,
    pub idle: f64,
}

/// 두 틱 표본의 차이. 카운터가 줄었거나 차이가 0이면 `None`.
pub fn cpu_usage(prev: &CpuTicks, cur: &CpuTicks) -> Option<CpuUsage> {
    let d = |a: u64, b: u64| b.checked_sub(a);
    let du = d(prev.user, cur.user)? + d(prev.nice, cur.nice)?;
    let ds = d(prev.system, cur.system)?;
    let di = d(prev.idle, cur.idle)?;
    let total = (du + ds + di) as f64;
    if total == 0.0 {
        return None;
    }
    Some(CpuUsage {
        percent: (du + ds) as f64 / total * 100.0,
        user: du as f64 / total * 100.0,
        system: ds as f64 / total * 100.0,
        idle: di as f64 / total * 100.0,
    })
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CpuReading {
    pub total: CpuUsage,
    /// 논리 코어별 사용률 (FR-MON-002).
    pub cores: Vec<Option<f64>>,
    /// 묶음별 사용률. 코어 종류가 하나뿐이면 없다 (FR-MON-003).
    pub performance: Option<f64>,
    pub efficiency: Option<f64>,
}

/// 한 종류 코어의 묶음 사용률.
fn cluster(prev: &CpuSample, cur: &CpuSample, kind: CoreKind) -> Option<f64> {
    if cur.core_kinds.len() != cur.per_core.len() || prev.per_core.len() != cur.per_core.len() {
        return None;
    }
    let sum = |s: &CpuSample| {
        s.per_core.iter().zip(&cur.core_kinds).filter(|(_, k)| **k == kind).fold(CpuTicks::default(), |a, (t, _)| {
            CpuTicks {
                user: a.user + t.user,
                system: a.system + t.system,
                idle: a.idle + t.idle,
                nice: a.nice + t.nice,
            }
        })
    };
    cpu_usage(&sum(prev), &sum(cur)).map(|u| u.percent)
}

pub fn cpu_reading(prev: &CpuSample, cur: &CpuSample) -> Option<CpuReading> {
    let total = cpu_usage(&prev.total, &cur.total)?;
    let cores = if prev.per_core.len() == cur.per_core.len() {
        prev.per_core.iter().zip(&cur.per_core).map(|(a, b)| cpu_usage(a, b).map(|u| u.percent)).collect()
    } else {
        Vec::new()
    };
    Some(CpuReading {
        total,
        cores,
        performance: cluster(prev, cur, CoreKind::Performance),
        efficiency: cluster(prev, cur, CoreKind::Efficiency),
    })
}

/// 누적 카운터 → 초당 속도.
#[derive(Clone, Copy, Debug, Default)]
pub struct Counter {
    prev: Option<(u64, Instant)>,
}

impl Counter {
    pub fn update(&mut self, value: u64, now: Instant) -> Option<f64> {
        let rate = match self.prev {
            Some((v, t)) if value >= v && now > t => Some((value - v) as f64 / (now - t).as_secs_f64()),
            _ => None,
        };
        self.prev = Some((value, now));
        rate
    }

    pub fn reset(&mut self) {
        self.prev = None;
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MemoryReading {
    pub used_percent: Option<f64>,
    pub used_bytes: u64,
    pub total_bytes: u64,
    pub swap_used_bytes: Option<u64>,
    pub pressure: Option<MemoryPressure>,
    pub categories: Vec<(String, u64)>,
}

/// FR-MON-004, 005. OS가 압박 지표를 주지 않으면 여유 비율로 도출한다.
pub fn memory_reading(m: &MemorySample) -> MemoryReading {
    let used_percent = (m.total_bytes > 0).then(|| m.used_bytes as f64 / m.total_bytes as f64 * 100.0);
    let pressure = m.pressure.or_else(|| {
        used_percent.map(|u| {
            let free = 100.0 - u;
            if free < 5.0 {
                MemoryPressure::Critical
            } else if free < 15.0 {
                MemoryPressure::Warning
            } else {
                MemoryPressure::Normal
            }
        })
    });
    MemoryReading {
        used_percent,
        used_bytes: m.used_bytes,
        total_bytes: m.total_bytes,
        swap_used_bytes: m.swap_used_bytes,
        pressure,
        categories: m.categories.clone(),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct InterfaceReading {
    pub name: String,
    pub down: Option<f64>,
    pub up: Option<f64>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub excluded: bool,
    pub addresses: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NetReading {
    /// 바이트/초. 제외한 인터페이스는 합계에 없다 (FR-MON-010).
    pub down: Option<f64>,
    pub up: Option<f64>,
    pub interfaces: Vec<InterfaceReading>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VolumeReading {
    pub id: String,
    pub name: String,
    pub mount: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub free_percent: Option<f64>,
    pub removable: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DiskReading {
    pub read: Option<f64>,
    pub write: Option<f64>,
}

/// GPU (FR-MON-011). 여럿이면 가장 바쁜 것의 사용률과 메모리 합.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GpuReading {
    pub percent: Option<f64>,
    pub memory_used_bytes: Option<u64>,
}

fn gpu_reading(list: &[GpuSample]) -> GpuReading {
    let max = list.iter().filter_map(|g| g.percent).fold(None, |a: Option<f32>, b| Some(a.map_or(b, |a| a.max(b))));
    let mems: Vec<u64> = list.iter().filter_map(|g| g.memory_used_bytes).collect();
    GpuReading { percent: max.map(f64::from), memory_used_bytes: (!mems.is_empty()).then(|| mems.iter().sum()) }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProcInfo {
    pub pid: i32,
    pub name: String,
    pub app_id: Option<String>,
    /// 한 코어 기준 % (여러 코어를 쓰면 100을 넘을 수 있다).
    pub cpu_percent: Option<f64>,
    /// OS가 알려 주지 않으면 없다. 묶음에서는 아는 것만 더한다.
    pub resident_bytes: Option<u64>,
    /// 앱 단위로 묶었을 때 포함한 PID.
    pub pids: Vec<i32>,
    pub started_us: u64,
    /// 시작한 뒤 쓴 CPU 시간. OS가 보고하는 값이다.
    pub cpu_time_ns: Option<u64>,
    /// 끝낼 수 있는가: 내 프로세스이고 OS 필수가 아니며 X 자신이 아니다 (FR-MON-073).
    pub killable: bool,
}

/// X의 실행 파일들.
pub const OWN_PROCESSES: [&str; 5] = ["X", "x-agent", "x-helper", "x-worker", "x-exthost"];

pub fn killable(p: &ProcessSample) -> bool {
    p.owner == ProcessOwner::Me
        && !p.essential
        && p.pid > 1
        && p.pid != std::process::id() as i32
        && !OWN_PROCESSES.contains(&p.name.as_str())
}

/// 프로세스 CPU 사용률: 누적 CPU 시간 차이 ÷ 실제 경과 시간.
#[derive(Debug, Default)]
pub struct ProcTracker {
    prev: HashMap<i32, u64>,
    prev_at: Option<Instant>,
}

impl ProcTracker {
    pub fn update(&mut self, list: &[ProcessSample], now: Instant) -> Vec<ProcInfo> {
        let wall_ns = self.prev_at.filter(|t| now > *t).map(|t| (now - t).as_nanos() as f64);
        let out = list
            .iter()
            .map(|p| {
                let cpu = match (wall_ns, p.cpu_time_ns, self.prev.get(&p.pid)) {
                    (Some(w), Some(now), Some(prev)) if now >= *prev => Some((now - prev) as f64 / w * 100.0),
                    _ => None,
                };
                ProcInfo {
                    pid: p.pid,
                    name: p.name.clone(),
                    app_id: p.app_id.clone(),
                    cpu_percent: cpu,
                    resident_bytes: p.resident_bytes,
                    pids: vec![p.pid],
                    started_us: p.started_us,
                    cpu_time_ns: p.cpu_time_ns,
                    killable: killable(p),
                }
            })
            .collect();
        self.prev = list.iter().filter_map(|p| Some((p.pid, p.cpu_time_ns?))).collect();
        self.prev_at = Some(now);
        out
    }

    pub fn reset(&mut self) {
        self.prev.clear();
        self.prev_at = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ProcSort {
    #[default]
    Cpu,
    Memory,
}

/// 같은 앱의 보조 프로세스를 묶고 상위 N개를 고른다 (FR-MON-016, 070).
pub fn top_processes(list: &[ProcInfo], sort: ProcSort, n: usize, group_by_app: bool) -> Vec<ProcInfo> {
    let mut rows: Vec<ProcInfo> = if group_by_app {
        let mut by: Vec<ProcInfo> = Vec::new();
        let sum = |a: Option<u64>, b: Option<u64>| match (a, b) {
            (Some(a), Some(b)) => Some(a + b),
            _ => a.or(b),
        };
        for p in list {
            let key = p.app_id.clone();
            match key.as_ref().and_then(|k| by.iter_mut().find(|x| x.app_id.as_ref() == Some(k))) {
                Some(g) => {
                    g.cpu_percent = match (g.cpu_percent, p.cpu_percent) {
                        (Some(a), Some(b)) => Some(a + b),
                        (a, b) => a.or(b),
                    };
                    g.resident_bytes = sum(g.resident_bytes, p.resident_bytes);
                    g.pids.push(p.pid);
                    g.cpu_time_ns = sum(g.cpu_time_ns, p.cpu_time_ns);
                    // 먼저 뜬 프로세스(보통 앱 본체)가 묶음을 대표한다. 종료 요청도 그것에 보낸다.
                    if p.pid < g.pid {
                        g.pid = p.pid;
                        g.name.clone_from(&p.name);
                        g.started_us = p.started_us;
                        g.killable = p.killable;
                    }
                }
                None => by.push(p.clone()),
            }
        }
        by
    } else {
        list.to_vec()
    };
    match sort {
        ProcSort::Cpu => rows.sort_by(|a, b| {
            b.cpu_percent.unwrap_or(-1.0).total_cmp(&a.cpu_percent.unwrap_or(-1.0)).then(a.pid.cmp(&b.pid))
        }),
        ProcSort::Memory => rows.sort_by(|a, b| b.resident_bytes.cmp(&a.resident_bytes).then(a.pid.cmp(&b.pid))),
    }
    rows.truncate(n);
    rows
}

/// 지표 허브: 표본 상태와 마지막 계산 값.
#[derive(Debug, Default)]
pub struct Hub {
    cpu_prev: Option<CpuSample>,
    pub cpu: Option<CpuReading>,
    pub memory: Option<MemoryReading>,
    net: HashMap<String, (Counter, Counter)>,
    pub network: Option<NetReading>,
    disk_r: Counter,
    disk_w: Counter,
    pub disk: Option<DiskReading>,
    pub volumes: Option<Vec<VolumeReading>>,
    pub battery: Option<BatteryState>,
    pub gpu: Option<GpuReading>,
    pub sensors: Option<Vec<SensorReading>>,
    procs: ProcTracker,
    pub processes: Option<Vec<ProcInfo>>,
    pub at: HashMap<Group, Instant>,
}

impl Hub {
    /// 잠자기 복귀 직후: 다음 표본을 속도 계산에서 뺀다 (FR-MON-026).
    pub fn reset_rates(&mut self) {
        self.cpu_prev = None;
        for (a, b) in self.net.values_mut() {
            a.reset();
            b.reset();
        }
        self.disk_r.reset();
        self.disk_w.reset();
        self.procs.reset();
    }

    /// 계산 값만 복사한다 (카운터 상태는 비운다).
    pub fn values(&self) -> Hub {
        Hub {
            cpu: self.cpu.clone(),
            memory: self.memory.clone(),
            network: self.network.clone(),
            disk: self.disk.clone(),
            volumes: self.volumes.clone(),
            battery: self.battery.clone(),
            gpu: self.gpu.clone(),
            sensors: self.sensors.clone(),
            processes: self.processes.clone(),
            at: self.at.clone(),
            ..Default::default()
        }
    }

    pub fn last(&self, g: Group) -> Option<Instant> {
        self.at.get(&g).copied()
    }

    pub fn ingest(&mut self, raw: &Batch, exclude: &[String]) {
        let now = raw.at;
        if let Some(r) = &raw.cpu {
            self.at.insert(Group::Cpu, now);
            match r {
                Ok(cur) => {
                    self.cpu = self.cpu_prev.as_ref().and_then(|p| cpu_reading(p, cur));
                    self.cpu_prev = Some(cur.clone());
                }
                Err(_) => {
                    self.cpu = None;
                    self.cpu_prev = None;
                }
            }
        }
        if let Some(r) = &raw.memory {
            self.at.insert(Group::Memory, now);
            self.memory = r.as_ref().ok().map(memory_reading);
        }
        if let Some(r) = &raw.network {
            self.at.insert(Group::Network, now);
            match r {
                Ok(list) => self.network = Some(self.net_reading(list, now, exclude)),
                Err(_) => {
                    self.network = None;
                    self.net.clear();
                }
            }
        }
        if let Some(r) = &raw.disk_io {
            self.at.insert(Group::DiskIo, now);
            match r {
                Ok(c) => {
                    let read = self.disk_r.update(c.read_bytes, now);
                    let write = self.disk_w.update(c.write_bytes, now);
                    self.disk = Some(DiskReading { read, write });
                }
                Err(_) => {
                    self.disk = None;
                    self.disk_r.reset();
                    self.disk_w.reset();
                }
            }
        }
        if let Some(r) = &raw.volumes {
            self.at.insert(Group::DiskSpace, now);
            self.volumes = r.as_ref().ok().map(|v| {
                v.iter()
                    .map(|v| VolumeReading {
                        free_percent: (v.total_bytes > 0).then(|| v.free_bytes as f64 / v.total_bytes as f64 * 100.0),
                        id: v.id.clone(),
                        name: v.name.clone(),
                        mount: v.mount.clone(),
                        total_bytes: v.total_bytes,
                        free_bytes: v.free_bytes,
                        removable: v.removable,
                    })
                    .collect()
            });
        }
        if let Some(r) = &raw.battery {
            self.at.insert(Group::Battery, now);
            self.battery = r.as_ref().ok().filter(|b| b.present).cloned();
        }
        if let Some(r) = &raw.gpu {
            self.at.insert(Group::Gpu, now);
            self.gpu = r.as_ref().ok().map(|v| gpu_reading(v));
        }
        if let Some(r) = &raw.thermal {
            self.at.insert(Group::Thermal, now);
            // 범위를 벗어난 값은 값 없음이다 (specs/05 §11).
            self.sensors = r.as_ref().ok().map(|v| v.iter().filter(|s| plausible(s)).cloned().collect());
        }
        if let Some(r) = &raw.processes {
            self.at.insert(Group::Processes, now);
            match r {
                Ok(list) => self.processes = Some(self.procs.update(list, now)),
                Err(_) => {
                    self.processes = None;
                    self.procs.reset();
                }
            }
        }
    }

    fn net_reading(&mut self, list: &[NetCounters], now: Instant, exclude: &[String]) -> NetReading {
        let mut down = Some(0.0);
        let mut up = Some(0.0);
        let mut interfaces = Vec::new();
        let mut seen = BTreeSet::new();
        for c in list {
            seen.insert(c.interface.clone());
            let e = self.net.entry(c.interface.clone()).or_default();
            let rx = e.0.update(c.rx_bytes, now);
            let tx = e.1.update(c.tx_bytes, now);
            let ex = excluded(&c.interface, exclude);
            if !ex {
                // 카운터가 줄었거나 첫 표본이면 합계도 버린다.
                down = down.zip(rx).map(|(a, b)| a + b);
                up = up.zip(tx).map(|(a, b)| a + b);
            }
            interfaces.push(InterfaceReading {
                name: c.interface.clone(),
                down: rx,
                up: tx,
                rx_bytes: c.rx_bytes,
                tx_bytes: c.tx_bytes,
                excluded: ex,
                addresses: c.addresses.clone(),
            });
        }
        // 사라진 인터페이스는 계열을 끝낸다.
        self.net.retain(|k, _| seen.contains(k));
        NetReading { down, up, interfaces }
    }

    pub fn readings(&self, kind: SensorKind) -> impl Iterator<Item = &SensorReading> {
        self.sensors.iter().flatten().filter(move |s| s.kind == kind)
    }

    /// 한 부류에서 가장 뜨거운 값.
    pub fn temperature(&self, class: SensorClass) -> Option<f64> {
        let v = self
            .readings(SensorKind::Temperature)
            .filter(|s| classify(&s.id) == class)
            .map(|s| f64::from(s.value))
            .max_by(f64::total_cmp);
        // 배터리 온도는 배터리 표본에도 있다.
        if class == SensorClass::Battery {
            return v.or_else(|| self.battery.as_ref()?.temperature_c.map(f64::from));
        }
        v
    }

    /// 가장 빠른 팬.
    pub fn fan(&self) -> Option<f64> {
        self.readings(SensorKind::Fan).map(|s| f64::from(s.value)).max_by(f64::total_cmp)
    }

    /// 전력 값들과 이름 (FR-MON-015): 시스템 전체, 배터리 방전, 어댑터 입력.
    pub fn power(&self) -> Vec<(&str, f64)> {
        let mut v: Vec<(&str, f64)> =
            self.readings(SensorKind::Power).map(|s| (s.id.as_str(), f64::from(s.value))).collect();
        if let Some(b) = &self.battery
            && b.on_ac == Some(false)
            && let Some(w) = b.power_watts
        {
            v.push(("battery", f64::from(w)));
        }
        v.sort_by_key(|(id, _)| match *id {
            "system" => 0,
            "battery" => 1,
            _ => 2,
        });
        v
    }

    /// 방금 읽은 그룹의 기록 계열 (specs/05 §8.5). 프로세스별 값은 넣지 않는다 (FR-MON-058).
    pub fn series(&self, raw: &Batch) -> Vec<(String, f64)> {
        let mut out = Vec::new();
        let mut put = |name: String, v: Option<f64>| {
            if let Some(v) = v {
                out.push((name, v));
            }
        };
        if raw.cpu.is_some()
            && let Some(c) = &self.cpu
        {
            put("cpu.total".into(), Some(c.total.percent));
            put("cpu.system".into(), Some(c.total.system));
            put("cpu.performance".into(), c.performance);
            put("cpu.efficiency".into(), c.efficiency);
            // 코어가 많으면 코어별 기록은 하지 않는다 (specs/05 §11).
            if c.cores.len() < 32 {
                for (i, v) in c.cores.iter().enumerate() {
                    put(format!("cpu.core.{i}"), *v);
                }
            }
        }
        if raw.memory.is_some()
            && let Some(m) = &self.memory
        {
            put("memory.used".into(), m.used_percent);
            put("memory.swap".into(), m.swap_used_bytes.map(|b| b as f64));
        }
        if raw.network.is_some()
            && let Some(n) = &self.network
        {
            put("network.total.down".into(), n.down);
            put("network.total.up".into(), n.up);
            for i in n.interfaces.iter().filter(|i| !i.excluded && i.rx_bytes + i.tx_bytes > 0) {
                put(format!("network.{}.down", i.name), i.down);
                put(format!("network.{}.up", i.name), i.up);
            }
        }
        if raw.disk_io.is_some()
            && let Some(d) = &self.disk
        {
            put("disk.read".into(), d.read);
            put("disk.write".into(), d.write);
        }
        if raw.volumes.is_some() {
            for v in self.volumes.iter().flatten() {
                put(format!("disk.used.{}", v.name), v.free_percent.map(|f| 100.0 - f));
            }
        }
        if raw.battery.is_some() {
            put("battery.percent".into(), self.battery.as_ref().and_then(|b| b.percent).map(f64::from));
        }
        if raw.gpu.is_some() {
            put("gpu.total".into(), self.gpu.as_ref().and_then(|g| g.percent));
        }
        if raw.thermal.is_some() {
            for c in SensorClass::NAMED {
                put(format!("temperature.{}", c.id()), self.temperature(c));
            }
            for s in self.readings(SensorKind::Fan) {
                put(s.id.clone(), Some(f64::from(s.value)));
            }
            for (id, w) in self.power() {
                put(format!("power.{id}"), Some(w));
            }
        }
        out
    }

    /// 시스템 볼륨(처음 나오는 고정 볼륨).
    pub fn system_volume(&self) -> Option<&VolumeReading> {
        self.volumes.as_ref()?.iter().find(|v| !v.removable)
    }
}

fn plausible(s: &SensorReading) -> bool {
    s.value.is_finite()
        && match s.kind {
            SensorKind::Temperature => s.value > -20.0 && s.value < 130.0,
            SensorKind::Fan => (0.0..20_000.0).contains(&s.value),
            SensorKind::Power => (0.0..2_000.0).contains(&s.value),
        }
}

/// 유효 숫자 두 자리 (네트워크 신호 양자화, specs/05 §9).
pub fn sig2(v: f64) -> f64 {
    if v <= 0.0 || !v.is_finite() {
        return 0.0;
    }
    let mag = 10f64.powf(v.log10().floor() - 1.0);
    (v / mag).round() * mag
}

/// 사람이 읽는 크기 (`1.2M`, `80K`, `0B`). 단위 기호는 지역화하지 않는다.
pub fn human_bytes(v: f64, bits: bool) -> String {
    let (mut v, units): (f64, [&str; 5]) =
        if bits { (v * 8.0, ["b", "Kb", "Mb", "Gb", "Tb"]) } else { (v, ["B", "K", "M", "G", "T"]) };
    let base = if bits { 1000.0 } else { 1024.0 };
    let mut i = 0;
    while v >= 999.5 && i < units.len() - 1 {
        v /= base;
        i += 1;
    }
    if i == 0 || v >= 9.95 { format!("{:.0}{}", v, units[i]) } else { format!("{:.1}{}", v, units[i]) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn globs() {
        assert!(glob_match("utun*", "utun3"));
        assert!(glob_match("lo*", "lo0"));
        assert!(!glob_match("lo*", "en0"));
        assert!(glob_match("en?", "en1"));
        assert!(!glob_match("en?", "en10"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a*b*c", "aXXbYYc"));
    }

    /// FR-MON-001: 두 표본의 차이로 사용·시스템·유휴를 나눈다.
    #[test]
    fn cpu_from_ticks() {
        let a = CpuTicks { user: 100, system: 50, idle: 850, nice: 0 };
        let b = CpuTicks { user: 200, system: 100, idle: 1700, nice: 0 };
        let u = cpu_usage(&a, &b).unwrap();
        assert!((u.percent - 15.0).abs() < 1e-9);
        assert!((u.user - 10.0).abs() < 1e-9);
        assert!((u.idle - 85.0).abs() < 1e-9);
        // 카운터가 줄면 버린다.
        assert!(cpu_usage(&b, &a).is_none());
        assert!(cpu_usage(&a, &a).is_none());
    }

    /// FR-MON-026: 첫 표본과 줄어든 카운터는 버린다.
    #[test]
    fn counter_drops_first_and_backwards() {
        let t0 = Instant::now();
        let mut c = Counter::default();
        assert_eq!(c.update(1000, t0), None);
        assert_eq!(c.update(3000, t0 + Duration::from_secs(2)), Some(1000.0));
        assert_eq!(c.update(500, t0 + Duration::from_secs(4)), None);
        assert_eq!(c.update(2500, t0 + Duration::from_secs(6)), Some(1000.0));
    }

    #[test]
    fn memory_pressure_derived_when_missing() {
        let m = MemorySample { total_bytes: 100, used_bytes: 96, ..Default::default() };
        assert_eq!(memory_reading(&m).pressure, Some(MemoryPressure::Critical));
        let m = MemorySample { total_bytes: 0, ..Default::default() };
        let r = memory_reading(&m);
        assert_eq!(r.used_percent, None);
        assert_eq!(r.pressure, None);
    }

    #[test]
    fn fr_mon_018_unreadable_process_values_stay_unknown() {
        let t0 = Instant::now();
        let mut tr = ProcTracker::default();
        let p = |pid, v: Option<u64>| ProcessSample {
            pid,
            app_id: Some("a".into()),
            cpu_time_ns: v,
            resident_bytes: v,
            ..Default::default()
        };
        tr.update(&[p(1, None), p(2, Some(5))], t0);
        let r = tr.update(&[p(1, None), p(2, Some(5))], t0 + Duration::from_secs(1));
        assert_eq!((r[0].cpu_percent, r[0].resident_bytes, r[0].cpu_time_ns), (None, None, None), "0%가 아니다");
        assert_eq!(r[1].cpu_percent, Some(0.0));
        // 묶음은 아는 값만 더한다. 모르는 것은 맨 뒤로 간다.
        assert_eq!(top_processes(&r, ProcSort::Memory, 5, true)[0].resident_bytes, Some(5));
        for s in [ProcSort::Cpu, ProcSort::Memory] {
            assert_eq!(top_processes(&r, s, 5, false).last().unwrap().pid, 1);
        }
    }

    #[test]
    fn process_cpu_and_grouping() {
        let t0 = Instant::now();
        let mut tr = ProcTracker::default();
        let p = |pid, app: &str, ns| ProcessSample {
            pid,
            name: format!("p{pid}"),
            app_id: Some(app.into()),
            cpu_time_ns: Some(ns),
            resident_bytes: Some(10),
            ..Default::default()
        };
        let first = tr.update(&[p(1, "a", 0), p(2, "a", 0), p(3, "b", 0)], t0);
        assert!(first.iter().all(|x| x.cpu_percent.is_none()));
        let second = tr.update(
            &[p(1, "a", 100_000_000), p(2, "a", 200_000_000), p(3, "b", 500_000_000)],
            t0 + Duration::from_secs(1),
        );
        let top = top_processes(&second, ProcSort::Cpu, 5, true);
        assert_eq!(top[0].app_id.as_deref(), Some("b"));
        assert!((top[0].cpu_percent.unwrap() - 50.0).abs() < 1e-6);
        assert!((top[1].cpu_percent.unwrap() - 30.0).abs() < 1e-6);
        assert_eq!(top[1].pids, vec![1, 2]);
        assert_eq!(top_processes(&second, ProcSort::Cpu, 1, false).len(), 1);
    }

    /// FR-MON-003: 코어 종류가 둘이면 묶음 사용률을 따로 낸다. 종류를 모르면 값이 없다.
    #[test]
    fn fr_mon_003_core_clusters() {
        let t = |busy, idle| CpuTicks { user: busy, idle, ..Default::default() };
        let kinds = vec![CoreKind::Efficiency, CoreKind::Performance, CoreKind::Performance];
        let a = CpuSample { total: t(0, 0), per_core: vec![t(0, 0); 3], core_kinds: kinds.clone() };
        let b = CpuSample { total: t(150, 150), per_core: vec![t(90, 10), t(20, 80), t(40, 60)], core_kinds: kinds };
        let r = cpu_reading(&a, &b).unwrap();
        assert_eq!((r.efficiency, r.performance), (Some(90.0), Some(30.0)));
        let plain = CpuSample { core_kinds: Vec::new(), ..b.clone() };
        let r = cpu_reading(&CpuSample { core_kinds: Vec::new(), ..a }, &plain).unwrap();
        assert_eq!((r.efficiency, r.performance), (None, None));
    }

    #[test]
    fn fr_mon_073_what_can_be_ended() {
        let p = ProcessSample { pid: 500, name: "editor".into(), ..Default::default() };
        assert!(killable(&p));
        assert!(!killable(&ProcessSample { owner: ProcessOwner::Other, ..p.clone() }));
        assert!(!killable(&ProcessSample { essential: true, ..p.clone() }));
        assert!(!killable(&ProcessSample { name: "x-helper".into(), ..p.clone() }));
        assert!(!killable(&ProcessSample { pid: std::process::id() as i32, ..p }));
    }

    #[test]
    fn formatting() {
        assert_eq!(human_bytes(0.0, false), "0B");
        assert_eq!(human_bytes(80.0 * 1024.0, false), "80K");
        assert_eq!(human_bytes(1.2 * 1024.0 * 1024.0, false), "1.2M");
        assert_eq!(sig2(12345.0), 12000.0);
        assert_eq!(sig2(0.0), 0.0);
    }
}
