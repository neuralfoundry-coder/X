//! 압축 화면 (specs/04 §7): 묻는 창, 폴더 고르기, 작업 진행, 탐색 창.
//! 칸과 버튼은 모듈이 준 대로 그리고 누른 것과 값을 돌려주기만 한다.

mod browser;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use gtk::{gdk, gio, glib, prelude::*};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use x_core::Origin;
use x_viewmodel::archive::*;

use super::host::Host;
use super::sheet::escape_closes;
use super::style::token;
use super::widgets::*;
use crate::core::Core;

const MODULE: &str = "archive";

pub struct Archive {
    core: Core,
    host: Rc<Host>,
    asks: RefCell<HashMap<u64, Rc<Ask>>>,
    jobs: Jobs,
    browsers: RefCell<HashMap<u64, Rc<browser::Browser>>>,
}

/// 파일을 모듈에 넘긴다. 무엇을 할지는 모듈이 정한다 (FR-ARC-080–082).
pub fn files(core: &Core, paths: &[String], action: &str, option: bool) {
    if !paths.is_empty() {
        core.module(MODULE, "files", json!({"paths": paths, "action": action, "option": option}));
    }
}

/// 끌어다 놓기. Alt를 누른 채 놓으면 다른 동작이다.
pub fn accept_drops(core: &Core, w: &impl IsA<gtk::Widget>) {
    let core = core.clone();
    super::dialog::file_drop(w, move |paths, held| {
        files(&core, &paths, "drop", held.contains(gdk::ModifierType::ALT_MASK));
        true
    });
}

impl Archive {
    pub fn new(core: Core, host: &Rc<Host>) -> Rc<Self> {
        let jobs = Jobs::new(core.clone());
        Rc::new(Self { core, host: host.clone(), asks: RefCell::default(), jobs, browsers: RefCell::default() })
    }

    pub fn apply(self: &Rc<Self>, kind: &str, v: Value) {
        fn read<T: DeserializeOwned>(kind: &str, v: Value) -> Option<T> {
            serde_json::from_value(v).inspect_err(|e| tracing::error!(kind, error = %e, "뷰 모델 형식이 다르다")).ok()
        }
        match kind {
            VIEW_DIALOG => read(kind, v).into_iter().for_each(|v| self.ask(v)),
            VIEW_PICK => read(kind, v).into_iter().for_each(|v| self.pick(&v)),
            VIEW_JOBS => read(kind, v).into_iter().for_each(|v| self.jobs.apply(&v, &self.host)),
            VIEW_BROWSER => read(kind, v).into_iter().for_each(|v: BrowserVm| {
                if !v.visible {
                    let b = self.browsers.borrow_mut().remove(&v.id);
                    b.into_iter().for_each(|b| b.dismiss());
                    return;
                }
                let old = self.browsers.borrow().get(&v.id).cloned();
                let b = old.unwrap_or_else(|| {
                    let b = browser::Browser::new(&self.core, v.id);
                    self.browsers.borrow_mut().insert(v.id, b.clone());
                    b
                });
                b.apply(v);
            }),
            // 탐색 창에서 밖으로 끌어내기는 아직 없다.
            _ => tracing::debug!(kind, "Linux 셸에 아직 없는 화면"),
        }
    }

    fn ask(&self, vm: DialogVm) {
        if !vm.visible {
            if let Some(a) = self.asks.borrow_mut().remove(&vm.id) {
                a.forget();
                a.win.destroy();
            }
            return;
        }
        let old = self.asks.borrow().get(&vm.id).cloned();
        match old {
            Some(a) => a.apply(vm),
            None => {
                let id = vm.id;
                let a = Ask::new(&self.core, vm);
                a.win.present();
                self.asks.borrow_mut().insert(id, a);
            }
        }
    }

    /// 폴더·파일 고르기 (FR-ARC-012). 샌드박스 안이면 포털이 대신 띄운다.
    /// `FileDialog`에는 최근 폴더를 보일 자리가 없어 바로 가기를 둘 수 있는 쪽을 쓴다.
    #[allow(deprecated)]
    fn pick(&self, vm: &PickVm) {
        let action = if vm.folder { gtk::FileChooserAction::SelectFolder } else { gtk::FileChooserAction::Open };
        let d = gtk::FileChooserNative::new(Some(&vm.title), None::<&gtk::Window>, action, Some(&vm.button), None);
        d.set_select_multiple(!vm.folder);
        d.set_create_folders(vm.folder);
        if !vm.start.is_empty() {
            let _ = d.set_current_folder(Some(&gio::File::for_path(&vm.start)));
        }
        for p in &vm.recent {
            let _ = d.add_shortcut_folder(&gio::File::for_path(p));
        }
        let (core, id) = (self.core.clone(), vm.id);
        // 대답할 때까지 살려 둔다.
        let keep = RefCell::new(Some(d.clone()));
        d.connect_response(move |d, r| {
            let list = d.files();
            let chosen: Vec<gio::File> =
                (0..list.n_items()).filter_map(|i| list.item(i)?.downcast().ok()).collect::<Vec<_>>();
            let paths = if r == gtk::ResponseType::Accept { super::dialog::local_paths(&chosen) } else { vec![] };
            core.module(MODULE, "pick", json!({"id": id, "paths": paths}));
            keep.take();
        });
        d.show();
    }
}

// ───────────── 묻는 창 ─────────────

type Setter = Box<dyn Fn(&str)>;

struct Ask {
    core: Core,
    win: gtk::Window,
    root: gtk::Box,
    message: gtk::Label,
    error: gtk::Label,
    fields: gtk::Box,
    buttons: gtk::Box,
    vm: RefCell<DialogVm>,
    values: RefCell<BTreeMap<String, String>>,
    setters: RefCell<HashMap<String, Setter>>,
    applying: Cell<bool>,
}

/// 값만 빼고 같은가. 같으면 칸을 다시 만들지 않아 치던 글과 조합 중인 글자가 남는다.
fn same_shape(a: &[FieldVm], b: &[FieldVm]) -> bool {
    let info = |f: &FieldVm| if f.kind == FieldKind::Info { f.value.clone() } else { String::new() };
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            (&a.id, a.kind, &a.label, &a.options, a.live, info(a))
                == (&b.id, b.kind, &b.label, &b.options, b.live, info(b))
        })
}

impl Ask {
    fn new(core: &Core, vm: DialogVm) -> Rc<Self> {
        let root = vbox(token::SPACE_3);
        pad(&root, token::SPACE_4);
        root.set_size_request((token::ARCHIVE_DIALOG_WIDTH - 2.0 * token::SPACE_4) as i32, -1);
        let (message, error) = (label("", &[]), label("", &["x-error"]));
        let (fields, buttons) = (vbox(token::SPACE_2), hbox(token::SPACE_2));
        buttons.set_halign(gtk::Align::End);
        let win = gtk::Window::builder().name("x-archive-dialog").resizable(false).child(&root).build();
        escape_closes(&win);
        let empty = DialogVm { fields: vec![], buttons: vec![], ..vm.clone() };
        let me = Rc::new(Self {
            core: core.clone(),
            win,
            root,
            message,
            error,
            fields,
            buttons,
            vm: RefCell::new(empty),
            values: RefCell::default(),
            setters: RefCell::default(),
            applying: Cell::new(false),
        });
        me.root.append(&me.message);
        me.root.append(&me.fields);
        me.root.append(&me.error);
        me.root.append(&me.buttons);
        // 닫기는 취소와 같다. 창은 모듈의 답이 오면 닫는다.
        let m = Rc::downgrade(&me);
        me.win.connect_close_request(move |_| {
            if let Some(me) = m.upgrade() {
                let c = me.vm.borrow().buttons.iter().find(|b| b.cancel).map(|b| b.id.clone());
                if let Some(c) = c {
                    me.values.borrow_mut().clear();
                    me.reply(&c);
                }
            }
            glib::Propagation::Stop
        });
        me.apply(vm);
        me
    }

    /// 입력한 암호를 들고 있지 않는다.
    fn forget(&self) {
        self.values.borrow_mut().clear();
        self.setters.borrow_mut().clear();
        clear(&self.fields);
    }

    fn reply(&self, button: &str) {
        let v = json!({"id": self.vm.borrow().id, "button": button, "values": *self.values.borrow()});
        self.core.module(MODULE, "dialog", v);
    }

    fn changed(&self, id: &str, value: String, live: bool) {
        if self.applying.get() || self.values.borrow().get(id) == Some(&value) {
            return;
        }
        self.values.borrow_mut().insert(id.into(), value);
        if live {
            self.reply("");
        }
    }

    fn apply(self: &Rc<Self>, vm: DialogVm) {
        self.applying.set(true);
        let old = self.vm.replace(vm.clone());
        self.win.set_title(Some(&vm.title));
        for (l, t) in [(&self.message, &vm.message), (&self.error, &vm.error)] {
            l.set_text(t);
            l.set_visible(!t.is_empty());
        }
        {
            let mut v = self.values.borrow_mut();
            // 암호는 모듈이 되돌려 보내지 않는다. 입력하던 것을 그대로 둔다.
            let keep = |f: &FieldVm| if f.kind == FieldKind::Secure { v.get(&f.id).cloned() } else { None };
            let next = vm.fields.iter().map(|f| (f.id.clone(), keep(f).unwrap_or_else(|| f.value.clone()))).collect();
            *v = next;
        }
        if !same_shape(&old.fields, &vm.fields) {
            self.draw_fields(&vm.fields);
        }
        for (id, v) in self.values.borrow().iter() {
            if let Some(set) = self.setters.borrow().get(id) {
                set(v);
            }
        }
        if old.buttons != vm.buttons {
            self.draw_buttons(&vm.buttons);
        }
        self.applying.set(false);
    }

    fn draw_buttons(self: &Rc<Self>, all: &[ButtonVm]) {
        self.win.set_default_widget(None::<&gtk::Widget>);
        clear(&self.buttons);
        for b in all {
            let (m, id) = (Rc::downgrade(self), b.id.clone());
            let k = button(&b.label, move || m.upgrade().into_iter().for_each(|me| me.reply(&id)));
            k.set_widget_name(&format!("button-{}", b.id));
            self.buttons.append(&k);
            if b.default {
                k.add_css_class("suggested-action");
                self.win.set_default_widget(Some(&k));
            }
        }
    }

    fn draw_fields(self: &Rc<Self>, all: &[FieldVm]) {
        clear(&self.fields);
        self.setters.borrow_mut().clear();
        let list = vbox(token::SPACE_2);
        for f in all {
            list.append(&self.field(f));
        }
        if all.len() > 12 {
            let h = token::ARCHIVE_JOBS_HEIGHT as i32;
            let s = gtk::ScrolledWindow::builder().child(&list).hscrollbar_policy(gtk::PolicyType::Never);
            self.fields.append(&s.propagate_natural_height(true).max_content_height(h).build());
        } else {
            self.fields.append(&list);
        }
    }

    fn setter(&self, id: &str, f: impl Fn(&str) + 'static) {
        self.setters.borrow_mut().insert(id.into(), Box::new(f));
    }

    fn field(self: &Rc<Self>, f: &FieldVm) -> gtk::Widget {
        let (m, id, live) = (Rc::downgrade(self), f.id.clone(), f.live);
        let set = Rc::new(move |v: String| {
            if let Some(me) = m.upgrade() {
                me.changed(&id, v, live);
            }
        });
        let named = |w: &gtk::Widget| {
            w.set_widget_name(&f.id);
            w.update_property(&[gtk::accessible::Property::Label(&f.label)]);
        };
        let row = |w: &gtk::Widget| {
            named(w);
            let b = hbox(token::SPACE_3);
            let l = label(&f.label, &[]);
            l.set_hexpand(true);
            b.append(&l);
            b.append(w);
            b.upcast::<gtk::Widget>()
        };
        match f.kind {
            FieldKind::Info if f.label.is_empty() => label(&f.value, &["x-caption", "x-dim"]).upcast(),
            FieldKind::Info => {
                let v = line(&f.value, &["x-dim"]);
                v.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                v.set_tooltip_text(Some(&f.value));
                row(v.upcast_ref())
            }
            FieldKind::Text | FieldKind::Secure => {
                let e: gtk::Editable = if f.kind == FieldKind::Secure {
                    gtk::PasswordEntry::builder().show_peek_icon(true).activates_default(true).build().upcast()
                } else {
                    gtk::Entry::builder().activates_default(true).build().upcast()
                };
                e.set_width_chars(22);
                e.connect_changed(move |e| set(e.text().into()));
                let w = e.clone();
                self.setter(&f.id, move |v| {
                    if w.text() != v {
                        w.set_text(v);
                    }
                });
                row(e.upcast_ref())
            }
            FieldKind::Toggle => {
                let c = gtk::CheckButton::with_label(&f.label);
                c.connect_toggled(move |c| set(c.is_active().to_string()));
                let w = c.clone();
                self.setter(&f.id, move |v| w.set_active(v == "true"));
                named(c.upcast_ref());
                c.upcast()
            }
            FieldKind::Choice => {
                let names: Vec<&str> = f.options.iter().map(|o| o.label.as_str()).collect();
                let keys: Vec<String> = f.options.iter().map(|o| o.value.clone()).collect();
                let d = gtk::DropDown::from_strings(&names);
                let k = keys.clone();
                d.connect_selected_notify(move |d| {
                    k.get(d.selected() as usize).into_iter().for_each(|k| set(k.clone()))
                });
                let w = d.clone();
                self.setter(&f.id, move |v| {
                    let at = keys.iter().position(|k| k == v);
                    w.set_selected(at.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32));
                });
                row(d.upcast_ref())
            }
            FieldKind::Radio => {
                let b = vbox(token::SPACE_1);
                b.append(&label(&f.label, &["x-title"]));
                let mut all: Vec<(String, gtk::CheckButton)> = Vec::new();
                for o in &f.options {
                    let text = vbox(2.0);
                    text.append(&label(&o.label, &[]));
                    for d in &o.detail {
                        let l = line(d, &["x-caption", "x-dim"]);
                        l.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                        text.append(&l);
                    }
                    let c = gtk::CheckButton::builder().child(&text).name(format!("{}-{}", f.id, o.value)).build();
                    c.update_property(&[gtk::accessible::Property::Label(&o.label)]);
                    c.set_group(all.first().map(|a| &a.1));
                    let (set, v) = (set.clone(), o.value.clone());
                    c.connect_toggled(move |c| {
                        if c.is_active() {
                            set(v.clone());
                        }
                    });
                    b.append(&c);
                    all.push((o.value.clone(), c));
                }
                self.setter(&f.id, move |v| all.iter().filter(|a| a.0 == v).for_each(|a| a.1.set_active(true)));
                b.upcast()
            }
        }
    }
}

// ───────────── 작업 진행 (FR-ARC-060) ─────────────

struct Jobs {
    core: Core,
    win: gtk::Window,
    list: gtk::Box,
    old: RefCell<Vec<JobVm>>,
    rows: RefCell<Vec<(gtk::Label, gtk::ProgressBar)>>,
}

impl Jobs {
    fn new(core: Core) -> Self {
        let list = vbox(token::SPACE_3);
        pad(&list, token::SPACE_4);
        let s = gtk::ScrolledWindow::builder().child(&list).hscrollbar_policy(gtk::PolicyType::Never).build();
        let win = gtk::Window::builder()
            .name("x-archive-jobs")
            .default_width(token::ARCHIVE_JOBS_WIDTH as i32)
            .default_height(token::ARCHIVE_JOBS_HEIGHT as i32)
            .hide_on_close(true)
            .child(&s)
            .build();
        escape_closes(&win);
        let c = core.clone();
        win.connect_close_request(move |_| {
            c.module(MODULE, "jobs", json!({"intent": "closed"}));
            glib::Propagation::Proceed
        });
        Self { core, win, list, old: RefCell::default(), rows: RefCell::default() }
    }

    fn apply(&self, vm: &JobsVm, host: &Rc<Host>) {
        self.win.set_title(Some(&vm.title));
        // 진행만 바뀌면 누르려던 단추가 사라지지 않게 줄을 그대로 둔다.
        let still = |j: &JobVm| JobVm { detail: String::new(), fraction: j.fraction.map(|_| 0.0), ..j.clone() };
        let old = self.old.replace(vm.jobs.clone());
        if old.is_empty() || old.iter().map(still).ne(vm.jobs.iter().map(still)) {
            self.draw(vm);
        }
        for (j, (detail, bar)) in vm.jobs.iter().zip(self.rows.borrow().iter()) {
            detail.set_text(&j.detail);
            match j.fraction {
                Some(f) => bar.set_fraction(f64::from(f.clamp(0.0, 1.0))),
                None => bar.pulse(),
            }
        }
        if vm.show && !self.win.is_visible() {
            // 저절로 뜰 수도 있으므로 하던 일의 포커스를 가져가지 않는다.
            host.quiet(&self.win);
            self.win.set_visible(true);
        }
    }

    fn draw(&self, vm: &JobsVm) {
        clear(&self.list);
        let mut rows = Vec::new();
        if vm.jobs.is_empty() {
            self.list.append(&label(&vm.empty, &["x-dim"]));
        }
        for j in &vm.jobs {
            let row = hbox(token::SPACE_3);
            let i = icon(&j.icon, 22.0);
            i.set_valign(gtk::Align::Start);
            row.append(&i);
            let col = vbox(token::SPACE_1);
            col.set_hexpand(true);
            let t = line(&j.title, &[]);
            t.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            col.append(&t);
            let bar = gtk::ProgressBar::builder().visible(j.running).build();
            bar.update_property(&[gtk::accessible::Property::Label(&j.title)]);
            col.append(&bar);
            let detail = label("", &["x-caption", "x-dim", "x-number"]);
            col.append(&detail);
            if !j.notes.is_empty() {
                let notes = label(&j.notes.join("\n"), &["x-caption"]);
                notes.set_selectable(true);
                let e = gtk::Expander::builder().label(j.notes.len().to_string()).child(&notes).build();
                col.append(&e);
            }
            row.append(&col);
            for a in &j.buttons {
                let (core, a2) = (self.core.clone(), a.clone());
                let k = button(&a.label, move || core.invoke_json(&a2.command, &a2.args_json, Origin::Panel));
                k.set_valign(gtk::Align::Start);
                row.append(&k);
            }
            self.list.append(&row);
            rows.push((detail, bar));
        }
        *self.rows.borrow_mut() = rows;
    }
}
