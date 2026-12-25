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
use crate::logic::place_tiles;

const COLUMNS: i32 = 3;

pub struct Panel {
    core: Core,
    host: Rc<Host>,
    win: gtk::Window,
    root: gtk::Box,
    tiles: gtk::Box,
    search: gtk::SearchEntry,
    edit: gtk::ToggleButton,
    body: gtk::Box,
    applying: Cell<bool>,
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
        let vm = PanelVm::default();
        let (tiles, body, top) = (vbox(token::SPACE_3), vbox(token::SPACE_3), hbox(token::SPACE_2));
        pad(&tiles, token::SPACE_4);
        tiles.set_size_request(token::PANEL_WIDTH as i32, -1);
        // 검색 칸은 다시 그려도 남아 있어 치던 글이 끊기지 않는다 (FR-CMD-063).
        let search = gtk::SearchEntry::builder().hexpand(true).name("panel-search").build();
        let edit = gtk::ToggleButton::builder().icon_name("document-edit-symbolic").css_classes(["flat"]).build();
        top.append(&search);
        top.append(&edit);
        let (c, name) = (core.clone(), core.text("shell.linux.menu_settings"));
        top.append(&icon_button("preferences-system-symbolic", &name, move || {
            c.invoke("settings.window.open", json!({}), Origin::Panel);
        }));
        tiles.append(&top);
        tiles.append(&body);
        let me = Rc::new(Self {
            core,
            host: host.clone(),
            win,
            root,
            tiles,
            search,
            edit,
            body,
            applying: Cell::new(false),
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
        let m = Rc::downgrade(&me);
        me.search.connect_search_changed(move |e| {
            if let Some(me) = m.upgrade().filter(|me| !me.applying.get()) {
                me.view(CoreViewIntent::PanelSearch { text: e.text().into() });
            }
        });
        let m = Rc::downgrade(&me);
        me.search.connect_activate(move |_| {
            let Some(me) = m.upgrade() else { return };
            let first = me.vm.borrow().results.iter().find(|r| r.disabled_reason.is_none()).map(|r| r.id.clone());
            first.into_iter().for_each(|command| me.view(CoreViewIntent::PanelRun { command }));
        });
        let m = Rc::downgrade(&me);
        me.edit.connect_toggled(move |_| {
            m.upgrade().filter(|me| !me.applying.get()).into_iter().for_each(|me| me.draw());
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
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

    fn view(&self, i: CoreViewIntent) {
        if let Ok(v) = serde_json::to_value(i) {
            self.core.settings_raw(v);
        }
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
        if changed && self.is_open() {
            self.draw();
        }
        if !self.is_open() {
            self.applying.set(true);
            self.search.set_text(&self.vm.borrow().query);
            self.edit.set_active(false);
            self.applying.set(false);
            self.draw();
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
        if self.tiles.parent().is_none() {
            clear(&self.root);
            self.root.append(&self.tiles);
        }
        let focus = GtkWindowExt::focus(&self.win);
        let searching = focus.as_ref().is_some_and(|f| f.is_ancestor(&self.search));
        let focus = focus.map(|w| w.widget_name());
        clear(&self.body);
        let vm = self.vm.borrow();
        let word = |k: &str| vm.labels.get(k).cloned().unwrap_or_default();
        self.search.set_placeholder_text(Some(&vm.placeholder));
        let editing = self.edit.is_active();
        let name = word(if editing { "done" } else { "edit_tiles" });
        self.edit.set_tooltip_text(Some(&name));
        self.edit.update_property(&[gtk::accessible::Property::Label(&name)]);
        let mut first: Option<gtk::Widget> = None;
        if vm.query.is_empty() {
            first = self.draw_tiles(&vm, editing, focus.as_deref().or(vm.focus_tile.as_deref()));
        } else {
            vm.empty.iter().for_each(|e| self.body.append(&label(e, &["x-dim"])));
            vm.results.iter().for_each(|r| self.body.append(&self.result(r)));
        }
        if !vm.automation.is_empty() {
            self.body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            let core = self.core.clone();
            let k = button("", move || {
                core.invoke("settings.window.open", json!({"path": "receipt"}), Origin::Panel);
            });
            k.set_child(Some(&line(&vm.automation, &["x-caption"])));
            k.add_css_class("flat");
            self.body.append(&k);
        }
        if !vm.recent.is_empty() {
            self.body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            vm.recent.iter().for_each(|r| self.body.append(&line(r, &["x-caption", "x-dim"])));
        }
        self.win.set_default_size(-1, -1);
        if !searching {
            first.into_iter().for_each(|f| {
                f.grab_focus();
            });
        }
    }

    /// 커맨드 검색 결과 한 줄 (FR-CMD-063).
    fn result(&self, r: &RowVm) -> gtk::Button {
        let b = hbox(token::SPACE_2);
        b.append(&icon(&r.icon, 18.0));
        let col = vbox(0.0);
        col.set_hexpand(true);
        col.append(&line(&r.title, &[]));
        r.disabled_reason.iter().for_each(|d| col.append(&line(d, &["x-caption", "x-dim"])));
        b.append(&col);
        b.append(&line(&r.shortcut, &["x-mono", "x-dim"]));
        let k = gtk::Button::builder().child(&b).css_classes(["flat"]).name(&r.id).build();
        k.set_sensitive(r.disabled_reason.is_none());
        let (core, command) = (self.core.clone(), r.id.clone());
        k.connect_clicked(move |_| {
            if let Ok(v) = serde_json::to_value(CoreViewIntent::PanelRun { command: command.clone() }) {
                core.settings_raw(v);
            }
        });
        k
    }

    /// 타일을 그리고, 키보드로 고른 채로 둘 타일을 돌려준다.
    fn draw_tiles(&self, vm: &PanelVm, editing: bool, focus: Option<&str>) -> Option<gtk::Widget> {
        let gap = token::PANEL_TILE_GAP as i32;
        let grid = gtk::Grid::builder().column_spacing(gap).row_spacing(gap).column_homogeneous(true).build();
        let mut first: Option<gtk::Widget> = None;
        let sizes: Vec<(u8, u8)> = vm.tiles.iter().map(|t| (t.cols, t.rows)).collect();
        for (i, (t, at)) in vm.tiles.iter().zip(place_tiles(&sizes, COLUMNS as usize)).enumerate() {
            let k = self.tile(t);
            let hit = focus == Some(t.id.as_str());
            if hit {
                k.add_css_class("x-focus");
            }
            if hit || first.is_none() {
                first = Some(k.clone().upcast());
            }
            let w: gtk::Widget = if editing && !t.id.starts_with("notice.") {
                k.set_sensitive(false);
                self.tile_editor(vm, i, &k)
            } else {
                k.upcast()
            };
            grid.attach(&w, at.0 as i32, at.1 as i32, at.2 as i32, at.3 as i32);
        }
        self.body.append(&grid);
        if editing && !vm.available.is_empty() {
            let list = vbox(0.0);
            let pop = gtk::Popover::builder().child(&list).build();
            for (id, name) in &vm.available {
                let (core, id, p) = (self.core.clone(), id.clone(), pop.downgrade());
                let k = button(name, move || {
                    p.upgrade().into_iter().for_each(|p| p.popdown());
                    if let Ok(v) = serde_json::to_value(CoreViewIntent::PanelTileAdd { id: id.clone() }) {
                        core.settings_raw(v);
                    }
                });
                k.add_css_class("flat");
                list.append(&k);
            }
            let text = vm.labels.get("add_tile").map_or("", |s| s);
            let add = gtk::MenuButton::builder().label(text).popover(&pop).halign(gtk::Align::Start).build();
            self.body.append(&add);
        }
        let menus = self.menus.borrow();
        for t in &vm.tiles {
            let Some(m) = menus.get(&t.id).filter(|m| m.on_tile && !m.items.is_empty()) else { continue };
            self.body.append(&label(&t.title, &["x-caption", "x-dim"]));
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
            self.body.append(&flow);
        }
        first
    }

    /// 타일 구성 편집 (FR-CMD-062). 키보드로도 옮길 수 있게 버튼으로 둔다.
    fn tile_editor(&self, vm: &PanelVm, i: usize, tile: &gtk::Button) -> gtk::Widget {
        let (id, all) = (vm.tiles[i].id.clone(), &vm.tiles);
        let left = i.checked_sub(1).map(|p| all[p].id.clone()).filter(|p| !p.starts_with("notice."));
        let right = (i + 1 < all.len()).then(|| all.get(i + 2).map(|t| t.id.clone()));
        let title = &all[i].title;
        let bar = hbox(0.0);
        bar.set_halign(gtk::Align::End);
        bar.set_valign(gtk::Align::Start);
        let add = |icon: &str, name: &str, intent: Option<CoreViewIntent>| {
            let on = intent.is_some();
            let core = self.core.clone();
            let k = icon_button(icon, name, move || {
                if let Some(Ok(v)) = intent.as_ref().map(serde_json::to_value) {
                    core.settings_raw(v);
                }
            });
            k.add_css_class("x-arrow");
            k.set_sensitive(on);
            bar.append(&k);
        };
        let to = |before| CoreViewIntent::PanelTileMove { id: id.clone(), before };
        add("go-previous-symbolic", title, left.map(|p| to(Some(p))));
        add("go-next-symbolic", title, right.map(to));
        let name = format!("{}, {title}", vm.labels.get("remove_tile").map_or("", |s| s));
        add("list-remove-symbolic", &name, Some(CoreViewIntent::PanelTileRemove { id: id.clone() }));
        let o = gtk::Overlay::builder().child(tile).build();
        o.add_overlay(&bar);
        o.upcast()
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
        let t_is_archive = t.id == "archive";
        let (core, t) = (self.core.clone(), t.clone());
        k.connect_clicked(move |_| core.invoke_json(&t.command, &t.args_json, Origin::Panel));
        if t_is_archive {
            super::archive::accept_drops(&self.core, &k);
        }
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
        if self.vm.borrow().as_window {
            // 붙일 아이콘이 없으면 가운데에 띄운다 (FR-CMD-066).
            return self.host.place(&self.win, &d, (a.x + (a.w - w) / 2, a.y + (a.h - h) / 2));
        }
        let y = if y > a.y + a.h / 2 { a.bottom() - h - gap } else { a.y + gap };
        let x = (x - w / 2).min(a.right() - w - gap).max(a.x + gap);
        self.host.place(&self.win, &d, (x, y.max(a.y)));
    }
}
