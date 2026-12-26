//! 신호 목록: 엔진이 직접 보는 환경 신호(specs/09 §4.2)와 모듈 신호(§9).

use x_core::signal::{SignalSpec, SignalType::*, module_signal};

const fn s(id: &'static str, ty: x_core::signal::SignalType) -> SignalSpec {
    SignalSpec::new(id, ty)
}

pub const WEEKDAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// 환경 신호 22개.
pub const ENV_SIGNALS: &[SignalSpec] = &[
    s("env.power.source", Enum(&["ac", "battery"])).settle(2_000),
    s("env.battery.present", Bool),
    s("env.battery.percent", Int).unit("%").hysteresis(3.0),
    s("env.battery.charging", Bool).settle(5_000),
    s("env.display.count", Int).settle(3_000),
    s("env.display.external", Int).settle(3_000),
    s("env.display.layout", Str).settle(3_000),
    s("env.display.mirrored", Bool).settle(3_000),
    s("env.lid.closed", Bool).settle(1_000),
    s("env.app.frontmost", Str).settle(300),
    s("env.app.running", Set).settle(1_000),
    s("env.window.fullscreen", Bool).settle(500),
    s("env.idle.duration", Duration).unit("s"),
    s("env.session.locked", Bool),
    s("env.wifi.ssid", Str).settle(5_000),
    s("env.network.kind", Enum(&["none", "wifi", "ethernet", "other"])).settle(5_000),
    s("env.usb.devices", Set).settle(2_000),
    s("env.bluetooth.devices", Set).settle(2_000),
    s("env.audio.output", Str).settle(1_000),
    s("env.time.clock", Time),
    s("env.time.weekday", Enum(&WEEKDAYS)),
    s("env.focus.active", Bool).settle(1_000),
];

/// 값이 끊임없이 흐르는 신호. 경계값 없이는 관찰할 수 없다 (FR-CTX-005).
pub fn is_continuous(id: &str) -> bool {
    matches!(id, "env.time.clock" | "env.idle.duration")
}

pub fn find(id: &str) -> Option<&'static SignalSpec> {
    ENV_SIGNALS.iter().find(|s| s.id == id).or_else(|| module_signal(id))
}

/// 앱, 네트워크, 기기, 프로필 이름처럼 사람을 알아볼 수 있는 값. `xctl`이 아닌 프로그램은 허용을 받아야 읽는다.
/// 등록부에 없는 신호는 무엇이 들었는지 모르므로 같이 다룬다 (specs/10 §8.8).
pub fn is_private(id: &str) -> bool {
    find(id).is_none_or(|s| matches!(s.ty, Str | Set))
}

pub fn all() -> impl Iterator<Item = &'static SignalSpec> {
    ENV_SIGNALS.iter().chain(x_core::signal::MODULE_SIGNALS)
}

pub fn is_env(id: &str) -> bool {
    id.starts_with("env.")
}
