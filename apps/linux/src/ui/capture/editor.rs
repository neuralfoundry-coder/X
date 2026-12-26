//! 주석 편집기 (FR-CAP-030–038). 문서는 모듈이 가지고, 여기서는 그리기 명령을 그리고 입력을 돌려준다.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::cairo::{Context, FillRule, Filter, ImageSurface, LineCap, LineJoin, Operator};
use gtk::{gdk, glib, pango, prelude::*};
use x_viewmodel::capture::*;
use x_viewmodel::frames::FrameRef;

use super::super::style::{self, token};
use super::super::widgets::*;
use super::{frame_surface, held, key_name, rgba, send, tool};
use crate::core::Core;

const TAU: f64 = std::f64::consts::TAU;

pub struct Editor {
    core: Core,
    win: gtk::Window,
    tools: gtk::Box,
    actions: gtk::Box,
    style: gtk::Box,
    scroll: gtk::ScrolledWindow,
    page: gtk::Overlay,
    canvas: gtk::DrawingArea,
    status: gtk::Label,
    zoom_label: gtk::Label,
    suggestion: gtk::Label,
    accept: gtk::Button,
    vm: RefCell<EditorVm>,
    zoom: Cell<f64>,
    images: RefCell<HashMap<u64, ImageSurface>>,
    input: RefCell<Option<(u64, gtk::TextView)>>,
    text_css: gtk::CssProvider,
}

impl Editor {
    pub fn new(core: Core) -> Rc<Self> {
        let all = vbox(token::SPACE_1);
        pad(&all, token::SPACE_2);
        let (top, tools, actions) = (hbox(token::SPACE_1), hbox(2.0), hbox(2.0));
        tools.set_hexpand(true);
        top.append(&tools);
        top.append(&actions);
        let canvas = gtk::DrawingArea::builder().focusable(true).name("canvas").build();
        canvas.set_accessible_role(gtk::AccessibleRole::Img);
        let page = gtk::Overlay::builder().child(&canvas).build();
        page.set_halign(gtk::Align::Center);
        page.set_valign(gtk::Align::Center);
        let scroll = gtk::ScrolledWindow::builder().child(&page).vexpand(true).hexpand(true).build();
        let bottom = hbox(token::SPACE_3);
        let (status, zoom_label) = (line("", &["x-caption", "x-dim"]), line("", &["x-caption", "x-dim", "x-number"]));
        let (suggestion, accept) = (line("", &["x-caption", "x-dim"]), gtk::Button::new());
        accept.add_css_class("x-tool");
        zoom_label.set_hexpand(true);
        bottom.append(&status);
        bottom.append(&zoom_label);
        bottom.append(&suggestion);
        bottom.append(&accept);
        let style = hbox(token::SPACE_1);
        all.append(&top);
        all.append(&style);
        all.append(&scroll);
        all.append(&bottom);
        let win = gtk::Window::builder()
            .name("x-capture-editor")
            .default_width(token::CAPTURE_EDITOR_WIDTH as i32)
            .default_height(token::CAPTURE_EDITOR_HEIGHT as i32)
            .child(&all)
            .build();
        let text_css = gtk::CssProvider::new();
        let above = gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1;
        gtk::style_context_add_provider_for_display(&WidgetExt::display(&win), &text_css, above);
        let me = Rc::new(Self {
            core,
            win,
            tools,
            actions,
            style,
            scroll,
            page,
            canvas,
            status,
            zoom_label,
            suggestion,
            accept,
            vm: RefCell::default(),
            zoom: Cell::new(1.0),
            images: RefCell::default(),
            input: RefCell::default(),
            text_css,
        });
        me.connect();
        me
    }

    fn send(&self, i: EditorIntent) {
        if let Ok(v) = serde_json::to_value(i) {
            send(&self.core, "editor", v);
        }
    }

    pub fn apply(self: &Rc<Self>, vm: EditorVm) {
        let old = self.vm.replace(vm.clone());
        if !vm.visible {
            self.win.set_visible(false);
            self.images.borrow_mut().clear();
            if let Some((_, t)) = self.input.take() {
                self.page.remove_overlay(&t);
            }
            return;
        }
        self.win.set_title(Some(&vm.title));
        self.keep_images(&vm);
        if !old.visible {
            self.fit();
        }
        self.resize();
        self.draw_tools(&old, &vm);
        self.status.set_text(&vm.status);
        self.suggestion.set_text(vm.suggestion_label.as_deref().unwrap_or_default());
        self.accept.set_label(&vm.accept_all);
        self.accept.set_visible(!vm.suggestions.is_empty());
        self.canvas.update_property(&[
            gtk::accessible::Property::Label(&vm.title),
            gtk::accessible::Property::Description(&vm.status),
        ]);
        self.canvas.queue_draw();
        if !old.visible {
            self.win.present();
            self.canvas.grab_focus();
        }
        self.sync_input();
    }

    fn keep_images(&self, vm: &EditorVm) {
        let patches =
            vm.prims.iter().filter_map(|p| if let Prim::Patch { image, .. } = p { Some(*image) } else { None });
        let used: Vec<FrameRef> = patches.chain([vm.image]).collect();
        let mut all = self.images.borrow_mut();
        all.retain(|id, _| used.iter().any(|u| u.id == *id));
        for r in used {
            if !all.contains_key(&r.id)
                && let Some(s) = frame_surface(r)
            {
                all.insert(r.id, s);
            }
        }
    }

    // ───────── 배율 ─────────

    /// 처음에는 화면에서 본 크기를 넘지 않게 맞춘다.
    fn fit(&self) {
        let (vm, pad) = (self.vm.borrow(), 4.0 * token::SPACE_2);
        let (w, h) = (self.scroll.width(), self.scroll.height());
        let room = if w > 1 && h > 1 {
            (f64::from(w), f64::from(h))
        } else {
            (token::CAPTURE_EDITOR_WIDTH - pad, token::CAPTURE_EDITOR_HEIGHT - 130.0)
        };
        let full = 1.0 / f64::from(self.win.scale_factor());
        self.zoom.set((room.0 / vm.crop.w.max(1.0)).min(room.1 / vm.crop.h.max(1.0)).min(full));
    }

    fn set_zoom(&self, z: f64) {
        self.zoom.set(z.clamp(0.05, 16.0));
        self.resize();
        self.place_input();
        self.canvas.queue_draw();
    }

    fn resize(&self) {
        let (c, z) = (self.vm.borrow().crop, self.zoom.get());
        self.canvas.set_content_width((c.w * z).round().max(1.0) as i32);
        self.canvas.set_content_height((c.h * z).round().max(1.0) as i32);
        let percent = z * f64::from(self.win.scale_factor()) * 100.0;
        self.zoom_label.set_text(&format!("{}%", percent.round() as i64));
    }

    // ───────── 도구 막대 ─────────

    /// 버튼 구성이 바뀔 때만 다시 만든다. 끄는 동안 매번 만들지 않는다.
    fn draw_tools(self: &Rc<Self>, old: &EditorVm, vm: &EditorVm) {
        let fill = |b: &gtk::Box, all: &[ButtonVm], make: fn(String) -> EditorIntent| {
            clear(b);
            for v in all {
                let (m, id) = (Rc::downgrade(self), v.id.clone());
                let k = tool(v, false, move || {
                    if let Some(me) = m.upgrade() {
                        me.commit();
                        me.send(make(id.clone()));
                        me.canvas.grab_focus();
                    }
                });
                k.set_focus_on_click(false);
                b.append(&k);
            }
        };
        if !old.visible || old.tools != vm.tools {
            fill(&self.tools, &vm.tools, |id| EditorIntent::Tool { id });
        }
        if !old.visible || old.actions != vm.actions {
            fill(&self.actions, &vm.actions, |id| EditorIntent::Action { id });
        }
        let parts = |v: &EditorVm| {
            (v.options.clone(), v.colors.clone(), v.color, v.font.clone(), v.fonts.len(), v.width, v.width_range)
        };
        if old.visible && parts(old) == parts(vm) {
            return;
        }
        clear(&self.style);
        let shared = Rc::downgrade(self);
        for c in &vm.colors {
            self.style.append(&self.swatch(*c, *c == vm.color));
        }
        let (r, g, b, a) = rgba(vm.color);
        let now = gdk::RGBA::new(r as f32, g as f32, b as f32, a as f32);
        let well = gtk::ColorDialogButton::builder().dialog(&gtk::ColorDialog::new()).rgba(&now).build();
        let m = shared.clone();
        well.connect_rgba_notify(move |w| {
            let c = w.rgba();
            let color = [c.red(), c.green(), c.blue(), c.alpha()].map(|v| (v * 255.0).round() as u8);
            m.upgrade().into_iter().for_each(|me| me.send(EditorIntent::Color { color }));
        });
        self.style.append(&well);
        let (lo, hi) = vm.width_range;
        let slider = gtk::Scale::with_range(gtk::Orientation::Horizontal, lo, hi.max(lo + 0.1), 1.0);
        slider.set_value(vm.width);
        slider.set_size_request((token::CAPTURE_THUMB_WIDTH / 2.0) as i32, -1);
        slider.set_tooltip_text(Some(&vm.width_label));
        slider.update_property(&[gtk::accessible::Property::Label(&vm.width_label)]);
        // 끄는 동안에는 보내지 않고 멈추면 보낸다. 되돌리기 한 번에 한 번이 되게 한다.
        let wait: Rc<Cell<Option<glib::SourceId>>> = Rc::default();
        let m = shared.clone();
        slider.connect_value_changed(move |s| {
            if let Some(t) = wait.take() {
                t.remove();
            }
            let (m, value, w) = (m.clone(), s.value(), wait.clone());
            let ms = std::time::Duration::from_millis(250);
            wait.set(Some(glib::timeout_add_local_once(ms, move || {
                w.take();
                m.upgrade().into_iter().for_each(|me| me.send(EditorIntent::Width { value }));
            })));
        });
        self.style.append(&slider);
        if !vm.fonts.is_empty() {
            // 빈 이름은 기본 글꼴이다.
            let names: Vec<&str> = vm.fonts.iter().map(|f| if f.is_empty() { "Sans" } else { f }).collect();
            let d = gtk::DropDown::from_strings(&names);
            d.set_enable_search(true);
            d.set_selected(vm.fonts.iter().position(|f| *f == vm.font).unwrap_or(0) as u32);
            let (m, fonts) = (shared.clone(), vm.fonts.clone());
            d.connect_selected_notify(move |d| {
                if let (Some(me), Some(name)) = (m.upgrade(), fonts.get(d.selected() as usize)) {
                    me.send(EditorIntent::Font { name: name.clone() });
                }
            });
            self.style.append(&d);
        }
        let options = hbox(2.0);
        fill(&options, &vm.options, |id| EditorIntent::Option { id });
        self.style.append(&options);
    }

    fn swatch(self: &Rc<Self>, color: [u8; 4], on: bool) -> gtk::Button {
        let side = token::CAPTURE_SWATCH;
        let a = gtk::DrawingArea::builder().content_width(side as i32).content_height(side as i32).build();
        a.set_draw_func(move |a, cr, w, h| {
            let (x, y, ink) = (f64::from(w) / 2.0, f64::from(h) / 2.0, a.color());
            let (r, g, b, al) = rgba(color);
            cr.arc(x, y, side / 2.0 - 3.0, 0.0, TAU);
            cr.set_source_rgba(r, g, b, al);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(ink.red().into(), ink.green().into(), ink.blue().into(), 0.3);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
            if on {
                cr.arc(x, y, side / 2.0 - 1.0, 0.0, TAU);
                style::set_source(cr, style::color(token::COLOR_BRAND), 1.0);
                cr.set_line_width(1.5);
                let _ = cr.stroke();
            }
        });
        let name = format!("#{:02X}{:02X}{:02X}", color[0], color[1], color[2]);
        let k = gtk::Button::builder().child(&a).css_classes(["flat", "x-arrow"]).tooltip_text(&name).build();
        k.set_valign(gtk::Align::Center);
        k.update_property(&[gtk::accessible::Property::Label(&name)]);
        let pressed = if on { gtk::AccessibleTristate::True } else { gtk::AccessibleTristate::False };
        k.update_state(&[gtk::accessible::State::Pressed(pressed)]);
        let m = Rc::downgrade(self);
        k.connect_clicked(move |_| m.upgrade().into_iter().for_each(|me| me.send(EditorIntent::Color { color })));
        k
    }

    // ───────── 글자 입력 (한글 조합을 위해 TextView를 쓴다) ─────────

    fn sync_input(self: &Rc<Self>) {
        let want = self.vm.borrow().text_input.clone();
        let Some(t) = want else {
            if let Some((_, v)) = self.input.take() {
                self.page.remove_overlay(&v);
                self.canvas.grab_focus();
            }
            return;
        };
        if self.input.borrow().as_ref().is_none_or(|i| i.0 != t.token) {
            if let Some((_, v)) = self.input.take() {
                self.page.remove_overlay(&v);
            }
            let v = gtk::TextView::builder().name("x-editor-text").css_classes(["x-editor-text"]).build();
            v.set_halign(gtk::Align::Start);
            v.set_valign(gtk::Align::Start);
            v.buffer().set_text(&t.text);
            let k = gtk::EventControllerKey::new();
            let m = Rc::downgrade(self);
            // Esc는 확정, Return은 줄바꿈, Ctrl+Return도 확정. 조합 중인 키는 입력기가 먼저 가져간다.
            k.connect_key_pressed(move |_, k, _, mods| {
                let enter = matches!(k, gdk::Key::Return | gdk::Key::KP_Enter);
                let done = k == gdk::Key::Escape || enter && mods.contains(gdk::ModifierType::CONTROL_MASK);
                if let Some(me) = m.upgrade().filter(|_| done) {
                    me.commit();
                    me.canvas.grab_focus();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            v.add_controller(k);
            let m = Rc::downgrade(self);
            v.buffer().connect_changed(move |_| m.upgrade().into_iter().for_each(|me| me.widen()));
            self.page.add_overlay(&v);
            *self.input.borrow_mut() = Some((t.token, v.clone()));
            self.place_input();
            v.grab_focus();
            let b = v.buffer();
            b.select_range(&b.start_iter(), &b.end_iter());
        } else {
            self.place_input();
        }
    }

    fn place_input(&self) {
        let (input, vm) = (self.input.borrow(), self.vm.borrow());
        let (Some((_, v)), Some(t)) = (&*input, &vm.text_input) else { return };
        let z = self.zoom.get();
        v.set_margin_start(((t.x - vm.crop.x) * z).max(0.0) as i32);
        v.set_margin_top(((t.y - vm.crop.y) * z).max(0.0) as i32);
        let name: String = t.font.chars().filter(|c| !matches!(c, '"' | '\\') && !c.is_control()).collect();
        let family = if name.is_empty() { "sans-serif".into() } else { format!("\"{name}\"") };
        let [r, g, b, a] = t.color;
        let (size, weight, alpha) = (t.size * z, if t.bold { 700 } else { 400 }, f64::from(a) / 255.0);
        self.text_css.load_from_string(&format!(
            ".x-editor-text, .x-editor-text text {{ background: alpha(currentColor, 0.08); padding: 0; \
             font-family: {family}; font-size: {size}px; font-weight: {weight}; \
             color: rgba({r},{g},{b},{alpha}); caret-color: rgba({r},{g},{b},1); }}"
        ));
        self.widen();
    }

    /// 글자 칸은 쓴 만큼 넓힌다. 그대로 두면 `TextView`가 가로로 밀려 앞 글자가 가려진다.
    fn widen(&self) {
        let (Ok(input), Ok(vm)) = (self.input.try_borrow(), self.vm.try_borrow()) else { return };
        let (Some((_, v)), Some(t)) = (&*input, &vm.text_input) else { return };
        let b = v.buffer();
        let text = b.text(&b.start_iter(), &b.end_iter(), false);
        let (w, _) = v.create_pango_layout(Some(&text)).pixel_size();
        v.set_size_request(w + (t.size * self.zoom.get()) as i32, -1);
    }

    fn commit(&self) {
        let Some((token, v)) = self.input.take() else { return };
        let b = v.buffer();
        let text = b.text(&b.start_iter(), &b.end_iter(), false).into();
        self.page.remove_overlay(&v);
        self.send(EditorIntent::Text { token, text });
    }

    // ───────── 입력 ─────────

    fn connect(self: &Rc<Self>) {
        let m = Rc::downgrade(self);
        self.win.connect_close_request(move |_| {
            if let Some(me) = m.upgrade() {
                me.commit();
                me.send(EditorIntent::Close);
            }
            glib::Propagation::Stop
        });
        let m = Rc::downgrade(self);
        self.accept.connect_clicked(move |_| m.upgrade().into_iter().for_each(|me| me.send(EditorIntent::AcceptAll)));
        let m = Rc::downgrade(self);
        self.canvas.set_draw_func(move |_, cr, _, _| m.upgrade().into_iter().for_each(|me| me.paint(cr)));

        let click = gtk::GestureClick::new();
        let m = Rc::downgrade(self);
        click.connect_pressed(move |g, n, x, y| {
            if let Some(me) = m.upgrade() {
                me.press(n, (x, y), g.current_event_state());
            }
        });
        self.canvas.add_controller(click);
        let drag = gtk::GestureDrag::new();
        let m = Rc::downgrade(self);
        drag.connect_drag_update(move |g, dx, dy| {
            if let (Some(me), Some((x, y))) = (m.upgrade(), g.start_point()) {
                let (x, y) = me.image_at((x + dx, y + dy));
                me.send(EditorIntent::Drag { x, y, shift: held(g.current_event_state()).shift });
            }
        });
        let m = Rc::downgrade(self);
        drag.connect_drag_end(move |_, _, _| m.upgrade().into_iter().for_each(|me| me.send(EditorIntent::Up)));
        self.canvas.add_controller(drag);

        let k = gtk::EventControllerKey::new();
        let m = Rc::downgrade(self);
        k.connect_key_pressed(move |_, k, code, mods| {
            let (Some(me), Some(key)) = (m.upgrade(), key_name(k, code)) else { return glib::Propagation::Proceed };
            if k == gdk::Key::Tab || held(mods).command {
                return glib::Propagation::Proceed;
            }
            me.send(EditorIntent::Key { key, shift: held(mods).shift, command: false });
            glib::Propagation::Stop
        });
        self.canvas.add_controller(k);

        let k = gtk::EventControllerKey::new();
        k.set_propagation_phase(gtk::PropagationPhase::Capture);
        let m = Rc::downgrade(self);
        k.connect_key_pressed(move |_, k, code, mods| {
            let done = held(mods).command
                && m.upgrade().is_some_and(|me| key_name(k, code).is_some_and(|n| me.command(&n, held(mods).shift)));
            if done { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });
        self.win.add_controller(k);

        let s = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        s.set_propagation_phase(gtk::PropagationPhase::Capture);
        let m = Rc::downgrade(self);
        s.connect_scroll(move |s, _, dy| match m.upgrade().filter(|_| held(s.current_event_state()).command) {
            Some(me) => {
                me.set_zoom(me.zoom.get() * 1.1_f64.powf(-dy));
                glib::Propagation::Stop
            }
            None => glib::Propagation::Proceed,
        });
        self.scroll.add_controller(s);
    }

    fn image_at(&self, p: (f64, f64)) -> (f64, f64) {
        let (c, z) = (self.vm.borrow().crop, self.zoom.get());
        (p.0 / z + c.x, p.1 / z + c.y)
    }

    fn press(&self, clicks: i32, p: (f64, f64), mods: gdk::ModifierType) {
        self.commit();
        self.canvas.grab_focus();
        let (x, y) = self.image_at(p);
        let hit = self.vm.borrow().suggestions.iter().find(|s| s.rect.contains(x, y)).map(|s| s.id);
        self.send(match hit {
            Some(id) => EditorIntent::AcceptSuggestion { id },
            None => EditorIntent::Down { x, y, shift: held(mods).shift, clicks: clicks as u32, zoom: self.zoom.get() },
        });
    }

    fn command(&self, key: &str, shift: bool) -> bool {
        // 글자를 넣는 중의 편집 키는 입력 칸이 처리한다.
        if self.input.borrow().is_some() && matches!(key, "c" | "x" | "v" | "a" | "z" | "enter") {
            return false;
        }
        match key {
            "=" | "+" => self.set_zoom(self.zoom.get() * 1.25),
            "-" => self.set_zoom(self.zoom.get() / 1.25),
            "0" => {
                self.fit();
                self.set_zoom(self.zoom.get());
            }
            "z" | "d" | "[" | "]" | "c" | "s" | "w" => {
                self.commit();
                self.send(EditorIntent::Key { key: key.into(), shift, command: true });
            }
            _ => return false,
        }
        true
    }

    // ───────── 그리기 ─────────

    fn paint(&self, cr: &Context) {
        let (vm, images, z) = (self.vm.borrow(), self.images.borrow(), self.zoom.get());
        cr.scale(z, z);
        cr.translate(-vm.crop.x, -vm.crop.y);
        let _ = cr.save();
        cr.rectangle(vm.crop.x, vm.crop.y, vm.crop.w, vm.crop.h);
        cr.clip();
        if let Some(s) = images.get(&vm.image.id)
            && cr.set_source_surface(s, 0.0, 0.0).is_ok()
        {
            cr.source().set_filter(if z >= 2.0 { Filter::Nearest } else { Filter::Good });
            let _ = cr.paint();
        }
        let editing = vm.text_input.as_ref().filter(|_| self.input.borrow().is_some());
        for p in &vm.prims {
            // 고치는 중인 글은 입력 칸이 보여 준다. 두 번 겹쳐 그리지 않는다.
            let hidden = matches!((p, editing), (Prim::Text { x, y, .. }, Some(t)) if (*x, *y) == (t.x, t.y));
            if !hidden {
                prim(cr, p, &images);
            }
        }
        let _ = cr.restore();
        let px = 1.0 / z;
        let boxed = |r: &RectVm, c: [f64; 4], w: f64, dash: bool| {
            let on = [4.0 * w, 3.0 * w];
            cr.set_dash(if dash { &on } else { &[] }, 0.0);
            style::set_source(cr, c, 1.0);
            cr.set_line_width(w);
            cr.rectangle(r.x, r.y, r.w, r.h);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        };
        let brand = style::color(token::COLOR_BRAND);
        vm.selection.iter().for_each(|r| boxed(r, brand, px, false));
        let warn = style::color(token::COLOR_STATUS_WARNING);
        vm.suggestions.iter().for_each(|s| boxed(&s.rect, warn, 2.0 * px, true));
        if let Some(r) = &vm.crop_draft {
            cr.set_fill_rule(FillRule::EvenOdd);
            cr.rectangle(vm.crop.x, vm.crop.y, vm.crop.w, vm.crop.h);
            cr.rectangle(r.x, r.y, r.w, r.h);
            style::set_source(cr, style::color(token::COLOR_OVERLAY_DIM), 1.0);
            let _ = cr.fill();
            boxed(r, [1.0; 4], px, false);
        }
        for (x, y) in &vm.handles {
            cr.arc(*x, *y, token::CAPTURE_HANDLE * px / 2.0, 0.0, TAU);
            cr.set_source_rgb(1.0, 1.0, 1.0);
            let _ = cr.fill_preserve();
            style::set_source(cr, brand, 1.0);
            cr.set_line_width(px);
            let _ = cr.stroke();
        }
    }
}

fn prim(cr: &Context, p: &Prim, images: &HashMap<u64, ImageSurface>) {
    let source = |c: [u8; 4]| {
        let (r, g, b, a) = rgba(c);
        cr.set_source_rgba(r, g, b, a);
    };
    let _ = cr.save();
    match p {
        Prim::Path { cmds, fill, stroke, width, multiply } => {
            cr.new_path();
            for c in cmds {
                match *c {
                    PathCmd::M(x, y) => cr.move_to(x, y),
                    PathCmd::L(x, y) => cr.line_to(x, y),
                    PathCmd::C(a, b, c, d, x, y) => cr.curve_to(a, b, c, d, x, y),
                    PathCmd::Z => cr.close_path(),
                }
            }
            if *multiply {
                cr.set_operator(Operator::Multiply);
            }
            cr.set_line_cap(LineCap::Round);
            cr.set_line_join(LineJoin::Round);
            if let Some(f) = fill {
                source(*f);
                let _ = cr.fill_preserve();
            }
            if let Some(s) = stroke {
                source(*s);
                cr.set_line_width(*width);
                let _ = cr.stroke();
            }
            cr.new_path();
        }
        Prim::Text { x, y, text, font, size, bold, color } => {
            // 내보낼 때 PAL이 쓰는 글꼴 고르기와 같다 (x-pal-linux의 capture.rs).
            let l = pangocairo::functions::create_layout(cr);
            let mut f = pango::FontDescription::from_string(if font.is_empty() { "Sans" } else { font });
            f.set_absolute_size(size.clamp(1.0, 2000.0) * f64::from(pango::SCALE));
            if *bold {
                f.set_weight(pango::Weight::Bold);
            }
            l.set_font_description(Some(&f));
            l.set_text(text);
            source(*color);
            cr.move_to(*x, *y);
            pangocairo::functions::show_layout(cr, &l);
        }
        Prim::Patch { rect, image } => {
            if let Some(s) = images.get(&image.id) {
                cr.translate(rect.x, rect.y);
                cr.scale(rect.w / f64::from(s.width()), rect.h / f64::from(s.height()));
                if cr.set_source_surface(s, 0.0, 0.0).is_ok() {
                    cr.source().set_filter(Filter::Nearest);
                    let _ = cr.paint();
                }
            }
        }
    }
    let _ = cr.restore();
}
