//! OS 알림: UserNotifications 프레임워크 (공개 API).
//!
//! `UNUserNotificationCenter`는 앱 번들 밖(테스트, `cargo run`)에서 부르면 예외를 던진다. 그래서 번들로 실행 중일
//! 때만 만진다. 권한은 첫 알림을 보낼 때 묻는다.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use block2::{Block, RcBlock};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool};
use objc2::{AnyThread, class, define_class, msg_send};
use objc2_foundation::{NSBundle, NSDictionary, NSObject, NSString};
use parking_lot::Mutex;
use x_pal::{Capability, Listener, Notification, NotificationClick, Notifications, PalResult, Permission, Remedy};

#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

type Listeners = Arc<Mutex<Vec<Listener<NotificationClick>>>>;

/// 누른 알림을 받을 곳. 대리자 객체가 상태를 갖지 않도록 정적 변수로 둔다.
static CLICKS: Mutex<Option<Listeners>> = Mutex::new(None);

const ASKING: u8 = 1;
const GRANTED: u8 = 2;
const DENIED: u8 = 3;

const ALERT_AND_SOUND: usize = (1 << 2) | (1 << 1);
/// 앱이 앞에 있어도 배너와 목록에 보인다.
const PRESENT_BANNER_LIST: usize = (1 << 4) | (1 << 3);

define_class!(
    // SAFETY: NSObject를 상속하고 상태가 없다.
    #[unsafe(super(NSObject))]
    #[name = "XNotificationDelegate"]
    struct Delegate;

    impl Delegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(&self, _center: &AnyObject, response: &AnyObject, done: &Block<dyn Fn()>) {
            // SAFETY: response는 UNNotificationResponse다. 아래는 모두 공개 속성이며 값의 타입은 문서와 같다.
            let click = unsafe {
                let note: Retained<AnyObject> = msg_send![response, notification];
                let req: Retained<AnyObject> = msg_send![&*note, request];
                let id: Retained<NSString> = msg_send![&*req, identifier];
                let content: Retained<AnyObject> = msg_send![&*req, content];
                let info: Retained<AnyObject> = msg_send![&*content, userInfo];
                let get = |k: &str| -> String {
                    let v: Option<Retained<AnyObject>> = msg_send![&*info, objectForKey: &*NSString::from_str(k)];
                    v.and_then(|v| v.downcast::<NSString>().ok()).map(|s| s.to_string()).unwrap_or_default()
                };
                NotificationClick { id: id.to_string(), command: get("command"), args_json: get("args") }
            };
            let ls = CLICKS.lock().clone();
            if let Some(ls) = ls {
                for l in ls.lock().iter() {
                    l(click.clone());
                }
            }
            done.call(());
        }

        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(&self, _center: &AnyObject, _n: &AnyObject, done: &Block<dyn Fn(usize)>) {
            done.call((PRESENT_BANNER_LIST,));
        }
    }
);

fn bundled() -> bool {
    autoreleasepool(|_| {
        let b = NSBundle::mainBundle();
        b.bundleIdentifier().is_some() && b.bundlePath().to_string().ends_with(".app")
    })
}

/// 번들로 실행 중일 때만 부른다.
fn center() -> Retained<AnyObject> {
    // SAFETY: 공개 클래스 메서드. 번들 확인은 호출자가 했다.
    unsafe { msg_send![class!(UNUserNotificationCenter), currentNotificationCenter] }
}

#[derive(Default)]
pub struct MacNotifications {
    auth: Arc<AtomicU8>,
    listeners: Listeners,
}

fn send(n: &Notification) {
    autoreleasepool(|_| {
        // SAFETY: 공개 API. 문자열과 사전은 호출 동안 살아 있고 센터가 복사한다.
        unsafe {
            let content: Retained<AnyObject> = msg_send![class!(UNMutableNotificationContent), new];
            let () = msg_send![&*content, setTitle: &*NSString::from_str(&n.title)];
            let () = msg_send![&*content, setBody: &*NSString::from_str(&n.body)];
            let (command, args) = (NSString::from_str(&n.command), NSString::from_str(&n.args_json));
            let info = NSDictionary::from_slices(
                &[&*NSString::from_str("command"), &*NSString::from_str("args")],
                &[&*command, &*args],
            );
            let () = msg_send![&*content, setUserInfo: &*info];
            let none: Option<&AnyObject> = None;
            let req: Retained<AnyObject> = msg_send![
                class!(UNNotificationRequest),
                requestWithIdentifier: &*NSString::from_str(&n.id),
                content: &*content,
                trigger: none
            ];
            let done: Option<&Block<dyn Fn(*mut AnyObject)>> = None;
            let () = msg_send![&*center(), addNotificationRequest: &*req, withCompletionHandler: done];
        }
    })
}

impl Notifications for MacNotifications {
    fn capabilities(&self) -> Capability {
        if !bundled() {
            return Capability::unsupported("pal.notifications.not_bundled");
        }
        if self.auth.load(Ordering::Acquire) == DENIED {
            return Capability::blocked("pal.notifications.denied", Remedy::GrantPermission(Permission::Notifications));
        }
        Capability::available()
    }

    fn post(&self, n: &Notification) -> PalResult<()> {
        Notifications::capabilities(self).require()?;
        if self.auth.load(Ordering::Acquire) == GRANTED {
            send(n);
            return Ok(());
        }
        // 처음이면 권한을 묻고, 허용되면 그때 보낸다. 이미 정해졌으면 OS가 묻지 않고 곧바로 답한다.
        self.auth.store(ASKING, Ordering::Release);
        let (auth, n) = (self.auth.clone(), n.clone());
        let block = RcBlock::new(move |ok: Bool, _err: *mut AnyObject| {
            auth.store(if ok.as_bool() { GRANTED } else { DENIED }, Ordering::Release);
            if ok.as_bool() {
                send(&n);
            }
        });
        // SAFETY: 공개 API. 센터가 블록을 복사해 보관한다.
        unsafe {
            let () = msg_send![
                &*center(),
                requestAuthorizationWithOptions: ALERT_AND_SOUND,
                completionHandler: &*block
            ];
        }
        Ok(())
    }

    fn remove(&self, id: &str) -> PalResult<()> {
        Notifications::capabilities(self).require()?;
        let ids = objc2_foundation::NSArray::from_retained_slice(&[NSString::from_str(id)]);
        // SAFETY: 공개 API. 배열은 호출 동안 살아 있다.
        unsafe {
            let c = center();
            let () = msg_send![&*c, removeDeliveredNotificationsWithIdentifiers: &*ids];
            let () = msg_send![&*c, removePendingNotificationRequestsWithIdentifiers: &*ids];
        }
        Ok(())
    }

    fn watch(&self, listener: Listener<NotificationClick>) {
        self.listeners.lock().push(listener);
        if !bundled() {
            return;
        }
        let mut slot = CLICKS.lock();
        if slot.is_some() {
            return;
        }
        *slot = Some(self.listeners.clone());
        // SAFETY: 대리자는 약한 참조로만 잡히므로 프로세스 수명 동안 살려 둔다.
        unsafe {
            let d: Retained<Delegate> = msg_send![Delegate::alloc(), init];
            let () = msg_send![&*center(), setDelegate: &*d];
            std::mem::forget(d);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 번들 밖에서는 센터를 만지지 않고(만지면 예외) 이유를 돌려준다. 권한을 묻지 않는다.
    #[test]
    fn outside_a_bundle_it_reports_a_reason() {
        let n = MacNotifications::default();
        assert!(matches!(Notifications::capabilities(&n), Capability::Unsupported { .. }));
        assert!(n.post(&Notification::default()).is_err());
        n.watch(Box::new(|_| {}));
        assert!(CLICKS.lock().is_none());
    }
}
