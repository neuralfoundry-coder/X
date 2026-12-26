//! 창을 띄우는 방법. X11에서는 창 관리자를 거치지 않는 창을, Wayland에서는 레이어 셸을 쓴다.
//! 둘 다 없으면(GNOME Wayland) 평범한 창으로 띄우고 자리는 컴포지터가 정한다.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gdk4_x11::{X11Display, X11Surface};
use gtk::{gdk, glib, prelude::*};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use x_pal::{Display, Displays, Rect, Windows};
use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::logic::Held;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Keys {
    /// 포커스를 받지 않는다 (HUD, 미리보기).
    None,
    /// 뜨면 키를 받고, 닫으면 돌려준다.
    Take,
    /// 떠도 키를 받지 않고, 누르면 받는다 ([`Host::focus`]). 닫으면 돌려준다.
    OnClick,
}

struct X {
    conn: RustConnection,
    root: Window,
}

pub struct Host {
    x: Option<X>,
    layer: bool,
    displays: Arc<dyn Displays>,
    windows: Arc<dyn Windows>,
    /// 키를 가져오기 전에 포커스가 있던 창.
    previous: Cell<Option<Window>>,
}

fn xid(w: &gtk::Window) -> Option<Window> {
    w.surface()?.downcast::<X11Surface>().ok().map(|s| s.xid() as Window)
}

impl Host {
    pub fn new(displays: Arc<dyn Displays>, windows: Arc<dyn Windows>) -> Rc<Self> {
        let on_x = gdk::Display::default().is_some_and(|d| d.is::<X11Display>());
        let x = on_x
            .then(|| {
                let (conn, n) = x11rb::connect(None).ok()?;
                let root = conn.setup().roots[n].root;
                Some(X { conn, root })
            })
            .flatten();
        let layer = !on_x && gtk4_layer_shell::is_supported();
        Rc::new(Self { x, layer, displays, windows, previous: Cell::new(None) })
    }

    /// 화면 위 원하는 자리에 창을 띄울 수 있는가.
    pub fn can_place(&self) -> bool {
        self.x.is_some() || self.layer
    }

    /// 드래그를 쫓을 수 있는가: 포인터의 전역 위치를 알아야 한다.
    pub fn tracks_pointer(&self) -> bool {
        self.x.is_some()
    }

    /// 테두리 없는 창. 처음 한 번만 부른다.
    pub fn floating(self: &Rc<Self>, name: &str, keys: Keys) -> gtk::Window {
        let w = gtk::Window::builder().decorated(false).resizable(false).title(name).name(name).build();
        w.add_css_class("x-floating");
        if self.layer {
            w.init_layer_shell();
            w.set_namespace(Some(name));
            w.set_layer(Layer::Overlay);
            w.set_keyboard_mode(match keys {
                Keys::None => KeyboardMode::None,
                Keys::Take => KeyboardMode::Exclusive,
                Keys::OnClick => KeyboardMode::OnDemand,
            });
        }
        if self.x.is_some() {
            let me = Rc::downgrade(self);
            w.connect_realize(move |w| {
                if let Some(me) = me.upgrade() {
                    me.unmanage(w);
                }
            });
        }
        if keys == Keys::Take {
            let me = Rc::downgrade(self);
            w.connect_map(move |w| {
                let (me, w) = (me.clone(), w.clone());
                glib::idle_add_local_once(move || {
                    if let Some(me) = me.upgrade() {
                        me.take_focus(&w);
                    }
                });
            });
        }
        if keys != Keys::None {
            let me = Rc::downgrade(self);
            w.connect_unmap(move |w| {
                if let Some(me) = me.upgrade() {
                    me.give_back(w);
                }
            });
        }
        w
    }

    fn unmanage(&self, w: &gtk::Window) {
        let (Some(x), Some(id)) = (&self.x, xid(w)) else { return };
        WidgetExt::display(w).sync();
        let a = ChangeWindowAttributesAux::new().override_redirect(1);
        let _ = x.conn.change_window_attributes(id, &a);
        let _ = x.conn.sync();
    }

    /// 누른 창에 키를 준다.
    pub fn focus(&self, w: &gtk::Window) {
        self.take_focus(w);
    }

    /// X11의 창 번호. 캡처가 X의 창 중 남길 것을 고를 때 쓴다.
    pub fn number(&self, w: &gtk::Window) -> Option<u32> {
        self.x.as_ref().and(xid(w))
    }

    fn take_focus(&self, w: &gtk::Window) {
        let (Some(x), Some(id)) = (&self.x, xid(w)) else { return };
        WidgetExt::display(w).sync();
        let now = x.conn.get_input_focus().ok().and_then(|c| c.reply().ok()).map(|r| r.focus);
        if self.previous.get().is_none() {
            self.previous.set(now.filter(|f| *f != id));
        }
        if x.conn.set_input_focus(InputFocus::PARENT, id, x11rb::CURRENT_TIME).is_ok_and(|c| c.check().is_err()) {
            tracing::debug!("창이 아직 보이지 않아 포커스를 주지 못했다");
        }
    }

    /// 닫을 때 X가 아직 포커스를 갖고 있을 때만 돌려준다. 사용자가 다른 창을 눌렀으면 그대로 둔다 (FR-LAU-003).
    fn give_back(&self, w: &gtk::Window) {
        let (Some(x), Some(prev)) = (&self.x, self.previous.take()) else { return };
        let now = x.conn.get_input_focus().ok().and_then(|c| c.reply().ok()).map(|r| r.focus);
        // 창이 사라지면 서버가 포커스를 뿌리 창으로 옮긴다.
        let ours = now.is_none_or(|f| f <= 1 || f == x.root || Some(f) == xid(w));
        if ours && prev > 1 {
            let _ = x.conn.set_input_focus(InputFocus::PARENT, prev, x11rb::CURRENT_TIME);
            let _ = x.conn.flush();
        }
    }

    /// 닫으면서 다른 창이 앞으로 온다. 이전 창에 돌려주지 않되, 아무도 받지 않았으면 그때 돌려준다 (FR-LAU-003).
    pub fn hand_off(self: &Rc<Self>) {
        let Some(prev) = self.previous.take() else { return };
        let me = self.clone();
        glib::timeout_add_local_once(std::time::Duration::from_secs(1), move || {
            let Some(x) = &me.x else { return };
            let now = x.conn.get_input_focus().ok().and_then(|c| c.reply().ok()).map(|r| r.focus);
            if me.previous.get().is_none() && now.is_none_or(|f| f <= 1 || f == x.root) {
                let _ = x.conn.set_input_focus(InputFocus::PARENT, prev, x11rb::CURRENT_TIME);
                let _ = x.conn.flush();
            }
        });
    }

    /// 뜰 때 포커스를 가져가지 않는 평범한 창으로 만든다. 하던 일을 끊지 않는다.
    pub fn quiet(&self, w: &gtk::Window) {
        w.set_focus_on_click(false);
        WidgetExt::realize(w);
        let (Some(x), Some(id)) = (&self.x, xid(w)) else { return };
        WidgetExt::display(w).sync();
        let atom = x.conn.intern_atom(false, b"_NET_WM_USER_TIME").ok().and_then(|c| c.reply().ok());
        if let Some(a) = atom {
            let _ = x.conn.change_property32(PropMode::REPLACE, id, a.atom, AtomEnum::CARDINAL, &[0]);
            let _ = x.conn.sync();
        }
    }

    /// 전역 좌표 `at`에 왼쪽 위를 맞춘다. 디스플레이 `d` 안의 자리다.
    pub fn place(&self, w: &gtk::Window, d: &Display, at: (i32, i32)) {
        if let Some(x) = &self.x {
            WidgetExt::realize(w);
            if let Some(id) = xid(w) {
                WidgetExt::display(w).sync();
                let c = ConfigureWindowAux::new().x(at.0).y(at.1).stack_mode(StackMode::ABOVE);
                let _ = x.conn.configure_window(id, &c);
                let _ = x.conn.sync();
            }
        } else if self.layer {
            w.set_monitor(monitor(d).as_ref());
            // 다른 표면의 자리를 비켜 가지 않는다. 자리는 이미 작업 영역 안에서 정했다.
            w.set_exclusive_zone(-1);
            w.set_anchor(Edge::Left, true);
            w.set_anchor(Edge::Top, true);
            w.set_margin(Edge::Left, at.0 - d.frame.x);
            w.set_margin(Edge::Top, at.1 - d.frame.y);
        }
    }

    /// 이미 보이는 창을 맨 위로 올린다.
    pub fn raise(&self, w: &gtk::Window) {
        if let (Some(x), Some(id)) = (&self.x, xid(w)) {
            WidgetExt::display(w).sync();
            let _ = x.conn.configure_window(id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
            let _ = x.conn.flush();
        }
    }

    /// 클릭을 다시 받는다.
    pub fn take_clicks(&self, w: &gtk::Window) {
        if let Some(s) = w.surface() {
            s.set_input_region(None);
        }
    }

    /// 클릭을 통과시킨다. 창이 보인 뒤에 부른다.
    pub fn click_through(&self, w: &gtk::Window) {
        if let Some(s) = w.surface() {
            s.set_input_region(Some(&gtk::cairo::Region::create()));
        }
    }

    /// 합성 관리자가 없으면 투명한 곳이 검게 나온다. 그릴 곳만 남기고 창을 오려 낸다.
    pub fn cut_out(&self, w: &gtk::Window, parts: &[Rect]) {
        let (Some(x), Some(id)) = (&self.x, xid(w)) else { return };
        if WidgetExt::display(w).is_composited() {
            return;
        }
        let r: Vec<Rectangle> = parts
            .iter()
            .map(|r| Rectangle { x: r.x as i16, y: r.y as i16, width: r.w.max(0) as u16, height: r.h.max(0) as u16 })
            .collect();
        let (so, sk) = (shape::SO::SET, shape::SK::BOUNDING);
        let _ = x.conn.shape_rectangles(so, sk, ClipOrdering::UNSORTED, id, 0, 0, &r);
        let _ = x.conn.flush();
    }

    /// 포인터의 전역 위치와 누르고 있는 수식키.
    pub fn pointer(&self) -> Option<((i32, i32), Held)> {
        let x = self.x.as_ref()?;
        let p = x.conn.query_pointer(x.root).ok()?.reply().ok()?;
        let on = |m: KeyButMask| p.mask.contains(m);
        let held = Held {
            shift: on(KeyButMask::SHIFT),
            ctrl: on(KeyButMask::CONTROL),
            alt: on(KeyButMask::MOD1),
            cmd: on(KeyButMask::MOD4),
        };
        Some(((p.root_x.into(), p.root_y.into()), held))
    }

    pub fn displays(&self) -> Vec<Display> {
        self.displays.displays().unwrap_or_default()
    }

    pub fn display_at(&self, p: (i32, i32)) -> Option<Display> {
        let all = self.displays();
        let hit = all
            .iter()
            .position(|d| p.0 >= d.frame.x && p.0 < d.frame.right() && p.1 >= d.frame.y && p.1 < d.frame.bottom());
        let i = hit.or_else(|| all.iter().position(|d| d.primary)).unwrap_or(0);
        all.into_iter().nth(i)
    }

    pub fn pointer_display(&self) -> Option<Display> {
        match self.pointer() {
            Some((p, _)) => self.display_at(p),
            None => self.active_display(),
        }
    }

    /// 활성 창이 있는 디스플레이 (FR-LAU-002).
    pub fn active_display(&self) -> Option<Display> {
        let f = self.windows.focused().ok().flatten().map(|w| w.frame);
        self.display_at(f.map_or((i32::MIN, i32::MIN), |f| (f.x + f.w / 2, f.y + f.h / 2)))
    }

    /// GTK의 논리 크기 → PAL 좌표. X11의 PAL 좌표는 물리 픽셀이고 Wayland는 논리 좌표다.
    pub fn scale(&self, w: &impl IsA<gtk::Widget>) -> f64 {
        if self.x.is_some() { f64::from(w.scale_factor()) } else { 1.0 }
    }

    /// 내용이 바라는 크기 (PAL 좌표).
    pub fn natural_size(&self, child: &impl IsA<gtk::Widget>) -> (i32, i32) {
        let (_, n) = child.preferred_size();
        let s = self.scale(child);
        ((f64::from(n.width()) * s) as i32, (f64::from(n.height()) * s) as i32)
    }
}

/// PAL 디스플레이와 같은 자리의 GDK 모니터.
fn monitor(d: &Display) -> Option<gdk::Monitor> {
    let list = gdk::Display::default()?.monitors();
    let all = (0..list.n_items()).filter_map(|i| list.item(i)?.downcast::<gdk::Monitor>().ok());
    all.into_iter().find(|m| {
        m.connector().is_some_and(|c| c == d.id.0) || {
            let g = m.geometry();
            (g.x(), g.y()) == (d.frame.x, d.frame.y)
        }
    })
}

/// 살아 있는 동안만 Esc를 전역으로 받는다 (FR-CAP-006). 포커스를 옮기지 않아 열린 메뉴가 닫히지 않는다.
/// Wayland에는 방법이 없어 누르는 것으로만 취소한다.
pub struct EscapeKey(Option<glib::SourceId>);

impl EscapeKey {
    pub fn new(host: &Host, run: impl Fn() + 'static) -> Self {
        Self(host.x.as_ref().and_then(|_| Self::grab(run)))
    }

    /// 이벤트를 기다리는 연결은 따로 둔다. 연결을 닫으면 그랩도 풀린다.
    fn grab(run: impl Fn() + 'static) -> Option<glib::SourceId> {
        const ESCAPE: u32 = 0xff1b;
        let (conn, n) = x11rb::connect(None).ok()?;
        let s = conn.setup();
        let (root, lo, count) = (s.roots[n].root, s.min_keycode, s.max_keycode - s.min_keycode + 1);
        let m = conn.get_keyboard_mapping(lo, count).ok()?.reply().ok()?;
        let at = m.keysyms.chunks(m.keysyms_per_keycode.max(1).into()).position(|k| k.contains(&ESCAPE))?;
        let (any, mode) = (ModMask::ANY, GrabMode::ASYNC);
        conn.grab_key(false, root, any, lo + at as u8, mode, mode).ok()?.check().ok()?;
        conn.flush().ok()?;
        let fd = std::os::fd::AsRawFd::as_raw_fd(conn.stream());
        Some(glib_unix::unix_fd_add_local(fd, glib::IOCondition::IN, move |_, _| {
            loop {
                match conn.poll_for_event() {
                    Ok(Some(x11rb::protocol::Event::KeyPress(_))) => run(),
                    Ok(Some(_)) => {}
                    Ok(None) => return glib::ControlFlow::Continue,
                    Err(_) => return glib::ControlFlow::Break,
                }
            }
        }))
    }
}

impl Drop for EscapeKey {
    fn drop(&mut self) {
        if let Some(s) = self.0.take() {
            s.remove();
        }
    }
}
