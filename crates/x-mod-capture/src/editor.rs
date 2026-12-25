//! 주석 편집기 (FR-CAP-030–038, 084). 상태와 판정은 모두 여기 있고 셸은 [`EditorVm`]을 그린다.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use x_pal::PixelImage;
use x_viewmodel::capture::{ButtonVm, EditorIntent, EditorVm, Prim, RectVm, SuggestionVm, TextInputVm};
use x_viewmodel::capture_select::{HANDLE_EDGES, handle_points};
use x_viewmodel::frames::{self, FrameHandle};

use crate::annot::*;
use crate::draw::{self, TextRenderer};
use crate::redact::Hit;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tool {
    Select,
    Arrow,
    Line,
    Rect,
    Ellipse,
    Text,
    Bubble,
    Step,
    Redact,
    Pen,
    Highlighter,
    Crop,
}

/// (도구, 이름, 한 글자 키)
pub const TOOLS: [(Tool, &str, &str); 12] = [
    (Tool::Select, "select", "v"),
    (Tool::Arrow, "arrow", "a"),
    (Tool::Line, "line", "l"),
    (Tool::Rect, "rect", "r"),
    (Tool::Ellipse, "ellipse", "o"),
    (Tool::Text, "text", "t"),
    (Tool::Bubble, "bubble", "b"),
    (Tool::Step, "step", "n"),
    (Tool::Redact, "redact", "m"),
    (Tool::Pen, "pen", "p"),
    (Tool::Highlighter, "highlighter", "h"),
    (Tool::Crop, "crop", "c"),
];

impl Tool {
    fn by_name(s: &str) -> Option<Tool> {
        TOOLS.iter().find(|t| t.1 == s).map(|t| t.0)
    }
    fn of(s: &Shape) -> Tool {
        match s {
            Shape::Arrow { .. } => Tool::Arrow,
            Shape::Line { .. } => Tool::Line,
            Shape::Rect { .. } => Tool::Rect,
            Shape::Ellipse { .. } => Tool::Ellipse,
            Shape::Text { .. } => Tool::Text,
            Shape::Bubble { .. } => Tool::Bubble,
            Shape::Step { .. } => Tool::Step,
            Shape::Redact { .. } => Tool::Redact,
            Shape::Pen { .. } => Tool::Pen,
            Shape::Highlighter { .. } => Tool::Highlighter,
        }
    }
    fn sized_text(self) -> bool {
        matches!(self, Tool::Text | Tool::Bubble | Tool::Step)
    }
}

/// 도구별 마지막 값 (FR-CAP-031). 재시작 뒤에도 남긴다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolMemory {
    #[serde(default)]
    pub styles: BTreeMap<String, Style>,
    #[serde(default)]
    pub redact: RedactStyle,
    #[serde(default)]
    pub custom_colors: Vec<[u8; 4]>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    None,
    /// 화면을 다시 그린다.
    Redraw,
    /// 도구 값이 바뀌었다(저장).
    Memory,
    /// 복사·저장·업로드·고정 등.
    Action(String),
    Close,
}

#[derive(Clone, Debug)]
enum Drag {
    Create {
        id: u32,
        from: Pt,
        before: Doc,
    },
    Move {
        id: u32,
        last: Pt,
        before: Doc,
    },
    Resize {
        id: u32,
        edges: [bool; 4],
        from: RectVm,
        shape: Shape,
        before: Doc,
    },
    /// 선의 한쪽 끝, 말풍선 꼬리.
    Point {
        id: u32,
        end: usize,
        before: Doc,
    },
    Crop {
        from: Pt,
    },
}

#[derive(Clone, Debug)]
struct TextEdit {
    token: u64,
    id: u32,
    /// 새로 만든 것이면 비웠을 때 지운다.
    before: Doc,
}

pub struct Editor {
    /// 기록 ID. 파일·클립보드에서 연 이미지도 기록에 넣은 뒤 연다.
    pub capture: i64,
    pub base: Arc<PixelImage>,
    frame: FrameHandle,
    pub doc: Doc,
    history: History,
    tool: Tool,
    pub memory: ToolMemory,
    selected: Option<u32>,
    drag: Option<Drag>,
    crop_draft: Option<RectVm>,
    text: Option<TextEdit>,
    tokens: u64,
    suggestions: Vec<(u32, Hit)>,
    pub suggest_style: RedactStyle,
    /// 색상 추출로 고른 최근 색 (FR-CAP-069).
    pub recent: Vec<[u8; 4]>,
    renderer: Arc<dyn TextRenderer + Send + Sync>,
    fonts: Vec<String>,
    patches: HashMap<String, (Prim, FrameHandle)>,
    /// 저장된 뒤로 바뀌었는가.
    pub dirty: bool,
}

impl std::fmt::Debug for Editor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Editor").field("capture", &self.capture).finish_non_exhaustive()
    }
}

fn dist_to_segment(p: Pt, a: Pt, b: Pt) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let l2 = dx * dx + dy * dy;
    let t = if l2 == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / l2).clamp(0.0, 1.0) };
    (p.0 - a.0 - t * dx).hypot(p.1 - a.1 - t * dy)
}

impl Editor {
    pub fn new(
        capture: i64,
        base: Arc<PixelImage>,
        doc: Doc,
        memory: ToolMemory,
        renderer: Arc<dyn TextRenderer + Send + Sync>,
        fonts: Vec<String>,
    ) -> Self {
        let frame = frames::publish(base.w, base.h, base.rgba.clone());
        Self {
            capture,
            base,
            frame,
            doc,
            history: History::default(),
            tool: Tool::Arrow,
            memory,
            selected: None,
            drag: None,
            crop_draft: None,
            text: None,
            tokens: 0,
            suggestions: Vec::new(),
            suggest_style: RedactStyle::Fill,
            recent: Vec::new(),
            renderer,
            fonts,
            patches: HashMap::new(),
            dirty: false,
        }
    }

    /// 배율 2 화면에서도 같은 굵기로 보이게 기본값에 배율을 곱한다.
    fn style(&self, tool: Tool) -> Style {
        let name = TOOLS.iter().find(|t| t.0 == tool).map_or("", |t| t.1);
        if let Some(s) = self.memory.styles.get(name) {
            return s.clone();
        }
        let k = f64::from(self.base.scale.max(1.0));
        let (width, color) = match tool {
            Tool::Text | Tool::Bubble => (18.0, PALETTE[0]),
            Tool::Step => (18.0, PALETTE[0]),
            Tool::Redact => (12.0, PALETTE[6]),
            Tool::Highlighter => (5.0, PALETTE[2]),
            _ => (3.0, PALETTE[0]),
        };
        Style { color, width: width * k, ..Default::default() }
    }

    fn remember(&mut self, tool: Tool, s: Style) {
        if let Some(t) = TOOLS.iter().find(|t| t.0 == tool) {
            self.memory.styles.insert(t.1.into(), s);
        }
    }

    /// 지금 값을 보이고 고칠 도구: 고른 주석이 있으면 그 종류.
    fn active(&self) -> (Tool, Style) {
        match self.selected.and_then(|id| self.doc.get(id)) {
            Some(i) => (Tool::of(&i.shape), i.style.clone()),
            None => (self.tool, self.style(self.tool)),
        }
    }

    fn change(&mut self, f: impl FnOnce(&mut Doc)) {
        let before = self.doc.clone();
        f(&mut self.doc);
        self.finish(before);
    }

    fn finish(&mut self, before: Doc) {
        if before != self.doc {
            self.history.record(before);
            self.dirty = true;
        }
    }

    pub fn fonts(&self) -> &[String] {
        &self.fonts
    }

    pub fn set_suggestions(&mut self, hits: Vec<Hit>) {
        self.suggestions = hits.into_iter().enumerate().map(|(i, h)| (i as u32 + 1, h)).collect();
    }

    fn hit(&self, p: Pt, slack: f64) -> Option<u32> {
        self.doc
            .items
            .iter()
            .rev()
            .find(|it| {
                let near = slack + it.style.width / 2.0;
                match &it.shape {
                    Shape::Arrow { a, b } | Shape::Line { a, b } => dist_to_segment(p, *a, *b) <= near,
                    Shape::Pen { points } | Shape::Highlighter { points } => {
                        let near = if matches!(it.shape, Shape::Highlighter { .. }) { near * 3.0 } else { near };
                        points.windows(2).any(|w| dist_to_segment(p, w[0], w[1]) <= near)
                            || points.first().is_some_and(|q| dist_to_segment(p, *q, *q) <= near)
                    }
                    // 속이 빈 도형은 테두리에서만 잡힌다: 안의 다른 주석을 가리지 않는다.
                    Shape::Rect { r } | Shape::Ellipse { r } if !it.style.fill => {
                        r.inflate(near).contains(p.0, p.1) && !r.inflate(-near).contains(p.0, p.1)
                    }
                    _ => draw::bounds(it, &*self.renderer).inflate(slack).contains(p.0, p.1),
                }
            })
            .map(|i| i.id)
    }

    /// 고른 주석의 손잡이. 선은 두 끝, 말풍선은 여덟에 꼬리를 더한다.
    fn handles(&self) -> Vec<Pt> {
        let Some(it) = self.selected.and_then(|id| self.doc.get(id)) else { return Vec::new() };
        match &it.shape {
            Shape::Arrow { a, b } | Shape::Line { a, b } => vec![*a, *b],
            Shape::Text { .. } | Shape::Step { .. } => Vec::new(),
            s => {
                let mut v = handle_points(&draw::bounds(it, &*self.renderer)).to_vec();
                if let Shape::Bubble { tail, .. } = s {
                    v.push(*tail);
                }
                v
            }
        }
    }

    fn clamp(&self, p: Pt) -> Pt {
        (p.0.clamp(0.0, self.base.w.into()), p.1.clamp(0.0, self.base.h.into()))
    }

    fn down(&mut self, p: Pt, shift: bool, clicks: u32, zoom: f64) -> Effect {
        let slack = 6.0 / if zoom > 0.0 { zoom } else { 1.0 };
        if self.text.is_some() {
            // 셸이 글자를 확정해 보내기 전에 다른 곳을 눌렀다. 입력 중 내용은 뒤이어 온다.
            return Effect::None;
        }
        if self.tool == Tool::Crop {
            let p = self.clamp(p);
            self.crop_draft = Some(RectVm::new(p.0, p.1, 0.0, 0.0));
            self.drag = Some(Drag::Crop { from: p });
            return Effect::Redraw;
        }
        // 손잡이는 어떤 도구에서도 먼저 잡힌다.
        if let Some(id) = self.selected
            && let Some(i) = self.handles().iter().position(|h| (h.0 - p.0).hypot(h.1 - p.1) <= slack * 1.5)
            && let Some(it) = self.doc.get(id)
        {
            let before = self.doc.clone();
            self.drag = Some(match &it.shape {
                Shape::Arrow { .. } | Shape::Line { .. } => Drag::Point { id, end: i, before },
                _ if i == 8 => Drag::Point { id, end: 2, before },
                s => Drag::Resize {
                    id,
                    edges: HANDLE_EDGES[i],
                    from: draw::bounds(it, &*self.renderer),
                    shape: s.clone(),
                    before,
                },
            });
            return Effect::None;
        }
        if self.tool == Tool::Select || clicks >= 2 {
            self.selected = self.hit(p, slack);
            if let Some(id) = self.selected {
                let has_text =
                    matches!(self.doc.get(id).map(|i| &i.shape), Some(Shape::Text { .. } | Shape::Bubble { .. }));
                if clicks >= 2 && has_text {
                    let before = self.doc.clone();
                    self.begin_text(id, before);
                } else if self.tool == Tool::Select {
                    self.drag = Some(Drag::Move { id, last: p, before: self.doc.clone() });
                }
            }
            return Effect::Redraw;
        }
        let _ = shift;
        self.selected = None;
        let before = self.doc.clone();
        let style = self.style(self.tool);
        let shape = match self.tool {
            Tool::Arrow => Shape::Arrow { a: p, b: p },
            Tool::Line => Shape::Line { a: p, b: p },
            Tool::Rect => Shape::Rect { r: RectVm::new(p.0, p.1, 0.0, 0.0) },
            Tool::Ellipse => Shape::Ellipse { r: RectVm::new(p.0, p.1, 0.0, 0.0) },
            Tool::Redact => Shape::Redact { r: RectVm::new(p.0, p.1, 0.0, 0.0), style: self.memory.redact },
            Tool::Bubble => Shape::Bubble { r: RectVm::new(p.0, p.1, 0.0, 0.0), tail: p, text: String::new() },
            Tool::Pen => Shape::Pen { points: vec![p] },
            Tool::Highlighter => Shape::Highlighter { points: vec![p] },
            Tool::Step => Shape::Step { at: p },
            Tool::Text => {
                let id = self.doc.add(Shape::Text { at: p, text: String::new() }, style);
                self.begin_text(id, before);
                return Effect::Redraw;
            }
            Tool::Select | Tool::Crop => return Effect::None,
        };
        let id = self.doc.add(shape, style);
        self.drag = Some(Drag::Create { id, from: p, before });
        Effect::Redraw
    }

    fn begin_text(&mut self, id: u32, before: Doc) {
        self.tokens += 1;
        self.selected = Some(id);
        self.text = Some(TextEdit { token: self.tokens, id, before });
    }

    fn dragged(&mut self, p: Pt, shift: bool) -> Effect {
        let square = |from: Pt, p: Pt| {
            if !shift {
                return p;
            }
            let m = (p.0 - from.0).abs().max((p.1 - from.1).abs());
            (from.0 + m.copysign(p.0 - from.0), from.1 + m.copysign(p.1 - from.1))
        };
        // Shift: 선은 45도 단위
        let angled = |from: Pt, p: Pt| {
            if !shift {
                return p;
            }
            let (dx, dy) = (p.0 - from.0, p.1 - from.1);
            let step = std::f64::consts::FRAC_PI_4;
            let a = (dy.atan2(dx) / step).round() * step;
            let l = dx.hypot(dy);
            (from.0 + l * a.cos(), from.1 + l * a.sin())
        };
        match &mut self.drag {
            None => return Effect::None,
            Some(Drag::Crop { from }) => {
                let from = *from;
                let q = self.clamp(square(from, p));
                self.crop_draft = Some(RectVm::from_points(from, q));
            }
            Some(Drag::Create { id, from, .. }) => {
                let from = *from;
                let Some(it) = self.doc.items.iter_mut().find(|i| i.id == *id) else { return Effect::None };
                match &mut it.shape {
                    Shape::Arrow { b, .. } | Shape::Line { b, .. } => *b = angled(from, p),
                    Shape::Rect { r } | Shape::Ellipse { r } | Shape::Redact { r, .. } => {
                        *r = RectVm::from_points(from, square(from, p));
                    }
                    Shape::Bubble { r, tail, .. } => {
                        *r = RectVm::from_points(from, square(from, p));
                        *tail = (r.x + r.w * 0.25, r.bottom() + r.h * 0.4);
                    }
                    Shape::Pen { points } | Shape::Highlighter { points } => points.push(p),
                    Shape::Step { at } => *at = p,
                    Shape::Text { .. } => {}
                }
            }
            Some(Drag::Move { id, last, .. }) => {
                let (dx, dy) = (p.0 - last.0, p.1 - last.1);
                *last = p;
                if let Some(it) = self.doc.items.iter_mut().find(|i| i.id == *id) {
                    translate(&mut it.shape, dx, dy);
                }
            }
            Some(Drag::Point { id, end, .. }) => {
                if let Some(it) = self.doc.items.iter_mut().find(|i| i.id == *id) {
                    match (&mut it.shape, *end) {
                        (Shape::Arrow { a, b } | Shape::Line { a, b }, 0) => *a = angled(*b, p),
                        (Shape::Arrow { a, b } | Shape::Line { a, b }, _) => *b = angled(*a, p),
                        (Shape::Bubble { tail, .. }, _) => *tail = p,
                        _ => {}
                    }
                }
            }
            Some(Drag::Resize { id, edges, from, shape, .. }) => {
                let (x0, y0) = (if edges[0] { p.0 } else { from.x }, if edges[1] { p.1 } else { from.y });
                let (x1, y1) = (if edges[2] { p.0 } else { from.right() }, if edges[3] { p.1 } else { from.bottom() });
                let to = RectVm::from_points((x0, y0), (x1, y1));
                let mut s = shape.clone();
                remap(&mut s, from, &to);
                if let Some(it) = self.doc.items.iter_mut().find(|i| i.id == *id) {
                    it.shape = s;
                }
            }
        }
        Effect::Redraw
    }

    fn up(&mut self) -> Effect {
        match self.drag.take() {
            None => return Effect::None,
            Some(Drag::Crop { .. }) => {
                self.crop_draft = self.crop_draft.filter(|r| r.w >= 4.0 && r.h >= 4.0);
            }
            Some(Drag::Create { id, before, .. }) => {
                let empty = match self.doc.get(id).map(|i| &i.shape) {
                    Some(Shape::Arrow { a, b } | Shape::Line { a, b }) => (a.0 - b.0).hypot(a.1 - b.1) < 3.0,
                    Some(
                        Shape::Rect { r } | Shape::Ellipse { r } | Shape::Redact { r, .. } | Shape::Bubble { r, .. },
                    ) => r.w < 3.0 || r.h < 3.0,
                    _ => false,
                };
                if empty {
                    self.doc = before;
                } else if self.tool == Tool::Bubble {
                    self.begin_text(id, before);
                } else {
                    // 펜과 단계 번호는 잇달아 놓으므로 고르지 않는다.
                    if !matches!(self.tool, Tool::Pen | Tool::Highlighter | Tool::Step) {
                        self.selected = Some(id);
                    }
                    self.finish(before);
                }
            }
            Some(Drag::Move { before, .. } | Drag::Resize { before, .. } | Drag::Point { before, .. }) => {
                self.finish(before)
            }
        }
        Effect::Redraw
    }

    fn set_text(&mut self, token: u64, text: String) -> Effect {
        let Some(t) = self.text.take_if(|t| t.token == token) else { return Effect::None };
        let empty = text.trim().is_empty();
        if let Some(it) = self.doc.get_mut(t.id) {
            match &mut it.shape {
                Shape::Text { text: s, .. } | Shape::Bubble { text: s, .. } => *s = text,
                _ => {}
            }
        }
        // 글자 도구로 빈 칸을 남기면 없던 일로 한다. 빈 말풍선은 둘 수 있다.
        if empty && matches!(self.doc.get(t.id).map(|i| &i.shape), Some(Shape::Text { .. })) {
            self.doc.remove(t.id);
            self.selected = None;
        }
        self.finish(t.before);
        Effect::Redraw
    }

    fn edit_style(&mut self, f: impl Fn(&mut Style)) -> Effect {
        let (tool, mut s) = self.active();
        f(&mut s);
        self.remember(tool, s.clone());
        if let Some(id) = self.selected {
            self.change(|d| {
                if let Some(i) = d.get_mut(id) {
                    i.style = s;
                }
            });
        }
        Effect::Memory
    }

    fn option(&mut self, id: &str) -> Effect {
        let sel = self.selected;
        match id {
            "fill" => return self.edit_style(|s| s.fill = !s.fill),
            "bold" => return self.edit_style(|s| s.bold = !s.bold),
            "redact-fill" | "redact-pixelate" | "redact-blur" => {
                let style = match id {
                    "redact-fill" => RedactStyle::Fill,
                    "redact-pixelate" => RedactStyle::Pixelate,
                    _ => RedactStyle::Blur,
                };
                self.memory.redact = style;
                if let Some(sel) = sel {
                    self.change(|d| {
                        if let Some(Item { shape: Shape::Redact { style: s, .. }, .. }) = d.get_mut(sel) {
                            *s = style;
                        }
                    });
                }
                return Effect::Memory;
            }
            "step-more" => self.change(|d| d.step_start = d.step_start.saturating_add(1)),
            "step-less" => self.change(|d| d.step_start = d.step_start.saturating_sub(1).max(1)),
            "step-alpha" => self.change(|d| {
                d.step_format = match d.step_format {
                    StepFormat::Number => StepFormat::Alpha,
                    StepFormat::Alpha => StepFormat::Number,
                }
            }),
            "front" | "back" => {
                if let Some(s) = sel {
                    self.change(|d| d.reorder(s, if id == "front" { 1 } else { -1 }));
                }
            }
            "duplicate" => {
                if let Some(s) = sel {
                    let by = 12.0 * f64::from(self.base.scale.max(1.0));
                    let mut new = None;
                    self.change(|d| new = d.duplicate(s, by));
                    self.selected = new;
                }
            }
            "delete" => {
                if let Some(s) = sel {
                    self.change(|d| d.remove(s));
                    self.selected = None;
                }
            }
            "crop-apply" => {
                if let Some(r) = self.crop_draft.take() {
                    self.change(|d| d.crop = Some(r));
                    self.tool = Tool::Select;
                }
            }
            "crop-reset" => {
                self.crop_draft = None;
                self.change(|d| d.crop = None);
            }
            _ => return Effect::None,
        }
        Effect::Redraw
    }

    fn key(&mut self, key: &str, shift: bool, command: bool) -> Effect {
        if self.text.is_some() {
            return Effect::None;
        }
        if command {
            return match key {
                "z" => {
                    let done = if shift { self.history.redo(&mut self.doc) } else { self.history.undo(&mut self.doc) };
                    if done {
                        self.dirty = true;
                        self.selected = self.selected.filter(|id| self.doc.get(*id).is_some());
                    }
                    Effect::Redraw
                }
                "d" => self.option("duplicate"),
                "]" => self.option("front"),
                "[" => self.option("back"),
                "c" => Effect::Action("copy".into()),
                "s" => Effect::Action("save".into()),
                "w" => Effect::Close,
                _ => Effect::None,
            };
        }
        let step = if shift { 10.0 } else { 1.0 };
        let delta = match key {
            "left" => (-step, 0.0),
            "right" => (step, 0.0),
            "up" => (0.0, -step),
            "down" => (0.0, step),
            _ => (0.0, 0.0),
        };
        if delta != (0.0, 0.0) {
            if let Some(id) = self.selected {
                self.change(|d| {
                    if let Some(i) = d.get_mut(id) {
                        translate(&mut i.shape, delta.0, delta.1);
                    }
                });
            }
            return Effect::Redraw;
        }
        match key {
            "delete" => self.option("delete"),
            "enter" if self.crop_draft.is_some() => self.option("crop-apply"),
            "escape" => {
                if self.crop_draft.take().is_none() && self.selected.take().is_none() {
                    self.tool = Tool::Select;
                }
                Effect::Redraw
            }
            k => match TOOLS.iter().find(|t| t.2 == k) {
                Some(t) => self.pick(t.0),
                None => Effect::None,
            },
        }
    }

    fn pick(&mut self, t: Tool) -> Effect {
        self.tool = t;
        if t != Tool::Select {
            self.selected = None;
        }
        self.crop_draft = if t == Tool::Crop { self.doc.crop } else { None };
        Effect::Redraw
    }

    fn accept(&mut self, only: Option<u32>) -> Effect {
        let (take, keep): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.suggestions).into_iter().partition(|(i, _)| only.is_none_or(|o| o == *i));
        self.suggestions = keep;
        let (style, kind) = (self.style(Tool::Redact), self.suggest_style);
        self.change(|d| {
            for (_, h) in take {
                d.add(Shape::Redact { r: h.rect, style: kind }, style.clone());
            }
        });
        Effect::Redraw
    }

    pub fn handle(&mut self, i: EditorIntent) -> Effect {
        match i {
            EditorIntent::Down { x, y, shift, clicks, zoom } => self.down((x, y), shift, clicks, zoom),
            EditorIntent::Drag { x, y, shift } => self.dragged((x, y), shift),
            EditorIntent::Up => self.up(),
            EditorIntent::Key { key, shift, command } => self.key(&key, shift, command),
            EditorIntent::Tool { id } => Tool::by_name(&id).map_or(Effect::None, |t| self.pick(t)),
            EditorIntent::Color { color } => {
                if !PALETTE.contains(&color) && !self.memory.custom_colors.contains(&color) {
                    self.memory.custom_colors.insert(0, color);
                    self.memory.custom_colors.truncate(8);
                }
                self.edit_style(|s| s.color = color)
            }
            EditorIntent::Width { value } => {
                let (tool, _) = self.active();
                let (lo, hi) = self.width_range(tool);
                self.edit_style(|s| s.width = value.clamp(lo, hi))
            }
            EditorIntent::Font { name } => self.edit_style(|s| s.font.clone_from(&name)),
            EditorIntent::Option { id } => self.option(&id),
            EditorIntent::Text { token, text } => self.set_text(token, text),
            EditorIntent::AcceptSuggestion { id } => self.accept(Some(id)),
            EditorIntent::AcceptAll => self.accept(None),
            EditorIntent::Action { id } => match id.as_str() {
                "undo" => self.key("z", false, true),
                "redo" => self.key("z", true, true),
                _ => Effect::Action(id),
            },
            EditorIntent::Close => Effect::Close,
        }
    }

    fn width_range(&self, t: Tool) -> (f64, f64) {
        let k = f64::from(self.base.scale.max(1.0));
        if t.sized_text() {
            (8.0 * k, 96.0 * k)
        } else if t == Tool::Redact {
            (6.0, 60.0)
        } else {
            (1.0, 24.0 * k)
        }
    }

    pub fn export(&self) -> PixelImage {
        draw::render(&self.base, &self.doc, &*self.renderer)
    }

    pub fn vm(&mut self, text: &dyn Fn(&str) -> String) -> EditorVm {
        // 입력 중인 글자는 셸의 입력 칸이 보여 준다.
        let mut shown = self.doc.clone();
        if let Some(t) = &self.text
            && let Some(i) = shown.get_mut(t.id)
        {
            match &mut i.shape {
                Shape::Text { .. } => shown.remove(t.id),
                Shape::Bubble { text, .. } => text.clear(),
                _ => {}
            }
        }
        let mut used = Vec::new();
        let (base, cache) = (self.base.clone(), &mut self.patches);
        let prims = draw::compile(&shown, &*self.renderer, &mut |r, style, strength| {
            let key = format!("{r:?}{style:?}{strength}");
            if !cache.contains_key(&key) {
                cache.insert(key.clone(), draw::patch_prim(&base, r, style, strength)?);
            }
            let p = cache.get(&key).map(|c| c.0.clone());
            used.push(key);
            p
        });
        self.patches.retain(|k, _| used.contains(k));

        let (tool, style) = self.active();
        let button = |id: &str, icon: &str, on: bool| ButtonVm {
            on,
            ..ButtonVm::new(id, icon, text(&format!("capture.editor.option.{id}")))
        };
        let sel = self.selected.and_then(|id| self.doc.get(id)).cloned();
        let mut options = Vec::new();
        match tool {
            Tool::Rect | Tool::Ellipse => options.push(button("fill", "icon.capture.fill", style.fill)),
            Tool::Text => {
                options.push(button("fill", "icon.capture.fill", style.fill));
                options.push(button("bold", "icon.capture.bold", style.bold));
            }
            Tool::Bubble => options.push(button("bold", "icon.capture.bold", style.bold)),
            Tool::Redact => {
                let now = match sel.as_ref().map(|i| &i.shape) {
                    Some(Shape::Redact { style, .. }) => *style,
                    _ => self.memory.redact,
                };
                options.push(button("redact-fill", "icon.capture.redact", now == RedactStyle::Fill));
                options.push(button("redact-pixelate", "icon.capture.pixelate", now == RedactStyle::Pixelate));
                options.push(button("redact-blur", "icon.capture.blur", now == RedactStyle::Blur));
            }
            Tool::Step => {
                options.push(button("step-less", "icon.capture.minus", false));
                options.push(button("step-more", "icon.capture.plus", false));
                options.push(button("step-alpha", "icon.capture.alpha", self.doc.step_format == StepFormat::Alpha));
            }
            Tool::Crop => {
                if self.crop_draft.is_some() {
                    options.push(button("crop-apply", "icon.success", false));
                }
                if self.doc.crop.is_some() {
                    options.push(button("crop-reset", "icon.command.undo", false));
                }
            }
            _ => {}
        }
        if sel.is_some() {
            for (id, icon) in [
                ("front", "icon.capture.front"),
                ("back", "icon.capture.back"),
                ("duplicate", "icon.capture.duplicate"),
                ("delete", "icon.system.trash"),
            ] {
                options.push(button(id, icon, false));
            }
        }
        let (undo, redo) = self.history.can();
        let action = |id: &str, icon: &str, ok: bool| ButtonVm {
            disabled: (!ok).then(String::new),
            ..ButtonVm::new(id, icon, text(&format!("capture.action.{id}")))
        };
        let full = RectVm::new(0.0, 0.0, self.base.w.into(), self.base.h.into());
        // 자르기 도구를 쓰는 동안에는 전체를 보여 준다.
        let crop = if self.tool == Tool::Crop { full } else { self.doc.crop.unwrap_or(full) };
        let text_input = self.text.as_ref().and_then(|t| {
            let i = self.doc.get(t.id)?;
            let (x, y, s) = match &i.shape {
                Shape::Text { at, text } => (at.0, at.1, text.clone()),
                Shape::Bubble { r, text, .. } => (r.x + i.style.width / 2.0, r.y + i.style.width / 2.0, text.clone()),
                _ => return None,
            };
            Some(TextInputVm {
                token: t.token,
                x,
                y,
                text: s,
                font: i.style.font.clone(),
                size: i.style.width,
                bold: i.style.bold,
                color: i.style.color,
            })
        });
        EditorVm {
            visible: true,
            title: text("capture.editor.title"),
            image: self.frame.get(),
            crop,
            prims,
            selection: sel.as_ref().map(|i| draw::bounds(i, &*self.renderer)),
            handles: self.handles(),
            crop_draft: self.crop_draft,
            tools: TOOLS
                .iter()
                .map(|(t, name, key)| ButtonVm {
                    on: *t == self.tool,
                    ..ButtonVm::new(
                        name,
                        &format!("icon.capture.tool.{name}"),
                        format!("{} ({})", text(&format!("capture.tool.{name}")), key.to_uppercase()),
                    )
                })
                .collect(),
            colors: {
                let mut c: Vec<[u8; 4]> = PALETTE.to_vec();
                for x in self.memory.custom_colors.iter().chain(&self.recent) {
                    if !c.contains(x) {
                        c.push(*x);
                    }
                }
                c
            },
            color: style.color,
            width: style.width,
            width_range: self.width_range(tool),
            width_label: text(if tool.sized_text() {
                "capture.editor.size"
            } else if tool == Tool::Redact {
                "capture.editor.strength"
            } else {
                "capture.editor.width"
            }),
            options,
            fonts: if matches!(tool, Tool::Text | Tool::Bubble) { self.fonts.clone() } else { Vec::new() },
            font: style.font,
            actions: vec![
                action("undo", "icon.command.undo", undo),
                action("redo", "icon.capture.redo", redo),
                action("ocr", "icon.capture.text", true),
                action("pin", "icon.capture.pin", true),
                action("copy", "icon.capture.copy", true),
                action("save", "icon.capture.save", true),
                action("upload", "icon.capture.upload", true),
            ],
            status: format!("{} × {} @{}x", crop.w as i64, crop.h as i64, self.base.scale),
            suggestions: self
                .suggestions
                .iter()
                .map(|(id, h)| SuggestionVm {
                    id: *id,
                    rect: h.rect,
                    label: text(&format!("capture.redact.kind.{}", h.kind)),
                })
                .collect(),
            suggestion_label: (!self.suggestions.is_empty())
                .then(|| text("capture.redact.found").replace("{n}", &self.suggestions.len().to_string())),
            accept_all: text("capture.redact.accept_all"),
            text_input,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::tests::Boxes;

    fn editor() -> Editor {
        let base = Arc::new(PixelImage::filled(400, 300, 1.0, [255; 4]));
        Editor::new(1, base, Doc::default(), ToolMemory::default(), Arc::new(Boxes), vec!["A".into()])
    }

    fn drag(e: &mut Editor, a: Pt, b: Pt) {
        e.handle(EditorIntent::Down { x: a.0, y: a.1, shift: false, clicks: 1, zoom: 1.0 });
        e.handle(EditorIntent::Drag { x: (a.0 + b.0) / 2.0, y: (a.1 + b.1) / 2.0, shift: false });
        e.handle(EditorIntent::Drag { x: b.0, y: b.1, shift: false });
        e.handle(EditorIntent::Up);
    }

    fn key(e: &mut Editor, k: &str) -> Effect {
        e.handle(EditorIntent::Key { key: k.into(), shift: false, command: false })
    }

    fn cmd(e: &mut Editor, k: &str, shift: bool) -> Effect {
        e.handle(EditorIntent::Key { key: k.into(), shift, command: true })
    }

    fn vm(e: &mut Editor) -> EditorVm {
        e.vm(&|k| k.to_string())
    }

    #[test]
    fn fr_cap_030_034_single_letter_keys_pick_every_tool() {
        let mut e = editor();
        for (i, (_, name, k)) in TOOLS.iter().enumerate() {
            key(&mut e, k);
            let v = vm(&mut e);
            assert_eq!(v.tools.iter().position(|t| t.on), Some(i), "{name}");
        }
        assert_eq!(vm(&mut e).tools.len(), 12);
    }

    #[test]
    fn fr_cap_034_select_move_resize_restyle_duplicate_delete_reorder() {
        let mut e = editor();
        key(&mut e, "r");
        drag(&mut e, (50.0, 50.0), (150.0, 100.0));
        let first = e.doc.items[0].id;
        assert_eq!(vm(&mut e).selection, Some(RectVm::new(50.0, 50.0, 100.0, 50.0)));
        key(&mut e, "v");
        // 테두리를 잡아 옮긴다. 속은 비어 있어 잡히지 않는다.
        drag(&mut e, (75.0, 51.0), (85.0, 61.0));
        assert_eq!(vm(&mut e).selection, Some(RectVm::new(60.0, 60.0, 100.0, 50.0)));
        // 오른쪽 아래 손잡이
        drag(&mut e, (160.0, 110.0), (180.0, 140.0));
        assert_eq!(vm(&mut e).selection, Some(RectVm::new(60.0, 60.0, 120.0, 80.0)));
        e.handle(EditorIntent::Color { color: [1, 2, 3, 255] });
        assert_eq!(e.doc.items[0].style.color, [1, 2, 3, 255]);
        cmd(&mut e, "d", false);
        assert_eq!(e.doc.items.len(), 2);
        cmd(&mut e, "[", false);
        assert_eq!(e.doc.items[1].id, first, "복제본이 뒤로 갔다");
        key(&mut e, "delete");
        assert_eq!(e.doc.items.iter().map(|i| i.id).collect::<Vec<_>>(), [first]);
        // 삭제, 순서, 복제, 색
        for _ in 0..4 {
            cmd(&mut e, "z", false);
        }
        assert_eq!(e.doc.items.len(), 1);
        assert_ne!(e.doc.items[0].style.color, [1, 2, 3, 255]);
        cmd(&mut e, "z", true);
        assert_eq!(e.doc.items[0].style.color, [1, 2, 3, 255]);
        // 빈 곳을 누르면 선택이 풀린다.
        drag(&mut e, (390.0, 290.0), (390.0, 290.0));
        assert_eq!(vm(&mut e).selection, None);
    }

    #[test]
    fn fr_cap_031_style_is_remembered_per_tool() {
        let mut e = editor();
        key(&mut e, "a");
        e.handle(EditorIntent::Width { value: 9.0 });
        assert_eq!(e.handle(EditorIntent::Color { color: [9, 9, 9, 255] }), Effect::Memory);
        key(&mut e, "t");
        assert_ne!(vm(&mut e).color, [9, 9, 9, 255]);
        key(&mut e, "a");
        let v = vm(&mut e);
        assert_eq!((v.color, v.width), ([9, 9, 9, 255], 9.0));
        assert_eq!(v.colors.len(), 9, "기본 8개 + 사용자 색");
        e.handle(EditorIntent::Width { value: 9999.0 });
        assert_eq!(vm(&mut e).width, 24.0);
        // 저장했다가 새 편집기에서 다시 쓴다.
        let mem: ToolMemory = serde_json::from_str(&serde_json::to_string(&e.memory).unwrap()).unwrap();
        assert_eq!(mem, e.memory);
    }

    #[test]
    fn fr_cap_035_steps_count_up_and_format() {
        let mut e = editor();
        key(&mut e, "n");
        for x in [50.0, 100.0, 150.0] {
            drag(&mut e, (x, 50.0), (x, 50.0));
        }
        let labels = |e: &mut Editor| {
            vm(e)
                .prims
                .iter()
                .filter_map(|p| if let Prim::Text { text, .. } = p { Some(text.clone()) } else { None })
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(&mut e), ["1", "2", "3"]);
        e.handle(EditorIntent::Option { id: "step-more".into() });
        e.handle(EditorIntent::Option { id: "step-alpha".into() });
        assert_eq!(labels(&mut e), ["B", "C", "D"]);
        key(&mut e, "v");
        drag(&mut e, (100.0, 50.0), (100.0, 50.0));
        key(&mut e, "delete");
        assert_eq!(labels(&mut e), ["B", "C"]);
    }

    #[test]
    fn fr_cap_037_text_commits_once_and_can_be_reopened() {
        let mut e = editor();
        key(&mut e, "t");
        e.handle(EditorIntent::Down { x: 20.0, y: 20.0, shift: false, clicks: 1, zoom: 1.0 });
        let t = vm(&mut e).text_input.unwrap();
        assert_eq!(vm(&mut e).fonts, ["A"]);
        // 조합 중에는 단축키가 도구를 바꾸지 않는다.
        assert_eq!(key(&mut e, "r"), Effect::None);
        e.handle(EditorIntent::Text { token: t.token, text: "한글".into() });
        assert!(vm(&mut e).text_input.is_none());
        assert!(matches!(&e.doc.items[0].shape, Shape::Text { text, .. } if text == "한글"));
        // 늦게 온 같은 확정은 무시한다.
        assert_eq!(e.handle(EditorIntent::Text { token: t.token, text: "x".into() }), Effect::None);
        e.handle(EditorIntent::Down { x: 25.0, y: 25.0, shift: false, clicks: 2, zoom: 1.0 });
        let t = vm(&mut e).text_input.unwrap();
        assert_eq!(t.text, "한글");
        e.handle(EditorIntent::Text { token: t.token, text: " ".into() });
        assert!(e.doc.items.is_empty(), "비우면 지워진다");
        cmd(&mut e, "z", false);
        assert_eq!(e.doc.items.len(), 1);
    }

    #[test]
    fn fr_cap_038_crop_is_recorded_not_applied() {
        let mut e = editor();
        key(&mut e, "c");
        drag(&mut e, (300.0, 200.0), (500.0, 500.0));
        assert_eq!(e.doc.crop, None);
        key(&mut e, "enter");
        assert_eq!(e.doc.crop, Some(RectVm::new(300.0, 200.0, 100.0, 100.0)));
        assert_eq!((e.base.w, e.export().w), (400, 100), "원본은 그대로");
        cmd(&mut e, "z", false);
        assert_eq!(e.doc.crop, None);
    }

    #[test]
    fn fr_cap_084_suggestions_change_nothing_until_accepted() {
        let mut e = editor();
        let hit = |x| Hit { kind: "email".into(), rect: RectVm::new(x, 10.0, 40.0, 20.0) };
        e.set_suggestions(vec![hit(10.0), hit(100.0), hit(200.0)]);
        assert_eq!(vm(&mut e).suggestions.len(), 3);
        assert_eq!(e.export(), *e.base, "승인 전에는 바뀌지 않는다");
        e.handle(EditorIntent::AcceptSuggestion { id: 2 });
        assert_eq!((e.doc.items.len(), vm(&mut e).suggestions.len()), (1, 2));
        let out = e.export();
        assert_eq!((out.get(110, 20), out.get(20, 20)), ([0, 0, 0, 255], [255; 4]));
        e.handle(EditorIntent::AcceptAll);
        assert_eq!((e.doc.items.len(), vm(&mut e).suggestions.len()), (3, 0));
        cmd(&mut e, "z", false);
        assert_eq!(e.doc.items.len(), 1, "모두 가리기는 한 번에 되돌린다");
    }

    #[test]
    fn fr_cap_036_redact_patches_are_cached_and_released() {
        let mut e = editor();
        key(&mut e, "m");
        e.handle(EditorIntent::Option { id: "redact-pixelate".into() });
        drag(&mut e, (10.0, 10.0), (60.0, 60.0));
        let id = |e: &mut Editor| match &vm(e).prims[0] {
            Prim::Patch { image, .. } => image.id,
            p => panic!("{p:?}"),
        };
        let a = id(&mut e);
        assert_eq!(id(&mut e), a, "바뀌지 않으면 다시 만들지 않는다");
        e.handle(EditorIntent::Width { value: 30.0 });
        assert_ne!(id(&mut e), a);
        assert!(frames::get(a).is_none(), "쓰지 않는 조각은 버린다");
    }

    #[test]
    fn tiny_drags_leave_nothing_behind() {
        let mut e = editor();
        for k in ["a", "l", "r", "o", "b", "m"] {
            key(&mut e, k);
            drag(&mut e, (10.0, 10.0), (11.0, 11.0));
        }
        assert!(e.doc.items.is_empty());
        assert!(!vm(&mut e).actions[0].id.is_empty() && vm(&mut e).actions[0].disabled.is_some());
    }
}
