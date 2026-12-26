//! 신호의 선언 (specs/09 §4.1, §9). 모듈은 매니페스트에 ID를 적고, 타입·단위·안정화 값은
//! 명세 §9의 등록부를 옮긴 [`MODULE_SIGNALS`]에서 찾는다. 규칙의 타입 검사가 이것을 쓴다.

/// 신호 값의 타입.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalType {
    Bool,
    Int,
    Float,
    Str,
    /// 허용하는 값. 비어 있으면 아무 문자열이나 받는다.
    Enum(&'static [&'static str]),
    /// 문자열 집합.
    Set,
    /// 초 단위 정수.
    Duration,
    /// 로컬 `HH:MM`.
    Time,
}

impl SignalType {
    pub fn is_numeric(self) -> bool {
        matches!(self, SignalType::Int | SignalType::Float)
    }
}

/// 신호 하나의 선언 (FR-CTX-003).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SignalSpec {
    pub id: &'static str,
    pub ty: SignalType,
    pub unit: &'static str,
    /// 기본 안정화 시간 (FR-CTX-006).
    pub settle_ms: u64,
    /// 수치 비교의 기본 여유 폭 (FR-CTX-061).
    pub hysteresis: f64,
    pub pro: bool,
}

impl SignalSpec {
    pub const fn new(id: &'static str, ty: SignalType) -> Self {
        Self { id, ty, unit: "", settle_ms: 0, hysteresis: 0.0, pro: false }
    }
    pub const fn unit(mut self, unit: &'static str) -> Self {
        self.unit = unit;
        self
    }
    pub const fn settle(mut self, ms: u64) -> Self {
        self.settle_ms = ms;
        self
    }
    pub const fn hysteresis(mut self, by: f64) -> Self {
        self.hysteresis = by;
        self
    }
    pub const fn pro(mut self) -> Self {
        self.pro = true;
        self
    }
    /// 신호를 내는 모듈 (`power.awake.active` → `power`).
    pub fn module(&self) -> &'static str {
        self.id.split('.').next().unwrap_or("")
    }
}

use SignalType::*;

const fn s(id: &'static str, ty: SignalType) -> SignalSpec {
    SignalSpec::new(id, ty)
}

/// 모듈 신호 등록부 (specs/09 §9).
pub const MODULE_SIGNALS: &[SignalSpec] = &[
    s("power.awake.active", Bool),
    s("power.awake.display", Bool),
    s("power.awake.closed-lid", Bool),
    s("power.charge.limit", Int).unit("%"),
    s("power.charge.status", Enum(&["charging", "holding", "lowering", "discharging", "full", "unknown"]))
        .settle(5_000),
    s("power.charge.top-up", Bool),
    s("power.charge.overshoot", Bool),
    s("power.battery.temperature", Float).unit("°C").hysteresis(1.0),
    s("command.last.id", Str),
    s("command.secure-input.active", Bool),
    s("monitor.cpu.percent", Float).unit("%").hysteresis(3.0).pro(),
    s("monitor.memory.percent", Float).unit("%").hysteresis(3.0).pro(),
    s("monitor.memory.pressure", Enum(&["normal", "warning", "critical"])).pro(),
    s("monitor.disk.free-percent", Float).unit("%").hysteresis(1.0).pro(),
    s("monitor.network.down-rate", Float).unit("B/s").pro(),
    s("monitor.network.up-rate", Float).unit("B/s").pro(),
    s("monitor.gpu.percent", Float).unit("%").hysteresis(3.0).pro(),
    s("monitor.temp.cpu", Float).unit("°C").hysteresis(2.0).pro(),
    s("monitor.temp.gpu", Float).unit("°C").hysteresis(2.0).pro(),
    s("monitor.fan.rpm", Float).unit("rpm").hysteresis(100.0).pro(),
    s("monitor.power.watts", Float).unit("W").hysteresis(1.0).pro(),
    s("monitor.alert.active", Set).pro(),
    s("window.layout.active", Str),
    s("window.drag.active", Bool),
    s("menubar.backend.state", Enum(&["active", "limited", "unverified", "paused", "off"])),
    s("menubar.hidden.revealed", Bool),
    s("menubar.items.clipped", Bool),
    s("menubar.own.collapsed", Bool),
    s("menubar.items.count", Int),
    s("menubar.items.hidden-count", Int),
    s("input.transform.state", Enum(&["on", "off", "bypassed", "tripped", "blocked"])),
    s("input.mouse.connected", Bool).settle(2_000),
    s("archive.job.active", Bool),
    s("archive.job.count", Int),
    s("capture.record.active", Bool),
    s("capture.selection.active", Bool),
    s("capture.pin.count", Int),
    s("launcher.palette.visible", Bool),
    s("launcher.clipboard.paused", Bool),
    s("launcher.snippets.paused", Bool),
    s("settings.safe-mode.active", Bool),
    s("settings.update.available", Bool),
    s("settings.permissions.blocked", Int),
    s("settings.sync.state", Enum(&["off", "paused", "idle", "pending", "syncing", "conflict", "error"])),
    s("context.profile.active", Set),
    s("context.engine.paused", Bool),
];

/// 등록부에서 찾는다.
pub fn module_signal(id: &str) -> Option<&'static SignalSpec> {
    MODULE_SIGNALS.iter().find(|s| s.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_ids_are_unique_and_three_part() {
        for (i, a) in MODULE_SIGNALS.iter().enumerate() {
            assert!(crate::CommandId::is_valid(a.id), "{}", a.id);
            assert!(MODULE_SIGNALS[i + 1..].iter().all(|b| b.id != a.id), "{}", a.id);
        }
    }
}
