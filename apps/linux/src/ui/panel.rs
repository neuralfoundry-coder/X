//! X 패널 (specs/10 §4.7). 타일은 커맨드에 이어져 있다.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::{gdk, glib, prelude::*};
use serde_json::json;
use x_core::Origin;
use x_viewmodel::sheet::{ActionsVm, SHEET_CLOSED};
use x_viewmodel::*;

use super::host::{Host, Keys};
use super::sheet::SheetView;
use super::style::token;
use super::widgets::*;
use crate::core::Core;

const COLUMNS: i32 = 3;

pub struct Panel {
    core: Core,
    host: Rc<Host>,
    win: gtk::Window,
    root: gtk::Box,
    vm: RefCell<PanelVm>,
    menus: RefCell<HashMap<String, ActionsVm>>,
    sheet: RefCell<Option<Rc<SheetView>>>,
    /// 상태 항목을 누른 자리. 단축키로 열었으면 없다.
    anchor: Cell<Option<(i32, i32)>>,
}

impl Panel {
    pub fn new(core: Core, host: &Rc<Host>) -> Rc<Self> {
        let win = host.floating("x-panel", Keys::Take);
        let root = vbox(0.0);
        root.add_css_class("x-surface");
        root.add_css_class("x-popup");
        win.set_child(Some(&root));
        let vm = PanelVm { visible: false, tiles: Vec::new(), recent: Vec::new() };
        let me = Rc::new(Self {
            core,
            host: host.clone(),
            win,
            root,
            vm: RefCell::new(vm),
            menus: RefCell::default(),
            sheet: RefCell::default(),
            anchor: Cell::new(None),
        });
        let m = Rc::downgrade(&me);
        me.win.connect_is_active_notify(move |w| {
            if let Some(me) = m.upgrade().filter(|_| w.is_visible() && !w.is_active()) {
                me.close();
            }
        });
        let keys = gtk::EventControllerKey::new();
        let m = Rc::downgrade(&me);
        keys.connect_key_pressed(move |_, k, _, _| match (k, m.upgrade()) {
            (gdk::Key::Escape, Some(me)) => {
                let sheet = me.sheet.borrow().clone();
                match sheet {
                    Some(s) => s.act(SHEET_CLOSED, ""),
                    None => me.close(),
                }
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        me.win.add_controller(keys);
        me
    }

    pub fn is_open(&self) -> bool {
        self.win.is_visible()
    }

    pub fn set_anchor(&self, at: Option<(i32, i32)>) {
        self.anchor.set(at);
    }

    fn close(&self) {
        if !self.win.is_visible() {
            return;
        }
        self.win.set_visible(false);
        if let Some(s) = self.sheet.take() {
            s.act(SHEET_CLOSED, "");
        }
        self.core.panel(false);
    }

    pub fn apply(&self, vm: PanelVm) {
        let (open, changed) = (vm.visible, *self.vm.borrow() != vm);
        *self.vm.borrow_mut() = vm;
        if !open {
            return self.close();
        }
        if changed || !self.is_open() {
            self.draw();
        }
        if !self.is_open() {
            self.place();
            self.win.present();
            self.anchor.set(None);
        }
    }

    pub fn menu(&self, vm: ActionsVm) {
        let on_tile = vm.on_tile;
        self.menus.borrow_mut().insert(vm.target.clone(), vm);
        if on_tile && self.is_open() {
            self.draw();
        }
    }

    pub fn embed(&self, s: Option<Rc<SheetView>>) {
        *self.sheet.borrow_mut() = s;
        self.draw();
    }

    fn draw(&self) {
        // 시트는 스스로 다시 그린다.
        if let Some(s) = &*self.sheet.borrow() {
            if s.root.parent().is_none() {
                clear(&self.root);
                self.root.append(&s.root);
            }
            return self.win.set_default_size(-1, -1);
        }
        let focus = GtkWindowExt::focus(&self.win).map(|w| w.widget_name());
        clear(&self.root);
        let b = vbox(token::SPACE_3);
        pad(&b, token::SPACE_4);
        b.set_size_request(token::PANEL_WIDTH as i32, -1);
        let top = hbox(token::SPACE_2);
        let t = line(x_i18n::PRODUCT_NAME, &["x-title"]);
        t.set_hexpand(true);
        top.append(&t);
        let core = self.core.clone();
        let name = self.core.text("shell.linux.menu_settings");
        top.append(&icon_button("preferences-system-symbolic", &name, move || {
            core.invoke("settings.window.open", json!({}), Origin::Panel);
        }));
        b.append(&top);
        let gap = token::PANEL_TILE_GAP as i32;
        let grid = gtk::Grid::builder().column_spacing(gap).row_spacing(gap).column_homogeneous(true).build();
        let vm = self.vm.borrow();
        let mut first = None;
        for (i, t) in vm.tiles.iter().enumerate() {
            let k = self.tile(t);
            grid.attach(&k, i as i32 % COLUMNS, i as i32 / COLUMNS, 1, 1);
            if focus.as_ref().is_some_and(|f| *f == t.id) || first.is_none() {
                first = Some(k);
            }
        }
        b.append(&grid);
        let menus = self.menus.borrow();
        for t in &vm.tiles {
            let Some(m) = menus.get(&t.id).filter(|m| m.on_tile && !m.items.is_empty()) else { continue };
            b.append(&label(&t.title, &["x-caption", "x-dim"]));
            let flow = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).build();
            for a in &m.items {
                let (core, a2) = (self.core.clone(), a.clone());
                let k = button(&a.label, move || core.invoke_json(&a2.command, &a2.args_json, Origin::Panel));
                k.add_css_class("x-tab");
                if a.selected {
                    k.add_css_class("x-on");
                }
                flow.append(&k);
            }
            b.append(&flow);
        }
        if !vm.recent.is_empty() {
            b.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            vm.recent.iter().for_each(|r| b.append(&line(r, &["x-caption", "x-dim"])));
        }
        self.root.append(&b);
        self.win.set_default_size(-1, -1);
        first.into_iter().for_each(|f| {
            f.grab_focus();
        });
    }

    fn tile(&self, t: &TileVm) -> gtk::Button {
        let b = vbox(token::SPACE_1);
        b.set_valign(gtk::Align::Center);
        b.append(&icon(&t.icon, 22.0));
        let name = line(&t.title, &["x-caption"]);
        name.set_xalign(0.5);
        b.append(&name);
        if !t.subtitle.is_empty() {
            let s = line(&t.subtitle, &["x-caption", "x-dim"]);
            s.set_xalign(0.5);
            b.append(&s);
        }
        let k = gtk::Button::builder().child(&b).css_classes(["x-tile"]).name(&t.id).tooltip_text(&t.subtitle).build();
        match t.state {
            TileState::On => k.add_css_class("x-on"),
            TileState::Attention => k.add_css_class("x-attention"),
            TileState::Unavailable => k.set_sensitive(false),
            TileState::Off | TileState::Busy => {}
        }
        k.update_property(&[gtk::accessible::Property::Label(&format!("{} {}", t.title, t.subtitle))]);
        let (core, t) = (self.core.clone(), t.clone());
        k.connect_clicked(move |_| core.invoke_json(&t.command, &t.args_json, Origin::Panel));
        k
    }

    /// 누른 자리에 가장 가까운 화면 구석 쪽, 자리를 모르면 오른쪽 위.
    fn place(&self) {
        let at = self.anchor.get();
        let d = at.and_then(|p| self.host.display_at(p)).or_else(|| self.host.active_display());
        let Some(d) = d else { return };
        let ((w, h), a) = (self.host.natural_size(&self.root), d.work_area);
        let gap = token::SPACE_2 as i32;
        let (x, y) = at.unwrap_or((a.right(), a.y));
        let y = if y > a.y + a.h / 2 { a.bottom() - h - gap } else { a.y + gap };
        let x = (x - w / 2).min(a.right() - w - gap).max(a.x + gap);
        self.host.place(&self.win, &d, (x, y.max(a.y)));
    }
}
