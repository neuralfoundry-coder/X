//! 팔레트 창 (specs/01 §7).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use gtk::{gdk, gio, glib, prelude::*};
use serde_json::json;
use x_core::Origin;
use x_pal::Display;
use x_viewmodel::*;

use super::host::{Host, Keys};
use super::style::token;
use super::widgets::*;
use crate::core::Core;

pub struct Palette {
    core: Core,
    host: Rc<Host>,
    win: gtk::Window,
    text: gtk::Text,
    chip: gtk::Label,
    list: gtk::Box,
    scroll: gtk::ScrolledWindow,
    message: gtk::Label,
    preview: gtk::Box,
    footer: gtk::Label,
    vm: RefCell<Option<PaletteVm>>,
    generation: Cell<u64>,
    /// 보냈지만 아직 뷰 모델로 돌아오지 않은 질의. 늦게 온 뷰 모델이 새로 친 글을 덮지 않게 한다.
    sent: RefCell<VecDeque<String>>,
    preedit: RefCell<String>,
    /// 코어가 글을 바꾸는 중이다. 의도로 돌려보내지 않는다.
    applying: Cell<bool>,
    display: RefCell<Option<Display>>,
}

impl Palette {
    pub fn new(core: Core, host: &Rc<Host>) -> Rc<Self> {
        let win = host.floating("x-palette", Keys::Take);
        let text = gtk::Text::builder().hexpand(true).css_classes(["x-input"]).build();
        text.set_accessible_role(gtk::AccessibleRole::SearchBox);
        let chip = line("", &["x-chip"]);
        chip.set_margin_start(token::SPACE_4 as i32);
        chip.set_valign(gtk::Align::Center);
        let top = hbox(0.0);
        top.append(&chip);
        top.append(&text);
        let list = vbox(0.0);
        list.set_hexpand(true);
        list.set_accessible_role(gtk::AccessibleRole::List);
        let preview = vbox(token::SPACE_2);
        pad(&preview, token::SPACE_3);
        preview.set_size_request((token::PALETTE_WIDTH * 0.42) as i32, -1);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height((token::PALETTE_MAX_HEIGHT - token::PALETTE_INPUT_HEIGHT) as i32)
            .hexpand(true)
            .build();
        let body = hbox(0.0);
        body.set_vexpand(true);
        body.append(&scroll);
        body.append(&preview);
        let message = label("", &["x-dim"]);
        pad(&message, token::SPACE_3);
        message.set_xalign(0.5);
        let footer = line("", &["x-caption", "x-dim"]);
        footer.set_xalign(0.5);
        pad(&footer, token::SPACE_1);
        let root = vbox(0.0);
        root.add_css_class("x-surface");
        root.add_css_class("x-palette");
        root.set_size_request(token::PALETTE_WIDTH as i32, -1);
        root.append(&top);
        root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        root.append(&message);
        root.append(&body);
        root.append(&footer);
        win.set_child(Some(&root));
        win.set_default_widget(None::<&gtk::Widget>);
        GtkWindowExt::set_focus(&win, Some(&text));
        let me = Rc::new(Self {
            core,
            host: host.clone(),
            win,
            text,
            chip,
            list,
            scroll,
            message,
            preview,
            footer,
            vm: RefCell::default(),
            generation: Cell::new(0),
            sent: RefCell::default(),
            preedit: RefCell::default(),
            applying: Cell::new(false),
            display: RefCell::default(),
        });
        me.connect();
        me
    }

    fn connect(self: &Rc<Self>) {
        let me = Rc::downgrade(self);
        self.text.connect_changed(move |_| {
            if let Some(me) = me.upgrade() {
                me.query();
            }
        });
        let me = Rc::downgrade(self);
        self.text.connect_preedit_changed(move |_, s| {
            if let Some(me) = me.upgrade() {
                *me.preedit.borrow_mut() = s.to_string();
                me.query();
            }
        });
        let me = Rc::downgrade(self);
        self.win.connect_is_active_notify(move |w| {
            if let Some(me) = me.upgrade()
                && !w.is_active()
                && w.is_visible()
                && me.vm.borrow().as_ref().is_some_and(|v| v.visible && !v.keep_on_blur)
            {
                me.core.palette(PaletteIntent::Close);
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, k, _, m| {
            let used = me.upgrade().is_some_and(|me| me.key(k, m));
            if used { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });
        self.win.add_controller(keys);
    }

    /// 조합 중인 글자도 넣어 보낸다 (FR-LAU-031).
    fn query(&self) {
        if self.applying.get() {
            return;
        }
        let pre = self.preedit.borrow();
        let mut text: Vec<char> = self.text.text().chars().collect();
        let at = (self.text.position().max(0) as usize).min(text.len());
        text.splice(at..at, pre.chars());
        let text: String = text.into_iter().collect();
        let mut sent = self.sent.borrow_mut();
        if sent.back() == Some(&text) || (sent.is_empty() && self.vm.borrow().as_ref().is_some_and(|v| v.query == text))
        {
            return;
        }
        sent.push_back(text.clone());
        self.core.palette(PaletteIntent::QueryChanged { text, composing: !pre.is_empty() });
    }

    fn key(&self, k: gdk::Key, m: gdk::ModifierType) -> bool {
        use gdk::Key;
        let cmd = m.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SUPER_MASK);
        let composing = !self.preedit.borrow().is_empty();
        let intent = match k {
            // 조합 중 Enter는 확정과 실행을 한 번에 (FR-LAU-036).
            Key::Return | Key::KP_Enter => PaletteIntent::Activate { secondary: cmd },
            // 후보 창이 쓸 수 있는 키는 입력기에 맡긴다.
            Key::Up | Key::Down | Key::Tab | Key::ISO_Left_Tab | Key::Escape if composing => return false,
            Key::Up | Key::ISO_Left_Tab => PaletteIntent::Move { delta: -1 },
            Key::Down => PaletteIntent::Move { delta: 1 },
            Key::Tab => PaletteIntent::Complete,
            Key::Page_Down => PaletteIntent::Move { delta: token::PALETTE_VISIBLE_ROWS as i32 },
            Key::Page_Up => PaletteIntent::Move { delta: -token::PALETTE_VISIBLE_ROWS as i32 },
            Key::Escape => PaletteIntent::Back,
            Key::k | Key::K if cmd => PaletteIntent::ToggleActions,
            Key::comma if cmd => {
                self.core.invoke("settings.window.open", json!({}), Origin::Palette);
                PaletteIntent::Close
            }
            // 표시한 액션 키 (FR-LAU-060). 글이 있으면 Ctrl+Backspace는 낱말을 지우는 키다.
            Key::C | Key::P | Key::F if cmd => {
                PaletteIntent::Shortcut { key: format!("⇧{}", k.to_unicode().unwrap_or_default()) }
            }
            Key::BackSpace if cmd && self.text.text().is_empty() => PaletteIntent::Shortcut { key: "⌫".into() },
            k if cmd => {
                let n = k.to_unicode().and_then(|c| c.to_digit(10)).filter(|n| *n > 0);
                let id = n.and_then(|n| self.vm.borrow().as_ref()?.rows().nth(n as usize - 1).map(|r| r.id.clone()));
                let Some(id) = id else { return false };
                PaletteIntent::ActivateRow { id }
            }
            _ => return false,
        };
        self.core.palette(intent);
        true
    }

    pub fn apply(&self, vm: PaletteVm) {
        if vm.generation < self.generation.get() {
            return;
        }
        self.generation.set(vm.generation);
        if !vm.visible {
            if vm.handoff {
                self.host.hand_off();
            }
            *self.vm.borrow_mut() = Some(vm);
            self.sent.borrow_mut().clear();
            self.preedit.borrow_mut().clear();
            self.win.set_visible(false);
            return;
        }
        self.set_text(&vm.query);
        self.text.set_placeholder_text(Some(&vm.placeholder));
        let chip = match &vm.mode {
            PaletteMode::Root => String::new(),
            PaletteMode::Args { chip, arg_label } => format!("{chip} › {arg_label}"),
            PaletteMode::Sub { title } => title.clone(),
        };
        self.chip.set_visible(!chip.is_empty());
        self.chip.set_label(&chip);
        clear(&self.list);
        match &vm.actions {
            Some(rows) => rows.iter().enumerate().for_each(|(i, r)| self.row(r, i, vm.selected)),
            None => {
                let mut i = 0;
                for s in &vm.sections {
                    if !s.title.is_empty() && !s.rows.is_empty() {
                        let t = line(&s.title, &["x-caption", "x-dim"]);
                        t.set_margin_start(token::SPACE_4 as i32);
                        t.set_margin_top(token::SPACE_1 as i32);
                        self.list.append(&t);
                    }
                    for r in &s.rows {
                        self.row(r, i, vm.selected);
                        i += 1;
                    }
                }
            }
        }
        self.message.set_visible(vm.message.is_some());
        self.message.set_label(vm.message.as_deref().unwrap_or(""));
        let foot: Vec<String> = vm.footer.iter().map(|h| format!("{} {}", h.keys, h.label)).collect();
        self.footer.set_label(&foot.join("    "));
        self.show_preview(vm.preview.as_ref().filter(|_| vm.actions.is_none()));
        let fresh = !self.win.is_visible();
        let on_pointer = vm.on_pointer_display;
        *self.vm.borrow_mut() = Some(vm);
        if fresh {
            // 열려 있는 동안 디스플레이를 바꾸지 않는다.
            let d = if on_pointer { self.host.pointer_display() } else { self.host.active_display() };
            *self.display.borrow_mut() = d;
        }
        self.present();
    }

    fn set_text(&self, q: &str) {
        let mut sent = self.sent.borrow_mut();
        if let Some(i) = sent.iter().position(|s| s == q) {
            sent.drain(..=i);
            return;
        }
        // 아직 답이 오지 않은 질의가 있으면 이 뷰 모델은 그보다 먼저 만든 것이다.
        if !sent.is_empty() && self.win.is_visible() || !self.preedit.borrow().is_empty() {
            return;
        }
        sent.clear();
        drop(sent);
        if self.text.text() != q {
            self.applying.set(true);
            self.text.set_text(q);
            self.text.set_position(-1);
            self.applying.set(false);
        }
    }

    fn row(&self, r: &RowVm, i: usize, selected: u32) {
        let b = hbox(token::SPACE_3);
        b.add_css_class("x-row");
        let on = i as u32 == selected;
        if on {
            b.add_css_class("x-selected");
        }
        b.set_accessible_role(gtk::AccessibleRole::ListItem);
        b.update_state(&[gtk::accessible::State::Selected(Some(on))]);
        b.append(&icon(&r.icon, token::PALETTE_ICON_SIZE));
        let col = vbox(0.0);
        col.set_valign(gtk::Align::Center);
        col.set_hexpand(true);
        let title = line("", if r.disabled_reason.is_some() { &["x-dim"] } else { &[] });
        title.set_markup(&highlighted(&r.title, &r.highlight));
        col.append(&title);
        let sub = r.disabled_reason.as_ref().unwrap_or(&r.subtitle);
        if !sub.is_empty() {
            col.append(&line(sub, &["x-caption", "x-dim"]));
        }
        b.append(&col);
        for t in [&r.shortcut, &r.badge, &r.source] {
            if !t.is_empty() {
                b.append(&line(t, &["x-caption", "x-dim"]));
            }
        }
        b.update_property(&[gtk::accessible::Property::Label(&format!("{} {sub}", r.title))]);
        let (core, id, click) = (self.core.clone(), r.id.clone(), gtk::GestureClick::new());
        click.connect_released(move |_, _, _, _| core.palette(PaletteIntent::ActivateRow { id: id.clone() }));
        b.add_controller(click);
        self.list.append(&b);
    }

    fn show_preview(&self, p: Option<&PreviewVm>) {
        clear(&self.preview);
        self.preview.set_visible(p.is_some());
        let Some(p) = p else { return };
        if !p.title.is_empty() {
            self.preview.append(&label(&p.title, &["x-title"]));
        }
        if let Some(png) = &p.image_png
            && let Ok(t) = gdk::Texture::from_bytes(&glib::Bytes::from(png))
        {
            let i = gtk::Picture::for_paintable(&t);
            i.set_size_request(-1, 160);
            self.preview.append(&i);
        }
        if let Some(f) = &p.thumbnail_path {
            self.preview.append(&thumbnail(f));
        }
        if let Some(c) = p.swatch.as_ref().and_then(|c| gdk::RGBA::parse(c).ok()) {
            let a = gtk::DrawingArea::builder().height_request(64).build();
            a.set_draw_func(move |_, cr, w, h| {
                cr.set_source_rgba(c.red().into(), c.green().into(), c.blue().into(), c.alpha().into());
                cr.rectangle(0.0, 0.0, w.into(), h.into());
                let _ = cr.fill();
            });
            self.preview.append(&a);
        }
        if !p.body.is_empty() {
            let l = label(&p.body, &["x-mono"]);
            l.set_lines(18);
            l.set_ellipsize(gtk::pango::EllipsizeMode::End);
            self.preview.append(&l);
        }
        for (k, v) in &p.meta {
            self.preview.append(&line(&format!("{k}  {v}"), &["x-caption", "x-dim"]));
        }
    }

    /// 활성 창이 있는 디스플레이의 가운데, 위에서 1/4 (FR-LAU-002).
    fn present(&self) {
        if let Some(d) = &*self.display.borrow() {
            let w = (token::PALETTE_WIDTH * self.host.scale(&self.win)) as i32;
            let a = d.work_area;
            let y = a.y + (f64::from(a.h) * token::PALETTE_TOP_RATIO) as i32;
            self.host.place(&self.win, d, (a.x + (a.w - w) / 2, y));
        }
        self.win.present();
        // 결과가 줄면 창도 줄인다.
        self.win.set_default_size(-1, -1);
        self.text.grab_focus_without_selecting();
        self.reveal();
    }

    /// 고른 행이 보이게 스크롤한다. 자리는 배치가 끝난 뒤에 알 수 있다.
    fn reveal(&self) {
        let (list, adj) = (self.list.clone(), self.scroll.vadjustment());
        glib::idle_add_local_once(move || {
            let mut row = list.first_child();
            while let Some(r) = row {
                if r.has_css_class("x-selected") {
                    if let Some(b) = r.compute_bounds(&list) {
                        let (y, h) = (f64::from(b.y()), f64::from(b.height()));
                        adj.clamp_page(y, y + h);
                    }
                    return;
                }
                row = r.next_sibling();
            }
        });
    }
}

/// 강조할 글자를 굵게. 위치는 유니코드 스칼라 단위다.
fn highlighted(title: &str, at: &[(u32, u32)]) -> String {
    let mut out = String::new();
    for (i, c) in title.chars().enumerate() {
        let i = i as u32;
        let s = glib::markup_escape_text(c.encode_utf8(&mut [0; 4])).to_string();
        if at.iter().any(|(a, b)| (*a..*b).contains(&i)) {
            out.push_str(&format!("<b>{s}</b>"));
        } else {
            out.push_str(&s);
        }
    }
    out.replace("</b><b>", "")
}

/// 파일 관리자가 이미 만들어 둔 섬네일(freedesktop 섬네일 폴더)이 있으면 그것을, 없으면 형식 아이콘을 쓴다.
/// 원본 파일은 여기서 해석하지 않는다 (FR-LAU-009).
fn thumbnail(path: &str) -> gtk::Widget {
    let f = gio::File::for_path(path);
    let (keys, flags) = ("thumbnail::path,thumbnail::is-valid", gio::FileQueryInfoFlags::NONE);
    let made = f
        .query_info(keys, flags, None::<&gio::Cancellable>)
        .ok()
        .filter(|i| i.boolean("thumbnail::is-valid"))
        .and_then(|i| i.attribute_byte_string("thumbnail::path"));
    match made {
        Some(p) => {
            let i = gtk::Picture::for_filename(p.as_str());
            i.set_size_request(-1, 160);
            i.upcast()
        }
        None => icon(&format!("file:{path}"), 96.0).upcast(),
    }
}
