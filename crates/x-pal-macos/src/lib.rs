//! macOS PAL 구현 (08 §2, §5.1).
//!
//! 모든 코드는 `target_os = "macos"`에서만 컴파일된다. 다른 OS에서는 빈 크레이트다.
//! `unsafe`는 이 크레이트에서만 쓰며 블록마다 `// SAFETY:` 주석을 단다.
#![allow(unsafe_code)]

#[cfg(target_os = "macos")]
mod app_bundle;
#[cfg(target_os = "macos")]
mod apps;
#[cfg(target_os = "macos")]
mod capture;
#[cfg(target_os = "macos")]
mod cf;
#[cfg(target_os = "macos")]
mod charge;
#[cfg(target_os = "macos")]
mod clipboard;
#[cfg(target_os = "macos")]
mod compat;
#[cfg(target_os = "macos")]
mod context;
#[cfg(target_os = "macos")]
mod displays;
#[cfg(target_os = "macos")]
mod ffi;
#[cfg(target_os = "macos")]
mod file_ops;
#[cfg(target_os = "macos")]
mod hid_source;
#[cfg(target_os = "macos")]
mod host;
#[cfg(target_os = "macos")]
mod input;
#[cfg(target_os = "macos")]
mod keymap;
#[cfg(target_os = "macos")]
mod launcher;
#[cfg(target_os = "macos")]
mod menubar;
#[cfg(target_os = "macos")]
mod menubar_divider;
#[cfg(target_os = "macos")]
mod notifications;
#[cfg(target_os = "macos")]
mod permissions;
#[cfg(target_os = "macos")]
mod pointer;
#[cfg(target_os = "macos")]
mod power;
#[cfg(target_os = "macos")]
mod powerui;
#[cfg(target_os = "macos")]
mod runloop;
#[cfg(target_os = "macos")]
mod sensors;
#[cfg(target_os = "macos")]
mod swipe;
#[cfg(target_os = "macos")]
mod thermal;
#[cfg(target_os = "macos")]
mod windows;
#[cfg(target_os = "macos")]
mod ws;

#[cfg(target_os = "macos")]
pub use clipboard::T_SELF as CLIPBOARD_SELF_MARKER;
#[cfg(target_os = "macos")]
pub use input::SYNTH_MARKER;
#[cfg(target_os = "macos")]
pub use permissions::MacPermissions;

/// 실제 macOS 구현 묶음.
#[cfg(target_os = "macos")]
pub fn platform() -> x_pal::Platform {
    use std::sync::Arc;
    x_pal::Platform {
        os: x_pal::OsKind::Macos,
        displays: Arc::new(displays::MacDisplays),
        windows: Arc::new(windows::MacWindows::new()),
        input: Arc::new(input::MacInput::new()),
        power: Arc::new(power::MacPower::default()),
        battery: Arc::new(power::MacBattery),
        sensors: Arc::new(sensors::MacSensors),
        processes: Arc::new(sensors::MacProcesses),
        pointer: Arc::new(pointer::MacPointer),
        devices: Arc::new(pointer::MacDevices::new()),
        apps: Arc::new(apps::MacApps::new()),
        files: Arc::new(apps::MacFiles::default()),
        clipboard: Arc::new(clipboard::MacClipboard),
        text: Arc::new(clipboard::MacText),
        system_actions: Arc::new(clipboard::MacSystemActions),
        system_state: Arc::new(power::MacSystemState::new()),
        secrets: Arc::new(clipboard::MacSecrets),
        capture: Arc::new(capture::MacCapture::default()),
        menubar: Arc::new(menubar::MacMenuBar),
        notifications: Arc::new(notifications::MacNotifications::default()),
        charge: Arc::new(charge::MacCharge::default()),
        network: Arc::new(context::MacNetwork),
        peripherals: Arc::new(context::MacPeripherals),
        selection: Arc::new(launcher::MacSelection),
        file_ops: Arc::new(file_ops::MacFileOps),
        host: Arc::new(host::MacHost),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn platform_builds() {
        let p = super::platform();
        assert_eq!(p.os, x_pal::OsKind::Macos);
        assert!(p.displays.capabilities().is_available());
        assert!(!p.input.installed());
    }

    /// 새 로캘 키가 내장 사전 양쪽에 있다.
    #[test]
    fn locale_keys_exist() {
        let c = x_i18n::Catalog::builtin();
        for lang in [x_i18n::Lang::Ko, x_i18n::Lang::En] {
            for k in ["paste_accessibility", "screen_recording", "microphone", "camera", "no_media_device"] {
                assert!(c.has(lang, &format!("pal.macos.{k}")), "{k}");
            }
        }
    }
}
