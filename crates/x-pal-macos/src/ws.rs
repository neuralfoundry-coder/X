//! NSWorkspace·알림 보조 함수.

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use objc2_foundation::{NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSString};

#[derive(Clone, Debug)]
pub struct RunningApp {
    pub pid: i32,
    pub bundle_id: Option<String>,
    pub regular: bool,
}

fn app_info(app: &NSRunningApplication) -> RunningApp {
    RunningApp {
        pid: app.processIdentifier(),
        bundle_id: app.bundleIdentifier().map(|s| s.to_string()),
        regular: app.activationPolicy() == NSApplicationActivationPolicy::Regular,
    }
}

pub fn frontmost() -> Option<RunningApp> {
    autoreleasepool(|_| NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| app_info(&a)))
}

pub fn running_apps() -> Vec<RunningApp> {
    autoreleasepool(|_| NSWorkspace::sharedWorkspace().runningApplications().iter().map(|a| app_info(&a)).collect())
}

pub fn bundle_id_for_pid(pid: i32) -> Option<String> {
    autoreleasepool(|_| {
        NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            .and_then(|a| a.bundleIdentifier())
            .map(|s| s.to_string())
    })
}

pub fn activate_pid(pid: i32) -> bool {
    autoreleasepool(|_| {
        NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            .map(|a| a.activateWithOptions(objc2_app_kit::NSApplicationActivationOptions::empty()))
            .unwrap_or(false)
    })
}

/// 알림에 들어 있는 NSRunningApplication의 번들 ID.
pub fn notification_bundle_id(n: &NSNotification) -> Option<String> {
    let info = n.userInfo()?;
    let key = NSString::from_str("NSWorkspaceApplicationKey");
    // SAFETY: userInfo는 NSDictionary, 값은 NSRunningApplication이다.
    let app: Option<Retained<AnyObject>> = unsafe { msg_send![&*info, objectForKey: &*key] };
    let app = app?;
    // SAFETY: NSRunningApplication.bundleIdentifier는 NSString 또는 nil.
    let bid: Option<Retained<NSString>> = unsafe { msg_send![&*app, bundleIdentifier] };
    bid.map(|s| s.to_string())
}

fn observe(center: &NSNotificationCenter, name: &str, f: impl Fn(&NSNotification) + 'static) {
    let block = RcBlock::new(move |n: NonNull<NSNotification>| {
        // SAFETY: NSNotificationCenter는 유효한 알림 포인터를 넘긴다.
        let n = unsafe { n.as_ref() };
        f(n);
    });
    let name = NSString::from_str(name);
    // SAFETY: 블록은 'static이고 큐 없이 게시 스레드에서 불린다. 관찰자 토큰은 해제하지 않고
    // 프로세스 수명 동안 둔다(알림 센터가 블록을 보관한다).
    let token = unsafe { center.addObserverForName_object_queue_usingBlock(Some(&name), None, None, &block) };
    std::mem::forget(token);
}

/// NSWorkspace 알림 센터 구독. 알림은 메인 런루프에서 게시된다 (확인 필요: 셸이 메인 런루프를 돌려야 함).
pub fn observe_workspace(name: &str, f: impl Fn(&NSNotification) + 'static) {
    autoreleasepool(|_| {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        observe(&center, name, f);
    })
}

/// 이 프로세스의 기본 알림 센터 구독 (시스템 시각 변경 등).
pub fn observe_default(name: &str, f: impl Fn(&NSNotification) + 'static) {
    autoreleasepool(|_| {
        let center = NSNotificationCenter::defaultCenter();
        observe(&center, name, f);
    })
}

/// 분산 알림(화면 잠금 등) 구독.
pub fn observe_distributed(name: &str, f: impl Fn(&NSNotification) + 'static) {
    autoreleasepool(|_| {
        let center = NSDistributedNotificationCenter::defaultCenter();
        observe(&center, name, f);
    })
}
