//! 떠 있는 캡처 화면: 초읽기 (FR-CAP-006), 섬네일 (020–024), 고정 창 (040–043), 스크롤 진행, 녹화 준비 막대.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::{gdk, gio, glib, prelude::*};
use serde_json::{Value, json};
use x_viewmodel::capture::*;

use super::super::host::{EscapeKey, Host, Keys};
use super::super::style::token;
use super::super::widgets::*;
use super::select::pal;
use super::{Slot, bar, center, held, id_only, key_name, menu, send, tool};
use crate::core::Core;

type Slots = HashMap<i64, Rc<Slot>>;

pub struct Floats {
    core: Core,
    host: Rc<Host>,
    count: RefCell<Option<(gtk::Window, gtk::Label, EscapeKey)>>,
    cards: RefCell<Option<(gtk::Window, Slots)>>,
    shown: RefCell<ThumbsVm>,
    pins: RefCell<HashMap<i64, Rc<Pin>>>,
    progress: RefCell<Option<(gtk::Window, gtk::Label, gtk::Box)>>,
    record: RefCell<Option<gtk::Window>>,
}

impl Floats {
    pub fn new(core: Core, host: &Rc<Host>) -> Self {
        Self {
            core,
            host: host.clone(),
            count: RefCell::default(),
            cards: RefCell::default(),
            shown: RefCell::default(),
            pins: RefCell::default(),
            progress: RefCell::default(),
            record: RefCell::default(),
        }
    }

    // ───────── 초읽기 ─────────

    /// 지연 캡처의 남은 시간. 포커스를 가져가지 않아 열린 메뉴가 닫히지 않는다. 누르거나 Esc면 취소한다.
    pub fn countdown(&self, vm: &CountdownVm) {
        if !vm.visible {
            self.count.take().into_iter().for_each(|c| c.0.destroy());
            return;
        }
        let side = token::CAPTURE_COUNTDOWN_SIZE;
        let mut c = self.count.borrow_mut();
        let (win, l, _) = c.get_or_insert_with(|| {
            let win = self.host.floating("x-countdown", Keys::None);
            let l = gtk::Label::builder().css_classes(["x-countdown", "x-number"]).build();
            l.set_size_request(side as i32, side as i32);
            win.set_child(Some(&l));
            let (core, click) = (self.core.clone(), gtk::GestureClick::new());
            click.connect_pressed(move |_, _, _, _| send(&core, "countdown", id_only("cancel")));
            win.add_controller(click);
            let core = self.core.clone();
            let escape = EscapeKey::new(&self.host, move || send(&core, "countdown", id_only("cancel")));
            (win, l, escape)
        });
        l.set_text(&vm.seconds.to_string());
        let (x, y) = center(&vm.area);
        if let Some(d) = self.host.display_at((x, y)) {
            let half = (side * self.host.scale(win) / 2.0) as i32;
            self.host.place(win, &d, (x - half, y - half));
        }
        win.set_visible(true);
        announce(l, &vm.seconds.to_string());
    }

    // ───────── 섬네일 ─────────

    pub fn thumbs(&self, vm: &ThumbsVm) {
        if vm.items.is_empty() {
            self.cards.take().into_iter().for_each(|c| c.0.destroy());
            self.shown.take();
            return;
        }
        if *self.shown.borrow() == *vm {
            return;
        }
        *self.shown.borrow_mut() = vm.clone();
        let mut c = self.cards.borrow_mut();
        let (win, slots) = c.get_or_insert_with(|| (self.host.floating("x-thumbs", Keys::None), HashMap::new()));
        slots.retain(|id, _| vm.items.iter().any(|t| t.id == *id));
        let (top, left) = (vm.corner.starts_with("top"), vm.corner.ends_with("left"));
        let list = vbox(token::SPACE_2);
        for t in &vm.items {
            let slot = slots.entry(t.id).or_default();
            let k = self.card(t, slot);
            // 새것이 구석에 가장 가깝다.
            if top { list.append(&k) } else { list.prepend(&k) }
        }
        win.set_child(Some(&list));
        win.set_default_size(-1, -1);
        if let Some(d) = self.host.pointer_display() {
            let ((w, h), a) = (self.host.natural_size(&list), d.work_area);
            let m = token::SPACE_4 as i32;
            let x = if left { a.x + m } else { a.right() - w - m };
            let y = if top { a.y + m } else { a.bottom() - h - m };
            self.host.place(win, &d, (x, y));
        }
        win.set_visible(true);
    }

    fn card(&self, t: &ThumbVm, slot: &Slot) -> gtk::Widget {
        let (core, id) = (self.core.clone(), t.id);
        let act = Rc::new(move |a: &str| send(&core, "thumb", json!({"id": id, "action": a})));
        let w = token::CAPTURE_THUMB_WIDTH;
        let h = (w * f64::from(t.image.h) / f64::from(t.image.w.max(1)))
            .clamp(token::CAPTURE_THUMB_MIN_HEIGHT, token::CAPTURE_THUMB_MAX_HEIGHT);
        let base = gtk::DrawingArea::builder().content_width(w as i32).content_height(h as i32).build();
        let pic = gtk::Picture::builder().content_fit(gtk::ContentFit::Contain).can_shrink(true).build();
        pic.set_alternative_text(Some(&t.label));
        let image = slot.get(t.image);
        pic.set_paintable(image.as_ref());
        let tools = bar();
        tools.set_halign(gtk::Align::Center);
        tools.set_valign(gtk::Align::End);
        tools.set_margin_bottom(token::SPACE_2 as i32);
        tools.set_visible(false);
        for b in &t.buttons {
            let (act, id) = (act.clone(), b.id.clone());
            let k = tool(b, false, move || act(&id));
            k.set_focusable(false);
            tools.append(&k);
        }
        let all = gtk::Overlay::builder().child(&base).css_classes(["x-card"]).build();
        all.set_overflow(gtk::Overflow::Hidden);
        all.add_overlay(&pic);
        all.add_overlay(&tools);
        let motion = gtk::EventControllerMotion::new();
        let (a, k) = (act.clone(), tools.clone());
        motion.connect_enter(move |_, _, _| {
            k.set_visible(true);
            a("enter");
        });
        let a = act.clone();
        motion.connect_leave(move |_| {
            tools.set_visible(false);
            a("leave");
        });
        all.add_controller(motion);
        let (a, click) = (act.clone(), gtk::GestureClick::new());
        click.connect_pressed(move |_, n, _, _| {
            if n == 2 {
                a("open");
            }
        });
        all.add_controller(click);
        // 옆으로 밀면 닫는다.
        let (a, swipe) = (act.clone(), Rc::new(Cell::new(0.0)));
        let s = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::HORIZONTAL);
        let sw = swipe.clone();
        s.connect_scroll_begin(move |_| sw.set(0.0));
        s.connect_scroll(move |_, dx, _| {
            swipe.set(swipe.get() + dx * 10.0);
            if swipe.get().abs() > w / 3.0 {
                swipe.set(0.0);
                a("close");
            }
            glib::Propagation::Stop
        });
        all.add_controller(s);
        if let Some(f) = &t.file {
            // 끌면 파일이 나간다 (FR-CAP-022).
            let list = gdk::FileList::from_array(&[gio::File::for_path(f)]);
            let d = gtk::DragSource::builder().actions(gdk::DragAction::COPY).build();
            d.set_content(Some(&gdk::ContentProvider::for_value(&list.to_value())));
            d.set_icon(image.as_ref(), 0, 0);
            d.connect_drag_end(move |_, drag, _| {
                if !drag.selected_action().is_empty() {
                    act("dragged");
                }
            });
            // GTK는 누른 뒤 잠깐(100 ms) 도는 타이머가 `DragSource`를 참조 없이 가리킨다. 그 사이에 카드가
            // 사라지면 해제된 메모리에 쓰므로 타이머가 끝날 때까지 쥐고 있는다 (GTK 4.18에서 valgrind로 확인).
            let keep = d.clone();
            all.connect_unrealize(move |_| {
                let d = keep.clone();
                glib::timeout_add_local_once(std::time::Duration::from_secs(1), move || drop(d));
            });
            all.add_controller(d);
        }
        all.upcast()
    }

    // ───────── 고정 창 ─────────

    pub fn pins(&self, vm: PinsVm) {
        let mut pins = self.pins.borrow_mut();
        pins.retain(|id, p| {
            let keep = vm.items.iter().any(|i| i.id == *id);
            if !keep {
                p.win.destroy();
            }
            keep
        });
        for i in vm.items {
            let id = i.id;
            let new = !pins.contains_key(&id);
            let p = pins.entry(id).or_insert_with(|| Pin::new(&self.core, &self.host, id)).clone();
            p.apply(i);
            if new {
                p.win.set_visible(true);
                p.clicks();
                if let Some(n) = self.host.number(&p.win) {
                    // 캡처에서 고정 창을 남길지 정할 때 코어가 쓴다.
                    p.act("window", json!({"number": n}));
                }
            }
        }
    }

    // ───────── 스크롤 캡처, 녹화 준비 ─────────

    /// `area` 아래에, 자리가 없으면 안쪽 아래에 놓는다.
    fn under(&self, win: &gtk::Window, content: &gtk::Box, area: &RectVm) {
        let Some(d) = self.host.display_at(center(area)) else { return };
        let ((w, h), a, r) = (self.host.natural_size(content), d.work_area, pal(area));
        let gap = token::SPACE_3 as i32;
        let below = r.bottom() + gap;
        let y = if below + h > a.bottom() { r.bottom().min(a.bottom()) - h - gap } else { below };
        let x = (r.x + (r.w - w) / 2).min(a.right() - w).max(a.x);
        self.host.place(win, &d, (x, y));
    }

    pub fn scroll(&self, vm: &ScrollVm) {
        if !vm.visible {
            self.progress.take().into_iter().for_each(|p| p.0.destroy());
            return;
        }
        let mut p = self.progress.borrow_mut();
        let (win, text, b) = p.get_or_insert_with(|| {
            let (win, b, text) = (self.host.floating("x-scroll", Keys::None), bar(), line("", &["x-number"]));
            b.append(&text);
            let stop = ButtonVm::new("stop", "icon.capture.stop", vm.stop.clone());
            let core = self.core.clone();
            b.append(&tool(&stop, true, move || send(&core, "scroll", id_only("stop"))));
            win.set_child(Some(&b));
            (win, text, b)
        });
        text.set_text(&vm.text);
        self.under(win, b, &vm.area);
        win.set_visible(true);
    }

    /// 녹화 옵션 막대. Linux PAL은 아직 녹화를 하지 못하므로 시작하면 모듈이 이유를 알린다.
    pub fn record(&self, vm: &RecordVm) {
        self.record.take().into_iter().for_each(|w| w.destroy());
        if vm.phase != "setup" {
            return;
        }
        let (win, b) = (self.host.floating("x-record", Keys::Take), bar());
        let add = |v: &ButtonVm, text: bool| {
            let (core, id) = (self.core.clone(), v.id.clone());
            b.append(&tool(v, text, move || send(&core, "record", id_only(&id))));
        };
        vm.toggles.iter().for_each(|t| add(t, false));
        add(&ButtonVm::new("cancel", "", vm.cancel.clone()), true);
        add(&ButtonVm::new("start", "icon.capture.record", vm.start.clone()), true);
        win.set_child(Some(&b));
        let (core, k) = (self.core.clone(), gtk::EventControllerKey::new());
        k.set_propagation_phase(gtk::PropagationPhase::Capture);
        k.connect_key_pressed(move |_, k, _, _| {
            match k {
                gdk::Key::Escape => send(&core, "record", id_only("cancel")),
                gdk::Key::Return | gdk::Key::KP_Enter => send(&core, "record", id_only("start")),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        win.add_controller(k);
        self.under(&win, &b, &vm.area);
        win.set_visible(true);
        *self.record.borrow_mut() = Some(win);
    }
}

#[derive(Clone, Copy)]
struct Grab {
    /// 잡은 자리 (전역).
    at: (f64, f64),
    frame: RectVm,
    /// 모서리를 끌면 맞은편 모서리를 두고 비율대로 크기를 바꾼다.
    anchor: Option<(f64, f64)>,
}

/// 고정 창 하나. 끌어 옮기고, 휠로 크기, Alt+휠로 불투명도, 오른쪽 클릭으로 메뉴.
struct Pin {
    core: Core,
    host: Rc<Host>,
    id: i64,
    win: gtk::Window,
    size: gtk::DrawingArea,
    pic: gtk::Picture,
    slot: Slot,
    vm: RefCell<PinVm>,
    frame: Cell<RectVm>,
    grab: Cell<Option<Grab>>,
}

impl Pin {
    fn new(core: &Core, host: &Rc<Host>, id: i64) -> Rc<Self> {
        let win = host.floating("x-pin", Keys::OnClick);
        let (size, all) = (gtk::DrawingArea::new(), gtk::Overlay::new());
        let pic = gtk::Picture::builder().content_fit(gtk::ContentFit::Fill).can_shrink(true).build();
        pic.add_css_class("x-pin");
        all.set_child(Some(&size));
        all.add_overlay(&pic);
        win.set_child(Some(&all));
        let me = Rc::new(Self {
            core: core.clone(),
            host: host.clone(),
            id,
            win,
            size,
            pic,
            slot: Slot::default(),
            vm: RefCell::default(),
            frame: Cell::default(),
            grab: Cell::new(None),
        });
        me.connect();
        me
    }

    fn act(&self, action: &str, mut v: Value) {
        v["id"] = json!(self.id);
        v["action"] = json!(action);
        send(&self.core, "pin", v);
    }

    fn apply(&self, vm: PinVm) {
        self.pic.set_paintable(self.slot.get(vm.image).as_ref());
        self.pic.set_alternative_text(Some(&vm.label));
        self.win.set_opacity(vm.opacity);
        // 끄는 중에 늦게 온 자리로 되돌리지 않는다.
        if self.grab.get().is_none() {
            self.place(vm.frame);
        }
        *self.vm.borrow_mut() = vm;
        self.clicks();
    }

    fn clicks(&self) {
        if self.vm.borrow().click_through {
            self.host.click_through(&self.win);
        } else {
            self.host.take_clicks(&self.win);
        }
    }

    fn place(&self, f: RectVm) {
        self.frame.set(f);
        let s = self.host.scale(&self.win);
        self.size.set_content_width((f.w / s).round().max(1.0) as i32);
        self.size.set_content_height((f.h / s).round().max(1.0) as i32);
        self.win.set_default_size(-1, -1);
        if let Some(d) = self.host.display_at(center(&f)) {
            self.host.place(&self.win, &d, (f.x.round() as i32, f.y.round() as i32));
        }
    }

    fn moved(&self) {
        let f = self.frame.get();
        self.act("moved", json!({"x": f.x, "y": f.y, "w": f.w}));
    }

    /// 포인터의 전역 위치. 알 수 없는 데스크톱에서는 창의 자리에서 셈한다.
    fn global(&self, at: (f64, f64)) -> (f64, f64) {
        let (f, s) = (self.frame.get(), self.host.scale(&self.win));
        let here = (f.x + at.0 * s, f.y + at.1 * s);
        self.host.pointer().map_or(here, |((x, y), _)| (x.into(), y.into()))
    }

    fn connect(self: &Rc<Self>) {
        let c = gtk::EventControllerLegacy::new();
        let m = Rc::downgrade(self);
        c.connect_event(move |_, e| {
            if let (Some(me), Some(at)) = (m.upgrade(), e.position()) {
                me.pointer(e, at);
            }
            glib::Propagation::Proceed
        });
        self.size.set_can_target(false);
        self.pic.add_controller(c);
        let click = gtk::GestureClick::new();
        let m = Rc::downgrade(self);
        click.connect_pressed(move |_, n, _, _| {
            if n == 2 {
                m.upgrade().into_iter().for_each(|me| me.act("close", json!({})));
            }
        });
        self.pic.add_controller(click);
        let s = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let m = Rc::downgrade(self);
        s.connect_scroll(move |s, _, dy| {
            let Some(me) = m.upgrade().filter(|_| dy != 0.0) else { return glib::Propagation::Proceed };
            let d = -dy * 0.05;
            if s.current_event_state().contains(gdk::ModifierType::ALT_MASK) {
                let now = me.vm.borrow().opacity;
                me.act("opacity", json!({"value": now + d}));
            } else {
                me.act("zoom", json!({"factor": 1.0 + d}));
            }
            glib::Propagation::Stop
        });
        self.pic.add_controller(s);
        let k = gtk::EventControllerKey::new();
        let m = Rc::downgrade(self);
        k.connect_key_pressed(move |_, k, code, mods| {
            let done = m.upgrade().is_some_and(|me| key_name(k, code).is_some_and(|n| me.key(&n, mods)));
            if done { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });
        self.win.add_controller(k);
    }

    fn pointer(self: &Rc<Self>, e: &gdk::Event, at: (f64, f64)) {
        match e.event_type() {
            gdk::EventType::ButtonPress => {
                if e.downcast_ref::<gdk::ButtonEvent>().is_some_and(|b| b.button() == 3) {
                    let m = Rc::downgrade(self);
                    let pick = move |id: &str| m.upgrade().into_iter().for_each(|me| me.act(id, json!({})));
                    return self.menu(at, Rc::new(pick));
                }
                self.host.focus(&self.win);
                let (f, z) = (self.frame.get(), token::CAPTURE_HANDLE * 2.0);
                let (w, h) = (f64::from(self.pic.width()), f64::from(self.pic.height()));
                let (left, right, top, bottom) = (at.0 < z, at.0 > w - z, at.1 < z, at.1 > h - z);
                let corner = (left || right) && (top || bottom);
                let anchor = corner.then(|| (if left { f.right() } else { f.x }, if top { f.bottom() } else { f.y }));
                // 빠르게 끌면 포인터는 이미 다른 곳에 있다. 누른 자리는 사건에 적힌 것을 쓴다.
                let s = self.host.scale(&self.win);
                self.grab.set(Some(Grab { at: (f.x + at.0 * s, f.y + at.1 * s), frame: f, anchor }));
            }
            gdk::EventType::MotionNotify => self.pull(at),
            gdk::EventType::ButtonRelease if self.grab.take().is_some_and(|g| g.frame != self.frame.get()) => {
                self.moved();
            }
            _ => {}
        }
    }

    /// 팝오버의 부모는 배치 관리자가 있는 위젯이어야 자리를 얻는다. 그림 위젯에 달면 뜨지 않는다.
    fn menu(&self, at: (f64, f64), pick: Rc<dyn Fn(&str)>) {
        let Some(all) = self.win.child() else { return };
        menu(&all, Some(at), &self.vm.borrow().menu, pick);
    }

    /// 잡은 창을 포인터 자리로 끈다.
    fn pull(&self, at: (f64, f64)) {
        let Some(g) = self.grab.get() else { return };
        let (p, f) = (self.global(at), g.frame);
        let next = match g.anchor {
            Some(a) => {
                let ratio = f.h / f.w.max(1.0);
                let w = (p.0 - a.0).abs().max((p.1 - a.1).abs() / ratio.max(0.001)).max(token::SPACE_6);
                let h = w * ratio;
                let x = if p.0 < a.0 { a.0 - w } else { a.0 };
                RectVm::new(x, if p.1 < a.1 { a.1 - h } else { a.1 }, w, h)
            }
            None => RectVm::new(f.x + p.0 - g.at.0, f.y + p.1 - g.at.1, f.w, f.h),
        };
        self.place(next);
    }

    fn key(&self, name: &str, mods: gdk::ModifierType) -> bool {
        let m = held(mods);
        let step = if m.shift { 10.0 } else { 1.0 };
        let (dx, dy) = match (name, m.command) {
            ("escape" | "delete", _) | ("w", true) => {
                self.act("close", json!({}));
                return true;
            }
            ("c", true) => {
                self.act("copy", json!({}));
                return true;
            }
            ("s", true) => {
                self.act("save", json!({}));
                return true;
            }
            ("left", _) => (-step, 0.0),
            ("right", _) => (step, 0.0),
            ("up", _) => (0.0, -step),
            ("down", _) => (0.0, step),
            _ => return false,
        };
        let f = self.frame.get();
        self.place(RectVm::new(f.x + dx, f.y + dy, f.w, f.h));
        self.moved();
        true
    }
}
