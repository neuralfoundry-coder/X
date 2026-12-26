//! 상태 항목의 내용. 그림은 여기서 그려 [`Tray`]에 넘긴다.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::cairo::{Context, Format, ImageSurface};
use gtk::glib;
use serde_json::json;
use x_core::Origin;
use x_viewmodel::sheet::{ActionsVm, RunnerVm};
use x_viewmodel::*;

use super::overlay::pangocairo_layout;
use super::panel::Panel;
use super::runner;
use super::style::{self, token};
use super::widgets::paint_icon;
use crate::core::Core;
use crate::tray::{Event, Item, MenuEntry, Pixmap, Tray};

const MAIN: &str = "main";
/// 그림의 한 변. 트레이는 정사각형 칸이라 넓은 위젯도 이 안에 넣는다.
pub const SIDE: i32 = 44;

pub struct Status {
    core: Core,
    tray: Tray,
    panel: Rc<Panel>,
    vm: RefCell<Option<StatusItemsVm>>,
    menus: RefCell<HashMap<String, ActionsVm>>,
    runner: RefCell<Option<RunnerVm>>,
    /// 도는 애니메이션: 지금 속도와 그 타이머.
    playing: RefCell<Option<(f32, glib::SourceId)>>,
    frame: Cell<usize>,
    frames: RefCell<Option<(FrameKey, Vec<Pixmap>)>>,
}

/// 미리 그린 프레임을 가르는 것: 캐릭터와 어두운 모드.
type FrameKey = (String, bool);

/// 트레이는 프레임마다 그림을 D-Bus로 받는다. 코어가 이미 낮추지만 셸에서도 넘지 않게 한다 (specs/05 §8.4).
const MAX_FPS: f32 = 8.0;

/// X 아이콘 메뉴의 항목: 문구 키, 커맨드. 빈 것은 구분선이다.
const MAIN_MENU: [(&str, &str); 6] = [
    ("shell.linux.menu_palette", "launcher.palette.toggle"),
    ("shell.linux.menu_settings", "settings.window.open"),
    ("", ""),
    ("shell.linux.menu_resume", "input.transform.resume"),
    ("", ""),
    ("shell.linux.menu_quit", "settings.app.quit"),
];

impl Status {
    pub fn new(core: Core, tray: Tray, panel: &Rc<Panel>) -> Rc<Self> {
        Rc::new(Self {
            core,
            tray,
            panel: panel.clone(),
            vm: RefCell::default(),
            menus: RefCell::default(),
            runner: RefCell::default(),
            playing: RefCell::default(),
            frame: Cell::default(),
            frames: RefCell::default(),
        })
    }

    pub fn apply(&self, vm: StatusItemsVm) {
        *self.vm.borrow_mut() = Some(vm);
        self.redraw();
    }

    pub fn menu(&self, vm: ActionsVm) {
        self.menus.borrow_mut().insert(vm.target.clone(), vm);
        self.redraw();
    }

    /// 부하 애니메이션 (FR-MON-080–084). 언제 얼마나 빠르게 움직일지는 모듈이 정한다.
    pub fn runner(self: &Rc<Self>, vm: RunnerVm) {
        let fps = if vm.active && !vm.still { vm.fps.clamp(0.0, MAX_FPS) } else { 0.0 };
        let changed = self.runner.borrow().as_ref() != Some(&vm);
        *self.runner.borrow_mut() = Some(vm);
        if self.playing.borrow().as_ref().map_or(0.0, |p| p.0) != fps {
            if let Some((_, id)) = self.playing.take() {
                id.remove();
            }
            if fps > 0.0 {
                let w = Rc::downgrade(self);
                let id = glib::timeout_add_local(std::time::Duration::from_secs_f32(1.0 / fps), move || {
                    let Some(me) = w.upgrade() else { return glib::ControlFlow::Break };
                    me.frame.set(me.frame.get().wrapping_add(1));
                    if let Some(p) = me.runner_frame() {
                        me.tray.icon(MAIN, p);
                    }
                    glib::ControlFlow::Continue
                });
                *self.playing.borrow_mut() = Some((fps, id));
            }
        }
        if changed {
            self.redraw();
        }
    }

    /// 지금 보일 애니메이션 그림. 경고나 "깨어 있음" 표시가 있으면 그쪽이 먼저라 `None`이다.
    fn runner_frame(&self) -> Option<Pixmap> {
        let vm = self.vm.borrow();
        let icon = vm.as_ref()?.main_icon.as_str();
        if !matches!(icon, "" | "icon.x") {
            return None;
        }
        let r = self.runner.borrow();
        let r = r.as_ref().filter(|r| r.active)?;
        let c = ink(Level::Normal);
        if r.still {
            return Some(render(|cr| runner::still(cr, &r.character, r.load.into(), c)));
        }
        let key = (r.character.clone(), style::dark());
        let mut cache = self.frames.borrow_mut();
        if cache.as_ref().is_none_or(|f| f.0 != key) {
            let n = runner::count(&r.character);
            let all = (0..n).map(|i| render(|cr| runner::frame(cr, &r.character, i as f64 / n as f64, c)));
            *cache = Some((key, all.collect()));
        }
        let all = &cache.as_ref()?.1;
        all.get(self.frame.get() % all.len().max(1)).cloned()
    }

    pub fn redraw(&self) {
        let vm = self.vm.borrow();
        let Some(vm) = vm.as_ref() else { return };
        let mut items = Vec::new();
        if vm.main_visible {
            let name = x_i18n::PRODUCT_NAME;
            let title = if vm.main_badge.is_empty() { name.into() } else { format!("{name} · {}", vm.main_badge) };
            let icon = if vm.main_icon.is_empty() { "icon.x" } else { &vm.main_icon };
            let menu = MAIN_MENU
                .iter()
                .map(|(k, _)| MenuEntry {
                    label: if k.is_empty() { String::new() } else { self.core.text(k) },
                    separator: k.is_empty(),
                    checked: false,
                })
                .collect();
            let pixmap = self.runner_frame().unwrap_or_else(|| {
                render(|cr| paint_icon(cr, icon, (4.0, 4.0), f64::from(SIDE) - 8.0, ink(Level::Normal)))
            });
            items.push(Item { id: MAIN.into(), tooltip: title.clone(), title, pixmap, attention: false, menu });
        }
        let menus = self.menus.borrow();
        for w in &vm.items {
            let text = [w.text.as_str(), &w.text2].join(" ").trim().to_string();
            let tooltip = if w.tooltip.is_empty() { text.clone() } else { w.tooltip.clone() };
            let entry = |a: &x_viewmodel::sheet::ActionVm| MenuEntry {
                label: a.label.clone(),
                checked: a.selected,
                separator: false,
            };
            items.push(Item {
                id: w.id.clone(),
                title: if text.is_empty() { tooltip.clone() } else { text },
                tooltip,
                pixmap: render(|cr| widget(cr, w)),
                attention: w.level == Level::Critical,
                menu: menus.get(&w.id).map(|m| m.items.iter().map(entry).collect()).unwrap_or_default(),
            });
        }
        self.tray.set(items);
    }

    pub fn event(&self, e: Event) {
        match e {
            Event::Host(on) => self.core.settings_raw(json!({"intent": "status_icon", "visible": on})),
            Event::Activate { id, x, y } if id == MAIN => {
                // 자리를 알려 주지 않는 호스트는 0, 0을 보낸다.
                self.panel.set_anchor((x > 0 || y > 0).then_some((x, y)));
                self.core.invoke("command.panel.toggle", json!({}), Origin::Panel);
            }
            Event::Activate { id, .. } => {
                let vm = self.vm.borrow();
                if let Some(w) = vm.iter().flat_map(|v| &v.items).find(|w| w.id == id) {
                    self.core.invoke_json(&w.command, &w.args_json, Origin::Panel);
                }
            }
            Event::Menu { id, index } if id == MAIN => match MAIN_MENU.get(index) {
                Some((_, c @ "settings.app.quit")) => self.core.confirmed(c, Origin::Panel),
                Some((_, c)) => self.core.invoke(c, json!({}), Origin::Panel),
                None => {}
            },
            Event::Menu { id, index } => {
                if let Some(a) = self.menus.borrow().get(&id).and_then(|m| m.items.get(index)) {
                    self.core.invoke_json(&a.command, &a.args_json, Origin::Panel);
                }
            }
        }
    }
}

/// 트레이가 요구하는 네트워크 순서의 곱하지 않은 ARGB로 바꾼다.
fn render(draw: impl FnOnce(&Context)) -> Pixmap {
    let Ok(mut s) = ImageSurface::create(Format::ARgb32, SIDE, SIDE) else { return Pixmap::default() };
    if let Ok(cr) = Context::new(&s) {
        draw(&cr);
    }
    s.flush();
    let Ok(data) = s.data() else { return Pixmap::default() };
    let (px, _) = data.as_chunks::<4>();
    let out = px.iter().flat_map(|p| {
        let [a, r, g, b] = u32::from_ne_bytes(*p).to_be_bytes();
        let un = |c: u8| if a == 0 { 0 } else { (u32::from(c) * 255 / u32::from(a)).min(255) as u8 };
        [a, un(r), un(g), un(b)]
    });
    (SIDE, SIDE, out.collect())
}

fn ink(level: Level) -> [f64; 4] {
    match level {
        Level::Critical => style::color(token::COLOR_STATUS_CRITICAL),
        Level::Warning => style::color(token::COLOR_STATUS_WARNING),
        Level::Normal if style::dark() => [1.0, 1.0, 1.0, 0.95],
        Level::Normal => [0.1, 0.1, 0.1, 0.95],
    }
}

fn widget(cr: &Context, w: &StatusItemVm) {
    let (side, c) = (f64::from(SIDE), ink(w.level));
    // 글이 들어갈 세로 범위. 막대와 선은 아래쪽 띠에 그린다.
    let mut bottom = side;
    match w.style {
        WidgetStyle::Icon => return paint_icon(cr, &w.icon, (4.0, 4.0), side - 8.0, c),
        WidgetStyle::Text | WidgetStyle::Label => {}
        WidgetStyle::Bar => {
            let f = f64::from(w.fraction.unwrap_or(0.0).clamp(0.0, 1.0));
            style::set_source(cr, c, 0.3);
            cr.rectangle(2.0, side - 10.0, side - 4.0, 7.0);
            let _ = cr.fill();
            style::set_source(cr, c, 1.0);
            cr.rectangle(2.0, side - 10.0, (side - 4.0) * f, 7.0);
            let _ = cr.fill();
            bottom -= 11.0;
        }
        WidgetStyle::Sparkline => {
            let pts = &w.series[w.series.len().saturating_sub(30)..];
            style::set_source(cr, c, 1.0);
            cr.set_line_width(2.0);
            let step = (side - 4.0) / (pts.len().max(2) - 1) as f64;
            for (i, v) in pts.iter().enumerate() {
                let (x, y) = (2.0 + step * i as f64, side - 3.0 - f64::from(v.clamp(0.0, 1.0)) * 16.0);
                if i == 0 { cr.move_to(x, y) } else { cr.line_to(x, y) }
            }
            let _ = cr.stroke();
            bottom -= 20.0;
        }
    }
    let lines: Vec<&str> = [w.text.as_str(), &w.text2].into_iter().filter(|t| !t.is_empty()).collect();
    let each = bottom / lines.len().max(1) as f64;
    for (i, t) in lines.iter().enumerate() {
        // 칸에 맞는 가장 큰 글자. 폭과 높이 중 먼저 차는 쪽에 맞춘다.
        let probe = pangocairo_layout(cr, t, 20.0);
        let (pw, ph) = probe.pixel_size();
        let k = (side / f64::from(pw.max(1))).min(each / f64::from(ph.max(1)) * 1.15);
        let l = pangocairo_layout(cr, t, (20.0 * k).clamp(6.0, 26.0));
        let (w, h) = l.pixel_size();
        style::set_source(cr, c, 1.0);
        cr.move_to((side - f64::from(w)) / 2.0, each * i as f64 + (each - f64::from(h)) / 2.0);
        pangocairo::functions::show_layout(cr, &l);
    }
}
