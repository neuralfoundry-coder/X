//! `Notifications`의 가짜 구현.

use x_pal::*;

use crate::Fake;

#[derive(Default)]
pub struct FakeNotifications {
    pub posted: Vec<Notification>,
    pub removed: Vec<String>,
    listeners: Vec<Listener<NotificationClick>>,
}

impl Notifications for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("notifications")
    }
    fn post(&self, n: &Notification) -> PalResult<()> {
        self.check("notifications")?;
        self.world.lock().notes.posted.push(n.clone());
        Ok(())
    }
    fn remove(&self, id: &str) -> PalResult<()> {
        self.world.lock().notes.removed.push(id.to_string());
        Ok(())
    }
    fn watch(&self, listener: Listener<NotificationClick>) {
        self.world.lock().notes.listeners.push(listener);
    }
}

impl Fake {
    pub fn notifications(&self) -> Vec<Notification> {
        self.world.lock().notes.posted.clone()
    }

    /// 사용자가 마지막 알림을 누른 상황.
    pub fn click_last_notification(&self) {
        let (n, ls) = {
            let mut w = self.world.lock();
            let Some(n) = w.notes.posted.last().cloned() else { return };
            (n, std::mem::take(&mut w.notes.listeners))
        };
        for l in &ls {
            l(NotificationClick { id: n.id.clone(), command: n.command.clone(), args_json: n.args_json.clone() });
        }
        self.world.lock().notes.listeners.extend(ls);
    }
}
