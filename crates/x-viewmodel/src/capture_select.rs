//! 영역 선택 모델 (specs/08 §4.2). 셸의 오버레이가 `x-ffi`를 거쳐 직접 쥐고 쓴다.
//!
//! 끌기 중에는 코어(에이전트)를 부르지 않는다: 코어는 띄울 때 [`SelectInit`] 표를 넘기고, 셸은 포인터·키
//! 입력마다 이 모델을 같은 스레드에서 부른다. 판정을 셸 언어로 쓰지 않은 것은 세 셸이 같은 동작을 하고
//! 자동 테스트로 확인하기 위해서다. 락도 I/O도 없다.
//!
//! 좌표는 전역 논리 픽셀(소수). 모든 결과는 디스플레이의 물리 픽셀 격자에 맞춘다. "1 px"은 물리 픽셀이다.

use serde::{Deserialize, Serialize};

use crate::capture::RectVm;
use crate::frames;

/// 창 가장자리에 달라붙는 거리 (논리 픽셀).
pub const SNAP: f64 = 6.0;
/// 이보다 덜 움직이면 클릭이다.
const CLICK: f64 = 3.0;
const HANDLE: f64 = 8.0;
/// 돋보기 한 변의 픽셀 수. 8배로 그린다.
pub const LOUPE: i64 = 17;
pub const LOUPE_ZOOM: u32 = 8;
/// 가장자리로 보는 색 차이 (화면 자).
const EDGE: i32 = 24;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Area,
    Window,
    /// 색상 추출.
    Color,
    /// 화면 자.
    Ruler,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorFormat {
    #[default]
    Hex,
    Rgb,
    Hsl,
}

impl ColorFormat {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "hex" => Self::Hex,
            "rgb" => Self::Rgb,
            "hsl" => Self::Hsl,
            _ => return None,
        })
    }
    fn next(self) -> Self {
        match self {
            Self::Hex => Self::Rgb,
            Self::Rgb => Self::Hsl,
            Self::Hsl => Self::Hex,
        }
    }
    pub fn render(self, c: [u8; 4]) -> String {
        let [r, g, b, _] = c;
        match self {
            Self::Hex => format!("#{r:02X}{g:02X}{b:02X}"),
            Self::Rgb => format!("rgb({r}, {g}, {b})"),
            Self::Hsl => {
                let (rf, gf, bf) = (f64::from(r) / 255.0, f64::from(g) / 255.0, f64::from(b) / 255.0);
                let (max, min) = (rf.max(gf).max(bf), rf.min(gf).min(bf));
                let (l, d) = ((max + min) / 2.0, max - min);
                let s = if d == 0.0 { 0.0 } else { d / (1.0 - (2.0 * l - 1.0).abs()) };
                let h = if d == 0.0 {
                    0.0
                } else if max == rf {
                    60.0 * ((gf - bf) / d).rem_euclid(6.0)
                } else if max == gf {
                    60.0 * ((bf - rf) / d + 2.0)
                } else {
                    60.0 * ((rf - gf) / d + 4.0)
                };
                format!("hsl({}, {}%, {}%)", h.round() as i64 % 360, (s * 100.0).round(), (l * 100.0).round())
            }
        }
    }
}

/// 비율 제약 (FR-CAP-015).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Ratio {
    #[default]
    Free,
    Aspect {
        w: f64,
        h: f64,
    },
    /// 물리 픽셀로 고정한 크기.
    Fixed {
        w: f64,
        h: f64,
    },
}

impl Ratio {
    /// `free`, `16:9`, `1280x720`.
    pub fn parse(s: &str) -> Option<Ratio> {
        if s == "free" {
            return Some(Ratio::Free);
        }
        let pair = |sep: char| {
            let (a, b) = s.split_once(sep)?;
            let (a, b) = (a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?);
            (a > 0.0 && b > 0.0 && a.is_finite() && b.is_finite()).then_some((a, b))
        };
        pair(':')
            .map(|(w, h)| Ratio::Aspect { w, h })
            .or_else(|| pair('x').or_else(|| pair('×')).map(|(w, h)| Ratio::Fixed { w, h }))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SelectDisplay {
    pub id: String,
    pub frame: RectVm,
    pub scale: f64,
    /// 돋보기·자에 쓰는 이미지. 없으면 돋보기를 띄우지 않는다.
    pub image: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SelectWindow {
    pub id: u32,
    pub frame: RectVm,
}

/// 띄울 때 한 번 넘기는 표.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SelectInit {
    pub mode: Mode,
    /// 영역·창을 스페이스로 오갈 수 있는가.
    pub can_switch: bool,
    pub displays: Vec<SelectDisplay>,
    /// 앞에서 뒤 순서.
    pub windows: Vec<SelectWindow>,
    pub elements: Vec<RectVm>,
    pub snap: bool,
    /// `adjust` 방식: 떼도 끝나지 않고 고칠 수 있다.
    pub adjust: bool,
    pub magnifier: bool,
    pub color_format: ColorFormat,
    pub ratios: Vec<Ratio>,
    /// 시작할 때의 포인터 위치.
    pub pointer: (f64, f64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mods {
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub command: bool,
}

/// 끝난 결과. 셸은 그대로 코어에 넘긴다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Cancel,
    Area {
        display: String,
        rect: RectVm,
        /// 도구 막대에서 고른 동작.
        action: Option<String>,
    },
    Window {
        id: u32,
        action: Option<String>,
    },
    Color {
        value: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LoupeVm {
    /// 돋보기 상자의 왼쪽 위. 화면 끝에서는 반대쪽으로 넘어간다.
    pub x: f64,
    pub y: f64,
    /// 한 변의 픽셀 수와 배율.
    pub side: u32,
    pub zoom: u32,
    /// RGBA를 이어 붙인 값. 화면 밖은 투명이다.
    pub pixels: Vec<u8>,
    /// `812, 440` 물리 픽셀, 디스플레이 기준.
    pub position: String,
    pub color: String,
    pub swatch: [u8; 4],
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RulerVm {
    pub from: (f64, f64),
    pub to: (f64, f64),
    pub label: String,
    /// 가장 가까운 가장자리까지의 선 (왼·오른·위·아래).
    pub guides: Vec<((f64, f64), (f64, f64))>,
}

/// 그릴 상태.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SelectState {
    pub mode: Mode,
    pub rect: Option<RectVm>,
    /// 포인터 아래 창·요소.
    pub highlight: Option<RectVm>,
    /// `640 × 360` 물리 픽셀 (FR-CAP-013).
    pub size: String,
    pub size_at: (f64, f64),
    pub handles: Vec<(f64, f64)>,
    pub toolbar: bool,
    pub toolbar_at: (f64, f64),
    pub crosshair: (f64, f64),
    pub loupe: Option<LoupeVm>,
    pub ruler: Option<RulerVm>,
    pub ratio: usize,
    /// 클립보드에 넣을 색상 값 (`C`). 한 번만 나온다.
    pub copy_color: Option<String>,
    pub outcome: Option<Outcome>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    New { anchor: (f64, f64) },
    Move { grab: (f64, f64), origin: RectVm },
    /// 잡은 변: 왼, 위, 오른, 아래.
    Resize { edges: [bool; 4], origin: RectVm },
    Measure { from: (f64, f64) },
}

#[derive(Debug)]
pub struct Selection {
    init: SelectInit,
    mode: Mode,
    format: ColorFormat,
    ratio: usize,
    display: usize,
    pointer: (f64, f64),
    mods: Mods,
    rect: Option<RectVm>,
    drag: Option<Drag>,
    down_at: Option<(f64, f64)>,
    /// 키보드로 정한 시작점.
    key_anchor: Option<(f64, f64)>,
    measured: Option<((f64, f64), (f64, f64))>,
    copy: Option<String>,
    outcome: Option<Outcome>,
}

impl Selection {
    pub fn new(init: SelectInit) -> Self {
        let mut s = Self {
            mode: init.mode,
            format: init.color_format,
            pointer: init.pointer,
            ratio: 0,
            display: 0,
            mods: Mods::default(),
            rect: None,
            drag: None,
            down_at: None,
            key_anchor: None,
            measured: None,
            copy: None,
            outcome: None,
            init,
        };
        s.follow(s.pointer);
        s
    }

    fn display(&self) -> SelectDisplay {
        self.init.displays.get(self.display).cloned().unwrap_or_default()
    }

    fn scale(&self) -> f64 {
        self.init.displays.get(self.display).map_or(1.0, |d| if d.scale > 0.0 { d.scale } else { 1.0 })
    }

    fn frame(&self) -> RectVm {
        self.init.displays.get(self.display).map(|d| d.frame).unwrap_or_default()
    }

    /// 물리 픽셀 격자에 맞춘다.
    fn grid(&self, v: f64, origin: f64) -> f64 {
        let s = self.scale();
        ((v - origin) * s).round() / s + origin
    }

    fn snap_px(&self, p: (f64, f64)) -> (f64, f64) {
        let f = self.frame();
        (self.grid(p.0, f.x).clamp(f.x, f.right()), self.grid(p.1, f.y).clamp(f.y, f.bottom()))
    }

    /// 끌고 있지 않을 때만 디스플레이를 바꾼다: 선택은 시작한 디스플레이 안에 머문다 (FR-CAP-001).
    fn follow(&mut self, p: (f64, f64)) {
        if self.drag.is_none()
            && self.key_anchor.is_none()
            && let Some(i) = self.init.displays.iter().position(|d| d.frame.contains(p.0, p.1))
            && (i == self.display || self.rect.is_none())
        {
            self.display = i;
        }
        self.pointer = self.snap_px(p);
    }

    fn window_at(&self, p: (f64, f64)) -> Option<&SelectWindow> {
        self.init.windows.iter().find(|w| w.frame.contains(p.0, p.1))
    }

    /// 클릭 한 번으로 고를 사각형. 요소가 있으면 가장 작은 것, 없으면 창 (FR-CAP-011, 012).
    fn target_at(&self, p: (f64, f64)) -> Option<RectVm> {
        if !self.init.snap || self.mods.alt {
            return None;
        }
        let win = self.window_at(p).map(|w| w.frame);
        let el = self
            .init
            .elements
            .iter()
            .filter(|e| e.contains(p.0, p.1) && e.w >= 4.0 && e.h >= 4.0)
            .min_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h)));
        el.copied().or(win).map(|r| self.fit(r.intersect(&self.frame()))).filter(|r| r.w > 0.0 && r.h > 0.0)
    }

    /// 사각형의 네 변을 물리 픽셀에 맞춘다.
    fn fit(&self, r: RectVm) -> RectVm {
        let (a, b) = (self.snap_px((r.x, r.y)), self.snap_px((r.right(), r.bottom())));
        RectVm::from_points(a, b)
    }

    fn snap_axis(&self, v: f64, horizontal: bool) -> f64 {
        if !self.init.snap || self.mods.alt {
            return v;
        }
        self.init
            .windows
            .iter()
            .map(|w| &w.frame)
            .chain(&self.init.elements)
            .flat_map(|f| if horizontal { [f.x, f.right()] } else { [f.y, f.bottom()] })
            .filter(|e| (e - v).abs() <= SNAP)
            .min_by(|a, b| (a - v).abs().total_cmp(&(b - v).abs()))
            .unwrap_or(v)
    }

    fn snapped(&self, p: (f64, f64)) -> (f64, f64) {
        self.snap_px((self.snap_axis(p.0, true), self.snap_axis(p.1, false)))
    }

    fn current_ratio(&self) -> Ratio {
        if self.mods.shift {
            return Ratio::Aspect { w: 1.0, h: 1.0 };
        }
        self.init.ratios.get(self.ratio).copied().unwrap_or_default()
    }

    /// 고정점에서 `p`까지의 사각형. 비율과 디스플레이 경계를 함께 지킨다.
    fn spanned(&self, anchor: (f64, f64), p: (f64, f64)) -> RectVm {
        let f = self.frame();
        let (sx, sy) = (if p.0 < anchor.0 { -1.0 } else { 1.0 }, if p.1 < anchor.1 { -1.0 } else { 1.0 });
        let room = (
            if sx < 0.0 { anchor.0 - f.x } else { f.right() - anchor.0 },
            if sy < 0.0 { anchor.1 - f.y } else { f.bottom() - anchor.1 },
        );
        let (mut w, mut h) = ((p.0 - anchor.0).abs(), (p.1 - anchor.1).abs());
        match self.current_ratio() {
            Ratio::Free => {}
            Ratio::Aspect { w: rw, h: rh } => {
                let k = (w / rw).max(h / rh).min(room.0 / rw).min(room.1 / rh).max(0.0);
                (w, h) = (k * rw, k * rh);
            }
            Ratio::Fixed { w: fw, h: fh } => {
                let s = self.scale();
                (w, h) = ((fw / s).min(f.w), (fh / s).min(f.h));
                // 고정 크기는 포인터를 왼쪽 위 모서리로 삼아 옮긴다.
                let x = p.0.min(f.right() - w).max(f.x);
                let y = p.1.min(f.bottom() - h).max(f.y);
                return self.fit(RectVm::new(x, y, w, h));
            }
        }
        self.fit(RectVm::from_points(anchor, (anchor.0 + sx * w, anchor.1 + sy * h)))
    }

    pub fn pointer_move(&mut self, x: f64, y: f64, mods: Mods) {
        self.mods = mods;
        self.follow((x, y));
        let p = self.pointer;
        match self.drag {
            Some(Drag::New { anchor }) => self.rect = Some(self.spanned(anchor, self.snapped(p))),
            Some(Drag::Move { grab, origin }) => {
                let f = self.frame();
                let nx = (origin.x + p.0 - grab.0).clamp(f.x, (f.right() - origin.w).max(f.x));
                let ny = (origin.y + p.1 - grab.1).clamp(f.y, (f.bottom() - origin.h).max(f.y));
                self.rect = Some(RectVm::new(self.grid(nx, f.x), self.grid(ny, f.y), origin.w, origin.h));
            }
            Some(Drag::Resize { edges, origin }) => {
                let q = self.snapped(p);
                let ratio = self.current_ratio();
                if ratio != Ratio::Free && (edges[0] || edges[2]) && (edges[1] || edges[3]) {
                    let anchor = (
                        if edges[0] { origin.right() } else { origin.x },
                        if edges[1] { origin.bottom() } else { origin.y },
                    );
                    self.rect = Some(self.spanned(anchor, q));
                } else {
                    let x0 = if edges[0] { q.0 } else { origin.x };
                    let y0 = if edges[1] { q.1 } else { origin.y };
                    let x1 = if edges[2] { q.0 } else { origin.right() };
                    let y1 = if edges[3] { q.1 } else { origin.bottom() };
                    self.rect = Some(RectVm::from_points((x0, y0), (x1, y1)));
                }
            }
            Some(Drag::Measure { from }) => self.measured = Some((from, p)),
            None => {
                if let Some(a) = self.key_anchor {
                    self.rect = Some(self.spanned(a, p));
                }
            }
        }
    }

    /// `button` 0은 왼쪽, 1은 오른쪽.
    pub fn pointer_down(&mut self, x: f64, y: f64, button: u32, clicks: u32, mods: Mods) {
        self.mods = mods;
        self.follow((x, y));
        if button != 0 {
            self.outcome = Some(Outcome::Cancel);
            return;
        }
        let p = self.pointer;
        self.down_at = Some(p);
        match self.mode {
            Mode::Area => {
                if let Some(r) = self.rect.filter(|_| self.init.adjust) {
                    if clicks >= 2 && r.contains(p.0, p.1) {
                        self.commit(None);
                        return;
                    }
                    if let Some(edges) = grab_handle(&r, p) {
                        self.drag = Some(Drag::Resize { edges, origin: r });
                        return;
                    }
                    if r.contains(p.0, p.1) {
                        self.drag = Some(Drag::Move { grab: p, origin: r });
                        return;
                    }
                }
                self.key_anchor = None;
                self.rect = None;
                self.drag = Some(Drag::New { anchor: self.snapped(p) });
            }
            Mode::Ruler => {
                self.measured = None;
                self.drag = Some(Drag::Measure { from: p });
            }
            Mode::Window | Mode::Color => {}
        }
    }

    pub fn pointer_up(&mut self, x: f64, y: f64, mods: Mods) {
        self.pointer_move(x, y, mods);
        let p = self.pointer;
        let drag = self.drag.take();
        let Some(d) = self.down_at.take() else { return };
        let click = (p.0 - d.0).abs() < CLICK && (p.1 - d.1).abs() < CLICK;
        match self.mode {
            Mode::Area => {
                if matches!(drag, Some(Drag::New { .. })) {
                    if click && !matches!(self.current_ratio(), Ratio::Fixed { .. }) {
                        self.rect = self.target_at(p);
                    }
                    self.rect = self.rect.filter(|r| r.w > 0.0 && r.h > 0.0);
                    if self.rect.is_some() && !self.init.adjust {
                        self.commit(None);
                    }
                }
            }
            Mode::Window => {
                if click {
                    self.commit(None);
                }
            }
            Mode::Color => {
                if let Some(value) = self.color_value() {
                    self.outcome = Some(Outcome::Color { value });
                }
            }
            Mode::Ruler => {
                if click {
                    self.measured = None;
                }
            }
        }
    }

    fn commit(&mut self, action: Option<String>) {
        self.outcome = match self.mode {
            Mode::Window => self.window_at(self.pointer).map(|w| Outcome::Window { id: w.id, action }),
            Mode::Area => {
                self.rect.map(|rect| Outcome::Area { display: self.display().id, rect: self.fit(rect), action })
            }
            _ => None,
        };
    }

    /// 도구 막대의 버튼 (FR-CAP-017).
    pub fn action(&mut self, id: &str) {
        self.commit(Some(id.to_string()));
    }

    pub fn set_ratio(&mut self, index: usize) {
        if index < self.init.ratios.len() {
            self.ratio = index;
            if let Some(r) = self.rect {
                self.rect = Some(self.spanned((r.x, r.y), (r.right(), r.bottom())));
            }
        }
    }

    pub fn set_elements(&mut self, elements: Vec<RectVm>) {
        self.init.elements = elements;
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.rect = None;
        self.drag = None;
        self.key_anchor = None;
    }

    /// 키 이름: `left`, `right`, `up`, `down`, `enter`, `escape`, `space`, 한 글자.
    pub fn key(&mut self, name: &str, mods: Mods) {
        let step = if mods.shift { 10.0 } else { 1.0 } / self.scale();
        let delta = match name {
            "left" => (-step, 0.0),
            "right" => (step, 0.0),
            "up" => (0.0, -step),
            "down" => (0.0, step),
            _ => (0.0, 0.0),
        };
        if delta != (0.0, 0.0) {
            // 화살표의 Shift는 10픽셀이라는 뜻이다. 정사각형 제약으로 읽지 않는다.
            self.mods = Mods { shift: false, ..mods };
            return self.nudge(delta, mods.command);
        }
        self.mods = mods;
        match name {
            "escape" => self.outcome = Some(Outcome::Cancel),
            "space" if self.init.can_switch => {
                self.set_mode(if self.mode == Mode::Window { Mode::Area } else { Mode::Window });
            }
            "enter" => self.enter(),
            "c" => self.copy = self.color_value(),
            "f" => self.format = self.format.next(),
            "r" if !self.init.ratios.is_empty() => self.set_ratio((self.ratio + 1) % self.init.ratios.len()),
            _ => {}
        }
    }

    fn nudge(&mut self, (dx, dy): (f64, f64), resize: bool) {
        let f = self.frame();
        if let Some(r) = self.rect.filter(|_| self.key_anchor.is_none() && self.drag.is_none()) {
            let px = 1.0 / self.scale();
            self.rect = Some(if resize {
                RectVm::new(
                    r.x,
                    r.y,
                    (r.w + dx).clamp(px, f.right() - r.x),
                    (r.h + dy).clamp(px, f.bottom() - r.y),
                )
            } else {
                RectVm::new(
                    (r.x + dx).clamp(f.x, (f.right() - r.w).max(f.x)),
                    (r.y + dy).clamp(f.y, (f.bottom() - r.h).max(f.y)),
                    r.w,
                    r.h,
                )
            });
            return;
        }
        self.pointer = self.snap_px((self.pointer.0 + dx, self.pointer.1 + dy));
        if let Some(a) = self.key_anchor {
            self.rect = Some(self.spanned(a, self.pointer));
        }
    }

    /// 마우스 없이 고르기: 첫 Enter는 시작점, 다음 Enter는 끝점 (FR-CAP-014).
    fn enter(&mut self) {
        match self.mode {
            Mode::Window => self.commit(None),
            Mode::Color => {
                if let Some(value) = self.color_value() {
                    self.outcome = Some(Outcome::Color { value });
                }
            }
            Mode::Ruler => {
                if self.measured.is_some() {
                    self.measured = None;
                } else {
                    self.measured = Some((self.pointer, self.pointer));
                }
            }
            Mode::Area => {
                if self.key_anchor.take().is_some() {
                    self.rect = self.rect.filter(|r| r.w > 0.0 && r.h > 0.0);
                    if !self.init.adjust && self.rect.is_some() {
                        self.commit(None);
                    }
                } else if self.rect.is_some() {
                    self.commit(None);
                } else {
                    self.key_anchor = Some(self.pointer);
                }
            }
        }
    }

    fn image(&self) -> Option<std::sync::Arc<frames::FrameData>> {
        frames::get(self.init.displays.get(self.display)?.image?)
    }

    /// 포인터가 가리키는 물리 픽셀 (디스플레이 기준).
    fn pixel(&self) -> (i64, i64) {
        let (f, s) = (self.frame(), self.scale());
        let last = |len: f64| ((len * s).round() as i64 - 1).max(0);
        (
            (((self.pointer.0 - f.x) * s).round() as i64).clamp(0, last(f.w)),
            (((self.pointer.1 - f.y) * s).round() as i64).clamp(0, last(f.h)),
        )
    }

    fn color_value(&self) -> Option<String> {
        let (x, y) = self.pixel();
        self.image()?.pixel(x, y).map(|c| self.format.render(c))
    }

    fn loupe(&self) -> Option<LoupeVm> {
        if !(self.init.magnifier || self.mode == Mode::Color) || self.mode == Mode::Window {
            return None;
        }
        let img = self.image()?;
        let (cx, cy) = self.pixel();
        let swatch = img.pixel(cx, cy)?;
        let half = LOUPE / 2;
        let mut pixels = Vec::with_capacity((LOUPE * LOUPE * 4) as usize);
        for y in -half..=half {
            for x in -half..=half {
                pixels.extend(img.pixel(cx + x, cy + y).unwrap_or([0; 4]));
            }
        }
        let f = self.frame();
        let side = (LOUPE * i64::from(LOUPE_ZOOM)) as f64;
        let (gap, text) = (20.0, 44.0);
        let mut at = (self.pointer.0 + gap, self.pointer.1 + gap);
        if at.0 + side > f.right() {
            at.0 = self.pointer.0 - gap - side;
        }
        if at.1 + side + text > f.bottom() {
            at.1 = self.pointer.1 - gap - side - text;
        }
        Some(LoupeVm {
            x: at.0,
            y: at.1,
            side: LOUPE as u32,
            zoom: LOUPE_ZOOM,
            pixels,
            position: format!("{cx}, {cy}"),
            color: self.format.render(swatch),
            swatch,
        })
    }

    fn ruler(&self) -> Option<RulerVm> {
        if self.mode != Mode::Ruler {
            return None;
        }
        let s = self.scale();
        if let Some((a, b)) = self.measured {
            let (dx, dy) = (((b.0 - a.0) * s).abs().round(), ((b.1 - a.1) * s).abs().round());
            return Some(RulerVm {
                from: a,
                to: b,
                label: format!("↔ {dx}  ↕ {dy}  ⤢ {:.1}", dx.hypot(dy)),
                guides: Vec::new(),
            });
        }
        let img = self.image()?;
        let (x, y) = self.pixel();
        let d = edge_distances(&img, x, y);
        let p = self.pointer;
        let l = d.map(|v| v as f64 / s);
        Some(RulerVm {
            from: p,
            to: p,
            label: format!("↔ {}  ↕ {}", d[0] + d[1] + 1, d[2] + d[3] + 1),
            guides: vec![
                (p, (p.0 - l[0], p.1)),
                (p, (p.0 + l[1], p.1)),
                (p, (p.0, p.1 - l[2])),
                (p, (p.0, p.1 + l[3])),
            ],
        })
    }

    /// 지금 그릴 상태. `copy_color`와 `outcome`은 읽으면 비운다.
    pub fn state(&mut self) -> SelectState {
        let (f, s) = (self.frame(), self.scale());
        let highlight = match self.mode {
            Mode::Window => self.window_at(self.pointer).map(|w| w.frame),
            Mode::Area if self.rect.is_none() && self.drag.is_none() => self.target_at(self.pointer),
            _ => None,
        };
        let shown = self.rect.or(highlight);
        let size = shown
            .map(|r| format!("{} × {}", (r.w * s).round() as i64, (r.h * s).round() as i64))
            .unwrap_or_default();
        let size_at = shown
            .map(|r| (r.x, if r.bottom() + 24.0 > f.bottom() { (r.y - 24.0).max(f.y) } else { r.bottom() + 4.0 }))
            .unwrap_or_default();
        let settled = self.init.adjust && self.drag.is_none() && self.key_anchor.is_none();
        let toolbar = settled && self.rect.is_some();
        let toolbar_at = self
            .rect
            .map(|r| (r.x + r.w / 2.0, if r.bottom() + 72.0 > f.bottom() { r.y - 48.0 } else { r.bottom() + 32.0 }))
            .map(|(x, y)| (x, y.max(f.y)))
            .unwrap_or_default();
        SelectState {
            mode: self.mode,
            rect: self.rect,
            highlight,
            size,
            size_at,
            handles: self.rect.filter(|_| toolbar).map(|r| handle_points(&r).to_vec()).unwrap_or_default(),
            toolbar,
            toolbar_at,
            crosshair: self.pointer,
            loupe: if toolbar { None } else { self.loupe() },
            ruler: self.ruler(),
            ratio: self.ratio,
            copy_color: self.copy.take(),
            outcome: self.outcome.take(),
        }
    }
}

/// 왼쪽 위부터 시계 방향 8개.
pub fn handle_points(r: &RectVm) -> [(f64, f64); 8] {
    let (mx, my) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    [
        (r.x, r.y),
        (mx, r.y),
        (r.right(), r.y),
        (r.right(), my),
        (r.right(), r.bottom()),
        (mx, r.bottom()),
        (r.x, r.bottom()),
        (r.x, my),
    ]
}

/// 손잡이별로 움직이는 변: 왼, 위, 오른, 아래.
pub const HANDLE_EDGES: [[bool; 4]; 8] = [
    [true, true, false, false],
    [false, true, false, false],
    [false, true, true, false],
    [false, false, true, false],
    [false, false, true, true],
    [false, false, false, true],
    [true, false, false, true],
    [true, false, false, false],
];

fn grab_handle(r: &RectVm, p: (f64, f64)) -> Option<[bool; 4]> {
    handle_points(r)
        .iter()
        .position(|h| (h.0 - p.0).abs() <= HANDLE && (h.1 - p.1).abs() <= HANDLE)
        .map(|i| HANDLE_EDGES[i])
}

/// 색이 크게 바뀌는 곳까지의 픽셀 수: 왼, 오른, 위, 아래 (FR-CAP-070).
pub fn edge_distances(img: &frames::FrameData, x: i64, y: i64) -> [i64; 4] {
    let Some(start) = img.pixel(x, y) else { return [0; 4] };
    let differs = |c: [u8; 4]| (0..3).any(|i| (i32::from(c[i]) - i32::from(start[i])).abs() > EDGE);
    [(-1, 0), (1, 0), (0, -1), (0, 1)].map(|(dx, dy)| {
        let mut n = 0;
        while let Some(c) = img.pixel(x + dx * (n + 1), y + dy * (n + 1)) {
            if differs(c) {
                break;
            }
            n += 1;
        }
        n
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods { shift: false, alt: false, command: false };
    const SHIFT: Mods = Mods { shift: true, alt: false, command: false };
    const ALT: Mods = Mods { shift: false, alt: true, command: false };
    const CMD: Mods = Mods { shift: false, alt: false, command: true };

    fn init() -> SelectInit {
        SelectInit {
            can_switch: true,
            displays: vec![
                SelectDisplay {
                    id: "main".into(),
                    frame: RectVm::new(0.0, 0.0, 1000.0, 800.0),
                    scale: 2.0,
                    image: None,
                },
                SelectDisplay {
                    id: "side".into(),
                    frame: RectVm::new(1000.0, 0.0, 500.0, 500.0),
                    scale: 1.0,
                    image: None,
                },
            ],
            windows: vec![
                SelectWindow { id: 1, frame: RectVm::new(100.0, 100.0, 300.0, 200.0) },
                SelectWindow { id: 2, frame: RectVm::new(50.0, 50.0, 600.0, 500.0) },
            ],
            snap: true,
            ratios: vec![
                Ratio::Free,
                Ratio::parse("1:1").unwrap(),
                Ratio::parse("16:9").unwrap(),
                Ratio::parse("1280x720").unwrap(),
            ],
            ..Default::default()
        }
    }

    fn drag(s: &mut Selection, a: (f64, f64), b: (f64, f64), m: Mods) -> SelectState {
        s.pointer_down(a.0, a.1, 0, 1, m);
        s.pointer_move((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0, m);
        s.pointer_up(b.0, b.1, m);
        s.state()
    }

    fn area(st: &SelectState) -> (String, RectVm) {
        match st.outcome.clone() {
            Some(Outcome::Area { display, rect, .. }) => (display, rect),
            o => panic!("영역이 아니다: {o:?}"),
        }
    }

    #[test]
    fn fr_cap_001_drag_stays_on_starting_display() {
        let mut s = Selection::new(init());
        let st = drag(&mut s, (700.0, 600.0), (1400.0, 950.0), NONE);
        let (d, r) = area(&st);
        assert_eq!(d, "main");
        assert_eq!(r, RectVm::new(700.0, 600.0, 300.0, 200.0), "시작한 디스플레이 끝에서 멈춘다");
        // 다른 디스플레이에서 시작하면 그쪽 배율과 경계를 쓴다.
        let mut s = Selection::new(init());
        let (d, r) = area(&drag(&mut s, (1100.0, 100.0), (900.0, 300.0), NONE));
        assert_eq!((d.as_str(), r.x), ("side", 1000.0));
    }

    #[test]
    fn fr_cap_011_click_selects_window_and_edges_snap() {
        let mut s = Selection::new(init());
        s.pointer_move(150.0, 150.0, NONE);
        assert_eq!(s.state().highlight, Some(RectVm::new(100.0, 100.0, 300.0, 200.0)), "앞에 있는 창");
        let (_, r) = area(&drag(&mut s, (150.0, 150.0), (150.0, 150.0), NONE));
        assert_eq!(r, RectVm::new(100.0, 100.0, 300.0, 200.0));
        // 6 px 안이면 달라붙고, Alt를 누르면 붙지 않는다.
        let mut s = Selection::new(init());
        let (_, r) = area(&drag(&mut s, (300.0, 700.0), (405.0, 306.0), NONE));
        assert_eq!((r.right(), r.y), (400.0, 300.0));
        let mut s = Selection::new(init());
        let (_, r) = area(&drag(&mut s, (300.0, 700.0), (405.0, 306.0), ALT));
        assert_eq!((r.right(), r.y), (405.0, 306.0));
        s.pointer_move(150.0, 150.0, ALT);
        assert_eq!(s.state().highlight, None);
        // 7 px은 붙지 않는다.
        let mut s = Selection::new(init());
        let (_, r) = area(&drag(&mut s, (300.0, 700.0), (407.0, 620.0), NONE));
        assert_eq!(r.right(), 407.0);
    }

    #[test]
    fn fr_cap_012_smallest_element_wins_and_falls_back_to_window() {
        let mut s = Selection::new(init());
        s.set_elements(vec![RectVm::new(100.0, 100.0, 300.0, 40.0), RectVm::new(120.0, 110.0, 60.0, 20.0)]);
        s.pointer_move(130.0, 115.0, NONE);
        assert_eq!(s.state().highlight, Some(RectVm::new(120.0, 110.0, 60.0, 20.0)));
        s.pointer_move(130.0, 250.0, NONE);
        assert_eq!(s.state().highlight, Some(RectVm::new(100.0, 100.0, 300.0, 200.0)));
    }

    #[test]
    fn fr_cap_013_size_is_in_physical_pixels() {
        let mut s = Selection::new(init());
        s.pointer_down(700.0, 600.0, 0, 1, NONE);
        s.pointer_move(740.5, 630.0, NONE);
        let st = s.state();
        assert_eq!(st.size, "81 × 60");
        assert!(st.size_at.1 >= 630.0);
        // 아래에 자리가 없으면 위에 둔다.
        s.pointer_move(740.0, 800.0, NONE);
        assert!(s.state().size_at.1 < 600.0);
    }

    #[test]
    fn fr_cap_014_arrows_move_and_resize_by_exact_pixels() {
        let mut s = Selection::new(SelectInit { adjust: true, snap: false, ..init() });
        assert!(drag(&mut s, (100.0, 100.0), (200.0, 200.0), NONE).outcome.is_none());
        s.key("right", NONE);
        s.key("down", SHIFT);
        assert_eq!(s.state().rect, Some(RectVm::new(100.5, 105.0, 100.0, 100.0)), "1물리 픽셀 = 0.5");
        s.key("right", CMD);
        s.key("up", Mods { shift: true, command: true, alt: false });
        assert_eq!(s.state().rect, Some(RectVm::new(100.5, 105.0, 100.5, 95.0)));
        // 경계를 넘지 않는다.
        for _ in 0..300 {
            s.key("left", SHIFT);
        }
        assert_eq!(s.state().rect.unwrap().x, 0.0);
        s.key("enter", NONE);
        assert!(matches!(s.state().outcome, Some(Outcome::Area { .. })));
    }

    #[test]
    fn fr_cap_014_keyboard_only_selection() {
        let mut s = Selection::new(SelectInit { pointer: (500.0, 700.0), snap: false, ..init() });
        s.key("enter", NONE);
        for _ in 0..4 {
            s.key("right", SHIFT);
        }
        s.key("up", SHIFT);
        assert!(s.state().outcome.is_none());
        s.key("enter", NONE);
        assert_eq!(area(&s.state()).1, RectVm::new(500.0, 695.0, 20.0, 5.0));
    }

    #[test]
    fn fr_cap_015_ratio_locks() {
        let mut s = Selection::new(SelectInit { snap: false, ..init() });
        let (_, r) = area(&drag(&mut s, (100.0, 100.0), (300.0, 150.0), SHIFT));
        assert_eq!((r.w, r.h), (200.0, 200.0));
        // 경계에서도 비율을 지킨다.
        let (_, r) = area(&drag(&mut s, (900.0, 700.0), (1200.0, 1200.0), SHIFT));
        assert_eq!((r.w, r.h), (100.0, 100.0));
        s.key("r", NONE);
        s.key("r", NONE);
        assert_eq!(s.state().ratio, 2);
        let (_, r) = area(&drag(&mut s, (100.0, 100.0), (420.0, 110.0), NONE));
        assert_eq!((r.w, r.h), (320.0, 180.0));
        s.set_ratio(3);
        let (_, r) = area(&drag(&mut s, (100.0, 100.0), (110.0, 110.0), NONE));
        assert_eq!((r.w, r.h), (640.0, 360.0), "1280×720 물리 픽셀");
        assert_eq!(Ratio::parse("0:3"), None);
        assert_eq!(Ratio::parse("x"), None);
    }

    #[test]
    fn fr_cap_016_release_adjust_space_and_cancel() {
        let mut s = Selection::new(init());
        assert!(drag(&mut s, (700.0, 600.0), (750.0, 650.0), NONE).outcome.is_some(), "release는 떼면 끝난다");

        let mut s = Selection::new(SelectInit { adjust: true, snap: false, ..init() });
        let st = drag(&mut s, (700.0, 600.0), (750.0, 650.0), NONE);
        assert!(st.outcome.is_none());
        assert_eq!(st.handles.len(), 8);
        // 오른쪽 아래 손잡이를 끌어 고친다.
        let st = drag(&mut s, (750.0, 650.0), (780.0, 640.0), NONE);
        assert_eq!(st.rect, Some(RectVm::new(700.0, 600.0, 80.0, 40.0)));
        // 안쪽을 끌면 옮긴다.
        let st = drag(&mut s, (740.0, 620.0), (640.0, 520.0), NONE);
        assert_eq!(st.rect, Some(RectVm::new(600.0, 500.0, 80.0, 40.0)));
        // 더블클릭으로 확정
        s.pointer_down(640.0, 520.0, 0, 2, NONE);
        assert!(matches!(s.state().outcome, Some(Outcome::Area { .. })));

        let mut s = Selection::new(init());
        s.key("space", NONE);
        s.pointer_move(500.0, 400.0, NONE);
        assert_eq!(s.state().mode, Mode::Window);
        let st = drag(&mut s, (500.0, 400.0), (500.0, 400.0), NONE);
        assert_eq!(st.outcome, Some(Outcome::Window { id: 2, action: None }));
        s.key("space", NONE);
        assert_eq!(s.state().mode, Mode::Area);
        s.key("escape", NONE);
        assert_eq!(s.state().outcome, Some(Outcome::Cancel));
        s.pointer_down(1.0, 1.0, 1, 1, NONE);
        assert_eq!(s.state().outcome, Some(Outcome::Cancel));
    }

    #[test]
    fn fr_cap_017_toolbar_action_travels_with_the_selection() {
        let mut s = Selection::new(SelectInit { adjust: true, ..init() });
        assert!(!s.state().toolbar);
        let st = drag(&mut s, (700.0, 600.0), (750.0, 650.0), NONE);
        assert!(st.toolbar && st.toolbar_at.1 > 650.0);
        s.action("pin");
        match s.state().outcome {
            Some(Outcome::Area { action, .. }) => assert_eq!(action.as_deref(), Some("pin")),
            o => panic!("{o:?}"),
        }
        assert!(!Selection::new(init()).state().toolbar, "release 방식에는 없다");
    }

    fn with_image(mode: Mode) -> (Selection, frames::FrameHandle) {
        let (w, h) = (2000u32, 1600u32);
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                // 200..400 × 100..300 상자만 붉다.
                let inside = (200..400).contains(&x) && (100..300).contains(&y);
                px.extend(if inside { [200, 10, 10, 255] } else { [59, 130, 246, 255] });
            }
        }
        let f = frames::publish(w, h, px);
        let mut i = init();
        i.mode = mode;
        i.magnifier = true;
        i.displays[0].image = Some(f.get().id);
        (Selection::new(i), f)
    }

    #[test]
    fn fr_cap_010_loupe_reads_exact_pixel_and_formats() {
        let (mut s, _f) = with_image(Mode::Area);
        s.pointer_move(406.0, 220.0, NONE);
        let l = s.state().loupe.unwrap();
        assert_eq!((l.position.as_str(), l.color.as_str(), l.zoom), ("812, 440", "#3B82F6", 8));
        assert_eq!(l.pixels.len(), 17 * 17 * 4);
        s.pointer_move(100.0, 50.0, NONE);
        assert_eq!(s.state().loupe.unwrap().color, "#C80A0A", "상자의 첫 픽셀");
        s.pointer_move(99.5, 50.0, NONE);
        assert_eq!(s.state().loupe.unwrap().color, "#3B82F6");
        s.key("f", NONE);
        s.key("c", NONE);
        assert_eq!(s.state().copy_color.as_deref(), Some("rgb(59, 130, 246)"));
        assert_eq!(s.state().copy_color, None, "한 번만 나온다");
        s.key("f", NONE);
        assert_eq!(s.state().loupe.unwrap().color, "hsl(217, 91%, 60%)");
        // 화면 끝에서는 반대쪽에 뜬다.
        s.pointer_move(999.0, 799.0, NONE);
        let l = s.state().loupe.unwrap();
        assert!(l.x < 999.0 - 136.0 + 1.0 && l.y < 799.0);
    }

    #[test]
    fn fr_cap_069_color_mode_returns_value() {
        let (mut s, _f) = with_image(Mode::Color);
        let st = drag(&mut s, (150.0, 100.0), (150.0, 100.0), NONE);
        assert_eq!(st.outcome, Some(Outcome::Color { value: "#C80A0A".into() }));
        assert_eq!(ColorFormat::Hsl.render([128, 128, 128, 255]), "hsl(0, 0%, 50%)");
        assert_eq!(ColorFormat::Hsl.render([0, 255, 0, 255]), "hsl(120, 100%, 50%)");
    }

    #[test]
    fn fr_cap_070_ruler_measures_points_and_edges() {
        let (mut s, _f) = with_image(Mode::Ruler);
        s.pointer_move(150.0, 100.0, NONE);
        let r = s.state().ruler.unwrap();
        assert_eq!(r.label, "↔ 200  ↕ 200", "상자의 가로·세로");
        assert_eq!(r.guides.len(), 4);
        assert_eq!(r.guides[0].1, (100.0, 100.0));
        s.pointer_down(10.0, 10.0, 0, 1, NONE);
        s.pointer_up(25.0, 30.0, NONE);
        assert_eq!(s.state().ruler.unwrap().label, "↔ 30  ↕ 40  ⤢ 50.0");
    }

    /// 어떤 끌기든 결과는 시작한 디스플레이 안이고 물리 픽셀 격자에 맞는다.
    #[test]
    fn fr_cap_001_random_drags_stay_inside() {
        let mut seed = 7u64;
        let mut rnd = |n: f64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as f64 / f64::from(1u32 << 31) * n
        };
        for i in 0..500 {
            let mut s = Selection::new(init());
            s.set_ratio(i % 4);
            let a = (rnd(1000.0), rnd(800.0));
            let st = drag(&mut s, a, (rnd(2000.0) - 250.0, rnd(1400.0) - 300.0), if i % 3 == 0 { SHIFT } else { NONE });
            if let Some(Outcome::Area { rect: r, .. }) = st.outcome {
                assert!(r.x >= 0.0 && r.y >= 0.0 && r.right() <= 1000.0 && r.bottom() <= 800.0, "{r:?}");
                assert!([r.x, r.y, r.w, r.h].iter().all(|v| (v * 2.0).fract().abs() < 1e-9), "{r:?}");
            }
        }
    }
}
