//! 권한 조회·요청 (08 §4, §5.1). 공식 API만 쓴다(TCC DB를 읽지 않는다).

use std::process::{Command, Stdio};

use core_foundation::base::TCFType;
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::CFString;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaType, AVMediaTypeAudio, AVMediaTypeVideo};
use x_pal::app_control::AppControl;
use x_pal::{MediaKind, PalError, PalResult, Permission, PermissionState, Permissions};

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

/// 대상 앱별 확인 옵션 (macOS 27.3). 상수의 값이 아니라 상수 자체를 쓰라는 헤더의 지시대로 심볼에서 읽는다.
struct TargetCheck {
    key: CFString,
    all: CFString,
}

fn at_least_27_3(version: &str) -> bool {
    let mut n = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (n.next().unwrap_or(0), n.next().unwrap_or(0)) >= (27, 3)
}

fn constant(name: &std::ffi::CStr) -> Option<CFString> {
    // SAFETY: 이미 링크된 프레임워크에서 이름으로 찾는다. 없으면 NULL이다.
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) } as *const CFStringRef;
    if p.is_null() {
        return None;
    }
    // SAFETY: SDK 27.3 헤더에 `extern CFStringRef const`로 선언된 심볼이라 주소에 CFStringRef가 있다.
    let s = unsafe { *p };
    // SAFETY: 프레임워크가 소유한 상수 CFString이다.
    (!s.is_null()).then(|| unsafe { CFString::wrap_under_get_rule(s) })
}

impl TargetCheck {
    /// 27.3 미만이거나 심볼이 없으면 `Unsupported`.
    fn load(os: Option<&str>) -> PalResult<Self> {
        let found = os.filter(|v| at_least_27_3(v)).and_then(|_| {
            let key = constant(c"kAXTrustedCheckOptionTargetBundleIdentifier")?;
            Some(Self { key, all: constant(c"kAXTrustedCheckTargetAllApplications")? })
        });
        found.ok_or_else(|| PalError::unsupported("pal.common.unsupported"))
    }

    fn trusted(&self, target: &CFString, prompt: bool) -> bool {
        // SAFETY: kAXTrustedCheckOptionPrompt는 프레임워크가 제공하는 상수 CFString이다.
        let ask = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
        let value = if prompt { CFBoolean::true_value() } else { CFBoolean::false_value() };
        let opts = CFDictionary::from_CFType_pairs(&[(ask, value.as_CFType()), (self.key.clone(), target.as_CFType())]);
        // SAFETY: 유효한 옵션 사전.
        unsafe { AXIsProcessTrustedWithOptions(opts.as_concrete_TypeRef()) != 0 }
    }
}

/// 확인 창을 띄우지 않고 읽는다. 답은 언제든 바뀔 수 있어 저장하지 않는다.
pub fn app_control(apps: &[String], os: Option<&str>) -> PalResult<AppControl> {
    let check = TargetCheck::load(os)?;
    if check.trusted(&check.all, false) {
        return Ok(AppControl { all: true, ..Default::default() });
    }
    let allowed = apps.iter().filter(|id| check.trusted(&CFString::new(id), false)).cloned().collect();
    Ok(AppControl { all: false, allowed })
}

/// 이 앱을 제어해도 되는지 OS가 사용자에게 묻게 한다. 결과는 다음 조회에서 읽는다.
pub fn request_app_control(app: &str, os: Option<&str>) -> PalResult<()> {
    let check = TargetCheck::load(os)?;
    check.trusted(&CFString::new(app), true);
    Ok(())
}

fn media_type(kind: MediaKind) -> Option<&'static AVMediaType> {
    // SAFETY: 프레임워크가 제공하는 상수.
    unsafe { if kind == MediaKind::Microphone { AVMediaTypeAudio } else { AVMediaTypeVideo } }
}

fn media_state(kind: MediaKind) -> PermissionState {
    let Some(ty) = media_type(kind) else { return PermissionState::Unknown };
    // SAFETY: 상태 조회.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(ty) } {
        AVAuthorizationStatus::Authorized => PermissionState::Granted,
        AVAuthorizationStatus::NotDetermined => PermissionState::Unknown,
        _ => PermissionState::Denied,
    }
}

/// 시스템 대화상자를 띄웠으면 참.
fn ask_media(kind: MediaKind) -> bool {
    let Some(ty) = media_type(kind) else { return false };
    if media_state(kind) != PermissionState::Unknown {
        return false;
    }
    let done = block2::RcBlock::new(|_: objc2::runtime::Bool| {});
    // SAFETY: Info.plist에 용도 문구가 있는 앱에서만 부른다. 결과는 다음 조회에서 읽는다.
    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(ty, &done) };
    true
}

pub fn settings_url(p: Permission) -> &'static str {
    match p {
        Permission::Accessibility => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
        Permission::InputMonitoring => "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent",
        Permission::ScreenRecording => "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
        Permission::FullDiskAccess => "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles",
        Permission::Automation => "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation",
        Permission::Microphone => "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
        Permission::Camera => "x-apple.systempreferences:com.apple.preference.security?Privacy_Camera",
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
            Permission::Microphone => media_state(MediaKind::Microphone),
            Permission::Camera => media_state(MediaKind::Camera),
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
            // 처음이면 시스템이 묻고, 이미 거부했으면 설정에서 켜야 한다.
            Permission::Microphone if ask_media(MediaKind::Microphone) => {}
            Permission::Camera if ask_media(MediaKind::Camera) => {}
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

    /// FR-SET-034: 27.3 미만에서는 묻지 않고 `Unsupported`다. 읽기만 한다.
    #[test]
    fn fr_set_034_target_check_needs_27_3() {
        for (v, want) in
            [("26.5", false), ("27.2.1", false), ("27.3", true), ("27.10", true), ("28.0", true), ("", false)]
        {
            assert_eq!(at_least_27_3(v), want, "{v}");
        }
        for os in [None, Some("27.2.1")] {
            assert!(matches!(app_control(&["com.apple.finder".into()], os), Err(PalError::Unsupported { .. })));
        }
        // 버전이 맞아도 심볼이 없으면 부르지 않는다.
        if constant(c"kAXTrustedCheckTargetAllApplications").is_none() {
            assert!(matches!(app_control(&[], Some("27.3")), Err(PalError::Unsupported { .. })));
        }
        assert!(constant(c"kAXTrustedCheckOptionPrompt").is_some(), "상수 읽기 방법 확인");
    }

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
