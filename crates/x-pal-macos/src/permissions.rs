//! 권한 조회·요청 (08 §4, §5.1). 공식 API만 쓴다(TCC DB를 읽지 않는다).

use std::process::{Command, Stdio};

use core_foundation::base::TCFType;
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::CFString;
use x_pal::{Permission, PermissionState, Permissions};

use crate::ffi::*;

/// macOS 권한 서비스. 셸이 아직 주입하지 않았을 때 코어가 직접 써도 된다.
#[derive(Clone, Copy, Debug, Default)]
pub struct MacPermissions;

fn state(granted: bool) -> PermissionState {
    // 공식 API는 "거부"와 "아직 묻지 않음"을 구분해 주지 않는다.
    if granted { PermissionState::Granted } else { PermissionState::Denied }
}

fn ax_trusted(prompt: bool) -> bool {
    // SAFETY: kAXTrustedCheckOptionPrompt는 프레임워크가 제공하는 상수 CFString이다.
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let value = if prompt { CFBoolean::true_value() } else { CFBoolean::false_value() };
    let opts = CFDictionary::from_CFType_pairs(&[(key, value)]);
    // SAFETY: 유효한 옵션 사전.
    unsafe { AXIsProcessTrustedWithOptions(opts.as_concrete_TypeRef()) != 0 }
}

pub fn settings_url(p: Permission) -> &'static str {
    match p {
        Permission::Accessibility => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
        Permission::InputMonitoring => "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent",
        Permission::ScreenRecording => "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
        Permission::FullDiskAccess => "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles",
        Permission::Automation => "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation",
        Permission::Location => "x-apple.systempreferences:com.apple.preference.security?Privacy_LocationServices",
        Permission::Notifications => "x-apple.systempreferences:com.apple.Notifications-Settings.extension",
    }
}

impl Permissions for MacPermissions {
    fn status(&self, permission: Permission) -> PermissionState {
        match permission {
            Permission::Accessibility => state(ax_trusted(false)),
            // SAFETY: 인자 없는 조회.
            Permission::InputMonitoring => state(unsafe { CGPreflightListenEventAccess() }),
            // SAFETY: 인자 없는 조회.
            Permission::ScreenRecording => state(unsafe { CGPreflightScreenCaptureAccess() }),
            Permission::Location => crate::context::location_status(),
            _ => PermissionState::Unknown,
        }
    }

    fn request(&self, permission: Permission) {
        match permission {
            Permission::Accessibility => {
                ax_trusted(true);
            }
            Permission::InputMonitoring => {
                // SAFETY: 인자 없는 요청. 처음에만 시스템 대화상자가 뜬다.
                unsafe { CGRequestListenEventAccess() };
            }
            Permission::ScreenRecording => {
                // SAFETY: 위와 같다.
                unsafe { CGRequestScreenCaptureAccess() };
            }
            Permission::Location => crate::context::request_location(),
            other => self.open_settings(other),
        }
    }

    fn open_settings(&self, permission: Permission) {
        let _ = Command::new("/usr/bin/open")
            .arg(settings_url(permission))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .and_then(|mut c| c.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_queries_do_not_prompt_or_crash() {
        let p = MacPermissions;
        for perm in [Permission::Accessibility, Permission::InputMonitoring, Permission::ScreenRecording] {
            assert_ne!(p.status(perm), PermissionState::Unknown);
        }
        assert_eq!(p.status(Permission::Notifications), PermissionState::Unknown);
        assert!(settings_url(Permission::InputMonitoring).contains("ListenEvent"));
    }
}
