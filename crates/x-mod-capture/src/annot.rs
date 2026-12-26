//! 주석 문서 모델 (FR-CAP-030–038). 원본 이미지와 따로 저장하는 객체 목록이다.
//! 좌표는 원본 이미지 픽셀이다.

use serde::{Deserialize, Serialize};
use x_viewmodel::capture::RectVm;

pub type Pt = (f64, f64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RedactStyle {
    #[default]
    Fill,
    Pixelate,
    Blur,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Shape {
    Arrow {
        a: Pt,
        b: Pt,
    },
    Line {
        a: Pt,
        b: Pt,
    },
    Rect {
        r: RectVm,
    },
    Ellipse {
        r: RectVm,
    },
    Text {
        at: Pt,
        text: String,
    },
    /// 말풍선. `tail`은 꼬리 끝.
    Bubble {
        r: RectVm,
        tail: Pt,
        text: String,
    },
    Step {
        at: Pt,
    },
    Highlighter {
        points: Vec<Pt>,
    },
    Pen {
        points: Vec<Pt>,
    },
    Redact {
        r: RectVm,
        // `Item::style`과 한 층에 펼쳐지므로 이름이 겹치지 않게 한다.
        #[serde(rename = "redact")]
        style: RedactStyle,
    },
}

/// 색, 굵기(글자는 크기, 가림은 강도), 글꼴, 배경 채움.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Style {
    pub color: [u8; 4],
    pub width: f64,
    #[serde(default)]
    pub font: String,
    #[serde(default)]
    pub bold: bool,
    /// 도형 안쪽이나 글자 뒤를 채운다.
    #[serde(default)]
    pub fill: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self { color: PALETTE[0], width: 4.0, font: String::new(), bold: false, fill: false }
    }
}

/// 기본 색 8개 (FR-CAP-031).
pub const PALETTE: [[u8; 4]; 8] = [
    [229, 57, 53, 255],
    [251, 140, 0, 255],
    [253, 216, 53, 255],
    [67, 160, 71, 255],
    [30, 136, 229, 255],
    [142, 36, 170, 255],
    [0, 0, 0, 255],
    [255, 255, 255, 255],
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: u32,
    #[serde(flatten)]
    pub shape: Shape,
    pub style: Style,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepFormat {
    #[default]
    Number,
    Alpha,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Doc {
    /// 뒤에서 앞 순서.
    pub items: Vec<Item>,
    pub crop: Option<RectVm>,
    pub step_start: u32,
    pub step_format: StepFormat,
    next_id: u32,
}

impl Default for Doc {
    fn default() -> Self {
        Self { items: Vec::new(), crop: None, step_start: 1, step_format: StepFormat::Number, next_id: 1 }
    }
}

/// 1 → A, 26 → Z, 27 → AA
pub fn alpha(mut n: u32) -> String {
    let mut s = Vec::new();
    while n > 0 {
        n -= 1;
        s.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    s.iter().rev().map(|b| *b as char).collect()
}

impl Doc {
    pub fn add(&mut self, shape: Shape, style: Style) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.items.push(Item { id, shape, style });
        id
    }

    pub fn get(&self, id: u32) -> Option<&Item> {
        self.items.iter().find(|i| i.id == id)
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut Item> {
        self.items.iter_mut().find(|i| i.id == id)
    }

    pub fn remove(&mut self, id: u32) {
        self.items.retain(|i| i.id != id);
    }

    /// 단계 번호 글자. 놓은 순서로 매기므로 중간을 지우면 뒤가 당겨지고, 앞뒤 순서를 바꿔도 그대로다.
    pub fn step_label(&self, id: u32) -> String {
        let before = self.items.iter().filter(|i| matches!(i.shape, Shape::Step { .. }) && i.id < id).count() as u32;
        let n = self.step_start.saturating_add(before);
        match self.step_format {
            StepFormat::Number => n.to_string(),
            StepFormat::Alpha => alpha(n.max(1)),
        }
    }

    pub fn duplicate(&mut self, id: u32, by: f64) -> Option<u32> {
        let mut c = self.get(id)?.clone();
        translate(&mut c.shape, by, by);
        Some(self.add(c.shape, c.style))
    }

    /// 앞으로(`+1`) 또는 뒤로(`-1`) 한 칸, `i32::MAX`·`MIN`이면 끝까지.
    pub fn reorder(&mut self, id: u32, by: i32) {
        let Some(at) = self.items.iter().position(|i| i.id == id) else { return };
        let to = (at as i64 + i64::from(by)).clamp(0, self.items.len() as i64 - 1) as usize;
        let it = self.items.remove(at);
        self.items.insert(to, it);
    }

    pub fn has_redaction(&self) -> bool {
        self.items.iter().any(|i| matches!(i.shape, Shape::Redact { .. }))
    }
}

pub fn translate(s: &mut Shape, dx: f64, dy: f64) {
    let mv = |p: &mut Pt| *p = (p.0 + dx, p.1 + dy);
    match s {
        Shape::Arrow { a, b } | Shape::Line { a, b } => {
            mv(a);
            mv(b);
        }
        Shape::Rect { r } | Shape::Ellipse { r } | Shape::Redact { r, .. } => {
            *r = RectVm::new(r.x + dx, r.y + dy, r.w, r.h)
        }
        Shape::Text { at, .. } | Shape::Step { at } => mv(at),
        Shape::Bubble { r, tail, .. } => {
            *r = RectVm::new(r.x + dx, r.y + dy, r.w, r.h);
            mv(tail);
        }
        Shape::Highlighter { points } | Shape::Pen { points } => points.iter_mut().for_each(mv),
    }
}

/// 테두리 `from`을 `to`에 맞춰 늘리거나 줄인다.
pub fn remap(s: &mut Shape, from: &RectVm, to: &RectVm) {
    let ax = |v: f64| if from.w > 0.0 { to.x + (v - from.x) * to.w / from.w } else { to.x };
    let ay = |v: f64| if from.h > 0.0 { to.y + (v - from.y) * to.h / from.h } else { to.y };
    let mv = |p: &mut Pt| *p = (ax(p.0), ay(p.1));
    match s {
        Shape::Arrow { a, b } | Shape::Line { a, b } => {
            mv(a);
            mv(b);
        }
        Shape::Rect { r } | Shape::Ellipse { r } | Shape::Redact { r, .. } | Shape::Bubble { r, .. } => {
            *r = RectVm::from_points((ax(r.x), ay(r.y)), (ax(r.right()), ay(r.bottom())));
        }
        Shape::Text { at, .. } | Shape::Step { at } => mv(at),
        Shape::Highlighter { points } | Shape::Pen { points } => points.iter_mut().for_each(mv),
    }
}

/// 실행 취소 (FR-CAP-032). 문서 전체를 남긴다: 이미지는 들어 있지 않아 가볍다.
#[derive(Debug, Default)]
pub struct History {
    undo: Vec<Doc>,
    redo: Vec<Doc>,
}

pub const UNDO_DEPTH: usize = 200;

impl History {
    /// 바꾸기 전 상태를 남긴다.
    pub fn record(&mut self, before: Doc) {
        self.undo.push(before);
        if self.undo.len() > UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.redo.clear();
    }
    pub fn undo(&mut self, doc: &mut Doc) -> bool {
        let Some(p) = self.undo.pop() else { return false };
        self.redo.push(std::mem::replace(doc, p));
        true
    }
    pub fn redo(&mut self, doc: &mut Doc) -> bool {
        let Some(n) = self.redo.pop() else { return false };
        self.undo.push(std::mem::replace(doc, n));
        true
    }
    pub fn can(&self) -> (bool, bool) {
        (!self.undo.is_empty(), !self.redo.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(d: &mut Doc) -> u32 {
        d.add(Shape::Step { at: (0.0, 0.0) }, Style::default())
    }

    #[test]
    fn fr_cap_035_steps_renumber_after_delete() {
        let mut d = Doc::default();
        let ids: Vec<u32> = (0..4).map(|_| step(&mut d)).collect();
        let labels = |d: &Doc| {
            ids.iter().filter(|i| d.get(**i).is_some()).map(|i| d.step_label(*i)).collect::<Vec<_>>().join("")
        };
        assert_eq!(labels(&d), "1234");
        d.remove(ids[1]);
        assert_eq!(labels(&d), "123");
        d.reorder(ids[3], i32::MIN);
        assert_eq!(labels(&d), "123", "앞뒤 순서를 바꿔도 번호는 그대로");
        d.step_start = 25;
        d.step_format = StepFormat::Alpha;
        assert_eq!(labels(&d), "YZAA");
        assert_eq!(alpha(703), "AAA");
    }

    #[test]
    fn fr_cap_032_undo_at_least_100_steps() {
        let (mut d, mut h) = (Doc::default(), History::default());
        for _ in 0..150 {
            h.record(d.clone());
            step(&mut d);
        }
        let full = d.clone();
        for _ in 0..150 {
            assert!(h.undo(&mut d));
        }
        assert_eq!(d, Doc::default());
        assert!(!h.undo(&mut d));
        for _ in 0..150 {
            assert!(h.redo(&mut d));
        }
        assert_eq!(d, full);
        h.undo(&mut d);
        h.record(d.clone());
        step(&mut d);
        assert!(!h.redo(&mut d), "새로 바꾸면 다시 실행은 사라진다");
    }

    #[test]
    fn fr_cap_033_document_roundtrips_as_json() {
        let mut d = Doc::default();
        let r = RectVm::new(1.0, 2.0, 30.0, 40.0);
        for s in [
            Shape::Arrow { a: (0.0, 1.0), b: (2.0, 3.0) },
            Shape::Line { a: (0.0, 1.0), b: (2.0, 3.0) },
            Shape::Rect { r },
            Shape::Ellipse { r },
            Shape::Text { at: (1.0, 1.0), text: "한글\n둘째 줄".into() },
            Shape::Bubble { r, tail: (9.0, 9.0), text: "말".into() },
            Shape::Step { at: (5.0, 5.0) },
            Shape::Highlighter { points: vec![(0.0, 0.0), (1.0, 1.0)] },
            Shape::Pen { points: vec![(0.0, 0.0)] },
            Shape::Redact { r, style: RedactStyle::Pixelate },
        ] {
            d.add(s, Style::default());
        }
        d.crop = Some(r);
        let json = serde_json::to_string(&d).unwrap();
        let mut back: Doc = serde_json::from_str(&json).unwrap();
        assert_eq!(back, d);
        // 다시 연 문서에 더해도 번호가 겹치지 않는다.
        let id = step(&mut back);
        assert_eq!(back.items.iter().filter(|i| i.id == id).count(), 1);
    }

    #[test]
    fn remap_and_translate_every_shape() {
        let from = RectVm::new(0.0, 0.0, 10.0, 10.0);
        let to = RectVm::new(5.0, 5.0, 20.0, 40.0);
        let mut s = Shape::Line { a: (0.0, 0.0), b: (10.0, 10.0) };
        remap(&mut s, &from, &to);
        assert_eq!(s, Shape::Line { a: (5.0, 5.0), b: (25.0, 45.0) });
        let mut s = Shape::Pen { points: vec![(5.0, 5.0)] };
        remap(&mut s, &from, &to);
        translate(&mut s, 1.0, -1.0);
        assert_eq!(s, Shape::Pen { points: vec![(16.0, 24.0)] });
        // 너비가 0인 선도 NaN이 되지 않는다.
        let mut s = Shape::Line { a: (3.0, 0.0), b: (3.0, 10.0) };
        remap(&mut s, &RectVm::new(3.0, 0.0, 0.0, 10.0), &to);
        assert_eq!(s, Shape::Line { a: (5.0, 5.0), b: (5.0, 45.0) });
    }
}
