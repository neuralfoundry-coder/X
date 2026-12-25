//! 화면 위에 그리는 것들 (specs/02 §7): 놓을 자리 미리보기, 방사형 메뉴, 격자 편집기, 한 번 묻는 질문.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::{gdk, glib, prelude::*};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use x_core::Origin;
use x_pal::{Display, Rect};
use x_viewmodel::overlay::*;

use super::host::{Host, Keys};
use super::sheet::escape_closes;
use super::style::{self, token};
use super::widgets::*;
use crate::core::Core;
use crate::logic::{Grid, Held, ZoneTracker, radial_pick};

type Box4 = [f64; 4];

fn now_ms() -> u64 {
    (glib::monotonic_time() / 1000) as u64
}

pub fn rounded(cr: &gtk::cairo::Context, [x, y, w, h]: Box4, r: f64) {
    use std::f64::consts::PI;
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, PI * 1.5);
    cr.close_path();
}

// ───────────── 미리보기 ─────────────

#[derive(Default)]
struct Motion {
    from: (Box4, f64),
    to: (Box4, f64),
    start: u64,
    ms: f64,
}

impl Motion {
    fn at(&self, now: u64) -> ((Box4, f64), bool) {
        let t = if self.ms > 0.0 { (now.saturating_sub(self.start) as f64 / self.ms).min(1.0) } else { 1.0 };
        let e = 1.0 - (1.0 - t).powi(3);
        let mix = |a: f64, b: f64| a + (b - a) * e;
        let r = std::array::from_fn(|i| mix(self.from.0[i], self.to.0[i]));
        ((r, mix(self.from.1, self.to.1)), t >= 1.0)
    }
}

/// 디스플레이 하나를 덮는 투명 창. 클릭을 통과시키고 화면 내용을 읽지 않는다.
struct Cover {
    display: Display,
    win: gtk::Window,
    area: gtk::DrawingArea,
    motion: RefCell<Motion>,
    outlines: RefCell<Vec<Box4>>,
    target: Cell<Option<RectVm>>,
    ticking: Cell<bool>,
    host: Rc<Host>,
}

impl Cover {
    fn new(host: &Rc<Host>, display: Display) -> Rc<Self> {
        let win = host.floating("x-overlay", Keys::None);
        win.add_css_class("x-square");
        let s = host.scale(&win);
        let area = gtk::DrawingArea::new();
        area.set_content_width((f64::from(display.frame.w) / s) as i32);
        area.set_content_height((f64::from(display.frame.h) / s) as i32);
        win.set_child(Some(&area));
        let me = Rc::new(Self {
            display,
            win,
            area,
            motion: RefCell::default(),
            outlines: RefCell::default(),
            target: Cell::new(None),
            ticking: Cell::new(false),
            host: host.clone(),
        });
        let m = Rc::downgrade(&me);
        me.area.set_draw_func(move |_, cr, _, _| m.upgrade().into_iter().for_each(|me| me.paint(cr)));
        me
    }

    fn local(&self, r: RectVm) -> Box4 {
        let s = self.host.scale(&self.win);
        [r.x - self.display.frame.x, r.y - self.display.frame.y, r.w, r.h].map(|v| f64::from(v) / s)
    }

    fn paint(&self, cr: &gtk::cairo::Context) {
        let accent = style::color(token::COLOR_BRAND);
        let one = |r: Box4, fill: f64, alpha: f64| {
            let b = token::OVERLAY_BORDER;
            rounded(cr, [r[0] + b / 2.0, r[1] + b / 2.0, r[2] - b, r[3] - b], token::OVERLAY_RADIUS);
            style::set_source(cr, accent, fill * alpha);
            let _ = cr.fill_preserve();
            style::set_source(cr, accent, alpha);
            cr.set_line_width(b);
            let _ = cr.stroke();
        };
        self.outlines.borrow().iter().for_each(|r| one(*r, token::OVERLAY_OUTLINE_ALPHA, 1.0));
        let ((r, a), _) = self.motion.borrow().at(now_ms());
        if a > 0.0 {
            one(r, token::OVERLAY_FILL_ALPHA, a);
        }
    }

    fn open(&self) {
        if !self.win.is_visible() {
            self.host.place(&self.win, &self.display, (self.display.frame.x, self.display.frame.y));
            self.win.set_visible(true);
            self.host.click_through(&self.win);
        }
        self.cut();
        self.area.queue_draw();
    }

    /// 합성 관리자가 없을 때 남길 곳: 테두리만.
    fn cut(&self) {
        let s = self.host.scale(&self.win);
        let mut parts = Vec::new();
        let shown = self.target.get().map(|r| self.local(r));
        for r in self.outlines.borrow().iter().copied().chain(shown) {
            let [x, y, w, h] = r.map(|v| (v * s) as i32);
            let t = (token::OVERLAY_BORDER * 3.0 * s) as i32;
            parts.extend([
                Rect::new(x, y, w, t),
                Rect::new(x, y + h - t, w, t),
                Rect::new(x, y, t, h),
                Rect::new(x + w - t, y, t, h),
            ]);
        }
        self.host.cut_out(&self.win, &parts);
    }

    fn animate(self: &Rc<Self>, to: (Box4, f64), from: Option<(Box4, f64)>, ms: f64) {
        let now = now_ms();
        let from = from.unwrap_or_else(|| self.motion.borrow().at(now).0);
        *self.motion.borrow_mut() = Motion { from, to, start: now, ms };
        self.area.queue_draw();
        if self.ticking.replace(true) {
            return;
        }
        let me = Rc::downgrade(self);
        self.area.add_tick_callback(move |a, _| {
            let Some(me) = me.upgrade() else { return glib::ControlFlow::Break };
            a.queue_draw();
            if !me.motion.borrow().at(now_ms()).1 {
                return glib::ControlFlow::Continue;
            }
            me.ticking.set(false);
            me.close_if_idle();
            glib::ControlFlow::Break
        });
    }

    fn show(self: &Rc<Self>, r: RectVm, from: RectVm, reduced: bool) {
        let old = self.target.replace(Some(r));
        if old == Some(r) {
            return;
        }
        let to = self.local(r);
        self.open();
        // 움직임을 줄이면 자리는 바로 옮기고 밝기만 바꾼다 (FR-WIN-034).
        match (old, reduced) {
            (None, false) => self.animate((to, 1.0), Some((self.local(from), 0.0)), token::OVERLAY_ENTER_MS),
            (None, true) => self.animate((to, 1.0), Some((to, 0.0)), token::OVERLAY_ENTER_MS),
            (Some(_), false) => self.animate((to, 1.0), None, token::OVERLAY_MOVE_MS),
            (Some(_), true) => self.animate((to, 1.0), Some((to, 0.0)), token::OVERLAY_MOVE_MS),
        }
    }

    fn hide(self: &Rc<Self>) {
        if self.target.take().is_some() {
            let r = self.motion.borrow().to.0;
            self.animate((r, 0.0), None, token::OVERLAY_EXIT_MS);
        }
    }

    fn set_outlines(&self, r: Vec<Box4>) {
        let any = !r.is_empty();
        *self.outlines.borrow_mut() = r;
        if any { self.open() } else { self.close_if_idle() }
    }

    fn close_if_idle(&self) {
        if self.target.get().is_none() && self.outlines.borrow().is_empty() && !self.ticking.get() {
            self.win.set_visible(false);
        }
        self.area.queue_draw();
    }
}

/// 미리보기 표시. 드래그 스냅과 방사형 메뉴가 함께 쓴다.
struct Previews {
    host: Rc<Host>,
    covers: RefCell<Vec<Rc<Cover>>>,
}

impl Previews {
    fn covers(&self) -> Vec<Rc<Cover>> {
        let mut c = self.covers.borrow_mut();
        if c.is_empty() {
            *c = self.host.displays().into_iter().map(|d| Cover::new(&self.host, d)).collect();
        }
        c.clone()
    }

    fn show(&self, r: RectVm, from: RectVm, reduced: bool) {
        let rect = Rect::new(r.x, r.y, r.w, r.h);
        let all = self.covers();
        let best = all.iter().max_by_key(|c| c.display.frame.intersection_area(&rect)).cloned();
        for c in &all {
            match &best {
                Some(b) if Rc::ptr_eq(b, c) => c.show(r, from, reduced),
                _ => c.hide(),
            }
        }
    }

    fn hide(&self) {
        self.covers.borrow().iter().for_each(Cover::hide);
    }

    fn outlines(&self, r: &[RectVm]) {
        if r.is_empty() {
            return self.covers.borrow().iter().for_each(|c| c.set_outlines(Vec::new()));
        }
        for c in self.covers() {
            let mine =
                |r: &&RectVm| c.display.frame.contains_point(x_pal::Point { x: r.x + r.w / 2, y: r.y + r.h / 2 });
            c.set_outlines(r.iter().filter(mine).map(|r| c.local(*r)).collect());
        }
    }

    /// 디스플레이 구성이 바뀌면 옛 창을 버린다.
    fn reset(&self) {
        self.covers.take().iter().for_each(|c| c.win.destroy());
    }
}

// ───────────── 모음 ─────────────

pub struct Overlay {
    core: Core,
    host: Rc<Host>,
    previews: Rc<Previews>,
    zones: RefCell<ZoneTracker>,
    ticker: RefCell<Option<glib::SourceId>>,
    radial: Rc<Radial>,
    grid: RefCell<Option<gtk::Window>>,
    prompt: RefCell<Option<gtk::Window>>,
}

/// 드래그를 쫓는 간격. 창을 그리지 않는 동안에는 프레임 시계가 없어 타이머로 돈다. 드래그하는 동안에만 돈다.
const TRACK_MS: u64 = 12;

fn decode<T: DeserializeOwned>(kind: &str, v: Value) -> Option<T> {
    serde_json::from_value(v).inspect_err(|e| tracing::error!(kind, error = %e, "뷰 모델 형식이 다르다")).ok()
}

impl Overlay {
    pub fn new(core: Core, host: &Rc<Host>) -> Rc<Self> {
        let previews = Rc::new(Previews { host: host.clone(), covers: RefCell::default() });
        Rc::new(Self {
            radial: Radial::new(core.clone(), host, &previews),
            core,
            host: host.clone(),
            previews,
            zones: RefCell::default(),
            ticker: RefCell::default(),
            grid: RefCell::default(),
            prompt: RefCell::default(),
        })
    }

    pub fn apply(self: &Rc<Self>, k: &str, v: Value) {
        match k {
            kind::ZONES => {
                if let Some(t) = decode(k, v) {
                    self.end();
                    self.previews.reset();
                    self.zones.borrow_mut().set_table(t);
                }
            }
            kind::SESSION => decode(k, v).into_iter().for_each(|s| self.session(s)),
            kind::RADIAL => decode(k, v).into_iter().for_each(|r| self.radial.apply(r)),
            kind::GRID => decode(k, v).into_iter().for_each(|g| self.edit(g)),
            kind::PROMPT => decode(k, v).into_iter().for_each(|p| self.ask(p)),
            _ => tracing::warn!(kind = k, "알 수 없는 뷰"),
        }
    }

    fn end(&self) {
        if let Some(t) = self.ticker.take() {
            t.remove();
        }
        self.zones.borrow_mut().end();
        self.previews.hide();
        self.previews.outlines(&[]);
    }

    fn session(self: &Rc<Self>, s: DragSessionVm) {
        match s.phase {
            SessionPhase::Begin => {
                self.end();
                if !self.host.tracks_pointer() || !self.zones.borrow_mut().begin(s) {
                    return;
                }
                let me = Rc::downgrade(self);
                let t = glib::timeout_add_local(std::time::Duration::from_millis(TRACK_MS), move || {
                    let Some(me) = me.upgrade() else { return glib::ControlFlow::Break };
                    me.track();
                    glib::ControlFlow::Continue
                });
                *self.ticker.borrow_mut() = Some(t);
            }
            SessionPhase::Release => {
                self.track();
                let r = self.zones.borrow_mut().release();
                self.end();
                if let Some((command, args)) = r {
                    self.core.invoke(&command, args, Origin::Hud);
                }
            }
            SessionPhase::Cancel => self.end(),
        }
    }

    fn track(&self) {
        let Some((at, held)) = self.host.pointer() else { return };
        let mut z = self.zones.borrow_mut();
        if !z.track(at, held, now_ms()) {
            return;
        }
        self.previews.outlines(&z.outlines());
        match z.shown() {
            Some(s) => self.previews.show(s.preview, s.trigger, style::reduced(z.motion())),
            None => self.previews.hide(),
        }
    }

    // ───────────── 격자 편집기 ─────────────

    fn edit(self: &Rc<Self>, vm: GridEditorVm) {
        if let Some(w) = self.grid.take() {
            w.destroy();
        }
        if !vm.visible {
            return;
        }
        let area = Rect::new(vm.area.x, vm.area.y, vm.area.w, vm.area.h);
        let Some(d) = self.host.display_at((area.x + area.w / 2, area.y + area.h / 2)) else { return };
        let w = self.host.floating("x-grid", Keys::Take);
        w.add_css_class("x-square");
        let s = self.host.scale(&w);
        let size = (f64::from(area.w) / s, f64::from(area.h) / s);
        let grid = Rc::new(RefCell::new(Grid::new(&vm, size)));
        let canvas = gtk::DrawingArea::builder().focusable(true).build();
        canvas.set_content_width(size.0 as i32);
        canvas.set_content_height(size.1 as i32);
        canvas.update_property(&[
            gtk::accessible::Property::Label(&vm.labels.title),
            gtk::accessible::Property::Description(&vm.labels.hint),
        ]);
        let g = grid.clone();
        canvas.set_draw_func(move |_, cr, _, _| paint_grid(cr, &g.borrow()));
        let l = &vm.labels;
        let name = gtk::Entry::builder().text(&vm.name).placeholder_text(&l.name).build();
        name.set_size_request(token::GRID_EDITOR_FIELD_WIDTH as i32, -1);
        let save = gtk::Button::with_label(&l.save);
        save.add_css_class("suggested-action");
        let delete = gtk::Button::with_label(&l.delete);
        let refresh: Rc<dyn Fn()> = {
            let (g, c, n, s, d) = (grid.clone(), canvas.clone(), name.clone(), save.clone(), delete.clone());
            Rc::new(move || {
                let g = g.borrow();
                d.set_sensitive(g.selected.is_some());
                s.set_sensitive(!g.zones.is_empty() && !n.text().trim().is_empty());
                c.queue_draw();
            })
        };
        let r = refresh.clone();
        name.connect_changed(move |_| r());
        let row = hbox(token::SPACE_3);
        row.append(&name);
        let max_gap = vm.max_gap.max(0);
        type Set = fn(&mut Grid, i32);
        let steps: [(&str, i32, i32, i32, Set); 4] = [
            (&l.columns, vm.columns.into(), 1, vm.max_columns.into(), |g, v| g.resize(v as u8, g.rows)),
            (&l.rows, vm.rows.into(), 1, vm.max_rows.into(), |g, v| g.resize(g.columns, v as u8)),
            (&l.gap, vm.gap, 0, max_gap, |g, v| g.gap = v.into()),
            (&l.gap_outer, vm.gap_outer, 0, max_gap, |g, v| g.outer = v.into()),
        ];
        for (text, value, min, max, set) in steps {
            row.append(&line(text, &[]));
            let spin = gtk::SpinButton::with_range(min.into(), max.into(), 1.0);
            spin.set_value(value.into());
            spin.update_property(&[gtk::accessible::Property::Label(text)]);
            let (g, r) = (grid.clone(), refresh.clone());
            spin.connect_value_changed(move |s| {
                set(&mut g.borrow_mut(), s.value_as_int());
                r();
            });
            row.append(&spin);
        }
        row.append(&delete);
        let me = Rc::downgrade(self);
        let close: Rc<dyn Fn()> = Rc::new(move || {
            me.upgrade().and_then(|me| me.grid.take()).into_iter().for_each(|w| w.destroy());
        });
        let c = close.clone();
        row.append(&button(&l.cancel, move || c()));
        row.append(&save);
        let (g, r) = (grid.clone(), refresh.clone());
        let remove: Rc<dyn Fn()> = Rc::new(move || {
            g.borrow_mut().remove_selected();
            r();
        });
        let rm = remove.clone();
        delete.connect_clicked(move |_| rm());
        let (core, g, n, c) = (self.core.clone(), grid.clone(), name.clone(), close.clone());
        save.connect_clicked(move |_| {
            let args = json!({"definition": g.borrow().definition(n.text().trim()), "display": vm.display});
            c();
            core.invoke(&vm.save_command, args, Origin::Hud);
        });
        let bar = vbox(token::SPACE_2);
        bar.add_css_class("x-surface");
        bar.add_css_class("x-popup");
        bar.append(&row);
        bar.append(&label(&vm.labels.hint, &["x-caption", "x-dim"]));
        pad(&row, token::SPACE_2);
        bar.set_halign(gtk::Align::Center);
        bar.set_valign(gtk::Align::Start);
        bar.set_margin_top(token::SPACE_6 as i32);
        let all = gtk::Overlay::new();
        all.set_child(Some(&canvas));
        all.add_overlay(&bar);
        w.set_child(Some(&all));

        let drag = gtk::GestureDrag::new();
        let (g, r) = (grid.clone(), refresh.clone());
        drag.connect_drag_begin(move |d, x, y| {
            d.widget().into_iter().for_each(|w| {
                w.grab_focus();
            });
            g.borrow_mut().press((x, y), token::GRID_EDITOR_HANDLE);
            r();
        });
        let (g, r) = (grid.clone(), refresh.clone());
        drag.connect_drag_update(move |d, dx, dy| {
            let Some((x, y)) = d.start_point() else { return };
            if g.borrow_mut().drag_to((x + dx, y + dy)) {
                r();
            }
        });
        let g = grid.clone();
        drag.connect_drag_end(move |_, _, _| g.borrow_mut().release());
        canvas.add_controller(drag);
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, k, _, _| {
            if !matches!(k, gdk::Key::BackSpace | gdk::Key::Delete) {
                return glib::Propagation::Proceed;
            }
            remove();
            glib::Propagation::Stop
        });
        canvas.add_controller(keys);
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, k, _, _| {
            if k != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            close();
            glib::Propagation::Stop
        });
        w.add_controller(keys);
        refresh();
        self.host.place(&w, &d, (area.x, area.y));
        w.present();
        canvas.grab_focus();
        *self.grid.borrow_mut() = Some(w);
    }

    // ───────────── 질문 ─────────────

    fn ask(self: &Rc<Self>, vm: PromptVm) {
        if let Some(w) = self.prompt.take() {
            w.destroy();
        }
        if !vm.visible {
            return;
        }
        let b = vbox(token::SPACE_2);
        pad(&b, token::SPACE_6);
        b.set_size_request(token::PROMPT_WIDTH as i32, -1);
        b.append(&label(&vm.title, &["x-title"]));
        b.append(&label(&vm.body, &[]));
        for c in vm.choices {
            let me = Rc::downgrade(self);
            let (text, detail) = (c.label.clone(), c.detail.clone());
            let k = button(&text, move || {
                let Some(me) = me.upgrade() else { return };
                if let Some(w) = me.prompt.take() {
                    w.destroy();
                }
                me.core.invoke_json(&c.command, &c.args_json, Origin::Hud);
            });
            k.set_halign(gtk::Align::Start);
            b.append(&k);
            b.append(&label(&detail, &["x-caption", "x-dim"]));
        }
        let w = gtk::Window::builder().title(&vm.title).resizable(false).name("x-prompt").child(&b).build();
        escape_closes(&w);
        self.host.quiet(&w);
        w.set_visible(true);
        *self.prompt.borrow_mut() = Some(w);
    }
}

fn paint_grid(cr: &gtk::cairo::Context, g: &Grid) {
    style::set_source(cr, style::color(token::COLOR_OVERLAY_DIM), 1.0);
    let _ = cr.paint();
    let white = [1.0, 1.0, 1.0, 1.0];
    style::set_source(cr, white, 0.4);
    cr.set_line_width(token::OVERLAY_BORDER);
    for c in 0..g.columns {
        for r in 0..g.rows {
            let (x, y, w, h) = g.rect([c, r, 1, 1]);
            cr.rectangle(x, y, w, h);
        }
    }
    let _ = cr.stroke();
    for (i, z) in g.zones.iter().enumerate() {
        let (x, y, w, h) = g.rect(*z);
        rounded(cr, [x, y, w, h], token::OVERLAY_RADIUS);
        style::set_source(cr, style::color(token::COLOR_OVERLAY_ZONE), 1.0);
        let _ = cr.fill_preserve();
        let on = g.selected == Some(i);
        style::set_source(cr, if on { style::color(token::COLOR_BRAND) } else { white }, if on { 1.0 } else { 0.7 });
        cr.set_line_width(if on { 3.0 } else { token::OVERLAY_BORDER });
        let _ = cr.stroke();
        center_text(cr, &(i + 1).to_string(), (x + w / 2.0, y + h / 2.0), token::TYPE_INPUT_SIZE, white);
    }
}

fn center_text(cr: &gtk::cairo::Context, text: &str, (x, y): (f64, f64), size: f64, ink: [f64; 4]) {
    let l = pangocairo_layout(cr, text, size);
    let (w, h) = l.pixel_size();
    style::set_source(cr, ink, 1.0);
    cr.move_to(x - f64::from(w) / 2.0, y - f64::from(h) / 2.0);
    pangocairo::functions::show_layout(cr, &l);
}

pub fn pangocairo_layout(cr: &gtk::cairo::Context, text: &str, size: f64) -> gtk::pango::Layout {
    let l = pangocairo::functions::create_layout(cr);
    let mut f = gtk::pango::FontDescription::from_string("Sans");
    f.set_absolute_size(size * f64::from(gtk::pango::SCALE));
    l.set_font_description(Some(&f));
    l.set_text(text);
    l
}

// ───────────── 방사형 메뉴 ─────────────

struct Radial {
    core: Core,
    host: Rc<Host>,
    previews: Rc<Previews>,
    win: gtk::Window,
    area: gtk::DrawingArea,
    vm: RefCell<Option<RadialVm>>,
    selected: Cell<Option<usize>>,
    /// X11은 전역 좌표, Wayland는 창 안 좌표. 아직 모르면 없다.
    center: Cell<Option<(f64, f64)>>,
    /// 열 때 누르고 있던 수식키. 비어 있으면 클릭이나 Enter로 고른다.
    held: Cell<Held>,
    ticker: RefCell<Option<glib::SourceId>>,
}

impl Radial {
    fn new(core: Core, host: &Rc<Host>, previews: &Rc<Previews>) -> Rc<Self> {
        let win = host.floating("x-radial", Keys::Take);
        win.add_css_class("x-square");
        let area = gtk::DrawingArea::builder().focusable(true).build();
        area.set_accessible_role(gtk::AccessibleRole::Menu);
        win.set_child(Some(&area));
        let me = Rc::new(Self {
            core,
            host: host.clone(),
            previews: previews.clone(),
            win,
            area,
            vm: RefCell::default(),
            selected: Cell::new(None),
            center: Cell::new(None),
            held: Cell::default(),
            ticker: RefCell::default(),
        });
        let m = Rc::downgrade(&me);
        me.area.set_draw_func(move |_, cr, w, h| m.upgrade().into_iter().for_each(|me| me.paint(cr, w, h)));
        let click = gtk::GestureClick::new();
        let m = Rc::downgrade(&me);
        click.connect_pressed(move |_, _, _, _| m.upgrade().into_iter().for_each(|me| me.finish(me.selected.get())));
        me.area.add_controller(click);
        let wheel = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
        );
        let m = Rc::downgrade(&me);
        wheel.connect_scroll(move |_, _, dy| {
            if let Some(me) = m.upgrade()
                && let Some(vm) = &*me.vm.borrow()
                && dy != 0.0
            {
                let args = json!({"generation": vm.generation, "delta": if dy > 0.0 { 1 } else { -1 }});
                me.core.invoke(&vm.size_command, args, Origin::Hud);
            }
            glib::Propagation::Stop
        });
        me.area.add_controller(wheel);
        let keys = gtk::EventControllerKey::new();
        let m = Rc::downgrade(&me);
        keys.connect_key_pressed(move |_, k, _, _| {
            let Some(me) = m.upgrade() else { return glib::Propagation::Proceed };
            match k {
                gdk::Key::Escape => me.finish(None),
                gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space => me.finish(me.selected.get()),
                gdk::Key::Right | gdk::Key::Down | gdk::Key::Tab => me.step(1),
                gdk::Key::Left | gdk::Key::Up => me.step(-1),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        // Wayland에서는 전역 상태를 물을 수 없으므로 창이 받는 이벤트로 안다.
        let m = Rc::downgrade(&me);
        keys.connect_modifiers(move |_, s| {
            if let Some(me) = m.upgrade().filter(|me| !me.host.tracks_pointer()) {
                me.modifiers(held_of(s));
            }
            glib::Propagation::Proceed
        });
        me.win.add_controller(keys);
        let motion = gtk::EventControllerMotion::new();
        let m = Rc::downgrade(&me);
        motion.connect_motion(move |_, x, y| {
            if let Some(me) = m.upgrade().filter(|me| !me.host.tracks_pointer()) {
                me.point(x, y);
            }
        });
        me.area.add_controller(motion);
        me
    }

    fn apply(self: &Rc<Self>, vm: RadialVm) {
        if !vm.visible {
            return self.close();
        }
        let reopened =
            self.win.is_visible() && self.vm.borrow().as_ref().is_some_and(|v| v.generation == vm.generation);
        let (commit, hold) = (vm.commit, vm.hold);
        *self.vm.borrow_mut() = Some(vm);
        self.area.queue_draw();
        // 크기만 바뀐 것이면 메뉴는 그대로 두고 미리보기만 새로 그린다.
        if reopened {
            return if commit { self.finish(self.selected.get()) } else { self.preview() };
        }
        self.close_window();
        self.selected.set(None);
        let r = token::RADIAL_RADIUS;
        let Some(d) = self.host.pointer_display() else { return };
        match self.host.pointer() {
            Some((p, held)) => {
                self.center.set(Some((p.0.into(), p.1.into())));
                self.held.set(if hold { held } else { Held::default() });
                self.area.set_content_width((r * 2.0) as i32);
                self.area.set_content_height((r * 2.0) as i32);
                let half = (r * self.host.scale(&self.win)) as i32;
                self.host.place(&self.win, &d, (p.0 - half, p.1 - half));
            }
            None => {
                // 포인터 자리를 모른다. 화면을 덮고 처음 들어온 자리를 가운데로 삼는다.
                self.center.set(None);
                self.held.set(Held::default());
                self.area.set_content_width(d.frame.w);
                self.area.set_content_height(d.frame.h);
                self.host.place(&self.win, &d, (d.frame.x, d.frame.y));
            }
        }
        self.win.set_default_size(-1, -1);
        self.win.present();
        self.area.grab_focus();
        if self.host.tracks_pointer() {
            let half = (r * self.host.scale(&self.win)) as i32;
            self.host.cut_out(&self.win, &disc(half));
            let me = Rc::downgrade(self);
            let t = glib::timeout_add_local(std::time::Duration::from_millis(TRACK_MS), move || {
                let Some(me) = me.upgrade() else { return glib::ControlFlow::Break };
                if let Some((p, held)) = me.host.pointer() {
                    me.point(p.0.into(), p.1.into());
                    me.modifiers(held);
                }
                glib::ControlFlow::Continue
            });
            *self.ticker.borrow_mut() = Some(t);
        }
    }

    fn point(&self, x: f64, y: f64) {
        let Some(c) = self.center.get() else {
            self.center.set(Some((x, y)));
            return self.area.queue_draw();
        };
        let s = if self.host.tracks_pointer() { self.host.scale(&self.win) } else { 1.0 };
        let pick = match &*self.vm.borrow() {
            Some(vm) => radial_pick((x - c.0) / s, (y - c.1) / s, vm.dead_zone.into(), &vm.items),
            None => return,
        };
        // 키보드로 고른 뒤에는 포인터가 가운데를 벗어나야 다시 포인터를 따른다.
        if pick.is_some() || (x - c.0).hypot(y - c.1) > 2.0 {
            self.select(pick);
        }
    }

    fn modifiers(&self, now: Held) {
        let h = self.held.get();
        if h.any() && !now.contains(h) {
            self.finish(self.selected.get());
        } else if !self.host.tracks_pointer() && !h.any() && self.vm.borrow().as_ref().is_some_and(|v| v.hold) {
            self.held.set(now);
        }
    }

    fn step(&self, d: i32) {
        let next = {
            let vm = self.vm.borrow();
            let Some(vm) = vm.as_ref().filter(|v| v.items.iter().any(|i| i.enabled)) else { return };
            let n = vm.items.len() as i32;
            let mut i = self.selected.get().map_or(if d > 0 { -1 } else { n }, |i| i as i32);
            loop {
                i = (i + d).rem_euclid(n);
                if vm.items[i as usize].enabled {
                    break i as usize;
                }
            }
        };
        self.select(Some(next));
    }

    fn select(&self, i: Option<usize>) {
        if self.selected.replace(i) == i {
            return;
        }
        self.area.queue_draw();
        self.preview();
        let say = self.title();
        announce(&self.area, &say);
    }

    fn title(&self) -> String {
        let vm = self.vm.borrow();
        let Some(vm) = vm.as_ref() else { return String::new() };
        self.selected.get().and_then(|i| vm.items.get(i)).map_or_else(|| vm.cancel_label.clone(), |i| i.title.clone())
    }

    fn preview(&self) {
        let vm = self.vm.borrow();
        let Some(vm) = vm.as_ref() else { return };
        match self.selected.get().and_then(|i| vm.items.get(i)?.preview) {
            Some(r) => {
                let from = RectVm { x: r.x + r.w / 8, y: r.y + r.h / 8, w: r.w * 3 / 4, h: r.h * 3 / 4 };
                self.previews.show(r, from, style::reduced(&vm.motion));
                // 미리보기가 메뉴를 가리지 않는다.
                self.host.raise(&self.win);
            }
            None => self.previews.hide(),
        }
    }

    fn finish(&self, item: Option<usize>) {
        if !self.win.is_visible() {
            return;
        }
        let call = self.vm.borrow().as_ref().map(|vm| {
            let mut args = json!({"generation": vm.generation});
            if let Some(i) = item {
                args["item"] = i.into();
            }
            (vm.choose_command.clone(), args)
        });
        self.close();
        if let Some((command, args)) = call {
            self.core.invoke(&command, args, Origin::Hud);
        }
    }

    fn close_window(&self) {
        if let Some(t) = self.ticker.take() {
            t.remove();
        }
        self.win.set_visible(false);
    }

    fn close(&self) {
        if self.win.is_visible() {
            self.close_window();
            self.previews.hide();
        }
    }

    fn paint(&self, cr: &gtk::cairo::Context, w: i32, h: i32) {
        let vm = self.vm.borrow();
        let Some(vm) = vm.as_ref() else { return };
        let c = match self.center.get() {
            Some(c) if !self.host.tracks_pointer() => c,
            None if !self.host.tracks_pointer() => return,
            _ => (f64::from(w) / 2.0, f64::from(h) / 2.0),
        };
        let r = token::RADIAL_RADIUS;
        let (back, ink) = if style::dark() {
            ([0.13, 0.13, 0.14, 0.94], [1.0; 4])
        } else {
            ([0.98, 0.98, 0.98, 0.94], [0.1, 0.1, 0.1, 1.0])
        };
        style::set_source(cr, back, 1.0);
        cr.arc(c.0, c.1, r, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
        let n = vm.items.len().max(1) as f64;
        for (i, item) in vm.items.iter().enumerate().filter(|i| i.1.enabled) {
            let mid = std::f64::consts::TAU * i as f64 / n;
            if self.selected.get() == Some(i) {
                let half = std::f64::consts::PI / n;
                cr.arc(c.0, c.1, r, mid - half, mid + half);
                cr.arc_negative(c.0, c.1, vm.dead_zone.into(), mid + half, mid - half);
                cr.close_path();
                style::set_source(cr, style::color(token::COLOR_BRAND), token::OVERLAY_FILL_ALPHA);
                let _ = cr.fill();
            }
            let (d, s) = (r - token::RADIAL_ITEM_SIZE / 2.0 - token::SPACE_1, token::RADIAL_ICON_SIZE);
            paint_icon(cr, &item.icon, (c.0 + mid.cos() * d - s / 2.0, c.1 + mid.sin() * d - s / 2.0), s, ink);
        }
        center_text(cr, &self.title(), c, token::TYPE_CAPTION_SIZE, ink);
    }
}

fn held_of(s: gdk::ModifierType) -> Held {
    Held {
        shift: s.contains(gdk::ModifierType::SHIFT_MASK),
        ctrl: s.contains(gdk::ModifierType::CONTROL_MASK),
        alt: s.contains(gdk::ModifierType::ALT_MASK),
        cmd: s.intersects(gdk::ModifierType::SUPER_MASK | gdk::ModifierType::META_MASK),
    }
}

/// 반지름 `r`인 원을 가로줄로 나눈 것.
fn disc(r: i32) -> Vec<Rect> {
    let row = |y: i32| {
        let dy = f64::from(y - r) + 0.5;
        let half = (f64::from(r).powi(2) - dy * dy).max(0.0).sqrt() as i32;
        Rect::new(r - half, y, half * 2, 1)
    };
    (0..r * 2).map(row).collect()
}
