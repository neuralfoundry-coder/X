//! 코어의 대화상자(온보딩, 가져오기, 진단, 제거 …)와 키보드 치트시트 (specs/09, 11).
//! 무엇을 보일지는 코어가 정한다.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::{gdk, gio, glib, prelude::*};
use serde::Serialize;
use x_viewmodel::core_views::*;

use super::host::{Host, Keys};
use super::settings::{RowActions, setting_row};
use super::sheet::escape_closes;
use super::style::token;
use super::widgets::*;
use crate::core::Core;
use crate::logic::toml_string;

fn send(core: &Core, i: impl Serialize) {
    if let Ok(v) = serde_json::to_value(i) {
        core.settings_raw(v);
    }
}

/// 끌어다 놓은 파일의 경로를 받는다.
pub fn file_drop(w: &impl IsA<gtk::Widget>, f: impl Fn(Vec<String>, gdk::ModifierType) -> bool + 'static) {
    let t = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    t.connect_drop(move |t, v, _, _| {
        let Ok(list) = v.get::<gdk::FileList>() else { return false };
        let paths: Vec<String> =
            list.files().iter().filter_map(|f| f.path()).filter_map(|p| p.to_str().map(String::from)).collect();
        !paths.is_empty() && f(paths, t.current_event_state())
    });
    w.add_controller(t);
}

/// 시트와 안전 모드의 버튼 줄. Return으로 눌릴 버튼을 돌려준다.
pub fn buttons(core: &Core, id: &str, all: &[SheetButtonVm], root: &gtk::Box) -> Option<gtk::Button> {
    let row = hbox(token::SPACE_2);
    let (main, rest): (Vec<_>, Vec<_>) = all.iter().partition(|b| b.style == ButtonStyle::Primary);
    let mut default = None;
    for (i, b) in rest.iter().chain(&main).enumerate() {
        if i == rest.len() {
            let gap = hbox(0.0);
            gap.set_hexpand(true);
            row.append(&gap);
        }
        let (core, id, button_id) = (core.clone(), id.to_string(), b.id.clone());
        let k = button(&b.label, move || {
            send(&core, CoreViewIntent::SheetButton { id: id.clone(), button: button_id.clone() });
        });
        k.set_widget_name(&format!("button-{}", b.id));
        k.set_sensitive(b.enabled);
        match b.style {
            ButtonStyle::Primary => {
                k.add_css_class("suggested-action");
                default = Some(k.clone());
            }
            ButtonStyle::Destructive => k.add_css_class("destructive-action"),
            _ => {}
        }
        row.append(&k);
    }
    root.append(&row);
    default
}

pub struct Dialog {
    core: Core,
    win: gtk::Window,
    body: Body,
    vm: RefCell<Option<SheetVm>>,
}

impl Dialog {
    pub fn new(core: Core) -> Rc<Self> {
        let body = Body::new(token::SPACE_3);
        pad(&body.root, token::SPACE_6);
        body.root.set_size_request((token::DIALOG_WIDTH - 2.0 * token::SPACE_6) as i32, -1);
        let win =
            gtk::Window::builder().name("x-dialog").resizable(false).hide_on_close(true).child(&body.root).build();
        escape_closes(&win);
        let me = Rc::new(Self { core, win, body, vm: RefCell::default() });
        let m = Rc::downgrade(&me);
        me.win.connect_close_request(move |_| {
            if let Some(me) = m.upgrade()
                && let Some(vm) = me.vm.take()
            {
                send(&me.core, CoreViewIntent::SheetButton { id: vm.id, button: "close".into() });
            }
            glib::Propagation::Proceed
        });
        let m = Rc::downgrade(&me);
        file_drop(&me.win, move |paths, _| {
            let Some(me) = m.upgrade() else { return false };
            let id = me.vm.borrow().as_ref().filter(|v| v.accepts_drop).map(|v| v.id.clone());
            let Some(id) = id else { return false };
            for p in paths {
                let toml_value = toml_string(&p);
                send(&me.core, CoreViewIntent::SheetValue { id: id.clone(), key: "drop".into(), toml_value });
            }
            true
        });
        me
    }

    pub fn apply(self: &Rc<Self>, vm: SheetVm) {
        if !vm.visible {
            // 그사이 다른 시트로 바뀌었으면 닫지 않는다.
            if self.vm.borrow().as_ref().is_some_and(|v| v.id == vm.id) {
                self.vm.take();
                self.win.set_visible(false);
            }
            return;
        }
        let old = self.vm.replace(Some(vm.clone()));
        if old.as_ref() == Some(&vm) {
            return;
        }
        self.win.set_title(Some(&vm.title));
        let me = Rc::downgrade(self);
        self.body.draw(move |root| me.upgrade().into_iter().for_each(|me| me.draw(root)));
        if old.is_none() {
            self.win.present();
        }
    }

    fn draw(self: &Rc<Self>, root: &gtk::Box) {
        let vm = self.vm.borrow().clone();
        let Some(vm) = vm else { return };
        let top = hbox(token::SPACE_2);
        let title = label(&vm.title, &["x-title"]);
        title.set_hexpand(true);
        top.append(&title);
        if let Some((n, all)) = vm.step {
            top.append(&line(&format!("{n} / {all}"), &["x-caption", "x-dim"]));
        }
        root.append(&top);
        if !vm.text.is_empty() {
            root.append(&label(&vm.text, &[]));
        }
        if let Some(e) = &vm.error {
            root.append(&label(e, &["x-error"]));
        }
        let content = vbox(token::SPACE_3);
        if let Some(c) = &vm.code {
            let l = label(c, if vm.prose { &[] } else { &["x-mono"] });
            l.set_selectable(true);
            l.set_focusable(false);
            if vm.prose {
                // 약관은 글만 스크롤한다. 아래의 동의 스위치가 늘 보여야 한다.
                let max = (token::DIALOG_MAX_HEIGHT / 2.2) as i32;
                let s = gtk::ScrolledWindow::builder().child(&l).hscrollbar_policy(gtk::PolicyType::Never);
                root.append(&s.propagate_natural_height(true).max_content_height(max).build());
            } else {
                content.append(&l);
            }
        }
        for s in &vm.sections {
            if !s.title.is_empty() {
                content.append(&label(&s.title, &["x-title"]));
            }
            for r in &s.rows {
                let (core, id) = (self.core.clone(), vm.id.clone());
                let set = move |key: &str, toml_value| {
                    send(&core, CoreViewIntent::SheetValue { id: id.clone(), key: key.into(), toml_value });
                };
                content.append(&setting_row(&self.core, &self.body, r, RowActions { set: Rc::new(set), labels: None }));
            }
        }
        if content.first_child().is_some() {
            let max = (token::DIALOG_MAX_HEIGHT / 1.6) as i32;
            let s = gtk::ScrolledWindow::builder().child(&content).hscrollbar_policy(gtk::PolicyType::Never);
            root.append(&s.propagate_natural_height(true).max_content_height(max).build());
        }
        let default = buttons(&self.core, &vm.id, &vm.buttons, root);
        self.win.set_default_widget(default.as_ref());
        if let Some(d) = default.filter(|d| d.is_sensitive()) {
            d.grab_focus();
        }
    }
}

// ───────────── 치트시트 (FR-CMD-026) ─────────────

pub struct Cheatsheet {
    core: Core,
    host: Rc<Host>,
    win: gtk::Window,
    title: gtk::Label,
    search: gtk::SearchEntry,
    grid: gtk::Box,
    open: Cell<bool>,
    applying: Cell<bool>,
}

impl Cheatsheet {
    pub fn new(core: Core, host: &Rc<Host>) -> Rc<Self> {
        let win = host.floating("x-cheatsheet", Keys::Take);
        let all = vbox(token::SPACE_3);
        all.add_css_class("x-surface");
        all.add_css_class("x-popup");
        all.set_size_request(token::CHEATSHEET_WIDTH as i32, token::CHEATSHEET_HEIGHT as i32);
        let inner = vbox(token::SPACE_3);
        pad(&inner, token::SPACE_6);
        let (title, search, grid) = (line("", &["x-title"]), gtk::SearchEntry::new(), hbox(token::SPACE_6));
        inner.append(&title);
        inner.append(&search);
        let never = gtk::PolicyType::Never;
        inner.append(&gtk::ScrolledWindow::builder().child(&grid).hscrollbar_policy(never).vexpand(true).build());
        all.append(&inner);
        win.set_child(Some(&all));
        let me = Rc::new(Self {
            core,
            host: host.clone(),
            win,
            title,
            search,
            grid,
            open: Cell::new(false),
            applying: Cell::new(false),
        });
        let m = Rc::downgrade(&me);
        me.search.connect_search_changed(move |e| {
            if let Some(me) = m.upgrade().filter(|me| !me.applying.get()) {
                send(&me.core, CoreViewIntent::CheatsheetSearch { text: e.text().into() });
            }
        });
        let close = |me: &Rc<Self>| {
            if me.open.get() {
                send(&me.core, CoreViewIntent::CheatsheetClose);
            }
        };
        let m = Rc::downgrade(&me);
        me.search.connect_stop_search(move |_| m.upgrade().iter().for_each(close));
        let m = Rc::downgrade(&me);
        me.win.connect_is_active_notify(move |w| {
            if !w.is_active() {
                m.upgrade().iter().for_each(close);
            }
        });
        me
    }

    pub fn apply(self: &Rc<Self>, vm: &CheatSheetVm) {
        if !vm.visible {
            self.open.set(false);
            return self.win.set_visible(false);
        }
        self.title.set_text(&vm.title);
        self.search.set_placeholder_text(Some(&vm.placeholder));
        clear(&self.grid);
        if let Some(e) = &vm.empty {
            self.grid.append(&label(e, &["x-dim"]));
        }
        // 폭에 들어가는 만큼 세로줄을 두고, 가장 짧은 줄에 차례로 쌓는다.
        let n = ((token::CHEATSHEET_WIDTH - 2.0 * token::SPACE_6) / token::CHEATSHEET_COLUMN_MIN).max(1.0) as usize;
        let mut columns: Vec<(usize, gtk::Box)> = (0..n).map(|_| (0, vbox(token::SPACE_4))).collect();
        for g in &vm.groups {
            let b = vbox(2.0);
            b.append(&line(&g.title, &["x-title"]));
            for r in &g.rows {
                let row = hbox(token::SPACE_2);
                let t = line(&r.title, &[]);
                t.set_hexpand(true);
                row.append(&t);
                row.append(&gtk::Label::builder().label(&r.keys).css_classes(["x-mono", "x-dim"]).build());
                let k = gtk::Button::builder().child(&row).css_classes(["flat"]).name(&r.command).build();
                k.update_property(&[gtk::accessible::Property::Label(&format!("{}, {}", r.title, r.keys))]);
                let (core, command) = (self.core.clone(), r.command.clone());
                k.connect_clicked(move |_| {
                    send(&core, CoreViewIntent::CheatsheetRun { command: command.clone() });
                });
                b.append(&k);
            }
            if let Some(c) = columns.iter_mut().min_by_key(|c| c.0) {
                c.0 += g.rows.len() + 2;
                c.1.append(&b);
            }
        }
        for (rows, c) in columns {
            if rows > 0 {
                c.set_size_request(token::CHEATSHEET_COLUMN_MIN as i32, -1);
                c.set_hexpand(true);
                self.grid.append(&c);
            }
        }
        if self.open.replace(true) {
            return;
        }
        self.applying.set(true);
        self.search.set_text(&vm.query);
        self.applying.set(false);
        if let Some(d) = self.host.pointer_display() {
            let (s, a) = (self.host.scale(&self.win), d.work_area);
            let (w, h) = ((token::CHEATSHEET_WIDTH * s) as i32, (token::CHEATSHEET_HEIGHT * s) as i32);
            self.host.place(&self.win, &d, (a.x + (a.w - w) / 2, a.y + (a.h - h) / 2));
        }
        self.win.set_visible(true);
        self.search.grab_focus();
    }
}

/// 파일을 연 앱이 넘긴 `file://` 목록에서 경로만 고른다.
pub fn local_paths(files: &[gio::File]) -> Vec<String> {
    files.iter().filter(|f| f.is_native()).filter_map(|f| f.path()?.to_str().map(String::from)).collect()
}
