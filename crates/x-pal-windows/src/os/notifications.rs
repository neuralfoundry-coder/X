//! OS 알림 (Windows 토스트).

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::*;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
use windows::core::{HSTRING, IInspectable, w};
use x_pal::notifications::{Notification, NotificationClick, Notifications};
use x_pal::{Capability, Listener, PalResult, Remedy};

use super::{com, os_err, wide, win32};
use crate::text::{toast_tag, toast_xml};

/// 이 앱의 AppUserModelID. 셸과 설치 프로그램이 같은 값을 쓴다.
pub const APP_ID: &str = "dev.x.agent";

type Subs = Arc<Mutex<Vec<Arc<Listener<NotificationClick>>>>>;

#[derive(Default)]
pub struct WinNotifications {
    /// 떠 있는 알림. 버리면 누름을 받지 못한다.
    shown: Arc<Mutex<HashMap<String, ToastNotification>>>,
    subs: Subs,
}

/// 패키지로 설치하지 않은 앱은 이름을 등록해야 알림을 보낼 수 있다. 사용자 영역의 자기 키만 쓴다.
fn register() -> PalResult<()> {
    let name = wide("X");
    // SAFETY: 살아 있는 문자열과 널을 포함한 바이트 크기.
    let r = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(format!("Software\\Classes\\AppUserModelId\\{APP_ID}")),
            w!("DisplayName"),
            REG_SZ.0,
            Some(name.as_ptr() as *const _),
            (name.len() * 2) as u32,
        )
    };
    win32("RegSetKeyValue", r.0)
}

fn notifier() -> windows::core::Result<ToastNotifier> {
    com();
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))
}

impl Notifications for WinNotifications {
    fn capabilities(&self) -> Capability {
        match notifier().and_then(|n| n.Setting()) {
            Ok(NotificationSetting::Enabled) => Capability::available(),
            Ok(_) => Capability::blocked(
                "pal.win.notifications_off",
                Remedy::ChangeSystemSetting("ms-settings:notifications".into()),
            ),
            // 한 번도 보내지 않은 앱은 설정이 없다. 보낼 때 등록된다.
            Err(_) => Capability::available(),
        }
    }

    fn post(&self, n: &Notification) -> PalResult<()> {
        register()?;
        self.capabilities().require()?;
        let e = os_err("ToastNotification");
        let doc = XmlDocument::new().map_err(&e)?;
        doc.LoadXml(&HSTRING::from(toast_xml(&n.title, &n.body, &n.id))).map_err(&e)?;
        let t = ToastNotification::CreateToastNotification(&doc).map_err(&e)?;
        // 같은 태그의 앞 알림을 바꾼다.
        t.SetTag(&HSTRING::from(toast_tag(&n.id))).map_err(&e)?;
        let click = NotificationClick { id: n.id.clone(), command: n.command.clone(), args_json: n.args_json.clone() };
        let (subs, shown) = (self.subs.clone(), self.shown.clone());
        t.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, _| {
            shown.lock().remove(&click.id);
            let all = subs.lock().clone();
            for s in all {
                s(click.clone());
            }
            Ok(())
        }))
        .map_err(&e)?;
        notifier().and_then(|x| x.Show(&t)).map_err(&e)?;
        self.shown.lock().insert(n.id.clone(), t);
        Ok(())
    }

    fn remove(&self, id: &str) -> PalResult<()> {
        self.shown.lock().remove(id);
        com();
        // 이미 사라진 알림이면 할 일이 없다.
        if let Ok(h) = ToastNotificationManager::History() {
            let _ = h.RemoveGroupedTagWithId(&HSTRING::from(toast_tag(id)), &HSTRING::new(), &HSTRING::from(APP_ID));
        }
        Ok(())
    }

    fn watch(&self, listener: Listener<NotificationClick>) {
        self.subs.lock().push(Arc::new(listener));
    }
}
