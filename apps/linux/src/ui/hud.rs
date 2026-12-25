//! 결과를 한 줄로 알리는 HUD (05 §3). 포커스를 가져가지 않고 쌓지 않는다.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::{gio, glib, prelude::*};
use x_core::Origin;
use x_viewmodel::{ActionVm, HudKind, HudVm};

use super::host::{Host, Keys};
use super::style::token;
use super::widgets::*;
use crate::core::Core;

/// 이보다 짧게 보이지 않는다.
const MIN_MS: u32 = 800;

pub struct Hud {
    core: Core,
    host: Rc<Host>,
    app: gtk::Application,
    win: gtk::Window,
    row: gtk::Box,
    hovering: Cell<bool>,
    timer: RefCell<Option<glib::SourceId>>,
}

impl Hud {
    pub fn new(core: Core, host: &Rc<Host>, app: &gtk::Application) -> Rc<Self> {
        let win = host.floating("x-hud", Keys::None);
        win.set_focusable(false);
        let row = hbox(token::SPACE_2);
        row.add_css_class("x-surface");
        row.add_css_class("x-hud");
        row.set_size_request(token::HUD_MIN_WIDTH as i32, -1);
        win.set_child(Some(&row));
        let me = Rc::new(Self {
            core,
            host: host.clone(),
            app: app.clone(),
            win,
            row,
            hovering: Cell::new(false),
            timer: RefCell::default(),
        });
        // 포인터를 올려 두면 사라지지 않는다.
        let motion = gtk::EventControllerMotion::new();
        let m = Rc::downgrade(&me);
        motion.connect_enter(move |_, _, _| {
            if let Some(me) = m.upgrade() {
                me.hovering.set(true);
                me.stop();
            }
        });
        let m = Rc::downgrade(&me);
        motion.connect_leave(move |_| {
            if let Some(me) = m.upgrade().filter(|me| me.hovering.replace(false)) {
                me.schedule(token::HUD_DURATION_MS as u32);
            }
        });
        me.win.add_controller(motion);
        me
    }

    pub fn show(self: &Rc<Self>, vm: &HudVm) {
        if !self.host.can_place() {
            return self.notify(vm);
        }
        clear(&self.row);
        let i = icon(&vm.icon, 18.0);
        let class = match vm.kind {
            HudKind::Success => Some("x-ok"),
            HudKind::Warning => Some("x-warning"),
            HudKind::Error => Some("x-critical"),
            HudKind::Info | HudKind::Progress => None,
        };
        class.into_iter().for_each(|c| i.add_css_class(c));
        self.row.append(&i);
        let l = label(&vm.text, &[]);
        l.set_max_width_chars(60);
        l.set_hexpand(true);
        self.row.append(&l);
        for a in [&vm.action, &vm.secondary].into_iter().flatten() {
            let (me, a) = (Rc::downgrade(self), a.clone());
            let label = a.label.clone();
            let b = button(&label, move || {
                if let Some(me) = me.upgrade() {
                    me.core.invoke_json(&a.command, &a.args_json, Origin::Hud);
                    me.hide();
                }
            });
            b.set_focusable(false);
            self.row.append(&b);
        }
        if let Some(f) = vm.progress {
            let p =
                gtk::ProgressBar::builder().fraction(f64::from(f.clamp(0.0, 1.0))).valign(gtk::Align::Center).build();
            self.row.append(&p);
        }
        if let Some(d) = self.host.pointer_display() {
            let ((w, h), a) = (self.host.natural_size(&self.row), d.work_area);
            let s = self.host.scale(&self.win);
            self.host.place(
                &self.win,
                &d,
                (a.x + (a.w - w) / 2, a.bottom() - (token::HUD_BOTTOM_OFFSET * s) as i32 - h),
            );
        }
        self.win.set_default_size(-1, -1);
        self.win.set_visible(true);
        announce(&l, &vm.text);
        self.stop();
        if vm.kind != HudKind::Progress && !self.hovering.get() {
            self.schedule(vm.duration_ms);
        }
    }

    /// 창을 띄울 자리를 정할 수 없는 데스크톱에서는 알림으로 대신한다. 같은 이름이라 쌓이지 않는다.
    fn notify(&self, vm: &HudVm) {
        let n = gio::Notification::new(&vm.text);
        n.set_icon(&gicon(&vm.icon));
        let button = |a: &ActionVm| {
            let target = (a.command.as_str(), a.args_json.as_str()).to_variant();
            n.add_button_with_target_value(&a.label, "app.invoke", Some(&target));
        };
        [&vm.action, &vm.secondary].into_iter().flatten().for_each(button);
        self.app.send_notification(Some("x-hud"), &n);
    }

    fn stop(&self) {
        if let Some(t) = self.timer.take() {
            t.remove();
        }
    }

    fn hide(&self) {
        self.stop();
        self.hovering.set(false);
        self.win.set_visible(false);
    }

    fn schedule(self: &Rc<Self>, ms: u32) {
        self.stop();
        let me = Rc::downgrade(self);
        let t = glib::timeout_add_local_once(Duration::from_millis(ms.max(MIN_MS).into()), move || {
            if let Some(me) = me.upgrade() {
                me.timer.take();
                if !me.hovering.get() {
                    me.win.set_visible(false);
                }
            }
        });
        *self.timer.borrow_mut() = Some(t);
    }
}
