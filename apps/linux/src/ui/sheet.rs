//! 공용 시트: 상태 항목의 상세 창, 패널 안 화면, 독립 창 (x_viewmodel::sheet).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::{glib, prelude::*};
use x_core::Origin;
use x_viewmodel::sheet::*;

use super::panel::Panel;
use super::style::{level_class, token};
use super::widgets::*;
use crate::core::Core;

/// 시트 하나의 화면. 검색 칸은 다시 그려도 남아 있어 치던 글이 끊기지 않는다.
pub struct SheetView {
    pub root: gtk::Box,
    core: Core,
    head: gtk::Box,
    search: gtk::SearchEntry,
    body: Body,
    vm: Rc<RefCell<SheetVm>>,
    embedded: bool,
    /// 목록을 내려 본 자리. 다시 그려도 그대로 둔다.
    scroll: Rc<Cell<f64>>,
}

/// 이보다 행이 많으면 스크롤한다.
const LONG: usize = 9;
const LONG_HEIGHT: i32 = 380;
/// 넓은 화면은 패널 폭의 몇 배인가.
const WIDE: f64 = 1.8;

impl SheetView {
    pub fn new(core: &Core, vm: SheetVm, embedded: bool) -> Rc<Self> {
        let root = vbox(token::SPACE_3);
        pad(&root, token::SPACE_4);
        root.set_size_request((token::PANEL_WIDTH * if vm.wide { WIDE } else { 1.0 }) as i32, -1);
        let (head, body) = (vbox(token::SPACE_3), Body::new(token::SPACE_3));
        let search = gtk::SearchEntry::new();
        root.append(&head);
        root.append(&search);
        root.append(&body.root);
        if let Some(s) = &vm.search {
            search.set_text(&s.value);
        }
        let me = Rc::new(Self {
            root,
            core: core.clone(),
            head,
            search,
            body,
            vm: Rc::new(RefCell::new(vm)),
            embedded,
            scroll: Rc::default(),
        });
        let weak = Rc::downgrade(&me);
        me.search.connect_search_changed(move |e| {
            if let Some(me) = weak.upgrade() {
                let id = me.vm.borrow().search.as_ref().map(|s| s.id.clone());
                if let Some(id) = id {
                    me.act(&id, &e.text());
                }
            }
        });
        me.draw();
        me
    }

    pub fn act(&self, id: &str, value: &str) {
        self.core.sheet(&self.vm.borrow(), id, value);
    }

    pub fn set(self: &Rc<Self>, vm: SheetVm) {
        if *self.vm.borrow() != vm {
            *self.vm.borrow_mut() = vm;
            self.draw();
        }
    }

    fn draw(self: &Rc<Self>) {
        let vm = self.vm.borrow().clone();
        clear(&self.head);
        let top = hbox(token::SPACE_2);
        if self.embedded {
            let me = Rc::downgrade(self);
            let name = self.core.text("shell.linux.back");
            top.append(&icon_button("go-previous-symbolic", &name, move || {
                me.upgrade().into_iter().for_each(|me| me.act(SHEET_CLOSED, ""));
            }));
        }
        if !vm.icon.is_empty() {
            top.append(&icon(&vm.icon, 18.0));
        }
        let title = line(&vm.title, &["x-title"]);
        title.set_hexpand(true);
        top.append(&title);
        let value = line(&vm.value, &["x-value", "x-number"]);
        level_class(vm.level).into_iter().for_each(|c| value.add_css_class(c));
        top.append(&value);
        self.head.append(&top);
        if !vm.subtitle.is_empty() {
            self.head.append(&label(&vm.subtitle, &["x-caption", "x-dim"]));
        }
        // 묶음이 바뀔 때마다 줄을 바꾼다.
        let mut group: Option<(String, gtk::Box)> = None;
        for t in &vm.tabs {
            if group.as_ref().is_none_or(|g| g.0 != t.group) {
                let row = hbox(token::SPACE_1);
                self.head.append(&row);
                group = Some((t.group.clone(), row));
            }
            let (me, id) = (Rc::downgrade(self), t.id.clone());
            let b = button(&t.label, move || me.upgrade().into_iter().for_each(|me| me.act(&id, "")));
            b.add_css_class("x-tab");
            if t.selected {
                b.add_css_class("x-on");
            }
            if t.locked {
                b.set_tooltip_text(Some(&self.core.text("shell.linux.locked")));
                b.add_css_class("x-dim");
            }
            let pressed = if t.selected { gtk::AccessibleTristate::True } else { gtk::AccessibleTristate::False };
            b.update_state(&[gtk::accessible::State::Pressed(pressed)]);
            if let Some((_, row)) = &group {
                row.append(&b);
            }
        }
        if let Some(c) = &vm.chart {
            self.head.append(&chart(c));
        }
        self.search.set_visible(vm.search.is_some());
        if let Some(s) = &vm.search {
            self.search.set_placeholder_text(Some(&s.placeholder));
        }
        let me = Rc::downgrade(self);
        self.body.draw(move |root| {
            if let Some(me) = me.upgrade() {
                me.rows(root);
            }
        });
    }

    fn rows(self: &Rc<Self>, root: &gtk::Box) {
        let vm = self.vm.borrow().clone();
        let list = vbox(token::SPACE_3);
        for s in vm.sections.iter().filter(|s| !s.rows.is_empty()) {
            let b = vbox(token::SPACE_2);
            if !s.title.is_empty() {
                b.append(&label(&s.title, &["x-caption", "x-dim"]));
            }
            s.rows.iter().for_each(|r| b.append(&self.row(r)));
            list.append(&b);
        }
        if vm.wide || vm.sections.iter().map(|s| s.rows.len()).sum::<usize>() > LONG {
            let s = gtk::ScrolledWindow::builder().child(&list).hscrollbar_policy(gtk::PolicyType::Never);
            let s = s.height_request(LONG_HEIGHT).build();
            let (adj, at, want) = (s.vadjustment(), self.scroll.clone(), Cell::new(Some(self.scroll.get())));
            // 줄의 높이가 정해진 뒤에야 옮길 수 있다.
            adj.connect_changed(move |a| {
                if a.upper() > a.page_size()
                    && let Some(v) = want.take()
                {
                    a.set_value(v);
                }
            });
            adj.connect_value_changed(move |a| at.set(a.value()));
            root.append(&s);
        } else {
            root.append(&list);
        }
        if !vm.buttons.is_empty() {
            let flow = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).build();
            for b in &vm.buttons {
                flow.append(&self.button(b));
            }
            root.append(&flow);
        }
        if !vm.note.is_empty() {
            root.append(&label(&vm.note, &["x-caption", "x-dim"]));
        }
    }

    fn button(self: &Rc<Self>, b: &SheetButtonVm) -> gtk::Button {
        let (me, vm) = (Rc::downgrade(self), b.clone());
        let k = button(&b.label, move || {
            let Some(me) = me.upgrade() else { return };
            match &vm.save_as {
                None => me.act(&vm.id, ""),
                Some(name) => {
                    let win = me.root.root().and_downcast::<gtk::Window>();
                    let d = gtk::FileDialog::builder().initial_name(name).build();
                    let id = vm.id.clone();
                    d.save(win.as_ref(), None::<&gtk::gio::Cancellable>, move |r| {
                        if let Some(p) = r.ok().and_then(|f| f.path()) {
                            me.act(&id, &p.to_string_lossy());
                        }
                    });
                }
            }
        });
        k.set_widget_name(&b.id);
        if b.destructive {
            k.add_css_class("x-critical");
        }
        k
    }

    fn row(self: &Rc<Self>, r: &SheetRowVm) -> gtk::Box {
        let (all, b) = (vbox(2.0), hbox(token::SPACE_2));
        if let Some(on) = r.check {
            let k = gtk::CheckButton::builder().active(on).name(&r.id).valign(gtk::Align::Center).build();
            k.update_property(&[gtk::accessible::Property::Label(&r.title)]);
            let (me, id) = (Rc::downgrade(self), r.id.clone());
            k.connect_toggled(move |k| {
                let on = if k.is_active() { "true" } else { "false" };
                me.upgrade().into_iter().for_each(|me| me.act(&id, on));
            });
            b.append(&k);
        }
        let col = vbox(2.0);
        col.set_hexpand(true);
        let level = level_class(r.level);
        let title = label(&r.title, &[]);
        if r.value.is_empty() {
            level.into_iter().for_each(|c| title.add_css_class(c));
        }
        col.append(&title);
        if !r.subtitle.is_empty() {
            col.append(&label(&r.subtitle, &["x-caption", "x-dim"]));
        }
        b.append(&col);
        if !r.value.is_empty() {
            let v = label(&r.value, &["x-number"]);
            v.set_xalign(1.0);
            level.into_iter().for_each(|c| v.add_css_class(c));
            b.append(&v);
        }
        if let Some(c) = &r.control {
            let (me, id) = (Rc::downgrade(self), r.id.clone());
            let set = Rc::new(move |i: Input| {
                let Some(me) = me.upgrade() else { return };
                match i {
                    Input::Toggle(on) => me.act(&id, if on { "true" } else { "false" }),
                    Input::Number(s) | Input::Choice(s) | Input::Text(s) | Input::List(s) => me.act(&id, &s),
                    Input::Press(None) => me.act(&id, "true"),
                    Input::Press(Some((c, args))) => me.core.invoke_json(&c, &args, Origin::Panel),
                }
            });
            b.append(&self.body.control(&r.id, &r.title, c, set));
        }
        if !r.actions.is_empty() {
            let (menu, pop) = (vbox(0.0), gtk::Popover::new());
            for a in &r.actions {
                let k = self.button(a);
                k.add_css_class("flat");
                let p = pop.downgrade();
                k.connect_clicked(move |_| p.upgrade().into_iter().for_each(|p| p.popdown()));
                menu.append(&k);
            }
            pop.set_child(Some(&menu));
            let m = gtk::MenuButton::builder().icon_name("view-more-symbolic").popover(&pop).css_classes(["flat"]);
            let m = m.tooltip_text(self.core.text("shell.linux.more")).valign(gtk::Align::Center).build();
            m.set_widget_name(&format!("{}/more", r.id));
            b.append(&m);
        }
        all.append(&b);
        if let Some(f) = r.fraction {
            let p = gtk::ProgressBar::builder().fraction(f64::from(f.clamp(0.0, 1.0))).build();
            level.into_iter().for_each(|c| p.add_css_class(c));
            all.append(&p);
        }
        all
    }
}

struct Open {
    view: Rc<SheetView>,
    /// 독립 창. 패널 안에 있으면 없다.
    window: Option<gtk::Window>,
}

/// 시트를 놓을 곳: 열린 패널 안이거나 독립 창이다. SNI는 항목의 화면 자리를 알려 주지 않으므로
/// 상태 항목에 붙는 시트도 창으로 띄운다.
pub struct Sheets {
    core: Core,
    panel: Rc<Panel>,
    open: RefCell<HashMap<String, Open>>,
    closing: Cell<bool>,
}

impl Sheets {
    pub fn new(core: Core, panel: &Rc<Panel>) -> Rc<Self> {
        Rc::new(Self { core, panel: panel.clone(), open: RefCell::default(), closing: Cell::new(false) })
    }

    pub fn apply(self: &Rc<Self>, vm: SheetVm) {
        let id = vm.id.clone();
        if !vm.visible {
            return self.dismiss(&id);
        }
        let embedded = vm.anchor == "panel" && self.panel.is_open();
        let same = self.open.borrow().get(&id).filter(|o| o.window.is_none() == embedded).map(|o| {
            if let Some(w) = &o.window {
                w.set_title(Some(&vm.title));
            }
            o.view.clone()
        });
        if let Some(v) = same {
            return v.set(vm);
        }
        self.dismiss(&id);
        let title = vm.title.clone();
        let view = SheetView::new(&self.core, vm, embedded);
        let window = (!embedded).then(|| {
            let w = gtk::Window::builder().title(&title).resizable(false).child(&view.root).build();
            w.add_css_class("x-sheet");
            let me = Rc::downgrade(self);
            let name = id.clone();
            w.connect_close_request(move |_| {
                if let Some(me) = me.upgrade().filter(|m| !m.closing.get()) {
                    // 사용자가 닫았다. 코어도 갱신을 멈추게 알린다.
                    if let Some(o) = me.open.borrow_mut().remove(&name) {
                        o.view.act(SHEET_CLOSED, "");
                    }
                }
                glib::Propagation::Proceed
            });
            escape_closes(&w);
            w.present();
            w
        });
        if embedded {
            self.panel.embed(Some(view.clone()));
        }
        self.open.borrow_mut().insert(id, Open { view, window });
    }

    fn dismiss(&self, id: &str) {
        let Some(o) = self.open.borrow_mut().remove(id) else { return };
        self.closing.set(true);
        match o.window {
            Some(w) => w.close(),
            None => self.panel.embed(None),
        }
        self.closing.set(false);
    }
}

pub fn escape_closes(w: &gtk::Window) {
    let k = gtk::EventControllerKey::new();
    let win = w.downgrade();
    k.connect_key_pressed(move |_, k, _, _| {
        if k == gtk::gdk::Key::Escape {
            win.upgrade().into_iter().for_each(|w| w.close());
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    w.add_controller(k);
}
