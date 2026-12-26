//! Linux PAL 구현 (08 §5.3, ADR-007).
//!
//! 세션을 보고 백엔드를 고른다: X11은 EWMH·XRandR·XInput2, Wayland는 컴포지터가 허락하는 것만 쓴다.
//! 센서·전원·앱 목록처럼 화면 서버와 무관한 서비스는 procfs·sysfs·D-Bus로 같은 코드가 돈다.
//! 방법이 없는 것은 이유가 있는 `Unsupported`나 해결 방법이 있는 `Blocked`로 돌려준다.
//!
//! 모든 코드는 `target_os = "linux"`에서만 컴파일된다. 파일 경로의 뿌리([`Roots`])와 버스 주소([`Buses`])는
//! 밖에서 넣을 수 있어, 시험이 실제 시스템을 건드리지 않는다.
#![allow(unsafe_code)]

#[cfg(target_os = "linux")]
mod actions;
#[cfg(target_os = "linux")]
mod apps;
#[cfg(target_os = "linux")]
mod battery;
#[cfg(target_os = "linux")]
mod bus;
#[cfg(target_os = "linux")]
mod capture;
#[cfg(target_os = "linux")]
mod charge;
#[cfg(target_os = "linux")]
mod desktop;
#[cfg(target_os = "linux")]
mod devices;
#[cfg(target_os = "linux")]
mod file_ops;
#[cfg(target_os = "linux")]
mod files;
#[cfg(target_os = "linux")]
mod host;
#[cfg(target_os = "linux")]
mod hub;
#[cfg(target_os = "linux")]
mod inputd;
#[cfg(target_os = "linux")]
mod menubar;
#[cfg(target_os = "linux")]
mod network;
#[cfg(target_os = "linux")]
mod notifications;
#[cfg(target_os = "linux")]
mod peripherals;
#[cfg(target_os = "linux")]
mod pointer;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(target_os = "linux")]
mod power;
#[cfg(target_os = "linux")]
mod processes;
#[cfg(target_os = "linux")]
mod record;
#[cfg(target_os = "linux")]
mod secrets;
#[cfg(target_os = "linux")]
mod selection;
#[cfg(target_os = "linux")]
mod sensors;
#[cfg(target_os = "linux")]
mod session;
#[cfg(target_os = "linux")]
mod state;
#[cfg(target_os = "linux")]
mod sway;
#[cfg(target_os = "linux")]
mod util;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod x11;

#[cfg(target_os = "linux")]
mod assemble;
#[cfg(target_os = "linux")]
pub use assemble::*;
#[cfg(target_os = "linux")]
pub use {
    bus::Buses,
    desktop::app_index,
    hub::LinuxInput,
    session::{Compositor, DisplayServer, Session},
    util::Roots,
};

/// 다른 OS에서 워크스페이스를 빌드할 때의 자리표시.
#[cfg(not(target_os = "linux"))]
pub fn platform() -> x_pal::Platform {
    x_pal::unsupported::platform(x_pal::OsKind::Linux)
}
