//! 자동화 창 (specs/09 §7): 규칙, 편집기, 프로필, 기록, 시뮬레이터, 갤러리.
//! 뷰 모델을 그대로 그리고 `op`을 돌려보낸다. 판단은 코어가 한다.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use gtk::{gio, glib, prelude::*};
use serde_json::{Value, json};
use x_viewmodel::*;

use super::style::token;
use super::widgets::*;
use crate::core::Core;

/// 이보다 긴 선택지에는 찾기 칸을 붙인다.
const SEARCH_FROM: usize = 10;

/// 돌려보낼 의도. 비운 칸은 코어가 기본값으로 읽는다.
#[derive(Clone, Default)]
struct Op {
    op: String,
    id: String,
    key: String,
    index: usize,
    value: String,
}

impl Op {
    fn new(op: &str) -> Self {
        Self { op: op.into(), ..Default::default() }
    }
    fn id(mut self, v: &str) -> Self {
        self.id = v.into();
        self
    }
    fn key(mut self, v: &str) -> Self {
        self.key = v.into();
        self
    }
    fn at(mut self, i: usize) -> Self {
        self.index = i;
        self
    }
    fn value(mut self, v: impl Into<String>) -> Self {
        self.value = v.into();
        self
    }
}

pub struct Context {
    core: Core,
    win: gtk::Window,
    tabs: gtk::Box,
    top: gtk::Box,
    body: Body,
    foot: gtk::Box,
    scroll: gtk::ScrolledWindow,
    vm: RefCell<Option<ContextVm>>,
}

/// 상태의 그림과 색. 색만으로 구분하지 않도록 늘 글자와 함께 쓴다.
fn look(state: &str) -> (&'static str, &'static str) {
    match state {
        "applied" | "ok" | "true" => ("icon.success", "x-ok"),
        "needs_approval" | "signal_unavailable" | "module_off" | "tier_limit" | "loop_paused" | "partial"
        | "unknown" => ("icon.warning", "x-warning"),
        "error" | "failed" => ("icon.error", "x-critical"),
        _ => ("icon.info", "x-dim"),
    }
}

fn with_icon(icon_name: &str, class: &str, text: &str) -> gtk::Box {
    let b = hbox(token::SPACE_1);
    let i = icon(icon_name, token::TYPE_BODY_SIZE);
    i.add_css_class(class);
    b.append(&i);
    b.append(&label(text, &[class]));
    b
}

fn state(state: &str, text: &str) -> gtk::Box {
    let (i, class) = look(state);
    with_icon(i, class, text)
}

fn card() -> gtk::Box {
    let b = vbox(token::SPACE_2);
    b.add_css_class("card");
    b.add_css_class("x-group");
    b
}

fn error(root: &gtk::Box, text: Option<&String>) {
    if let Some(t) = text {
        root.append(&label(t, &["x-error", "x-caption"]));
    }
}

fn described(c: &ChoiceVm) -> String {
    if c.detail.is_empty() { c.label.clone() } else { format!("{} ({})", c.label, c.detail) }
}

impl Context {
    pub fn new(core: Core) -> Rc<Self> {
        let all = vbox(0.0);
        let head = vbox(token::SPACE_2);
        pad(&head, token::SPACE_4);
        let (tabs, top) = (hbox(0.0), vbox(token::SPACE_2));
        tabs.add_css_class("linked");
        tabs.set_halign(gtk::Align::Center);
        head.append(&tabs);
        head.append(&top);
        let body = Body::new(token::SPACE_3);
        pad(&body.root, token::SPACE_4);
        let never = gtk::PolicyType::Never;
        let scroll = gtk::ScrolledWindow::builder().child(&body.root).hscrollbar_policy(never).vexpand(true).build();
        let foot = hbox(token::SPACE_2);
        foot.set_halign(gtk::Align::End);
        pad(&foot, token::SPACE_4);
        all.append(&head);
        all.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        all.append(&scroll);
        all.append(&foot);
        let win = gtk::Window::builder()
            .name("x-context")
            .default_width(token::SETTINGS_WIDTH as i32)
            .default_height(token::SETTINGS_HEIGHT as i32)
            .hide_on_close(true)
            .child(&all)
            .build();
        let me = Rc::new(Self { core, win, tabs, top, body, foot, scroll, vm: RefCell::default() });
        let m = Rc::downgrade(&me);
        me.win.connect_close_request(move |_| {
            if let Some(me) = m.upgrade()
                && me.vm.borrow().is_some()
            {
                me.send(Op::new("close"));
            }
            glib::Propagation::Proceed
        });
        // 편집기의 Esc는 취소, Ctrl+S는 저장이다. 편집기가 아니면 Esc가 창을 닫는다.
        let keys = gtk::EventControllerKey::new();
        let m = Rc::downgrade(&me);
        keys.connect_key_pressed(move |_, k, _, held| {
            let Some(me) = m.upgrade() else { return glib::Propagation::Proceed };
            let editing = me.vm.borrow().as_ref().is_some_and(|v| v.editor.is_some());
            let ctrl = held.contains(gtk::gdk::ModifierType::CONTROL_MASK);
            match k {
                gtk::gdk::Key::Escape if editing => me.send(Op::new("ed_cancel")),
                gtk::gdk::Key::Escape => me.win.close(),
                gtk::gdk::Key::s if editing && ctrl => me.send(Op::new("ed_save")),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        me.win.add_controller(keys);
        me
    }

    /// 고치던 글을 먼저 보내고 의도를 보낸다. 저장이 마지막 글자를 빠뜨리지 않게 한다.
    fn send(&self, o: Op) {
        self.body.flush();
        self.raw(o);
    }

    fn raw(&self, o: Op) {
        self.core.settings_raw(json!({
            "intent": "context", "op": o.op, "id": o.id, "key": o.key, "index": o.index, "value": o.value,
        }));
    }

    pub fn apply(self: &Rc<Self>, v: Value) {
        // 닫을 때는 `visible`만 온다.
        if v["visible"] != json!(true) {
            self.vm.take();
            self.win.set_visible(false);
            return;
        }
        let vm: ContextVm = match serde_json::from_value(v) {
            Ok(v) => v,
            Err(e) => return tracing::error!(error = %e, "자동화 창의 뷰 모델 형식이 다르다"),
        };
        let old = self.vm.replace(Some(vm.clone()));
        if old.as_ref() == Some(&vm) {
            return;
        }
        self.win.set_title(Some(&vm.title));
        self.head(&vm);
        let w = Rc::downgrade(self);
        self.body.draw(move |root| {
            // 미뤄 둔 사이에 바뀌었을 수 있으므로 지금 것을 그린다.
            let Some(me) = w.upgrade() else { return };
            let vm = me.vm.borrow().clone();
            vm.into_iter().for_each(|vm| Draw { me: &me, w: Rc::downgrade(&me) }.all(root, &vm));
        });
        if old.as_ref().is_some_and(|o| o.tab != vm.tab || o.editor.is_some() != vm.editor.is_some()) {
            self.scroll.vadjustment().set_value(0.0);
        }
        // 신호가 바뀔 때마다 다시 그리므로 처음 열 때만 앞으로 가져온다.
        if old.is_none() {
            self.win.present();
        }
    }

    /// 창 위쪽(탭, 안내, 버튼)과 아래쪽(저장, 취소).
    fn head(self: &Rc<Self>, vm: &ContextVm) {
        clear(&self.tabs);
        for t in &vm.tabs {
            let b = gtk::ToggleButton::builder().label(&t.label).active(t.id == vm.tab).build();
            b.set_widget_name(&format!("tab-{}", t.id));
            let (m, id, on) = (Rc::downgrade(self), t.id.clone(), t.id == vm.tab);
            b.connect_clicked(move |b| {
                // 무엇이 골라졌는지는 코어가 정한다.
                b.set_active(on);
                m.upgrade().into_iter().for_each(|me| me.send(Op::new("tab").value(&*id)));
            });
            self.tabs.append(&b);
        }
        clear(&self.top);
        if let Some(b) = &vm.banner {
            self.top.append(&with_icon("icon.warning", "x-warning", b));
        }
        if let Some(m) = &vm.message {
            self.top.append(&with_icon("icon.info", "x-message", m));
        }
        let d = Draw { me: self, w: Rc::downgrade(self) };
        d.buttons(&self.top, &vm.buttons);
        clear(&self.foot);
        self.foot.set_visible(vm.editor.is_some());
        if let Some(e) = &vm.editor {
            self.foot.append(&d.press("ed-cancel", &e.cancel_label, Op::new("ed_cancel")));
            // 저장할 수 있는지는 보내지 않은 글자까지 받은 코어가 정한다. 이유는 위에 있다.
            let save = d.press("ed-save", &e.save_label, Op::new("ed_save"));
            save.add_css_class("suggested-action");
            self.foot.append(&save);
        }
    }

    /// 버튼을 누른다. 확인, 이름, 파일이 필요하면 먼저 받는다.
    fn press(self: &Rc<Self>, b: &OpVm) {
        self.body.flush();
        let cancel = self.vm.borrow().as_ref().map(|v| v.cancel_label.clone()).unwrap_or_default();
        let (me, b) = (self.clone(), b.clone());
        glib::spawn_future_local(async move {
            let op = Op::new(&b.op).id(&b.id);
            let value = if !b.confirm.is_empty() || !b.prompt.is_empty() {
                let Some(v) = me.question(&b, &cancel).await else { return };
                v
            } else {
                String::new()
            };
            let file = match b.op.as_str() {
                "export_file" => {
                    let d = gtk::FileDialog::builder().title(&b.label).initial_name("x-automation.toml").build();
                    d.save_future(Some(&me.win)).await
                }
                "import_file" => gtk::FileDialog::builder().title(&b.label).build().open_future(Some(&me.win)).await,
                _ => return me.raw(op.value(value)),
            };
            if let Some(p) = file.ok().and_then(|f: gio::File| f.path()).and_then(|p| p.to_str().map(String::from)) {
                me.raw(op.value(p));
            }
        });
    }

    /// 확인하거나 글 하나를 받는다. 취소하면 `None`.
    async fn question(&self, b: &OpVm, cancel: &str) -> Option<String> {
        let (tx, rx) = futures::channel::oneshot::channel();
        let tx = Rc::new(RefCell::new(Some(tx)));
        let root = vbox(token::SPACE_4);
        pad(&root, token::SPACE_6);
        root.append(&label(if b.confirm.is_empty() { &b.prompt } else { &b.confirm }, &[]));
        let entry =
            gtk::Entry::builder().name("question").activates_default(true).visible(!b.prompt.is_empty()).build();
        root.append(&entry);
        let win = gtk::Window::builder()
            .name("x-context-question")
            .title(&b.label)
            .transient_for(&self.win)
            .modal(true)
            .resizable(false)
            .default_width(token::DIALOG_WIDTH as i32)
            .child(&root)
            .build();
        super::sheet::escape_closes(&win);
        let row = hbox(token::SPACE_2);
        row.set_halign(gtk::Align::End);
        let w = win.downgrade();
        row.append(&button(cancel, move || w.upgrade().into_iter().for_each(|w| w.close())));
        let (w, t, e) = (win.downgrade(), tx.clone(), entry.clone());
        let ok = button(&b.label, move || {
            let t = t.take();
            if let Some(t) = t {
                let _ = t.send(String::from(e.text()));
            }
            w.upgrade().into_iter().for_each(|w| w.close());
        });
        ok.add_css_class(if b.destructive { "destructive-action" } else { "suggested-action" });
        row.append(&ok);
        root.append(&row);
        // 되돌릴 수 없는 일은 Enter로 바로 눌리지 않게 한다.
        win.set_default_widget((!b.destructive).then_some(&ok));
        win.connect_close_request(move |_| {
            tx.take();
            glib::Propagation::Proceed
        });
        win.present();
        rx.await.ok()
    }

    /// 프로필이 정한 값을 바꿀 때의 선택 (FR-CTX-047).
    pub fn ask(self: &Rc<Self>, vm: &OverrideVm) {
        let names: Vec<&str> = vm.choices.iter().map(|c| c.label.as_str()).chain([vm.cancel_label.as_str()]).collect();
        let last = vm.choices.len();
        let d = gtk::AlertDialog::builder().message(&vm.title).detail(&vm.message).modal(true).buttons(names);
        let d = d.cancel_button(last as i32).default_button(0).build();
        let parent = gtk::Window::list_toplevels().into_iter().filter_map(|w| w.downcast::<gtk::Window>().ok());
        let parent = parent.into_iter().find(|w| w.is_active());
        let (me, vm) = (self.clone(), vm.clone());
        glib::spawn_future_local(async move {
            let picked = d.choose_future(parent.as_ref()).await.ok().and_then(|i| usize::try_from(i).ok());
            if let Some(c) = picked.and_then(|i| vm.choices.get(i)) {
                me.raw(Op::new("override").key(&vm.key).id(&c.id).value(vm.toml_value));
            }
        });
    }
}

/// 창 내용을 한 번 그린다.
struct Draw<'a> {
    me: &'a Rc<Context>,
    w: Weak<Context>,
}

impl Draw<'_> {
    /// 값을 받으면 `op`에 담아 보내는 함수.
    fn sender(&self, op: Op) -> Rc<dyn Fn(String)> {
        let w = self.w.clone();
        Rc::new(move |v| w.upgrade().into_iter().for_each(|me| me.send(op.clone().value(&*v))))
    }

    /// 글 칸이 쓴다. 이미 비운 뒤에 부르므로 다시 비우지 않는다.
    fn committer(&self, op: Op) -> Rc<dyn Fn(String)> {
        let w = self.w.clone();
        Rc::new(move |v| w.upgrade().into_iter().for_each(|me| me.raw(op.clone().value(&*v))))
    }

    fn press(&self, name: &str, text: &str, op: Op) -> gtk::Button {
        let w = self.w.clone();
        let b = button(text, move || w.upgrade().into_iter().for_each(|me| me.send(op.clone())));
        b.set_widget_name(name);
        b.set_valign(gtk::Align::Center);
        b
    }

    fn icon_press(&self, icon_name: &str, name: &str, op: Op) -> gtk::Button {
        let w = self.w.clone();
        icon_button(icon_name, name, move || w.upgrade().into_iter().for_each(|me| me.send(op.clone())))
    }

    fn buttons(&self, root: &gtk::Box, all: &[OpVm]) {
        if all.is_empty() {
            return;
        }
        let row = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).max_children_per_line(12).build();
        row.set_column_spacing(token::SPACE_2 as u32);
        row.set_row_spacing(token::SPACE_1 as u32);
        row.set_halign(gtk::Align::Start);
        for b in all {
            let (w, vm) = (self.w.clone(), b.clone());
            let k = button(&b.label, move || w.upgrade().into_iter().for_each(|me| me.press(&vm)));
            k.set_widget_name(&format!("op-{}-{}", b.op, b.id));
            if b.destructive {
                k.add_css_class("destructive-action");
            }
            row.append(&k);
        }
        // 자리(FlowBoxChild)가 아니라 단추가 초점을 받는다.
        let mut c = row.first_child();
        while let Some(k) = c {
            k.set_focusable(false);
            c = k.next_sibling();
        }
        root.append(&row);
    }

    fn toggle(&self, id: &str, name: &str, on: bool, op: Op) -> gtk::Switch {
        let s = gtk::Switch::builder().active(on).name(id).valign(gtk::Align::Center).build();
        s.update_property(&[gtk::accessible::Property::Label(name)]);
        let set = self.sender(op);
        s.connect_active_notify(move |s| set(s.is_active().to_string()));
        s
    }

    fn choice(&self, id: &str, name: &str, value: &str, options: &[ChoiceVm], op: Op) -> gtk::DropDown {
        // 목록에 없는 값도 보인다. 고르지 않은 것처럼 보이면 안 된다.
        let mut all: Vec<(String, String)> = options.iter().map(|o| (o.id.clone(), o.label.clone())).collect();
        if !all.iter().any(|o| o.0 == value) {
            all.insert(0, (value.into(), value.into()));
        }
        let names: Vec<&str> = all.iter().map(|o| o.1.as_str()).collect();
        let d = gtk::DropDown::from_strings(&names);
        d.set_widget_name(id);
        d.set_valign(gtk::Align::Center);
        d.update_property(&[gtk::accessible::Property::Label(name)]);
        if all.len() >= SEARCH_FROM {
            let text = gtk::PropertyExpression::new(gtk::StringObject::static_type(), gtk::Expression::NONE, "string");
            d.set_expression(Some(&text));
            d.set_search_match_mode(gtk::StringFilterMatchMode::Substring);
            d.set_enable_search(true);
        }
        d.set_selected(all.iter().position(|o| o.0 == value).unwrap_or(0) as u32);
        let set = self.sender(op);
        d.connect_selected_notify(move |d| {
            if let Some(o) = all.get(d.selected() as usize) {
                set(o.0.clone());
            }
        });
        d
    }

    /// 누르면 목록이 뜨고, 고르면 보낸다. 목록은 열 때 만든다(커맨드가 수백 개다).
    fn chooser(&self, id: &str, name: &str, shown: Option<&str>, options: &[ChoiceVm], op: Op) -> gtk::MenuButton {
        let b = gtk::MenuButton::builder().name(id).valign(gtk::Align::Center).halign(gtk::Align::Start).build();
        match shown {
            Some(t) => b.set_label(t),
            None => b.set_icon_name("view-list-symbolic"),
        }
        b.update_property(&[gtk::accessible::Property::Label(name)]);
        let (options, set) = (Rc::new(options.to_vec()), self.sender(op));
        b.set_create_popup_func(move |b| b.set_popover(Some(&popup(options.clone(), set.clone()))));
        b
    }

    fn all(&self, root: &gtk::Box, vm: &ContextVm) {
        if let Some(e) = &vm.empty {
            root.append(&label(e, &["x-dim"]));
        }
        match &vm.editor {
            Some(e) => self.editor(root, e),
            None => vm.rules.iter().for_each(|r| self.rule(root, r)),
        }
        vm.profiles.iter().for_each(|p| self.profile(root, p));
        vm.log.iter().for_each(|l| self.log(root, l));
        vm.simulator.iter().for_each(|s| self.simulator(root, s));
        vm.gallery.iter().for_each(|t| self.template(root, t));
    }

    fn rule(&self, root: &gtk::Box, r: &RuleRowVm) {
        let c = card();
        c.update_property(&[gtk::accessible::Property::Label(&r.accessibility)]);
        let top = hbox(token::SPACE_2);
        top.append(&line(&r.name, &["heading"]));
        let s = state(&r.state, &r.state_label);
        s.set_hexpand(true);
        top.append(&s);
        top.append(&self.toggle(&format!("on-{}", r.id), &r.name, r.enabled, Op::new("set_rule").id(&r.id)));
        c.append(&top);
        if !r.condition.is_empty() {
            c.append(&label(&r.condition, &[]));
        }
        r.actions.iter().for_each(|a| c.append(&label(&format!("→ {a}"), &[])));
        if let Some(t) = &r.reason {
            c.append(&label(t, &["x-warning", "x-caption"]));
        }
        if !r.last_run.is_empty() {
            c.append(&label(&r.last_run, &["x-dim", "x-caption"]));
        }
        self.buttons(&c, &r.buttons);
        root.append(&c);
    }

    fn profile(&self, root: &gtk::Box, p: &ProfileRowVm) {
        let c = card();
        let top = hbox(token::SPACE_2);
        top.append(&line(&p.name, &["heading"]));
        top.append(&state(if p.active { "applied" } else { "idle" }, &p.state_label));
        c.append(&top);
        if let Some(t) = &p.reason {
            c.append(&label(t, &["x-dim", "x-caption"]));
        }
        for s in &p.settings {
            let l = label(s, &["x-mono"]);
            l.set_selectable(true);
            l.set_focusable(false);
            c.append(&l);
        }
        self.buttons(&c, &p.buttons);
        root.append(&c);
    }

    // ───────────── 편집기 ─────────────

    fn editor(&self, root: &gtk::Box, e: &RuleEditorVm) {
        root.append(&label(&e.title, &["x-title"]));
        e.errors.iter().for_each(|t| root.append(&label(t, &["x-error"])));
        e.warnings.iter().for_each(|t| root.append(&with_icon("icon.warning", "x-warning", t)));
        e.conditions.iter().for_each(|c| self.condition(root, c, &e.signals));
        self.buttons(root, std::slice::from_ref(&e.name_layout));
        self.actions(root, &e.actions_label, "do", &e.actions, e);
        e.exits.iter().for_each(|x| self.actions(root, &e.exits_label, "exit", x, e));
        let c = card();
        for f in &e.fields {
            self.field(&c, f, Op::new("ed_field").key(&f.key));
        }
        root.append(&c);
    }

    fn named_row(&self, name: &str) -> gtk::Box {
        let row = hbox(token::SPACE_2);
        let l = label(name, &[]);
        l.set_size_request(token::SETTINGS_SIDEBAR_WIDTH as i32, -1);
        row.append(&l);
        row
    }

    fn field(&self, root: &gtk::Box, f: &FieldVm, op: Op) {
        let (row, id) = (self.named_row(&f.label), format!("field-{}", f.key));
        match f.control.as_str() {
            "toggle" => row.append(&self.toggle(&id, &f.label, f.value == "true", op)),
            "choice" => row.append(&self.choice(&id, &f.label, &f.value, &f.options, op)),
            _ => drop(self.text(&row, &id, &f.label, &f.value, &f.options, op)),
        }
        root.append(&row);
        error(root, f.error.as_ref());
    }

    /// 글 칸과, 있으면 값 제안.
    fn text(&self, row: &gtk::Box, id: &str, name: &str, value: &str, options: &[ChoiceVm], op: Op) -> gtk::Entry {
        let e = self.me.body.field(id, name, value, self.committer(op.clone()));
        row.append(&e);
        if !options.is_empty() {
            row.append(&self.chooser(&format!("{id}-options"), name, None, options, op));
        }
        e
    }

    fn condition(&self, root: &gtk::Box, vm: &ConditionVm, signals: &[ChoiceVm]) {
        let c = card();
        let op = |o: &str| Op::new(o).key(&vm.key);
        let id = format!("cond-{}", vm.key);
        let top = hbox(token::SPACE_2);
        let l = label(&vm.label, &["heading"]);
        l.set_hexpand(true);
        top.append(&l);
        if !vm.as_text && vm.cards.len() > 1 {
            top.append(&self.choice(&format!("{id}-join"), &vm.label, &vm.join, &vm.joins, op("ed_join")));
        }
        if vm.can_use_cards {
            top.append(&self.press(&format!("{id}-toggle"), &vm.toggle_label, op("ed_toggle_text")));
        }
        c.append(&top);
        if vm.as_text {
            let row = hbox(0.0);
            self.text(&row, &format!("{id}-text"), &vm.label, &vm.text, &[], op("ed_text")).add_css_class("x-mono");
            c.append(&row);
        } else {
            vm.cards.iter().enumerate().for_each(|(i, k)| self.card(&c, &vm.key, i, k, signals));
            c.append(&self.chooser(
                &format!("{id}-add"),
                &vm.add_label,
                Some(&vm.add_label),
                signals,
                op("ed_add_card"),
            ));
        }
        error(&c, vm.error.as_ref());
        root.append(&c);
    }

    fn card(&self, root: &gtk::Box, key: &str, i: usize, c: &CardVm, signals: &[ChoiceVm]) {
        let op = |o: &str| Op::new(o).key(key).at(i);
        let (row, id) = (hbox(token::SPACE_2), format!("card-{key}-{i}"));
        let not = gtk::ToggleButton::builder().label(&c.negate_label).active(c.negated).build();
        not.set_widget_name(&format!("{id}-not"));
        not.set_valign(gtk::Align::Center);
        let set = self.sender(op("ed_card_negate"));
        not.connect_clicked(move |_| set(String::new()));
        row.append(&not);
        let name = &c.signal_label;
        row.append(&self.choice(&format!("{id}-signal"), name, &c.signal, signals, op("ed_card_signal")));
        if !c.ops.is_empty() {
            row.append(&self.choice(&format!("{id}-op"), name, &c.op, &c.ops, op("ed_card_op")));
        }
        if c.has_value {
            self.text(&row, &format!("{id}-value"), name, &c.value, &c.suggestions, op("ed_card_value"));
        }
        row.append(&self.icon_press("list-remove-symbolic", &format!("− {name}"), op("ed_remove_card")));
        root.append(&row);
        if !c.current.is_empty() {
            root.append(&label(&c.current, &["x-dim", "x-caption"]));
        }
    }

    fn actions(&self, root: &gtk::Box, title: &str, key: &str, all: &[ActionEditVm], e: &RuleEditorVm) {
        let c = card();
        c.append(&label(title, &["heading"]));
        for (i, a) in all.iter().enumerate() {
            self.action(&c, key, i, all.len(), a);
        }
        let (id, add) = (format!("add-{key}"), &e.add_action_label);
        c.append(&self.chooser(&id, add, Some(add), &e.commands, Op::new("ed_add_action").key(key)));
        root.append(&c);
    }

    fn action(&self, root: &gtk::Box, key: &str, i: usize, count: usize, a: &ActionEditVm) {
        let op = |o: &str| Op::new(o).key(key).at(i);
        let (row, id) = (hbox(token::SPACE_1), format!("action-{key}-{i}"));
        let l = label(&format!("{}. {}", i + 1, a.title), &[]);
        l.set_hexpand(true);
        row.append(&l);
        if !a.exits.is_empty() {
            row.append(&self.choice(&format!("{id}-exit"), &a.title, &a.on_exit, &a.exits, op("ed_action_exit")));
        }
        let up = self.icon_press("go-up-symbolic", &format!("↑ {}", a.title), op("ed_move_action").value("up"));
        up.set_sensitive(i > 0);
        row.append(&up);
        let down = self.icon_press("go-down-symbolic", &format!("↓ {}", a.title), op("ed_move_action").value("down"));
        down.set_sensitive(i + 1 < count);
        row.append(&down);
        row.append(&self.icon_press("list-remove-symbolic", &format!("− {}", a.title), op("ed_remove_action")));
        root.append(&row);
        error(root, a.reason.as_ref());
        for arg in &a.args {
            let label = if arg.required { format!("{} *", arg.label) } else { arg.label.clone() };
            let (row, id, op) =
                (self.named_row(&label), format!("{id}-{}", arg.name), op("ed_action_arg").id(&arg.name));
            match arg.control.as_str() {
                "bool" => row.append(&self.toggle(&id, &arg.label, arg.value == "true", op)),
                "choice" => row.append(&self.choice(&id, &arg.label, &arg.value, &arg.options, op)),
                _ => {
                    let e = self.text(&row, &id, &arg.label, &arg.value, &arg.options, op);
                    e.set_placeholder_text(Some(&arg.placeholder));
                }
            }
            root.append(&row);
            error(root, arg.error.as_ref());
        }
        a.notes.iter().for_each(|n| root.append(&label(n, &["x-dim", "x-caption"])));
    }

    // ───────────── 기록, 시뮬레이터, 갤러리 ─────────────

    fn log(&self, root: &gtk::Box, l: &RuleLogVm) {
        let row = hbox(token::SPACE_2);
        row.append(&self.choice("log-rule", "", &l.rule, &l.rules, Op::new("log_rule")));
        row.append(&self.choice("log-event", "", &l.event, &l.events, Op::new("log_event")));
        root.append(&row);
        for i in &l.items {
            let head = hbox(token::SPACE_2);
            head.append(&line(&i.time, &["x-dim", "x-caption", "x-number"]));
            head.append(&line(&i.title, &[]));
            head.append(&state(&i.status, &i.summary));
            let body = vbox(token::SPACE_1);
            for d in &i.details {
                let l = label(d, &[]);
                l.set_selectable(true);
                l.set_focusable(false);
                body.append(&l);
            }
            let e = gtk::Expander::builder().label_widget(&head).child(&body).name(format!("log-{}", i.id)).build();
            root.append(&e);
        }
    }

    fn simulator(&self, root: &gtk::Box, vm: &SimulatorVm) {
        let c = card();
        for s in &vm.signals {
            let row = hbox(token::SPACE_2);
            let names = vbox(0.0);
            names.set_size_request(token::PANEL_WIDTH as i32, -1);
            names.append(&line(&s.label, if s.is_virtual { &["heading"] } else { &[] }));
            names.append(&line(&s.id, &["x-mono", "x-dim", "x-caption"]));
            row.append(&names);
            let now = label(&s.current, if s.available { &[] } else { &["x-dim"] });
            now.set_hexpand(true);
            row.append(&now);
            let op = Op::new("sim_value").id(&s.id);
            let e = self.text(&row, &format!("sim-{}", s.id), &s.label, &s.value, &s.options, op);
            e.set_hexpand(false);
            c.append(&row);
        }
        root.append(&c);
        for r in &vm.rules {
            let c = card();
            let top = hbox(token::SPACE_2);
            top.append(&line(&r.name, &["heading"]));
            let s = state(&r.result, &r.result_label);
            s.set_hexpand(true);
            top.append(&s);
            top.append(&line(&r.outcome, if r.runs { &["heading"] } else { &[] }));
            c.append(&top);
            for p in &r.parts {
                let row = hbox(token::SPACE_2);
                row.set_margin_start((p.depth as f64 * token::SPACE_4) as i32);
                row.append(&label(&p.text, &["x-mono"]));
                row.append(&state(&p.result, &p.result_label));
                row.append(&label(&p.current, &["x-dim", "x-caption"]));
                c.append(&row);
            }
            root.append(&c);
        }
    }

    fn template(&self, root: &gtk::Box, t: &TemplateVm) {
        let c = card();
        c.append(&label(&t.title, &["heading"]));
        c.append(&label(&t.description, &["x-dim"]));
        t.slots.iter().for_each(|f| self.field(&c, f, Op::new("fill").key(&f.key)));
        if let Some(r) = &t.reason {
            c.append(&label(r, &["x-warning", "x-caption"]));
        }
        let b = self.press(&format!("add-{}", t.id), &t.add_label, Op::new("add_template").id(&t.id));
        b.set_sensitive(t.enabled);
        b.set_halign(gtk::Align::Start);
        c.append(&b);
        root.append(&c);
    }
}

fn popup(options: Rc<Vec<ChoiceVm>>, set: Rc<dyn Fn(String)>) -> gtk::Popover {
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    for o in options.iter() {
        let row = gtk::ListBoxRow::builder().child(&line(&described(o), &[])).sensitive(o.enabled).build();
        list.append(&row);
    }
    let root = vbox(token::SPACE_1);
    if options.len() >= SEARCH_FROM {
        let s = gtk::SearchEntry::new();
        let (l, all) = (list.clone(), options.clone());
        s.connect_search_changed(move |s| {
            let q = s.text().to_lowercase();
            let all = all.clone();
            l.set_filter_func(move |r| {
                let o = usize::try_from(r.index()).ok().and_then(|i| all.get(i));
                o.is_some_and(|o| q.is_empty() || described(o).to_lowercase().contains(&q) || o.id.contains(&q))
            });
        });
        root.append(&s);
    }
    let scroll = gtk::ScrolledWindow::builder().child(&list).hscrollbar_policy(gtk::PolicyType::Never);
    let max = (token::SETTINGS_HEIGHT / 2.0) as i32;
    root.append(&scroll.propagate_natural_height(true).max_content_height(max).build());
    let p = gtk::Popover::builder().child(&root).build();
    let w = p.downgrade();
    list.connect_row_activated(move |_, r| {
        w.upgrade().into_iter().for_each(|p| p.popdown());
        if let Some(o) = usize::try_from(r.index()).ok().and_then(|i| options.get(i)) {
            set(o.id.clone());
        }
    });
    p
}
