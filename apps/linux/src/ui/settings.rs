//! 설정 창 (specs/11 §7)과 안전 모드 창. 스키마에서 만든 뷰 모델을 그대로 그린다.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use gtk::{glib, prelude::*};
use x_core::Origin;
use x_viewmodel::*;

use super::sheet::escape_closes;
use super::style::token;
use super::widgets::*;
use crate::core::Core;
use crate::logic::{toml_list, toml_string};

pub struct Settings {
    core: Core,
    win: gtk::Window,
    nav: gtk::ListBox,
    search: gtk::SearchEntry,
    scroll: gtk::ScrolledWindow,
    body: Body,
    vm: RefCell<Option<SettingsVm>>,
    applying: Cell<bool>,
}

impl Settings {
    pub fn new(core: Core) -> Rc<Self> {
        let search = gtk::SearchEntry::builder().placeholder_text(core.text("shell.linux.search")).build();
        let nav = gtk::ListBox::builder().css_classes(["navigation-sidebar"]).build();
        let side = vbox(token::SPACE_2);
        pad(&search, token::SPACE_2);
        side.append(&search);
        side.append(&gtk::ScrolledWindow::builder().child(&nav).vexpand(true).build());
        side.set_size_request(token::SETTINGS_SIDEBAR_WIDTH as i32, -1);
        let body = Body::new(token::SPACE_4);
        pad(&body.root, token::SPACE_6);
        let never = gtk::PolicyType::Never;
        let scroll = gtk::ScrolledWindow::builder().child(&body.root).hexpand(true).hscrollbar_policy(never).build();
        let all = hbox(0.0);
        all.append(&side);
        all.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        all.append(&scroll);
        let win = gtk::Window::builder()
            .title(core.text("shell.linux.settings_title"))
            .default_width(token::SETTINGS_WIDTH as i32)
            .default_height(token::SETTINGS_HEIGHT as i32)
            .hide_on_close(true)
            .name("x-settings")
            .child(&all)
            .build();
        escape_closes(&win);
        let me =
            Rc::new(Self { core, win, nav, search, scroll, body, vm: RefCell::default(), applying: Cell::new(false) });
        let m = Rc::downgrade(&me);
        me.win.connect_close_request(move |_| {
            m.upgrade().into_iter().for_each(|me| me.core.settings(SettingsIntent::Close));
            glib::Propagation::Proceed
        });
        let m = Rc::downgrade(&me);
        me.search.connect_search_changed(move |e| {
            if let Some(me) = m.upgrade().filter(|me| !me.applying.get()) {
                me.core.settings(SettingsIntent::Search { text: e.text().into() });
            }
        });
        let m = Rc::downgrade(&me);
        me.nav.connect_row_selected(move |_, r| {
            if let (Some(me), Some(r)) = (m.upgrade().filter(|me| !me.applying.get()), r) {
                me.core.settings(SettingsIntent::Navigate { page: r.widget_name().into() });
            }
        });
        me
    }

    pub fn apply(self: &Rc<Self>, vm: SettingsVm) {
        let old = self.vm.replace(Some(vm.clone()));
        if !vm.visible {
            return self.win.set_visible(false);
        }
        self.applying.set(true);
        if old.as_ref().is_none_or(|o| o.nav != vm.nav || o.page.id != vm.page.id) {
            self.draw_nav(&vm);
        }
        if vm.search.is_empty() && !self.search.text().is_empty() && old.as_ref().is_some_and(|o| !o.search.is_empty())
        {
            self.search.set_text("");
        }
        self.applying.set(false);
        let moved = old.as_ref().is_none_or(|o| o.page.id != vm.page.id);
        let content = |v: &SettingsVm| (v.page.clone(), v.search.clone(), v.search_results.clone());
        if old.as_ref().is_none_or(|o| content(o) != content(&vm)) {
            let me = Rc::downgrade(self);
            self.body.draw(move |root| {
                me.upgrade().into_iter().for_each(|me| me.draw_page(root));
            });
        }
        if moved {
            self.scroll.vadjustment().set_value(0.0);
        }
        if !old.is_some_and(|o| o.visible) || !self.win.is_visible() {
            self.win.present();
        }
    }

    /// 찾아온 줄이 보이는 곳까지 옮긴다 (FR-SET-051, 052). 자리는 배치가 끝나야 안다.
    fn reveal(self: &Rc<Self>, w: &gtk::Box) {
        let (m, w) = (Rc::downgrade(self), w.downgrade());
        glib::timeout_add_local_once(std::time::Duration::from_millis(80), move || {
            let (Some(me), Some(w)) = (m.upgrade(), w.upgrade()) else { return };
            if let Some(p) = w.compute_point(&me.body.root, &gtk::graphene::Point::zero()) {
                let a = me.scroll.vadjustment();
                a.set_value(f64::from(p.y()) - a.page_size() / 2.0);
            }
        });
    }

    fn draw_nav(&self, vm: &SettingsVm) {
        self.nav.remove_all();
        for n in &vm.nav {
            let b = hbox(token::SPACE_2);
            pad(&b, token::SPACE_1);
            if n.group_start {
                b.set_margin_top(token::SPACE_4 as i32);
            }
            b.append(&icon(&n.icon, 16.0));
            let t = line(&n.title, &[]);
            t.set_hexpand(true);
            b.append(&t);
            if !n.badge.is_empty() {
                b.append(&line(&n.badge, &["x-chip"]));
            }
            let r = gtk::ListBoxRow::builder().child(&b).name(&n.id).build();
            self.nav.append(&r);
            if n.id == vm.page.id {
                self.nav.select_row(Some(&r));
            }
        }
    }

    fn draw_page(self: &Rc<Self>, root: &gtk::Box) {
        let vm = self.vm.borrow();
        let Some(vm) = vm.as_ref() else { return };
        let (core, p) = (&self.core, &vm.page);
        if !vm.search.is_empty() {
            let list = vbox(token::SPACE_1);
            for r in &vm.search_results {
                let b = vbox(0.0);
                b.append(&line(&r.title, &[]));
                b.append(&line(&r.subtitle, &["x-caption", "x-dim"]));
                let k = gtk::Button::builder().child(&b).css_classes(["flat"]).name(&r.id).build();
                let (core, page) = (core.clone(), r.id.clone());
                k.connect_clicked(move |_| core.settings(SettingsIntent::Navigate { page: page.clone() }));
                list.append(&k);
            }
            return root.append(&list);
        }
        let head = hbox(token::SPACE_3);
        let col = vbox(2.0);
        col.set_hexpand(true);
        col.append(&label(&p.title, &["x-title"]));
        if !p.usage.is_empty() {
            col.append(&label(&p.usage, &["x-caption", "x-dim"]));
        }
        if !p.summary.is_empty() {
            col.append(&label(&p.summary, &["x-caption"]));
        }
        head.append(&col);
        if let Some(on) = p.module_enabled {
            let (core, module) = (core.clone(), p.id.clone());
            let set = Rc::new(move |i: Input| {
                if let Input::Toggle(enabled) = i {
                    core.settings(SettingsIntent::SetModuleEnabled { module: module.clone(), enabled });
                }
            });
            head.append(&self.body.control("module", &p.title, &ControlVm::Toggle { on }, set));
        }
        root.append(&head);
        p.errors.iter().for_each(|e| root.append(&label(e, &["x-error"])));
        for a in &p.availability {
            let b = hbox(token::SPACE_3);
            let col = vbox(2.0);
            col.set_hexpand(true);
            col.append(&label(&a.status, &["x-title"]));
            col.append(&label(&a.reason, &["x-caption"]));
            b.append(&col);
            if let (Some(l), Some(c)) = (&a.remedy_label, &a.remedy_command) {
                let (core, c, args) = (core.clone(), c.clone(), a.remedy_args.clone());
                b.append(&button(l, move || core.invoke_json(&c, &args, Origin::Settings)));
            }
            root.append(&b);
        }
        for s in &p.sections {
            let b = vbox(token::SPACE_3);
            if !s.title.is_empty() {
                b.append(&label(&s.title, &["x-title"]));
            }
            s.rows.iter().for_each(|r| {
                let c = core.clone();
                let set =
                    move |key: &str, toml_value| c.settings(SettingsIntent::SetValue { key: key.into(), toml_value });
                let act = RowActions { set: Rc::new(set), labels: Some(vm.labels.clone()) };
                let w = setting_row(core, &self.body, r, act);
                if p.highlight.as_ref() == Some(&r.key) {
                    w.add_css_class("x-highlight");
                    self.reveal(&w);
                }
                b.append(&w);
            });
            root.append(&b);
        }
        let foot = hbox(token::SPACE_2);
        let c = core.clone();
        let reveal = button(&core.text("shell.linux.reveal"), move || c.settings(SettingsIntent::RevealConfig));
        foot.append(&reveal);
        if !p.link.is_empty() {
            let (w, link) = (foot.downgrade(), p.link.clone());
            foot.append(&button(vm.labels.get("copy_link").map_or("", |s| s), move || {
                w.upgrade().into_iter().for_each(|w| w.clipboard().set_text(&link));
            }));
        }
        if p.id != "permissions" && (p.module_enabled.is_some() || !p.sections.is_empty()) {
            let (c, section) = (core.clone(), p.id.clone());
            foot.append(&button(&core.text("shell.linux.reset_section"), move || {
                c.settings(SettingsIntent::ResetSection { section: section.clone() });
            }));
        }
        root.append(&foot);
    }
}

/// (키, TOML 리터럴)
pub type SetValue = Rc<dyn Fn(&str, String)>;

/// 줄이 돌려주는 의도.
pub struct RowActions {
    pub set: SetValue,
    /// 설정 창의 고정 문구. 대화상자의 줄에는 없고, 그때는 되돌리기와 기기별 적용도 없다.
    pub labels: Option<BTreeMap<String, String>>,
}

/// 설정 한 줄. 코어의 대화상자도 같은 줄을 쓴다. 바꾼 값은 `set`에 TOML 리터럴로 온다.
pub fn setting_row(core: &Core, body: &Body, r: &SettingRowVm, act: RowActions) -> gtk::Box {
    let RowActions { set, labels } = act;
    let plain = labels.is_none();
    let word = |k: &str| labels.as_ref().and_then(|l| l.get(k)).cloned().unwrap_or_default();
    let b = hbox(token::SPACE_3);
    let col = vbox(2.0);
    col.set_hexpand(true);
    let top = hbox(token::SPACE_1);
    top.append(&label(&r.label, &[]));
    if r.pro {
        top.append(&line(&core.text("shell.linux.locked"), &["x-chip"]));
    }
    if r.modified {
        top.append(&line("●", &["x-caption", "x-modified"]));
    }
    col.append(&top);
    if !r.description.is_empty() {
        col.append(&label(&r.description, &["x-caption", "x-dim"]));
    }
    if !plain {
        let source = if r.show_key { format!("{} · {}", r.key, r.source) } else { r.source.clone() };
        let s = label(&source, &["x-caption", "x-dim"]);
        s.set_selectable(r.show_key);
        s.set_focusable(false);
        col.append(&s);
    }
    let conflict = match &r.control {
        ControlVm::Shortcut { conflict, .. } => conflict.as_ref(),
        _ => None,
    };
    if let Some(b) = &r.base {
        col.append(&label(&format!("{}: {b}", word("base")), &["x-caption", "x-dim"]));
    }
    if let Some(e) = &r.error {
        col.append(&label(e, &["x-caption", "x-error"]));
    }
    if let (Some(on), false) = (r.local, plain) {
        let c = gtk::CheckButton::builder().label(word("local")).active(on).css_classes(["x-caption"]).build();
        let (core, key) = (core.clone(), r.key.clone());
        c.connect_toggled(move |c| {
            core.settings(SettingsIntent::SetLocal { key: key.clone(), local: c.is_active() });
        });
        col.append(&c);
    }
    for t in [r.disabled_reason.as_ref(), conflict].into_iter().flatten() {
        col.append(&label(t, &["x-caption", "x-warning"]));
    }
    b.append(&col);
    let (run, key) = (core.clone(), r.key.clone());
    let set = Rc::new(move |i: Input| {
        let toml_value = match i {
            Input::Toggle(on) => on.to_string(),
            Input::Number(n) => n,
            Input::Choice(s) | Input::Text(s) => toml_string(&s),
            Input::List(s) => toml_list(&s),
            Input::Press(None) => "true".into(),
            Input::Press(Some((command, args))) => return run.invoke_json(&command, &args, Origin::Settings),
        };
        set(&key, toml_value);
    });
    let c = body.control(&r.key, &r.label, &r.control, set);
    c.set_sensitive(r.disabled_reason.is_none() && !r.pro);
    b.append(&c);
    if r.modified && !plain {
        let (core, key) = (core.clone(), r.key.clone());
        let reset = core.text("shell.linux.reset");
        b.append(&icon_button("edit-undo-symbolic", &reset, move || {
            core.settings(SettingsIntent::ResetKey { key: key.clone() });
        }));
    }
    if !plain {
        copy_menu(core, &b, &r.key);
    }
    b
}

/// 보조 클릭: 설정 키 복사 (FR-SET-053).
fn copy_menu(core: &Core, b: &gtk::Box, key: &str) {
    let pop = gtk::Popover::new();
    let (p, k) = (pop.downgrade(), key.to_string());
    pop.set_child(Some(&button(&core.text("shell.linux.copy_key"), move || {
        if let Some(p) = p.upgrade() {
            p.clipboard().set_text(&k);
            p.popdown();
        }
    })));
    pop.set_parent(b);
    let p = pop.clone();
    b.connect_destroy(move |_| p.unparent());
    let click = gtk::GestureClick::builder().button(3).build();
    click.connect_pressed(move |_, _, x, y| {
        pop.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        pop.popup();
    });
    b.add_controller(click);
}

pub struct SafeMode {
    core: Core,
    win: gtk::Window,
}

impl SafeMode {
    pub fn new(core: Core) -> Self {
        let win = gtk::Window::builder().title(x_i18n::PRODUCT_NAME).resizable(false).hide_on_close(true);
        Self { core, win: win.name("x-safe-mode").build() }
    }

    pub fn apply(&self, vm: &SafeModeVm) {
        if !vm.visible {
            return self.win.set_visible(false);
        }
        let core = &self.core;
        let b = vbox(token::SPACE_3);
        pad(&b, token::SPACE_6);
        b.set_size_request(token::PROMPT_WIDTH as i32, -1);
        b.append(&label(&vm.title, &["x-title"]));
        b.append(&label(&vm.reason, &[]));
        if let Some(n) = &vm.note {
            b.append(&label(n, &["x-warning"]));
        }
        if !vm.reverted.is_empty() {
            b.append(&label(&vm.reverted_label, &["x-title"]));
            vm.reverted.iter().for_each(|r| b.append(&label(&format!("• {r}"), &["x-caption"])));
        }
        b.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        for m in &vm.modules {
            let row = hbox(token::SPACE_2);
            let t = line(&m.title, &[]);
            t.set_hexpand(true);
            row.append(&t);
            if m.suspect {
                row.append(&line(&vm.suspect_label, &["x-caption", "x-warning"]));
            }
            let s = gtk::Switch::builder().active(m.enabled).build();
            s.update_property(&[gtk::accessible::Property::Label(&m.title)]);
            let (core, module) = (core.clone(), m.id.clone());
            s.connect_active_notify(move |s| {
                core.settings(SettingsIntent::SetModuleEnabled { module: module.clone(), enabled: s.is_active() });
            });
            row.append(&s);
            b.append(&row);
        }
        let default = super::dialog::buttons(core, "safe-mode", &vm.buttons, &b);
        self.win.set_default_widget(None::<&gtk::Widget>);
        self.win.set_child(Some(&b));
        self.win.set_default_widget(default.as_ref());
        self.win.present();
    }
}
