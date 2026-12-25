//! 캡처 화면 (specs/08 §7): 영역 선택, 초읽기, 섬네일, 고정 창, 편집기, 기록.
//! 판정은 코어의 선택 모델과 모듈이 한다. 여기서는 입력을 넘기고 상태를 그린다.

mod dialogs;
mod editor;
mod floats;
mod select;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gtk::{gdk, glib, prelude::*};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use x_viewmodel::capture::{ButtonVm, RectVm};
use x_viewmodel::frames::{self, FrameData, FrameRef};

use super::host::Host;
use super::style::token;
use super::widgets::*;
use crate::core::Core;

const MODULE: &str = "capture";

fn send(core: &Core, surface: &str, v: Value) {
    core.module(MODULE, surface, v);
}

pub struct Capture {
    select: Rc<select::Select>,
    floats: floats::Floats,
    editor: Rc<editor::Editor>,
    dialogs: dialogs::Dialogs,
}

impl Capture {
    pub fn new(core: Core, host: &Rc<Host>) -> Self {
        Self {
            select: select::Select::new(core.clone(), host),
            floats: floats::Floats::new(core.clone(), host),
            editor: editor::Editor::new(core.clone()),
            dialogs: dialogs::Dialogs::new(core),
        }
    }

    pub fn apply(&self, kind: &str, v: Value) {
        fn with<T: DeserializeOwned>(kind: &str, v: Value, f: impl FnOnce(T)) {
            match serde_json::from_value(v) {
                Ok(v) => f(v),
                Err(e) => tracing::error!(kind, error = %e, "뷰 모델 형식이 다르다"),
            }
        }
        match kind {
            "capture.overlay" => with(kind, v, |v| self.select.apply(v)),
            "capture.countdown" => with(kind, v, |v| self.floats.countdown(&v)),
            "capture.thumbs" => with(kind, v, |v| self.floats.thumbs(&v)),
            "capture.pins" => with(kind, v, |v| self.floats.pins(v)),
            "capture.scroll" => with(kind, v, |v| self.floats.scroll(&v)),
            "capture.record" => with(kind, v, |v| self.floats.record(&v)),
            "capture.editor" => with(kind, v, |v| self.editor.apply(v)),
            "capture.permission" => with(kind, v, |v| self.dialogs.permission(&v)),
            "capture.code" => with(kind, v, |v| self.dialogs.code(&v)),
            "capture.history" => with(kind, v, |v| self.dialogs.history(v)),
            "capture.shutter" => shutter(),
            _ => tracing::debug!(kind, "Linux 셸에 아직 없는 화면"),
        }
    }
}

/// 데스크톱의 소리 테마에 있는 셔터 소리. 없으면 조용하다.
fn shutter() {
    const SOUND: &str = "/usr/share/sounds/freedesktop/stereo/camera-shutter.oga";
    if std::path::Path::new(SOUND).exists() {
        gtk::MediaFile::for_filename(SOUND).play();
    }
}

// ───────────── 이미지 빌리기 (ADR-004) ─────────────

/// 코어의 픽셀을 복사하지 않고 쥔다. 텍스처가 사라질 때 돌려준다.
struct Lease(Arc<FrameData>, u64);

impl AsRef<[u8]> for Lease {
    fn as_ref(&self) -> &[u8] {
        &self.0.rgba
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        frames::release(self.1);
    }
}

fn frame(r: FrameRef) -> Option<gdk::Texture> {
    let d = frames::acquire(r.id)?;
    let (w, h) = (d.w, d.h);
    texture(w, h, glib::Bytes::from_owned(Lease(d, r.id)))
}

/// 같은 이미지를 매번 새로 빌리지 않게 한다.
#[derive(Default)]
struct Slot(RefCell<Option<(FrameRef, gdk::Texture)>>);

impl Slot {
    fn get(&self, r: FrameRef) -> Option<gdk::Texture> {
        let mut s = self.0.borrow_mut();
        if s.as_ref().is_none_or(|s| s.0 != r) {
            *s = frame(r).map(|t| (r, t));
        }
        s.as_ref().map(|s| s.1.clone())
    }
}

/// cairo로 그릴 그림. cairo는 알파를 곱한 BGRA를 쓴다.
fn surface(w: u32, h: u32, rgba: &[u8]) -> Option<gtk::cairo::ImageSurface> {
    let (wi, hi) = (i32::try_from(w).ok()?, i32::try_from(h).ok()?);
    let stride = w as usize * 4;
    if w == 0 || h == 0 || rgba.len() != stride * h as usize {
        return None;
    }
    let mut out = Vec::with_capacity(rgba.len());
    for p in rgba.as_chunks::<4>().0 {
        let a = u32::from(p[3]);
        let k = |c: u8| (u32::from(c) * a + 127) / 255;
        out.extend_from_slice(&(a << 24 | k(p[0]) << 16 | k(p[1]) << 8 | k(p[2])).to_ne_bytes());
    }
    gtk::cairo::ImageSurface::create_for_data(out, gtk::cairo::Format::ARgb32, wi, hi, stride as i32).ok()
}

fn frame_surface(r: FrameRef) -> Option<gtk::cairo::ImageSurface> {
    let d = frames::get(r.id)?;
    surface(d.w, d.h, &d.rgba)
}

// ───────────── 함께 쓰는 것 ─────────────

fn rgba([r, g, b, a]: [u8; 4]) -> (f64, f64, f64, f64) {
    let f = |c| f64::from(c) / 255.0;
    (f(r), f(g), f(b), f(a))
}

fn held(m: gdk::ModifierType) -> x_viewmodel::capture_select::Mods {
    x_viewmodel::capture_select::Mods {
        shift: m.contains(gdk::ModifierType::SHIFT_MASK),
        alt: m.contains(gdk::ModifierType::ALT_MASK),
        command: m.contains(gdk::ModifierType::CONTROL_MASK),
    }
}

/// 코어가 아는 키 이름. 한글 자판에서도 글쇠 위치로 글자를 얻는다.
fn key_name(k: gdk::Key, code: u32) -> Option<String> {
    use gdk::Key;
    let name = match k {
        Key::Left | Key::KP_Left => "left",
        Key::Right | Key::KP_Right => "right",
        Key::Up | Key::KP_Up => "up",
        Key::Down | Key::KP_Down => "down",
        Key::Return | Key::KP_Enter => "enter",
        Key::Escape => "escape",
        Key::space => "space",
        Key::BackSpace | Key::Delete | Key::KP_Delete => "delete",
        _ => {
            let ascii = |k: Key| k.to_unicode().filter(char::is_ascii_graphic).map(|c| c.to_ascii_lowercase());
            let first = || {
                let all = gdk::Display::default()?.map_keycode(code)?;
                all.into_iter().filter(|(m, _)| m.level() == 0).find_map(|(_, k)| ascii(k))
            };
            return ascii(k).or_else(first).map(String::from);
        }
    };
    Some(name.into())
}

/// 뷰 모델의 버튼 하나. 도구처럼 맞는 그림이 없으면 이름을 쓴다.
fn tool(b: &ButtonVm, text: bool, f: impl Fn() + 'static) -> gtk::Button {
    let k = gtk::Button::builder().css_classes(["x-tool"]).name(format!("tool-{}", b.id)).build();
    let named = text || b.icon.is_empty() || b.icon.starts_with("icon.capture.tool.");
    if named {
        k.set_label(b.label.split(" (").next().unwrap_or_default());
    } else {
        k.add_css_class("flat");
        k.set_child(Some(&icon(&b.icon, token::CAPTURE_BUTTON_ICON)));
    }
    if b.on {
        k.add_css_class("x-on");
    }
    k.set_sensitive(b.disabled.is_none());
    let why = b.disabled.as_ref().filter(|d| !d.is_empty());
    k.set_tooltip_text(Some(&why.map_or(b.label.clone(), |d| format!("{} — {d}", b.label))));
    k.update_property(&[gtk::accessible::Property::Label(&b.label)]);
    let pressed = if b.on { gtk::AccessibleTristate::True } else { gtk::AccessibleTristate::False };
    k.update_state(&[gtk::accessible::State::Pressed(pressed)]);
    k.connect_clicked(move |_| f());
    k
}

fn bar() -> gtk::Box {
    let b = hbox(token::SPACE_1);
    b.add_css_class("x-surface");
    b.add_css_class("x-bar");
    b
}

/// 버튼 목록이 든 펼침 메뉴.
/// 누른 자리 `at`에 뜨는 메뉴. `parent`는 배치 관리자가 있는 위젯이어야 한다.
fn menu(parent: &impl IsA<gtk::Widget>, at: Option<(f64, f64)>, items: &[ButtonVm], pick: Rc<dyn Fn(&str)>) {
    let (list, pop) = (vbox(0.0), gtk::Popover::builder().has_arrow(false).build());
    for b in items {
        let (p, pick, id) = (pop.downgrade(), pick.clone(), b.id.clone());
        let text = if b.on { format!("✓ {}", b.label) } else { b.label.clone() };
        let k = button(&text, move || {
            p.upgrade().into_iter().for_each(|p| p.popdown());
            pick(&id);
        });
        k.add_css_class("flat");
        k.set_widget_name(&format!("menu-{}", b.id));
        k.set_sensitive(b.disabled.is_none());
        list.append(&k);
    }
    pop.set_child(Some(&list));
    pop.set_parent(parent);
    if let Some((x, y)) = at {
        pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    }
    pop.connect_closed(|p| {
        let p = p.clone();
        glib::idle_add_local_once(move || p.unparent());
    });
    pop.popup();
}

fn id_only(id: &str) -> Value {
    json!({"id": id})
}

fn center(r: &RectVm) -> (i32, i32) {
    ((r.x + r.w / 2.0) as i32, (r.y + r.h / 2.0) as i32)
}
