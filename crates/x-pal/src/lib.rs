//! PAL 트레이트 정의 (08 §2.3). 기능 모듈은 이 크레이트만 안다.
//!
//! 원칙 (08 §2.1):
//! - 능력은 실행 중에 묻는다. 모든 서비스는 `capabilities()`를 가진다.
//! - 불가능은 오류가 아닌 값이다: [`Capability::Unsupported`], [`Capability::Blocked`].
//! - 가장 좁은 공통분모로 깎지 않는다.
#![forbid(unsafe_code)]

pub mod app_control;
pub mod capability;
pub mod capture;
pub mod capture_mix;
pub mod charge;
pub mod compat;
pub mod disk;
pub mod drag;
pub mod editor;
pub mod file_ops;
pub mod geom;
pub mod host;
pub mod input;
pub mod input_transform;
pub mod menubar;
pub mod network;
pub mod notifications;
pub mod peripherals;
pub mod selection;
pub mod services;
pub mod touch;
pub mod unsupported;

pub use capability::*;
pub use capture::*;
pub use charge::*;
pub use disk::*;
pub use file_ops::*;
pub use geom::*;
pub use host::*;
pub use menubar::*;
pub use network::*;
pub use notifications::*;
pub use peripherals::*;
pub use selection::*;
pub use services::*;

use std::sync::Arc;

/// 한 OS의 PAL 구현 묶음. 코어는 이것 하나를 받아 서비스를 꺼내 쓴다.
/// 셸 언어로 구현하는 서비스(HUD, 권한 조회 등)는 셸이 나중에 주입한다.
#[derive(Clone)]
pub struct Platform {
    pub os: OsKind,
    pub displays: Arc<dyn Displays>,
    pub windows: Arc<dyn Windows>,
    pub input: Arc<dyn input::InputHub>,
    pub power: Arc<dyn PowerAssertions>,
    pub battery: Arc<dyn Battery>,
    pub sensors: Arc<dyn Sensors>,
    pub processes: Arc<dyn Processes>,
    pub pointer: Arc<dyn PointerSettings>,
    pub devices: Arc<dyn Devices>,
    pub apps: Arc<dyn Apps>,
    pub files: Arc<dyn FileSearch>,
    pub clipboard: Arc<dyn Clipboard>,
    pub text: Arc<dyn TextInjection>,
    pub system_actions: Arc<dyn SystemActions>,
    pub system_state: Arc<dyn SystemState>,
    pub secrets: Arc<dyn Secrets>,
    pub capture: Arc<dyn ScreenCapture>,
    pub menubar: Arc<dyn MenuBarItems>,
    pub notifications: Arc<dyn Notifications>,
    pub charge: Arc<dyn ChargeControl>,
    pub network: Arc<dyn Network>,
    pub peripherals: Arc<dyn Peripherals>,
    pub selection: Arc<dyn Selection>,
    pub file_ops: Arc<dyn FileOps>,
    pub host: Arc<dyn Host>,
}

impl std::fmt::Debug for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Platform").field("os", &self.os).finish_non_exhaustive()
    }
}

/// 실행 중인 OS 종류. 기능 모듈은 이 값으로 분기하지 않는다(능력 값을 쓴다).
/// 키 표기(⌘ vs Ctrl)처럼 표시에만 쓴다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OsKind {
    Macos,
    Windows,
    Linux,
}

impl OsKind {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            OsKind::Macos
        } else if cfg!(target_os = "windows") {
            OsKind::Windows
        } else {
            OsKind::Linux
        }
    }

    pub fn config_key(self) -> &'static str {
        match self {
            OsKind::Macos => "macos",
            OsKind::Windows => "windows",
            OsKind::Linux => "linux",
        }
    }
}
