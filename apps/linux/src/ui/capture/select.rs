//! 영역·창·색·자 고르기 오버레이 (FR-CAP-001, 010–017). 디스플레이마다 창 하나로 덮는다.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::{gdk, glib, prelude::*};
use serde_json::json;
use x_pal::Rect;
use x_viewmodel::capture::*;
use x_viewmodel::capture_select::*;

use super::super::host::{Host, Keys};
use super::super::overlay::rounded;
use super::super::style::{self, token};
use super::{frame, held, key_name, rgba, send, surface, tool};
use crate::core::Core;

type P = (f64, f64);

pub struct Select {
    core: Core,
    host: Rc<Host>,
    session: Cell<Option<u64>>,
    model: RefCell<Option<Selection>>,
    views: RefCell<Vec<Rc<View>>>,
}

struct View {
    win: gtk::Window,
    area: gtk::DrawingArea,
    tools: gtk::Box,
    ratio: Option<gtk::DropDown>,
    origin: P,
    scale: f64,
    hint: Option<String>,
    state: RefCell<SelectState>,
    applying: Cell<bool>,
    /// 마지막으로 누른 때와 자리. 두 번 누름을 센다.
    last: Cell<(u32, P, u32)>,
}

impl Select {
    pub fn new(core: Core, host: &Rc<Host>) -> Rc<Self> {
        let (session, model) = (Cell::new(None), RefCell::default());
        Rc::new(Self { core, host: host.clone(), session, model, views: RefCell::default() })
    }

    pub fn apply(self: &Rc<Self>, vm: OverlayVm) {
        if !vm.visible {
            if self.session.get() == Some(vm.session) {
                self.close();
            }
            return;
        }
        let Ok(init) = serde_json::from_str::<SelectInit>(&vm.init) else {
            let v = json!({"session": vm.session, "outcome": Outcome::Cancel});
            return send(&self.core, "overlay", v);
        };
        if self.session.get() == Some(vm.session) {
            return self.with(|s| s.set_mode(init.mode));
        }
        self.close();
        self.session.set(Some(vm.session));
        *self.model.borrow_mut() = Some(Selection::new(init));
        let all = self.host.displays();
        let here = self.host.pointer_display().map(|d| d.id.0);
        for (i, d) in vm.displays.iter().enumerate() {
            let Some(real) = all.iter().find(|r| r.id.0 == d.id) else { continue };
            let keys = here.as_ref().map_or(i == 0, |h| *h == d.id);
            let v = self.view(&vm, d, keys);
            let f = &d.frame;
            self.host.place(&v.win, real, (f.x as i32, f.y as i32));
            self.views.borrow_mut().push(v);
        }
        self.with(|_| {});
        self.views.borrow().iter().for_each(|v| v.win.set_visible(true));
    }

    fn close(&self) {
        self.session.set(None);
        self.model.take();
        self.views.take().iter().for_each(|v| v.win.destroy());
    }

    /// 모델에 입력을 넘기고 새 상태를 그린다. 결과는 뜯어보지 않고 그대로 돌려준다.
    fn with(&self, f: impl FnOnce(&mut Selection)) {
        let st = {
            let mut m = self.model.borrow_mut();
            let Some(m) = m.as_mut() else { return };
            f(m);
            m.state()
        };
        self.views.borrow().iter().for_each(|v| v.show(&st));
        if let Some(c) = &st.copy_color {
            send(&self.core, "overlay", json!({"copy_color": c}));
        }
        if let (Some(o), Some(session)) = (&st.outcome, self.session.get()) {
            send(&self.core, "overlay", json!({"session": session, "outcome": o}));
        }
    }

    fn view(self: &Rc<Self>, vm: &OverlayVm, d: &OverlayDisplayVm, keys: bool) -> Rc<View> {
        let win = self.host.floating("x-capture", if keys { Keys::Take } else { Keys::None });
        win.add_css_class("x-square");
        win.set_cursor_from_name(Some("crosshair"));
        let scale = self.host.scale(&win);
        let (w, h) = ((d.frame.w / scale) as i32, (d.frame.h / scale) as i32);
        let area = gtk::DrawingArea::builder().content_width(w).content_height(h).build();
        area.set_accessible_role(gtk::AccessibleRole::Img);
        area.update_property(&[gtk::accessible::Property::Label(vm.hint.as_deref().unwrap_or_default())]);
        let all = gtk::Overlay::new();
        // 합성 관리자가 없으면 창이 투명하지 않다. 그때는 방금 찍은 화면을 깔아 아래가 보이게 한다.
        let solid = vm.freeze || !WidgetExt::display(&win).is_composited();
        let base = gtk::Picture::builder().content_fit(gtk::ContentFit::Fill).can_shrink(true).build();
        base.set_paintable(d.image.filter(|_| solid).and_then(frame).as_ref());
        base.set_can_target(false);
        let size = gtk::DrawingArea::builder().content_width(w).content_height(h).build();
        all.set_child(Some(&size));
        all.add_overlay(&base);
        all.add_overlay(&area);
        let tools = super::bar();
        tools.set_halign(gtk::Align::Start);
        tools.set_valign(gtk::Align::Start);
        tools.set_visible(false);
        for b in &vm.toolbar {
            let (m, id) = (Rc::downgrade(self), b.id.clone());
            let act = move || m.upgrade().into_iter().for_each(|me| me.with(|s| s.action(&id)));
            let k = tool(b, false, act);
            k.set_focusable(false);
            tools.append(&k);
        }
        let ratio = (vm.ratios.len() > 1).then(|| {
            let names: Vec<&str> = vm.ratios.iter().map(String::as_str).collect();
            let d = gtk::DropDown::from_strings(&names);
            d.set_focusable(false);
            tools.append(&d);
            d
        });
        all.add_overlay(&tools);
        win.set_child(Some(&all));
        let v = Rc::new(View {
            win,
            area,
            tools,
            ratio,
            origin: (d.frame.x, d.frame.y),
            scale,
            hint: vm.hint.clone(),
            state: RefCell::default(),
            applying: Cell::new(false),
            last: Cell::default(),
        });
        self.connect(&v);
        v
    }

    fn connect(self: &Rc<Self>, v: &Rc<View>) {
        let w = Rc::downgrade(v);
        v.area.set_draw_func(move |a, cr, _, _| w.upgrade().into_iter().for_each(|v| v.paint(a, cr)));
        let c = gtk::EventControllerLegacy::new();
        let (m, w) = (Rc::downgrade(self), Rc::downgrade(v));
        c.connect_event(move |_, e| {
            let (Some(me), Some(v)) = (m.upgrade(), w.upgrade()) else { return glib::Propagation::Proceed };
            if let Some(at) = e.position() {
                me.pointer(&v, e, at);
            }
            glib::Propagation::Proceed
        });
        v.area.add_controller(c);
        let k = gtk::EventControllerKey::new();
        k.set_propagation_phase(gtk::PropagationPhase::Capture);
        let m = Rc::downgrade(self);
        k.connect_key_pressed(move |_, k, code, mods| {
            if let (Some(me), Some(n)) = (m.upgrade(), key_name(k, code)) {
                me.with(|s| s.key(&n, held(mods)));
            }
            glib::Propagation::Stop
        });
        v.win.add_controller(k);
        if let Some(d) = &v.ratio {
            let (m, w) = (Rc::downgrade(self), Rc::downgrade(v));
            d.connect_selected_notify(move |d| {
                if let (Some(me), Some(_)) = (m.upgrade(), w.upgrade().filter(|v| !v.applying.get())) {
                    me.with(|s| s.set_ratio(d.selected() as usize));
                }
            });
        }
    }

    fn pointer(&self, v: &View, e: &gdk::Event, at: P) {
        // 끌면서 다른 화면으로 나가도 전역 좌표가 이어진다.
        let (x, y) = (v.origin.0 + at.0 * v.scale, v.origin.1 + at.1 * v.scale);
        let mods = held(e.modifier_state());
        match e.event_type() {
            gdk::EventType::MotionNotify => self.with(|s| s.pointer_move(x, y, mods)),
            gdk::EventType::ButtonPress => {
                let n = e.downcast_ref::<gdk::ButtonEvent>().map_or(1, |b| b.button());
                let (t, p, clicks) = v.last.get();
                let near = (p.0 - at.0).abs() < 4.0 && (p.1 - at.1).abs() < 4.0;
                let clicks = if near && e.time().wrapping_sub(t) < 400 { clicks + 1 } else { 1 };
                v.last.set((e.time(), at, clicks));
                self.with(|s| s.pointer_down(x, y, n - 1, clicks, mods));
            }
            gdk::EventType::ButtonRelease => self.with(|s| s.pointer_up(x, y, mods)),
            _ => {}
        }
    }
}

impl View {
    fn at(&self, p: P) -> P {
        ((p.0 - self.origin.0) / self.scale, (p.1 - self.origin.1) / self.scale)
    }

    fn rect(&self, r: &RectVm) -> [f64; 4] {
        let (x, y) = self.at((r.x, r.y));
        [x, y, r.w / self.scale, r.h / self.scale]
    }

    fn show(&self, s: &SelectState) {
        let ((x, y), w, h) = (self.at(s.toolbar_at), self.area.width(), self.area.height());
        let (w, h) = (f64::from(w.max(self.area.content_width())), f64::from(h.max(self.area.content_height())));
        let here = s.toolbar && x >= 0.0 && x < w;
        self.tools.set_visible(here);
        if here {
            let (_, n) = self.tools.preferred_size();
            let (nw, nh) = (f64::from(n.width()), f64::from(n.height()));
            self.tools.set_margin_start((x - nw / 2.0).min(w - nw).max(0.0) as i32);
            self.tools.set_margin_top(y.min(h - nh).max(0.0) as i32);
            if let Some(d) = &self.ratio {
                self.applying.set(true);
                d.set_selected(s.ratio as u32);
                self.applying.set(false);
            }
        }
        let parts = [&s.size, s.loupe.as_ref().map_or(&s.size, |l| &l.color)];
        let text = s.ruler.as_ref().map_or_else(|| parts.map(String::as_str).join(", "), |r| r.label.clone());
        self.area.update_property(&[gtk::accessible::Property::Description(&text)]);
        *self.state.borrow_mut() = s.clone();
        self.area.queue_draw();
    }

    fn paint(&self, a: &gtk::DrawingArea, cr: &gtk::cairo::Context) {
        let s = self.state.borrow();
        let (w, h) = (f64::from(a.width()), f64::from(a.height()));
        let shown = s.rect.or(s.highlight).map(|r| self.rect(&r));
        if matches!(s.mode, Mode::Area | Mode::Window) {
            cr.set_fill_rule(gtk::cairo::FillRule::EvenOdd);
            cr.rectangle(0.0, 0.0, w, h);
            if let Some([x, y, w, h]) = shown {
                cr.rectangle(x, y, w, h);
            }
            style::set_source(cr, style::color(token::COLOR_OVERLAY_DIM), 1.0);
            let _ = cr.fill();
        }
        if let Some([x, y, rw, rh]) = shown {
            let brand = style::color(token::COLOR_BRAND);
            style::set_source(cr, brand, 1.0);
            cr.set_line_width(if s.rect.is_none() { 2.0 } else { 1.0 });
            cr.rectangle(x - 0.5, y - 0.5, rw + 1.0, rh + 1.0);
            let _ = cr.stroke();
            for p in &s.handles {
                let p = self.at(*p);
                cr.arc(p.0, p.1, token::CAPTURE_HANDLE / 2.0, 0.0, std::f64::consts::TAU);
                cr.set_source_rgb(1.0, 1.0, 1.0);
                let _ = cr.fill_preserve();
                style::set_source(cr, brand, 1.0);
                let _ = cr.stroke();
            }
            if !s.size.is_empty() && x < w && y < h && x + rw > 0.0 && y + rh > 0.0 {
                self.tag(a, cr, &s.size, self.at(s.size_at), None);
            }
        }
        let p = self.at(s.crosshair);
        if s.rect.is_none() && s.mode != Mode::Window && p.0 >= 0.0 && p.0 < w && p.1 >= 0.0 && p.1 < h {
            // 밝은 곳과 어두운 곳에서 모두 보이게 두 색으로 겹친다.
            for (c, d) in [(0.0, 1.0), (1.0, 0.0)] {
                cr.set_source_rgba(c, c, c, 0.5);
                cr.rectangle(p.0.floor() + d, 0.0, 1.0, h);
                cr.rectangle(0.0, p.1.floor() + d, w, 1.0);
                let _ = cr.fill();
            }
        }
        if let Some(r) = &s.ruler {
            style::set_source(cr, style::color(token::COLOR_STATUS_CRITICAL), 1.0);
            cr.set_line_width(1.0);
            for (a, b) in r.guides.iter().chain([&(r.from, r.to)]) {
                let (a, b) = (self.at(*a), self.at(*b));
                cr.move_to(a.0, a.1);
                cr.line_to(b.0, b.1);
            }
            let _ = cr.stroke();
            let p = self.at(r.to);
            self.tag(a, cr, &r.label, (p.0 + token::SPACE_3, p.1 + token::SPACE_3), None);
        }
        if let Some(l) = &s.loupe {
            self.loupe(a, cr, l);
        }
        if let Some(t) = self.hint.as_ref().filter(|_| s.rect.is_none()) {
            let (tw, _) = a.create_pango_layout(Some(t)).pixel_size();
            self.tag(a, cr, t, ((w - f64::from(tw)) / 2.0, h - token::HUD_BOTTOM_OFFSET), None);
        }
    }

    fn tag(&self, a: &gtk::DrawingArea, cr: &gtk::cairo::Context, t: &str, at: P, swatch: Option<[u8; 4]>) {
        let l = a.create_pango_layout(Some(t));
        let f = format!("monospace {}px", token::TYPE_MONO_SIZE);
        l.set_font_description(Some(&gtk::pango::FontDescription::from_string(&f)));
        let (tw, th) = l.pixel_size();
        let side = if swatch.is_some() { f64::from(th) + token::SPACE_1 } else { 0.0 };
        let (w, h) = (f64::from(tw) + side + 2.0 * token::SPACE_2, f64::from(th) + token::SPACE_1);
        let x = at.0.min(f64::from(a.width()) - w).max(0.0);
        let y = at.1.min(f64::from(a.height()) - h).max(0.0);
        rounded(cr, [x, y, w, h], token::SPACE_1);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.75);
        let _ = cr.fill();
        if let Some(c) = swatch {
            let (r, g, b, a) = rgba(c);
            cr.set_source_rgba(r, g, b, a);
            cr.rectangle(x + token::SPACE_2, y + 3.0, side - 6.0, side - 6.0);
            let _ = cr.fill();
        }
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.move_to(x + token::SPACE_2 + side, y + token::SPACE_1 / 2.0);
        pangocairo::functions::show_layout(cr, &l);
    }

    fn loupe(&self, a: &gtk::DrawingArea, cr: &gtk::cairo::Context, l: &LoupeVm) {
        let ((x, y), side) = (self.at((l.x, l.y)), f64::from(l.side * l.zoom) / self.scale);
        if x + side < 0.0 || y + side < 0.0 || x > f64::from(a.width()) || y > f64::from(a.height()) {
            return;
        }
        let Some(img) = surface(l.side, l.side, &l.pixels) else { return };
        let z = f64::from(l.zoom) / self.scale;
        let _ = cr.save();
        rounded(cr, [x, y, side, side], token::RADIUS_SMALL);
        cr.clip();
        cr.set_source_rgb(0.0, 0.0, 0.0);
        let _ = cr.paint();
        cr.translate(x, y);
        cr.scale(z, z);
        if cr.set_source_surface(&img, 0.0, 0.0).is_ok() {
            cr.source().set_filter(gtk::cairo::Filter::Nearest);
            let _ = cr.paint();
        }
        let _ = cr.restore();
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.set_line_width(1.0);
        let mid = f64::from(l.side / 2) * z;
        cr.rectangle(x + mid, y + mid, z, z);
        let _ = cr.stroke();
        rounded(cr, [x, y, side, side], token::RADIUS_SMALL);
        let _ = cr.stroke();
        self.tag(a, cr, &l.position, (x, y + side + 2.0), None);
        self.tag(a, cr, &l.color, (x, y + side + 24.0), Some(l.swatch));
    }
}

/// PAL 사각형으로 바꾼다.
pub fn pal(r: &RectVm) -> Rect {
    Rect::new(r.x.round() as i32, r.y.round() as i32, r.w.round() as i32, r.h.round() as i32)
}
