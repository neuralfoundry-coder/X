//! 데스크톱 알림 (freedesktop Notifications).

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use x_pal::*;

use crate::bus::{Buses, Options, SignalRule, Target, call, on_signals};

const NOTIFY: Target = Target {
    system: false,
    name: "org.freedesktop.Notifications",
    path: "/org/freedesktop/Notifications",
    iface: "org.freedesktop.Notifications",
};

#[derive(Default)]
struct Sent {
    /// X의 알림 ID → 서버 번호.
    by_id: HashMap<String, u32>,
    clicks: HashMap<u32, NotificationClick>,
}

pub struct LinuxNotifications {
    buses: Buses,
    sent: Arc<Mutex<Sent>>,
}

/// 본문에 태그를 쓰는 서버에서는 글자를 그대로 보이게 한다.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

impl LinuxNotifications {
    pub fn new(buses: Buses) -> Self {
        Self { buses, sent: Arc::default() }
    }
}

impl Notifications for LinuxNotifications {
    fn capabilities(&self) -> Capability {
        if self.buses.has(false, NOTIFY.name) {
            Capability::available()
        } else {
            Capability::unsupported("pal.linux.no_notifications")
        }
    }

    fn post(&self, n: &Notification) -> PalResult<()> {
        let p = self.buses.proxy(NOTIFY)?;
        let caps: Vec<String> = call(&p, "GetCapabilities", &())?;
        let has = |c: &str| caps.iter().any(|x| x == c);
        let body = if has("body-markup") { escape(&n.body) } else { n.body.clone() };
        // "default"는 알림 자체를 누른 것이다.
        let actions: Vec<&str> =
            if n.command.is_empty() || !has("actions") { Vec::new() } else { vec!["default", n.title.as_str()] };
        let hints = Options::from([("desktop-entry", "dev.x.agent".into())]);
        let mut sent = self.sent.lock();
        let replaces = sent.by_id.get(&n.id).copied().unwrap_or(0);
        let num: u32 =
            call(&p, "Notify", &("X", replaces, "dev.x.agent", n.title.as_str(), body, actions, hints, -1i32))?;
        sent.by_id.insert(n.id.clone(), num);
        sent.clicks.insert(
            num,
            NotificationClick { id: n.id.clone(), command: n.command.clone(), args_json: n.args_json.clone() },
        );
        Ok(())
    }

    fn remove(&self, id: &str) -> PalResult<()> {
        let num = {
            let mut s = self.sent.lock();
            let Some(num) = s.by_id.remove(id) else { return Ok(()) };
            s.clicks.remove(&num);
            num
        };
        call(&self.buses.proxy(NOTIFY)?, "CloseNotification", &(num,))
    }

    fn watch(&self, listener: Listener<NotificationClick>) {
        let Ok(c) = self.buses.session() else { return };
        let sent = self.sent.clone();
        let rules =
            [SignalRule::new(NOTIFY.iface, "ActionInvoked"), SignalRule::new(NOTIFY.iface, "NotificationClosed")];
        let _ = on_signals(&c, &rules, "x-notifications", move |m| {
            if let Ok((num, _)) = m.body().deserialize::<(u32, String)>() {
                // 다른 앱의 알림도 이 신호로 온다. X가 보낸 번호만 본다.
                let click = sent.lock().clicks.get(&num).cloned();
                if let Some(click) = click.filter(|c| !c.command.is_empty()) {
                    listener(click);
                }
            } else if let Ok((num, _)) = m.body().deserialize::<(u32, u32)>() {
                let mut s = sent.lock();
                if s.clicks.remove(&num).is_some() {
                    s.by_id.retain(|_, n| *n != num);
                }
            }
            true
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn markup_is_shown_literally() {
        assert_eq!(super::escape("a<b>&c"), "a&lt;b&gt;&amp;c");
    }
}
