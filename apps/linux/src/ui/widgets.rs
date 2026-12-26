//! 화면들이 함께 쓰는 작은 위젯: 글, 아이콘, 입력 칸, 그래프.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use gtk::{gdk, gio, glib, prelude::*};
use x_viewmodel::ControlVm;
use x_viewmodel::sheet::ChartVm;

use super::style::{self, token};
use crate::logic::{icon_names, number};

pub fn vbox(gap: f64) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, gap as i32)
}

pub fn hbox(gap: f64) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, gap as i32)
}

pub fn pad(w: &impl IsA<gtk::Widget>, n: f64) {
    let n = n as i32;
    w.set_margin_top(n);
    w.set_margin_bottom(n);
    w.set_margin_start(n);
    w.set_margin_end(n);
}

/// 줄바꿈하는 글.
pub fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::builder().label(text).xalign(0.0).wrap(true).css_classes(classes).build();
    l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    l
}

/// 한 줄로 자르는 글.
pub fn line(text: &str, classes: &[&str]) -> gtk::Label {
    let e = gtk::pango::EllipsizeMode::End;
    gtk::Label::builder().label(text).xalign(0.0).ellipsize(e).css_classes(classes).build()
}

pub fn button(text: &str, f: impl Fn() + 'static) -> gtk::Button {
    let b = gtk::Button::with_label(text);
    b.connect_clicked(move |_| f());
    b
}

pub fn icon_button(icon: &str, name: &str, f: impl Fn() + 'static) -> gtk::Button {
    let b = gtk::Button::builder().icon_name(icon).tooltip_text(name).css_classes(["flat"]).build();
    b.set_valign(gtk::Align::Center);
    b.update_property(&[gtk::accessible::Property::Label(name)]);
    b.connect_clicked(move |_| f());
    b
}

pub fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

// ───────────── 아이콘 ─────────────

fn themed(names: &[&str]) -> gio::Icon {
    gio::ThemedIcon::from_names(names).upcast()
}

/// 뷰 모델의 아이콘 이름 → 아이콘. `app:`과 `file:` 뒤에는 경로가 온다.
pub fn gicon(name: &str) -> gio::Icon {
    if let Some(p) = name.strip_prefix("app:") {
        let info = gio_unix::DesktopAppInfo::from_filename(p);
        return info.and_then(|i| i.icon()).unwrap_or_else(|| themed(icon_names("icon.app")));
    }
    if let Some(p) = name.strip_prefix("file:") {
        let kind = if Path::new(p).is_dir() {
            "inode/directory".into()
        } else {
            gio::content_type_guess(Some(p), None::<&[u8]>).0
        };
        return gio::content_type_get_icon(&kind);
    }
    themed(icon_names(name))
}

pub fn icon(name: &str, size: f64) -> gtk::Image {
    let i = gtk::Image::from_gicon(&gicon(name));
    i.set_pixel_size(size as i32);
    i
}

/// 아이콘을 `cr`의 `(x, y)`에 한 색으로 그린다.
pub fn paint_icon(cr: &gtk::cairo::Context, name: &str, (x, y): (f64, f64), size: f64, ink: [f64; 4]) {
    let Some(d) = gdk::Display::default() else { return };
    let none = gtk::TextDirection::None;
    let p = gtk::IconTheme::for_display(&d).lookup_by_gicon(
        &gicon(name),
        size as i32,
        2,
        none,
        gtk::IconLookupFlags::empty(),
    );
    let s = gtk::Snapshot::new();
    let [r, g, b, a] = ink.map(|c| c as f32);
    let c = gdk::RGBA::new(r, g, b, a);
    p.snapshot_symbolic(&s, size, size, &[c; 4]);
    if let Some(n) = s.to_node() {
        let _ = cr.save();
        cr.translate(x, y);
        n.draw(cr);
        let _ = cr.restore();
    }
}

// ───────────── 입력 칸 ─────────────

/// 사용자가 정한 값. 화면마다 자기 형식으로 바꿔 보낸다.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Toggle(bool),
    Number(String),
    Choice(String),
    Text(String),
    List(String),
    /// 버튼. 커맨드가 있으면 (커맨드, 인자 JSON).
    Press(Option<(String, String)>),
}

/// 다시 그려도 되는 자리. 사용자가 글을 고치는 동안에는 미뤄 두었다가 끝나면 그린다.
/// 고치던 글과 조합 중인 글자가 사라지지 않게 하기 위해서다.
#[derive(Clone)]
pub struct Body {
    pub root: gtk::Box,
    editing: Rc<Cell<bool>>,
    pending: Rc<RefCell<Option<Build>>>,
    /// 고쳤지만 아직 보내지 않은 글 ([`Self::field`]).
    unsent: Rc<RefCell<Option<Finish>>>,
}

type Finish = Box<dyn FnOnce()>;
type Build = Box<dyn FnOnce(&gtk::Box)>;

/// 창은 기본 버튼을 약하게 가리킬 뿐이라, 지우기 전에 놓게 하지 않으면 지운 위젯을 건드려 죽는다.
pub fn forget_default(w: &impl IsA<gtk::Widget>) {
    if let Some(win) = w.root().and_downcast::<gtk::Window>() {
        win.set_default_widget(None::<&gtk::Widget>);
    }
}

impl Body {
    pub fn new(gap: f64) -> Self {
        Self { root: vbox(gap), editing: Rc::default(), pending: Rc::default(), unsent: Rc::default() }
    }

    pub fn draw(&self, build: impl FnOnce(&gtk::Box) + 'static) {
        if self.editing.get() {
            *self.pending.borrow_mut() = Some(Box::new(build));
        } else {
            self.now(Box::new(build));
        }
    }

    fn now(&self, build: Build) {
        // 키보드로 고른 위젯은 다시 그린 뒤에도 고른 채로 둔다.
        let focus = self.root.root().and_then(|r| r.focus()).filter(|f| f.is_ancestor(&self.root));
        let name = focus.map(|f| f.widget_name()).filter(|n| !n.is_empty() && !n.starts_with("Gtk"));
        forget_default(&self.root);
        clear(&self.root);
        build(&self.root);
        if let Some(w) = name.and_then(|n| find(self.root.upcast_ref(), &n)) {
            w.grab_focus();
        }
    }

    /// 고치기가 끝났다. 버튼을 누르는 중일 수 있으므로 다음 차례에 그린다.
    fn done(&self) {
        self.editing.set(false);
        let me = self.clone();
        glib::idle_add_local_once(move || {
            if !me.editing.get()
                && let Some(b) = me.pending.take()
            {
                me.now(b);
            }
        });
    }

    fn entry(&self, id: &str, name: &str, value: &str, chars: i32, submit: Rc<dyn Fn(String)>) -> gtk::Entry {
        let e = self.field(id, name, value, submit);
        e.set_hexpand(false);
        e.set_width_chars(chars);
        e.set_max_width_chars(chars);
        e
    }

    /// 초점을 옮기거나 다른 것을 눌러도 고친 글을 보내는 칸.
    pub fn field(&self, id: &str, name: &str, value: &str, submit: Rc<dyn Fn(String)>) -> gtk::Entry {
        let e = gtk::Entry::builder().text(value).name(id).hexpand(true).valign(gtk::Align::Center).build();
        e.update_property(&[gtk::accessible::Property::Label(name)]);
        let (me, old) = (self.clone(), value.to_string());
        e.connect_changed(move |e| {
            me.editing.set(true);
            let (text, submit) = (String::from(e.text()), submit.clone());
            *me.unsent.borrow_mut() = (text != old).then(|| Box::new(move || submit(text)) as Finish);
        });
        let finish = |me: Self| {
            move || {
                me.flush();
                me.done();
            }
        };
        let f = finish(self.clone());
        e.connect_activate(move |_| f());
        let (f, focus) = (finish(self.clone()), gtk::EventControllerFocus::new());
        focus.connect_leave(move |_| f());
        e.add_controller(focus);
        e
    }

    /// 아직 보내지 않은 글을 보낸다. 다른 의도를 보내기 전에 부른다.
    pub fn flush(&self) {
        let f = self.unsent.take();
        if let Some(f) = f {
            f();
        }
    }

    /// 뷰 모델의 입력 칸. `name`은 보조 기술이 읽을 이름이다.
    pub fn control(&self, id: &str, name: &str, c: &ControlVm, set: Rc<dyn Fn(Input)>) -> gtk::Widget {
        let named = |w: gtk::Widget| {
            w.update_property(&[gtk::accessible::Property::Label(name)]);
            w.set_valign(gtk::Align::Center);
            w
        };
        match c {
            ControlVm::Toggle { on } => {
                let s = gtk::Switch::builder().active(*on).name(id).build();
                s.connect_active_notify(move |s| set(Input::Toggle(s.is_active())));
                named(s.upcast())
            }
            ControlVm::Number { value, min, max, step, unit } => {
                let (step, b) = (if *step > 0.0 { *step } else { 1.0 }, hbox(token::SPACE_1));
                let (min, max, value) = (*min, *max, *value);
                let submit = set.clone();
                let e = self.entry(
                    id,
                    name,
                    &number(value, step),
                    6,
                    // 숫자는 비울 수 없다.
                    Rc::new(move |s| {
                        if !s.is_empty() {
                            submit(Input::Number(s))
                        }
                    }),
                );
                EditableExt::set_alignment(&e, 1.0);
                b.append(&named(e.upcast()));
                for (icon, d) in [("list-remove-symbolic", -step), ("list-add-symbolic", step)] {
                    let set = set.clone();
                    // 0.1을 여러 번 더한 오차가 보이지 않게 자릿수를 맞춘다.
                    let to = (((value + d) / step).round() * step * 1e6).round() / 1e6;
                    let k = icon_button(icon, name, move || set(Input::Number(number(to.clamp(min, max), step))));
                    k.set_sensitive(to >= min && to <= max);
                    k.set_widget_name(&format!("{id}{d}"));
                    b.append(&k);
                }
                if !unit.is_empty() {
                    b.append(&line(unit, &["x-dim"]));
                }
                b.upcast()
            }
            ControlVm::Choice { value, options } => {
                let names: Vec<&str> = options.iter().map(|o| o.1.as_str()).collect();
                let d = gtk::DropDown::from_strings(&names);
                d.set_widget_name(id);
                let at = options.iter().position(|o| o.0 == *value);
                d.set_selected(at.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32));
                let keys: Vec<String> = options.iter().map(|o| o.0.clone()).collect();
                d.connect_selected_notify(move |d| {
                    if let Some(k) = keys.get(d.selected() as usize) {
                        set(Input::Choice(k.clone()));
                    }
                });
                named(d.upcast())
            }
            ControlVm::Text { value } | ControlVm::Shortcut { value, .. } => {
                named(self.entry(id, name, value, 18, Rc::new(move |s| set(Input::Text(s)))).upcast())
            }
            ControlVm::List { values, .. } => {
                named(self.entry(id, name, &values.join(", "), 24, Rc::new(move |s| set(Input::List(s)))).upcast())
            }
            ControlVm::Button { label, command, args_json, destructive } => {
                let act = command.clone().map(|c| (c, args_json.clone()));
                let b = button(label, move || set(Input::Press(act.clone())));
                b.set_widget_name(id);
                if *destructive {
                    b.add_css_class("destructive-action");
                }
                b.set_valign(gtk::Align::Center);
                b.upcast()
            }
            ControlVm::Info { value } => label(value, &["x-dim"]).upcast(),
        }
    }
}

fn find(w: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if w.widget_name() == name {
        return Some(w.clone());
    }
    let mut c = w.first_child();
    while let Some(k) = c {
        if let Some(f) = find(&k, name) {
            return Some(f);
        }
        c = k.next_sibling();
    }
    None
}

// ───────────── 그래프 ─────────────

const CHART_HEIGHT: i32 = 96;

pub fn chart(vm: &ChartVm) -> gtk::Widget {
    let b = vbox(token::SPACE_1);
    let area = gtk::DrawingArea::builder().height_request(CHART_HEIGHT).hexpand(true).build();
    area.set_accessible_role(gtk::AccessibleRole::Img);
    area.update_property(&[gtk::accessible::Property::Label(&vm.summary)]);
    let series = vm.series.clone();
    area.set_draw_func(move |a, cr, w, h| {
        let (w, h, ink) = (f64::from(w), f64::from(h), a.color());
        cr.set_source_rgba(ink.red().into(), ink.green().into(), ink.blue().into(), 0.1);
        cr.set_line_width(1.0);
        for y in [0.5, h / 2.0, h - 0.5] {
            cr.move_to(0.0, y);
            cr.line_to(w, y);
        }
        let _ = cr.stroke();
        cr.set_line_width(1.5);
        cr.set_line_join(gtk::cairo::LineJoin::Round);
        for s in &series {
            style::set_source(cr, series_color(s.color), if s.faint { 0.35 } else { 1.0 });
            for seg in &s.segments {
                for (i, (x, y)) in seg.iter().enumerate() {
                    let (x, y) = (f64::from(*x) * w, (1.0 - f64::from(*y)) * h);
                    if i == 0 { cr.move_to(x, y) } else { cr.line_to(x, y) }
                }
                if let [(x, y)] = seg[..] {
                    cr.arc(f64::from(x) * w, (1.0 - f64::from(y)) * h, 1.0, 0.0, std::f64::consts::TAU);
                }
            }
            let _ = cr.stroke();
        }
    });
    let top = gtk::Overlay::new();
    top.set_child(Some(&area));
    for (text, at) in [(&vm.top, gtk::Align::Start), (&vm.bottom, gtk::Align::End)] {
        let l = line(text, &["x-caption", "x-dim"]);
        l.set_valign(at);
        l.set_halign(gtk::Align::Start);
        top.add_overlay(&l);
    }
    b.append(&top);
    let ends = hbox(token::SPACE_2);
    let start = line(&vm.start, &["x-caption", "x-dim"]);
    start.set_hexpand(true);
    ends.append(&start);
    ends.append(&line(&vm.end, &["x-caption", "x-dim"]));
    b.append(&ends);
    if vm.series.len() > 1 {
        let legend = hbox(token::SPACE_2);
        for s in &vm.series {
            let [r, g, b, _] = series_color(s.color).map(|c| (c * 255.0) as u8);
            let dot = gtk::Label::new(None);
            let name = glib::markup_escape_text(&s.label);
            dot.set_markup(&format!("<span color=\"#{r:02x}{g:02x}{b:02x}\">●</span> {name}"));
            dot.add_css_class("x-caption");
            legend.append(&dot);
        }
        b.append(&legend);
    }
    b.upcast()
}

fn series_color(n: u8) -> [f64; 4] {
    style::color(match n {
        2 => token::COLOR_CHART_2,
        3 => token::COLOR_CHART_3,
        4 => token::COLOR_CHART_4,
        _ => token::COLOR_CHART_1,
    })
}

/// 화면 낭독기에 알린다. 접근성 버스가 없으면 GTK가 대체 문맥을 쓰는데, 그 문맥은 이 기능의 함수가
/// 비어 있어 부르면 프로세스가 죽는다. 실제 AT-SPI 문맥일 때만 부른다.
pub fn announce(w: &impl IsA<gtk::Accessible>, text: &str) {
    if w.as_ref().at_context().type_().name() == "GtkAtSpiContext" {
        w.as_ref().announce(text, gtk::AccessibleAnnouncementPriority::Medium);
    }
}

/// 알파를 곱하지 않은 RGBA 픽셀.
pub fn texture(w: u32, h: u32, rgba: glib::Bytes) -> Option<gdk::Texture> {
    let stride = w as usize * 4;
    let ok = w > 0 && h > 0 && rgba.len() == stride * h as usize;
    let f = gdk::MemoryFormat::R8g8b8a8;
    ok.then(|| gdk::MemoryTexture::new(w as i32, h as i32, f, &rgba, stride).upcast())
}
