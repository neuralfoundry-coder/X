//! 컨텍스트 엔진이 보는 나머지 상태: 앱 목록, 잠금, 집중 모드, 다음 입력, 시계.

use x_pal::*;

use crate::{Fake, World};

#[derive(Default)]
pub struct ContextWorld {
    pub running: Vec<String>,
    pub app_run_listeners: Vec<Listener<()>>,
    pub battery_listeners: Vec<Listener<()>>,
    pub locked: Option<bool>,
    /// `None`이면 집중 모드를 알 수 없는 환경.
    pub focus: Option<bool>,
    pub focus_listeners: Vec<Listener<()>>,
    pub activity: Vec<Box<dyn FnOnce() + Send>>,
    pub clock_listeners: Vec<Listener<()>>,
    pub identities: Option<Vec<DisplayIdentity>>,
    pub mirrored: bool,
}

impl Fake {
    /// 잠금을 쥔 채 콜백을 부르지 않도록 꺼내서 부르고 돌려놓는다.
    pub(crate) fn notify<E: Clone>(&self, list: impl Fn(&mut World) -> &mut Vec<Listener<E>>, ev: E) {
        let taken = self.with(|w| std::mem::take(list(w)));
        for l in &taken {
            l(ev.clone());
        }
        self.with(|w| {
            let added = std::mem::replace(list(w), taken);
            list(w).extend(added);
        });
    }

    pub fn set_running_apps(&self, ids: &[&str]) {
        self.with(|w| w.context.running = ids.iter().map(|s| s.to_string()).collect());
        self.notify(|w| &mut w.context.app_run_listeners, ());
    }

    pub fn set_battery(&self, percent: f32, charging: bool) {
        self.with(|w| {
            w.battery.percent = Some(percent);
            w.battery.charging = Some(charging);
        });
        self.notify(|w| &mut w.context.battery_listeners, ());
    }

    pub fn set_focus(&self, on: Option<bool>) {
        self.with(|w| w.context.focus = on);
        self.notify(|w| &mut w.context.focus_listeners, ());
    }

    /// 전원 연결. 상태와 이벤트를 함께 바꾼다.
    pub fn set_power(&self, on_ac: bool) {
        self.with(|w| {
            w.on_ac = Some(on_ac);
            w.battery.on_ac = Some(on_ac);
        });
        self.emit_system(SystemEvent::PowerSourceChanged { on_ac });
    }

    pub fn clock_changed(&self) {
        self.notify(|w| &mut w.context.clock_listeners, ());
    }

    /// 사용자가 입력했다. 유휴 시간이 0이 된다.
    pub fn user_activity(&self) {
        let fs = self.with(|w| {
            w.idle_seconds = 0.0;
            std::mem::take(&mut w.context.activity)
        });
        fs.into_iter().for_each(|f| f());
    }
}
