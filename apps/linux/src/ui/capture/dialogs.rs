//! 캡처의 보통 창: 화면 읽기 안내 (FR-CAP-094), QR 결과 (067), 기록 (075–080).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::{glib, prelude::*};
use serde_json::{Value, json};
use x_viewmodel::capture::*;

use super::super::sheet::escape_closes;
use super::super::style::token;
use super::super::widgets::*;
use super::{Slot, id_only, menu, send};
use crate::core::Core;

pub struct Dialogs {
    core: Core,
    ask: RefCell<Option<gtk::Window>>,
    qr: RefCell<Option<gtk::Window>>,
    list: Rc<History>,
}

impl Dialogs {
    pub fn new(core: Core) -> Self {
        Self { list: History::new(core.clone()), core, ask: RefCell::default(), qr: RefCell::default() }
    }

    pub fn permission(&self, vm: &PermissionVm) {
        self.ask.take().into_iter().for_each(|w| w.destroy());
        if vm.visible {
            let text = label(&vm.body, &[]);
            let w = self.message("x-capture-permission", &vm.title, &text, &vm.buttons, ("permission", "cancel"));
            *self.ask.borrow_mut() = Some(w);
        }
    }

    pub fn code(&self, vm: &CodeVm) {
        self.qr.take().into_iter().for_each(|w| w.destroy());
        if vm.visible {
            let text = label(&vm.text, &["x-mono"]);
            text.set_selectable(true);
            let w = self.message("x-capture-code", "", &text, &vm.buttons, ("code", "close"));
            *self.qr.borrow_mut() = Some(w);
        }
    }

    pub fn history(&self, vm: HistoryVm) {
        self.list.apply(vm);
    }

    /// 닫기는 `close.1` 버튼과 같다. 창은 모듈의 답이 오면 닫는다.
    fn message(
        &self,
        name: &str,
        title: &str,
        text: &gtk::Label,
        buttons: &[ButtonVm],
        close: (&'static str, &'static str),
    ) -> gtk::Window {
        let b = vbox(token::SPACE_3);
        pad(&b, token::SPACE_6);
        b.set_size_request((token::CAPTURE_DIALOG_WIDTH - 2.0 * token::SPACE_6) as i32, -1);
        if !title.is_empty() {
            b.append(&label(title, &["x-title"]));
        }
        b.append(text);
        let row = hbox(token::SPACE_2);
        row.set_halign(gtk::Align::End);
        for v in buttons {
            let (core, id) = (self.core.clone(), v.id.clone());
            let k = button(&v.label, move || send(&core, close.0, id_only(&id)));
            k.set_widget_name(&format!("button-{}", v.id));
            k.set_sensitive(v.disabled.is_none());
            k.set_tooltip_text(v.disabled.as_deref());
            row.append(&k);
        }
        b.append(&row);
        let title = if title.is_empty() { x_i18n::PRODUCT_NAME } else { title };
        let w = gtk::Window::builder().name(name).title(title).resizable(false).child(&b).build();
        escape_closes(&w);
        let core = self.core.clone();
        w.connect_close_request(move |_| {
            send(&core, close.0, id_only(close.1));
            glib::Propagation::Stop
        });
        w.present();
        w
    }
}

struct History {
    core: Core,
    win: gtk::Window,
    search: gtk::SearchEntry,
    filters: gtk::Box,
    message: gtk::Label,
    grid: gtk::FlowBox,
    scroll: gtk::ScrolledWindow,
    images: RefCell<HashMap<i64, Rc<Slot>>>,
    vm: RefCell<HistoryVm>,
    applying: Cell<bool>,
}

impl History {
    fn new(core: Core) -> Rc<Self> {
        let all = vbox(token::SPACE_2);
        pad(&all, token::SPACE_3);
        let top = hbox(token::SPACE_2);
        let (search, filters) = (gtk::SearchEntry::builder().hexpand(true).build(), hbox(token::SPACE_2));
        top.append(&search);
        top.append(&filters);
        let grid = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .activate_on_single_click(false)
            .valign(gtk::Align::Start)
            .column_spacing(token::SPACE_3 as u32)
            .row_spacing(token::SPACE_3 as u32)
            .max_children_per_line(12)
            .build();
        let never = gtk::PolicyType::Never;
        let scroll = gtk::ScrolledWindow::builder().child(&grid).hscrollbar_policy(never).vexpand(true).build();
        let message = label("", &["x-dim"]);
        message.set_halign(gtk::Align::Center);
        all.append(&top);
        all.append(&message);
        all.append(&scroll);
        let win = gtk::Window::builder()
            .name("x-capture-history")
            .default_width(token::CAPTURE_EDITOR_WIDTH as i32)
            .default_height(token::CAPTURE_EDITOR_HEIGHT as i32)
            .child(&all)
            .build();
        escape_closes(&win);
        let me = Rc::new(Self {
            core,
            win,
            search,
            filters,
            message,
            grid,
            scroll,
            images: RefCell::default(),
            vm: RefCell::default(),
            applying: Cell::new(false),
        });
        let m = Rc::downgrade(&me);
        me.win.connect_close_request(move |_| {
            m.upgrade().into_iter().for_each(|me| me.act(json!({"action": "close"})));
            glib::Propagation::Stop
        });
        let m = Rc::downgrade(&me);
        me.search.connect_search_changed(move |e| {
            if let Some(me) = m.upgrade().filter(|me| !me.applying.get()) {
                me.act(json!({"action": "query", "value": e.text().as_str()}));
            }
        });
        let m = Rc::downgrade(&me);
        me.grid.connect_child_activated(move |_, c| {
            let Some(me) = m.upgrade() else { return };
            let vm = me.vm.borrow();
            if let Some(i) = vm.items.get(c.index() as usize) {
                let first = i.menu.first().map_or("annotate", |b| &b.id);
                me.act(json!({"id": i.id, "action": first}));
            }
        });
        let m = Rc::downgrade(&me);
        me.scroll.connect_edge_reached(move |_, at| {
            if let Some(me) = m.upgrade().filter(|me| at == gtk::PositionType::Bottom && me.vm.borrow().more) {
                me.act(json!({"action": "more"}));
            }
        });
        me
    }

    fn act(&self, v: Value) {
        send(&self.core, "history", v);
    }

    fn apply(self: &Rc<Self>, vm: HistoryVm) {
        let old = self.vm.replace(vm.clone());
        if !vm.visible {
            self.win.set_visible(false);
            self.grid.remove_all();
            self.images.borrow_mut().clear();
            return;
        }
        self.applying.set(true);
        self.win.set_title(Some(&vm.title));
        self.search.set_placeholder_text(Some(&vm.placeholder));
        if !old.visible {
            self.search.set_text(&vm.query);
        }
        self.message.set_text(vm.message.as_deref().unwrap_or_default());
        self.message.set_visible(vm.message.is_some());
        let filters = |v: &HistoryVm| {
            let now = [&v.app, &v.mode, &v.date].map(String::clone);
            (v.apps.clone(), v.modes.clone(), v.dates.clone(), now)
        };
        if !old.visible || filters(&old) != filters(&vm) {
            clear(&self.filters);
            let all = [("app", &vm.apps, &vm.app), ("mode", &vm.modes, &vm.mode), ("date", &vm.dates, &vm.date)];
            all.into_iter().for_each(|(k, options, now)| self.filters.append(&self.filter(k, options, now)));
        }
        if !old.visible || old.items != vm.items {
            // 뒤에 더 붙기만 했으면 앞의 것은 그대로 두어 고른 것과 스크롤이 남는다.
            let same = old.visible && vm.items.starts_with(&old.items);
            if !same {
                self.grid.remove_all();
            }
            self.images.borrow_mut().retain(|id, _| vm.items.iter().any(|i| i.id == *id));
            let skip = if same { old.items.len() } else { 0 };
            vm.items.iter().skip(skip).for_each(|i| self.grid.append(&self.card(i)));
        }
        self.applying.set(false);
        if !old.visible {
            self.win.present();
        }
    }

    fn filter(self: &Rc<Self>, action: &'static str, options: &[(String, String)], now: &str) -> gtk::DropDown {
        let names: Vec<&str> = options.iter().map(|o| o.1.as_str()).collect();
        let keys: Vec<String> = options.iter().map(|o| o.0.clone()).collect();
        let d = gtk::DropDown::from_strings(&names);
        d.set_selected(keys.iter().position(|k| k == now).map_or(gtk::INVALID_LIST_POSITION, |i| i as u32));
        let m = Rc::downgrade(self);
        d.connect_selected_notify(move |d| {
            if let (Some(me), Some(k)) = (m.upgrade(), keys.get(d.selected() as usize)) {
                me.act(json!({"action": action, "value": k}));
            }
        });
        d
    }

    fn card(self: &Rc<Self>, i: &HistoryItemVm) -> gtk::Widget {
        let b = vbox(2.0);
        let (w, h) = (token::CAPTURE_THUMB_WIDTH as i32, (token::CAPTURE_THUMB_MAX_HEIGHT / 1.5) as i32);
        let size = gtk::DrawingArea::builder().content_width(w).content_height(h).build();
        let pic = gtk::Picture::builder().content_fit(gtk::ContentFit::Contain).can_shrink(true).build();
        let slot = self.images.borrow_mut().entry(i.id).or_default().clone();
        pic.set_paintable(i.image.and_then(|r| slot.get(r)).as_ref());
        let o = gtk::Overlay::builder().child(&size).css_classes(["x-tile"]).build();
        o.add_overlay(&pic);
        if i.kept {
            let k = icon("icon.capture.keep", 16.0);
            k.set_halign(gtk::Align::End);
            k.set_valign(gtk::Align::Start);
            o.add_overlay(&k);
        }
        b.append(&o);
        b.append(&line(&i.title, &["x-caption"]));
        b.append(&line(&i.subtitle, &["x-caption", "x-dim"]));
        b.update_property(&[gtk::accessible::Property::Label(&format!("{}, {}", i.title, i.subtitle))]);
        let click = gtk::GestureClick::builder().button(3).build();
        let (m, id, items, at) = (Rc::downgrade(self), i.id, i.menu.clone(), b.downgrade());
        click.connect_pressed(move |_, _, x, y| {
            let (m, Some(b)) = (m.clone(), at.upgrade()) else { return };
            let pick = move |a: &str| {
                m.upgrade().into_iter().for_each(|me| me.act(json!({"id": id, "action": a})));
            };
            menu(&b, Some((x, y)), &items, Rc::new(pick));
        });
        b.add_controller(click);
        b.upcast()
    }
}
