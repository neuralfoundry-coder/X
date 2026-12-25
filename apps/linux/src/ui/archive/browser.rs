//! 압축 파일 탐색 창 (FR-ARC-030–036). 모듈은 보이는 근처의 행만 보낸다.
//! 표는 전체 행 수만큼 빈 자리를 두고, 그릴 때 내용이 없는 자리가 있으면 그 범위를 다시 달라고 한다.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use gtk::{gdk, glib, prelude::*};
use serde_json::{Value, json};
use x_viewmodel::archive::*;

use super::super::style::token;
use super::super::widgets::*;
use super::MODULE;
use crate::core::Core;

mod slots {
    use std::cell::Cell;

    use gtk::{gio, glib, prelude::*, subclass::prelude::*};

    #[derive(Default)]
    pub struct Imp(Cell<u32>);

    #[glib::object_subclass]
    impl ObjectSubclass for Imp {
        const NAME: &'static str = "XArchiveSlots";
        type Type = Slots;
        type Interfaces = (gio::ListModel,);
    }
    impl ObjectImpl for Imp {}
    impl ListModelImpl for Imp {
        fn item_type(&self) -> glib::Type {
            glib::Object::static_type()
        }
        fn n_items(&self) -> u32 {
            self.0.get()
        }
        fn item(&self, i: u32) -> Option<glib::Object> {
            (i < self.0.get()).then(glib::Object::new)
        }
    }

    glib::wrapper! {
        /// 자리만 있는 목록. 내용은 자리 번호로 따로 찾는다.
        pub struct Slots(ObjectSubclass<Imp>) @implements gio::ListModel;
    }

    impl Default for Slots {
        fn default() -> Self {
            glib::Object::new()
        }
    }

    impl Slots {
        /// `at`부터 `removed`개를 빼고 `added`개를 넣는다.
        pub fn splice(&self, at: u32, removed: u32, added: u32) {
            let n = &self.imp().0;
            n.set(n.get() - removed + added);
            self.items_changed(at, removed, added);
        }
    }
}

pub struct Browser {
    core: Core,
    id: u64,
    win: gtk::Window,
    notice: gtk::Label,
    search: gtk::SearchEntry,
    extract: gtk::Button,
    extract_all: gtk::Button,
    view: gtk::ColumnView,
    slots: slots::Slots,
    selection: gtk::MultiSelection,
    status: gtk::Label,
    encoding_label: gtk::Label,
    encoding: gtk::DropDown,
    preview: gtk::Box,
    vm: RefCell<Option<BrowserVm>>,
    /// 지금까지 받은 행의 경로. 스크롤로 범위를 벗어난 선택을 잃지 않으려고 둔다.
    paths: RefCell<BTreeMap<u32, String>>,
    selected: RefCell<HashSet<String>>,
    /// 화면에 걸려 있는 칸.
    cells: RefCell<Vec<(glib::WeakRef<gtk::ColumnViewCell>, String)>>,
    asked: Cell<Option<u32>>,
    applying: Cell<bool>,
}

impl Browser {
    pub fn new(core: &Core, id: u64) -> Rc<Self> {
        let slots = slots::Slots::default();
        let selection = gtk::MultiSelection::new(Some(slots.clone()));
        let view = gtk::ColumnView::builder().model(&selection).name("entries").hexpand(true).build();
        let all = vbox(token::SPACE_2);
        pad(&all, token::SPACE_3);
        let win = gtk::Window::builder()
            .name("x-archive-browser")
            .default_width(token::ARCHIVE_BROWSER_WIDTH as i32)
            .default_height(token::ARCHIVE_BROWSER_HEIGHT as i32)
            .child(&all)
            .build();
        let me = Rc::new(Self {
            core: core.clone(),
            id,
            win,
            notice: label("", &["x-warning"]),
            search: gtk::SearchEntry::builder().hexpand(true).build(),
            extract: gtk::Button::builder().name("extract").build(),
            extract_all: gtk::Button::builder().name("extract-all").build(),
            view,
            slots,
            selection,
            status: line("", &["x-caption", "x-dim"]),
            encoding_label: line("", &["x-caption", "x-dim"]),
            encoding: gtk::DropDown::from_strings(&[]),
            preview: vbox(token::SPACE_2),
            vm: RefCell::default(),
            paths: RefCell::default(),
            selected: RefCell::default(),
            cells: RefCell::default(),
            asked: Cell::new(None),
            applying: Cell::new(false),
        });
        let top = hbox(token::SPACE_2);
        top.append(&me.search);
        top.append(&me.extract);
        top.append(&me.extract_all);
        let middle = hbox(token::SPACE_3);
        middle.set_vexpand(true);
        middle.append(&gtk::ScrolledWindow::builder().child(&me.view).hexpand(true).build());
        me.preview.set_size_request(token::ARCHIVE_PREVIEW_WIDTH as i32, -1);
        middle.append(&me.preview);
        let bottom = hbox(token::SPACE_2);
        me.status.set_hexpand(true);
        bottom.append(&me.status);
        bottom.append(&me.encoding_label);
        bottom.append(&me.encoding);
        all.append(&top);
        all.append(&me.notice);
        all.append(&middle);
        all.append(&bottom);
        me.connect();
        me
    }

    fn send(&self, name: &str, mut extra: Value) {
        extra["id"] = json!(self.id);
        extra["intent"] = json!(name);
        self.core.module(MODULE, "browser", extra);
    }

    fn connect(self: &Rc<Self>) {
        macro_rules! with {
            ($me:ident, $body:expr) => {{
                let m = Rc::downgrade(self);
                move |_| {
                    if let Some($me) = m.upgrade().filter(|me| !me.applying.get()) {
                        $body
                    }
                }
            }};
        }
        let m = Rc::downgrade(self);
        self.win.connect_close_request(move |_| {
            m.upgrade().into_iter().for_each(|me| me.send("close", json!({})));
            glib::Propagation::Stop
        });
        self.search.connect_search_changed(with!(me, me.send("search", json!({"text": me.search.text().as_str()}))));
        self.search.connect_stop_search(with!(me, {
            me.view.grab_focus();
        }));
        self.extract.connect_clicked(with!(me, me.extract_selected()));
        self.extract_all.connect_clicked(with!(me, me.send("extract_all", json!({}))));
        self.encoding.connect_selected_notify(with!(me, {
            let i = me.encoding.selected() as usize;
            let v = me.vm.borrow().as_ref().and_then(|v| Some(v.encodings.get(i)?.value.clone()));
            v.into_iter().for_each(|v| me.send("encoding", json!({"value": v})));
        }));
        let m = Rc::downgrade(self);
        self.selection.connect_selection_changed(move |_, _, _| {
            if let Some(me) = m.upgrade().filter(|me| !me.applying.get()) {
                let chosen = me.positions().into_iter().filter_map(|i| me.paths.borrow().get(&i).cloned()).collect();
                *me.selected.borrow_mut() = chosen;
                me.update_buttons();
                me.send("select", json!({"paths": *me.selected.borrow()}));
            }
        });
        let m = Rc::downgrade(self);
        self.view.connect_activate(move |_, i| {
            if let Some(me) = m.upgrade()
                && let Some(e) = me.entry(i)
            {
                me.send("open", json!({"path": e.path}));
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let m = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, k, _, held| {
            let handled = m.upgrade().is_some_and(|me| me.key(k, held));
            if handled { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });
        self.view.add_controller(keys);
        let find = gtk::EventControllerKey::new();
        let m = Rc::downgrade(self);
        find.connect_key_pressed(move |_, k, _, held| {
            let on = held.contains(gdk::ModifierType::CONTROL_MASK) && matches!(k, gdk::Key::f | gdk::Key::F);
            match m.upgrade().filter(|_| on) {
                Some(me) => {
                    me.search.grab_focus();
                    glib::Propagation::Stop
                }
                None => glib::Propagation::Proceed,
            }
        });
        self.win.add_controller(find);
    }

    fn positions(&self) -> Vec<u32> {
        let s = self.selection.selection();
        gtk::BitsetIter::init_first(&s)
            .map(|(it, first)| std::iter::once(first).chain(it).collect())
            .unwrap_or_default()
    }

    fn entry(&self, i: u32) -> Option<EntryRowVm> {
        let vm = self.vm.borrow();
        let vm = vm.as_ref()?;
        vm.rows.get(i.checked_sub(vm.offset)? as usize).cloned()
    }

    fn key(&self, k: gdk::Key, held: gdk::ModifierType) -> bool {
        if held.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) {
            return false;
        }
        let one = self.positions().first().and_then(|i| self.entry(*i));
        match (k, one) {
            (gdk::Key::space, Some(e)) => {
                let shown = self.vm.borrow().as_ref().and_then(|v| Some(v.preview.as_ref()?.path == e.path));
                if shown == Some(true) {
                    self.send("close_preview", json!({}));
                } else {
                    self.send("preview", json!({"path": e.path}));
                }
            }
            (gdk::Key::Return | gdk::Key::KP_Enter, Some(_)) => self.extract_selected(),
            (gdk::Key::Left, Some(e)) if e.expanded => self.send("toggle", json!({"path": e.path})),
            (gdk::Key::Right, Some(e)) if e.dir && !e.expanded => self.send("toggle", json!({"path": e.path})),
            _ => return false,
        }
        true
    }

    /// 아직 받지 못한 행이 섞인 선택으로는 풀지 않는다. 일부만 풀리고도 다 푼 것처럼 보이기 때문이다.
    fn complete(&self) -> bool {
        let (p, known) = (self.positions(), self.paths.borrow());
        !p.is_empty() && p.iter().all(|i| known.contains_key(i))
    }

    fn everything(&self) -> bool {
        let searching = self.vm.borrow().as_ref().is_none_or(|v| !v.search.is_empty());
        let n = self.slots.n_items();
        !searching && n > 0 && self.selection.selection().size() == u64::from(n)
    }

    fn update_buttons(&self) {
        self.extract.set_sensitive(self.complete() || self.everything());
    }

    fn extract_selected(&self) {
        if self.everything() {
            self.send("extract_all", json!({}));
        } else if self.complete() {
            self.send("extract", json!({"paths": *self.selected.borrow()}));
        }
    }

    pub fn dismiss(&self) {
        self.win.destroy();
    }

    pub fn apply(self: &Rc<Self>, vm: BrowserVm) {
        self.applying.set(true);
        let old = self.vm.replace(Some(vm.clone()));
        self.asked.set(None);
        self.win.set_title(Some(&vm.title));
        self.notice.set_text(&vm.notice);
        self.notice.set_visible(!vm.notice.is_empty());
        self.search.set_placeholder_text(Some(&vm.search_label));
        // 입력하는 동안에는 늦게 온 글자로 덮지 않는다.
        if !self.search.has_focus() && self.search.focus_child().is_none() && self.search.text() != vm.search {
            self.search.set_text(&vm.search);
        }
        self.extract.set_label(&vm.extract_selected);
        self.extract_all.set_label(&vm.extract_all);
        self.status.set_text(&vm.status);
        if old.as_ref().is_none_or(|o| o.columns != vm.columns) {
            self.draw_columns(&vm.columns);
        }
        let order = if vm.descending { gtk::SortType::Descending } else { gtk::SortType::Ascending };
        let columns = self.view.columns();
        let sorted = (0..columns.n_items())
            .filter_map(|i| columns.item(i).and_downcast::<gtk::ColumnViewColumn>())
            .find(|c| c.id().is_some_and(|i| i == vm.sort));
        self.view.sort_by_column(sorted.as_ref(), order);
        self.place_rows(old.as_ref(), &vm);
        self.refill();
        self.update_buttons();
        self.encoding.set_visible(!vm.encodings.is_empty());
        self.encoding_label.set_visible(!vm.encodings.is_empty());
        self.encoding_label.set_text(&vm.encoding_label);
        if old.as_ref().is_none_or(|o| o.encodings != vm.encodings) {
            let names: Vec<&str> = vm.encodings.iter().map(|o| o.label.as_str()).collect();
            self.encoding.set_model(Some(&gtk::StringList::new(&names)));
        }
        let at = vm.encodings.iter().position(|o| o.value == vm.encoding);
        self.encoding.set_selected(at.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32));
        if old.as_ref().is_none_or(|o| o.preview != vm.preview) {
            self.draw_preview(vm.preview.as_ref());
        }
        self.applying.set(false);
        if old.is_none() {
            self.win.present();
            self.view.grab_focus();
        }
    }

    /// 자리 수를 맞춘다. 펼치고 접을 때는 바뀐 곳만 넣고 빼서 스크롤이 움직이지 않게 한다.
    fn place_rows(&self, old: Option<&BrowserVm>, vm: &BrowserVm) {
        let mut paths = self.paths.borrow_mut();
        let first = |p: &BTreeMap<u32, String>| {
            vm.rows.iter().zip(vm.offset..).find(|(r, i)| p.get(i).is_some_and(|x| *x != r.path)).map(|(_, i)| i)
        };
        let (was, now) = (self.slots.n_items(), vm.total);
        let same_list = old.is_some_and(|o| {
            (&o.search, &o.sort, o.descending, &o.encoding) == (&vm.search, &vm.sort, vm.descending, &vm.encoding)
        });
        let split = first(&paths);
        if !same_list || (split.is_none() && was != now) {
            paths.clear();
            self.slots.splice(0, was, now);
        } else if let Some(at) = split {
            paths.retain(|i, _| *i < at);
            let at = at.min(was).min(now);
            if now > was {
                self.slots.splice(at, 0, now - was);
            } else {
                self.slots.splice(at, was - now, 0);
            }
        }
        paths.extend(vm.rows.iter().zip(vm.offset..).map(|(r, i)| (i, r.path.clone())));
        // 자리가 밀렸을 수 있으므로 고른 것을 경로로 다시 맞춘다.
        let chosen = self.selected.borrow();
        let set = gtk::Bitset::new_empty();
        paths.iter().filter(|(_, p)| chosen.contains(*p)).for_each(|(i, _)| {
            set.add(*i);
        });
        drop(paths);
        self.selection.set_selection(&set, &gtk::Bitset::new_range(0, now.max(1)));
    }

    // ───────── 칸 ─────────

    fn draw_columns(self: &Rc<Self>, all: &[ColumnVm]) {
        let columns = self.view.columns();
        while let Some(c) = columns.item(0).and_downcast::<gtk::ColumnViewColumn>() {
            self.view.remove_column(&c);
        }
        for c in all {
            let f = gtk::SignalListItemFactory::new();
            let (m, id) = (Rc::downgrade(self), c.id.clone());
            f.connect_bind(move |_, i| {
                if let (Some(me), Some(i)) = (m.upgrade(), i.downcast_ref::<gtk::ColumnViewCell>()) {
                    me.fill(i, &id);
                    me.cells.borrow_mut().push((i.downgrade(), id.clone()));
                }
            });
            let m = Rc::downgrade(self);
            f.connect_unbind(move |_, i| {
                if let (Some(me), Some(i)) = (m.upgrade(), i.downcast_ref::<gtk::ColumnViewCell>()) {
                    me.cells.borrow_mut().retain(|c| c.0.upgrade().is_some_and(|c| c != *i));
                }
            });
            let col = gtk::ColumnViewColumn::builder().id(&c.id).title(&c.label).factory(&f).resizable(true).build();
            match c.id.as_str() {
                "name" => col.set_expand(true),
                "modified" => col.set_fixed_width(140),
                "encrypted" => col.set_fixed_width(56),
                _ => col.set_fixed_width(88),
            }
            // 머리글을 누르면 GTK가 정렬 방향을 바꾸며 부른다. 실제 정렬은 모듈이 한다.
            col.set_sorter(Some(&gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal)));
            self.view.append_column(&col);
        }
        if let Some(s) = self.view.sorter().and_downcast::<gtk::ColumnViewSorter>() {
            let (m, waiting) = (Rc::downgrade(self), Rc::new(Cell::new(false)));
            s.connect_changed(move |s, _| {
                let Some(me) = m.upgrade().filter(|me| !me.applying.get()) else { return };
                let Some(id) = s.primary_sort_column().and_then(|c| c.id()) else { return };
                // 한 번 누를 때 여러 번 불릴 수 있어 묶는다.
                if !waiting.replace(true) {
                    let waiting = waiting.clone();
                    glib::idle_add_local_once(move || {
                        waiting.set(false);
                        me.send("sort", json!({"column": id.as_str()}));
                    });
                }
            });
        }
    }

    fn refill(self: &Rc<Self>) {
        let cells: Vec<_> = self.cells.borrow().iter().filter_map(|c| Some((c.0.upgrade()?, c.1.clone()))).collect();
        cells.iter().for_each(|(c, id)| self.fill(c, id));
    }

    fn fill(self: &Rc<Self>, cell: &gtk::ColumnViewCell, column: &str) {
        let at = cell.position();
        let Some(e) = self.entry(at) else {
            cell.set_child(None::<&gtk::Widget>);
            return self.want(at);
        };
        let text = |t: &str, right: bool| {
            let l = line(t, &["x-number"]);
            l.set_xalign(if right { 1.0 } else { 0.0 });
            l.upcast::<gtk::Widget>()
        };
        let w: gtk::Widget = match column {
            "name" => {
                let b = hbox(token::SPACE_1);
                b.set_margin_start((f64::from(e.depth.min(32)) * token::SPACE_4) as i32);
                let (m, path) = (Rc::downgrade(self), e.path.clone());
                let arrow = if e.expanded { "pan-down-symbolic" } else { "pan-end-symbolic" };
                let k = icon_button(arrow, &e.name, move || {
                    m.upgrade().into_iter().for_each(|me| me.send("toggle", json!({"path": path})));
                });
                k.add_css_class("x-arrow");
                k.set_sensitive(e.dir);
                k.set_opacity(if e.dir { 1.0 } else { 0.0 });
                k.set_focusable(false);
                b.append(&k);
                b.append(&icon(&e.icon, 16.0));
                let l = line(&e.name, &[]);
                l.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                b.append(&l);
                if !e.warning.is_empty() {
                    let i = icon("icon.warning", 14.0);
                    i.add_css_class("x-warning");
                    i.set_tooltip_text(Some(&e.warning));
                    i.update_property(&[gtk::accessible::Property::Label(&e.warning)]);
                    b.append(&i);
                }
                b.upcast()
            }
            "size" => text(&e.size, true),
            "packed" => text(&e.packed, true),
            "modified" => text(&e.modified, false),
            "encrypted" if e.encrypted => icon("icon.archive.lock", 14.0).upcast(),
            _ => text("", false),
        };
        cell.set_child(Some(&w));
    }

    /// 비어 있는 자리를 보이게 됐다. 이번 그리기가 끝난 뒤 맨 앞 자리부터 달라고 한다.
    fn want(self: &Rc<Self>, at: u32) {
        let old = self.asked.get();
        if old.is_some_and(|o| o <= at) {
            return;
        }
        self.asked.set(Some(at));
        if old.is_none() {
            let m = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(me) = m.upgrade()
                    && let Some(at) = me.asked.get()
                {
                    me.send("range", json!({"offset": at}));
                }
            });
        }
    }

    fn draw_preview(&self, p: Option<&EntryPreviewVm>) {
        clear(&self.preview);
        self.preview.set_visible(p.is_some());
        let Some(p) = p else { return };
        self.preview.append(&label(&p.title, &["x-title"]));
        if !p.note.is_empty() {
            self.preview.append(&label(&p.note, &["x-caption", "x-dim"]));
        }
        // 워커가 해석한 픽셀만 받는다. 원본 이미지 파일은 여기서 해석하지 않는다 (FR-ARC-070).
        let pixels = Some(p).filter(|p| !p.rgba.is_empty()).map(|p| glib::base64_decode(&p.rgba));
        if let Some(t) = pixels.and_then(|b| texture(p.width, p.height, glib::Bytes::from_owned(b))) {
            let i = gtk::Picture::for_paintable(&t);
            i.set_content_fit(gtk::ContentFit::ScaleDown);
            i.set_alternative_text(Some(&p.title));
            self.preview.append(&i);
        }
        if !p.text.is_empty() {
            let t = gtk::TextView::builder().editable(false).cursor_visible(false).monospace(true).build();
            t.buffer().set_text(&p.text);
            self.preview.append(&gtk::ScrolledWindow::builder().child(&t).vexpand(true).build());
        }
    }
}
