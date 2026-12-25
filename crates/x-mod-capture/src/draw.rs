//! 주석 → 그리기 명령 → 픽셀.
//!
//! [`compile`]이 만든 명령을 셸은 화면에 그리고 [`render`]는 내보낼 이미지에 그린다. 두 곳이 같은 목록을
//! 쓰므로 보이는 것과 저장되는 것이 같다. 글자 모양만 PAL(OS 글꼴 처리)에 맡긴다.

use tiny_skia::{BlendMode, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform};
use x_pal::{PixelImage, TextSpec};
use x_viewmodel::capture::{PathCmd, Prim, RectVm};
use x_viewmodel::frames::{self, FrameHandle};

use crate::annot::{Doc, Item, Pt, RedactStyle, Shape, Style};
use crate::redact;

/// 글자를 그리는 쪽. 실패하면 빈 이미지로 친다.
pub trait TextRenderer {
    fn text(&self, spec: &TextSpec) -> Option<std::sync::Arc<PixelImage>>;
}

pub fn text_spec(text: &str, s: &Style, color: [u8; 4]) -> TextSpec {
    TextSpec { text: text.into(), font: s.font.clone(), size: s.width.max(4.0), bold: s.bold, color }
}

fn contrast(c: [u8; 4]) -> [u8; 4] {
    let l = 0.299 * f64::from(c[0]) + 0.587 * f64::from(c[1]) + 0.114 * f64::from(c[2]);
    if l > 150.0 { [0, 0, 0, 255] } else { [255, 255, 255, 255] }
}

const K: f64 = 0.552_284_749_8;

pub fn ellipse(r: &RectVm) -> Vec<PathCmd> {
    let (rx, ry) = (r.w / 2.0, r.h / 2.0);
    let (cx, cy) = (r.x + rx, r.y + ry);
    let (kx, ky) = (rx * K, ry * K);
    vec![
        PathCmd::M(cx + rx, cy),
        PathCmd::C(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry),
        PathCmd::C(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy),
        PathCmd::C(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry),
        PathCmd::C(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy),
        PathCmd::Z,
    ]
}

fn polygon(p: &[Pt]) -> Vec<PathCmd> {
    let mut v = polyline(p);
    v.push(PathCmd::Z);
    v
}

fn polyline(p: &[Pt]) -> Vec<PathCmd> {
    p.iter().enumerate().map(|(i, q)| if i == 0 { PathCmd::M(q.0, q.1) } else { PathCmd::L(q.0, q.1) }).collect()
}

fn rect_path(r: &RectVm) -> Vec<PathCmd> {
    polygon(&[(r.x, r.y), (r.right(), r.y), (r.right(), r.bottom()), (r.x, r.bottom())])
}

/// 손으로 그린 점을 부드럽게 잇는다.
fn smooth(p: &[Pt]) -> Vec<PathCmd> {
    if p.len() < 3 {
        return polyline(p);
    }
    let mut v = vec![PathCmd::M(p[0].0, p[0].1)];
    for i in 0..p.len() - 1 {
        let (p0, p1, p2, p3) = (p[i.saturating_sub(1)], p[i], p[i + 1], p[(i + 2).min(p.len() - 1)]);
        let c1 = (p1.0 + (p2.0 - p0.0) / 6.0, p1.1 + (p2.1 - p0.1) / 6.0);
        let c2 = (p2.0 - (p3.0 - p1.0) / 6.0, p2.1 - (p3.1 - p1.1) / 6.0);
        v.push(PathCmd::C(c1.0, c1.1, c2.0, c2.1, p2.0, p2.1));
    }
    v
}

fn bubble(r: &RectVm, tail: Pt) -> Vec<PathCmd> {
    let c = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    if r.contains(tail.0, tail.1) {
        return rect_path(r);
    }
    let (dx, dy) = (tail.0 - c.0, tail.1 - c.1);
    let half = (r.w.min(r.h) / 6.0).max(4.0);
    let (tl, tr, br, bl) = ((r.x, r.y), (r.right(), r.y), (r.right(), r.bottom()), (r.x, r.bottom()));
    // 꼬리가 나가는 변을 정하고 그 변의 가운데를 벌린다.
    if dx.abs() * r.h > dy.abs() * r.w {
        if dx > 0.0 {
            polygon(&[tl, tr, (tr.0, c.1 - half), tail, (tr.0, c.1 + half), br, bl])
        } else {
            polygon(&[tl, tr, br, bl, (tl.0, c.1 + half), tail, (tl.0, c.1 - half)])
        }
    } else if dy > 0.0 {
        polygon(&[tl, tr, br, (c.0 + half, bl.1), tail, (c.0 - half, bl.1), bl])
    } else {
        polygon(&[tl, (c.0 - half, tl.1), tail, (c.0 + half, tl.1), tr, br, bl])
    }
}

fn stroke(cmds: Vec<PathCmd>, color: [u8; 4], width: f64) -> Prim {
    Prim::Path { cmds, fill: None, stroke: Some(color), width, multiply: false }
}

fn fill(cmds: Vec<PathCmd>, color: [u8; 4]) -> Prim {
    Prim::Path { cmds, fill: Some(color), stroke: None, width: 0.0, multiply: false }
}

fn text_prim(spec: TextSpec, x: f64, y: f64) -> Prim {
    Prim::Text { x, y, text: spec.text, font: spec.font, size: spec.size, bold: spec.bold, color: spec.color }
}

pub fn step_radius(s: &Style) -> f64 {
    s.width.max(4.0) * 0.8
}

/// 주석이 차지하는 사각형 (선 굵기는 빼고).
pub fn bounds(it: &Item, t: &dyn TextRenderer) -> RectVm {
    let hull = |p: &[Pt]| {
        p.iter().skip(1).fold(p.first().map(|q| RectVm::new(q.0, q.1, 0.0, 0.0)).unwrap_or_default(), |r, q| {
            r.union(&RectVm::new(q.0, q.1, 0.0, 0.0))
        })
    };
    match &it.shape {
        Shape::Arrow { a, b } | Shape::Line { a, b } => RectVm::from_points(*a, *b),
        Shape::Rect { r } | Shape::Ellipse { r } | Shape::Redact { r, .. } | Shape::Bubble { r, .. } => *r,
        Shape::Text { at, text } => {
            let size = t.text(&text_spec(text, &it.style, it.style.color)).map_or((0, 0), |i| (i.w, i.h));
            RectVm::new(at.0, at.1, size.0.into(), size.1.into())
        }
        Shape::Step { at } => {
            let r = step_radius(&it.style);
            RectVm::new(at.0 - r, at.1 - r, 2.0 * r, 2.0 * r)
        }
        Shape::Highlighter { points } | Shape::Pen { points } => hull(points),
    }
}

/// 가림 조각을 만드는 쪽. 화면용은 결과를 [`FrameHandle`]로 붙잡아 둔다.
pub type Patcher<'a> = &'a mut dyn FnMut(&RectVm, RedactStyle, f64) -> Option<Prim>;

fn item(doc: &Doc, it: &Item, t: &dyn TextRenderer, patch: Patcher<'_>, out: &mut Vec<Prim>) {
    let s = &it.style;
    match &it.shape {
        Shape::Line { a, b } => out.push(stroke(polyline(&[*a, *b]), s.color, s.width)),
        Shape::Arrow { a, b } => {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len = dx.hypot(dy);
            if len < 0.5 {
                return;
            }
            let (ux, uy) = (dx / len, dy / len);
            let head = (s.width * 4.0).max(10.0).min(len);
            let base = (b.0 - ux * head, b.1 - uy * head);
            let half = head * 0.5;
            out.push(stroke(polyline(&[*a, (b.0 - ux * head * 0.8, b.1 - uy * head * 0.8)]), s.color, s.width));
            out.push(fill(
                polygon(&[*b, (base.0 - uy * half, base.1 + ux * half), (base.0 + uy * half, base.1 - ux * half)]),
                s.color,
            ));
        }
        Shape::Rect { r } | Shape::Ellipse { r } => {
            let path = if matches!(it.shape, Shape::Rect { .. }) { rect_path(r) } else { ellipse(r) };
            if s.fill {
                out.push(fill(path.clone(), [s.color[0], s.color[1], s.color[2], s.color[3] / 4]));
            }
            out.push(stroke(path, s.color, s.width));
        }
        Shape::Text { at, text } => {
            let color = if s.fill {
                out.push(fill(rect_path(&bounds(it, t).inflate(s.width * 0.25)), s.color));
                contrast(s.color)
            } else {
                s.color
            };
            out.push(text_prim(text_spec(text, s, color), at.0, at.1));
        }
        Shape::Bubble { r, tail, text } => {
            out.push(fill(bubble(r, *tail), s.color));
            let spec = text_spec(text, s, contrast(s.color));
            let size = t.text(&spec).map_or((0.0, 0.0), |i| (f64::from(i.w), f64::from(i.h)));
            out.push(text_prim(spec, r.x + (r.w - size.0) / 2.0, r.y + (r.h - size.1) / 2.0));
        }
        Shape::Step { at } => {
            out.push(fill(ellipse(&bounds(it, t)), s.color));
            let label = Style { bold: true, ..s.clone() };
            let spec = text_spec(&doc.step_label(it.id), &label, contrast(s.color));
            let size = t.text(&spec).map_or((0.0, 0.0), |i| (f64::from(i.w), f64::from(i.h)));
            out.push(text_prim(spec, at.0 - size.0 / 2.0, at.1 - size.1 / 2.0));
        }
        Shape::Highlighter { points } => out.push(Prim::Path {
            cmds: smooth(points),
            fill: None,
            stroke: Some(s.color),
            width: s.width * 4.0,
            multiply: true,
        }),
        Shape::Pen { points } => out.push(stroke(smooth(points), s.color, s.width)),
        Shape::Redact { r, style: RedactStyle::Fill } => {
            // 반투명한 색을 골랐어도 가림은 언제나 불투명하다.
            out.push(fill(rect_path(&grow(r)), [s.color[0], s.color[1], s.color[2], 255]));
        }
        Shape::Redact { r, style } => out.extend(patch(&grow(r), *style, s.width)),
    }
}

/// 걸친 픽셀까지 덮도록 바깥 정수로 넓힌다. 가장자리에 원본이 섞여 남지 않는다.
fn grow(r: &RectVm) -> RectVm {
    let (x, y) = (r.x.floor(), r.y.floor());
    RectVm::new(x, y, r.right().ceil() - x, r.bottom().ceil() - y)
}

pub fn compile(doc: &Doc, t: &dyn TextRenderer, patch: Patcher<'_>) -> Vec<Prim> {
    let mut out = Vec::new();
    for it in &doc.items {
        item(doc, it, t, patch, &mut out);
    }
    out
}

pub fn patch_image(base: &PixelImage, r: &RectVm, style: RedactStyle, strength: f64) -> PixelImage {
    let b = redact::block(strength, base.scale);
    match style {
        RedactStyle::Blur => redact::blurred(base, r, b),
        _ => redact::pixelated(base, r, b),
    }
}

/// 조각을 프레임으로 올려 두고 참조하는 명령을 만든다.
pub fn patch_prim(base: &PixelImage, r: &RectVm, style: RedactStyle, strength: f64) -> Option<(Prim, FrameHandle)> {
    let (x0, y0, ..) = redact::pixels(r, base);
    let p = patch_image(base, r, style, strength);
    if p.w == 0 || p.h == 0 {
        return None;
    }
    let rect = RectVm::new(x0.into(), y0.into(), p.w.into(), p.h.into());
    let h = frames::publish(p.w, p.h, p.rgba);
    Some((Prim::Patch { rect, image: h.get() }, h))
}

// ───────────────────────────── 픽셀로 굽기 ─────────────────────────────

fn premul(img: &[u8], w: u32, h: u32) -> Option<Pixmap> {
    let mut p = Pixmap::new(w, h)?;
    for (d, s) in p.data_mut().as_chunks_mut::<4>().0.iter_mut().zip(img.as_chunks::<4>().0) {
        let a = u32::from(s[3]);
        for k in 0..3 {
            d[k] = ((u32::from(s[k]) * a + 127) / 255) as u8;
        }
        d[3] = s[3];
    }
    Some(p)
}

fn path(cmds: &[PathCmd]) -> Option<tiny_skia::Path> {
    let mut b = PathBuilder::new();
    let f = |v: f64| v as f32;
    for c in cmds {
        match *c {
            PathCmd::M(x, y) => b.move_to(f(x), f(y)),
            PathCmd::L(x, y) => b.line_to(f(x), f(y)),
            PathCmd::C(a, b1, c, d, x, y) => b.cubic_to(f(a), f(b1), f(c), f(d), f(x), f(y)),
            PathCmd::Z => b.close(),
        }
    }
    b.finish()
}

fn paint(c: [u8; 4], multiply: bool) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c[0], c[1], c[2], c[3]);
    p.anti_alias = true;
    if multiply {
        p.blend_mode = BlendMode::Multiply;
    }
    p
}

/// 원본에 주석을 얹고 잘라 한 장으로 만든다. 가린 자리는 조각으로 덮어쓰므로 원본 픽셀이 남지 않는다.
pub fn render(base: &PixelImage, doc: &Doc, t: &dyn TextRenderer) -> PixelImage {
    let mut held = Vec::new();
    let prims = compile(doc, t, &mut |r, style, strength| {
        let (p, h) = patch_prim(base, r, style, strength)?;
        held.push(h);
        Some(p)
    });
    let mut out = base.clone();
    if !prims.is_empty()
        && let Some(mut pix) = premul(&base.rgba, base.w, base.h)
    {
        for p in &prims {
            draw(&mut pix, p, t);
        }
        for (d, s) in out.rgba.as_chunks_mut::<4>().0.iter_mut().zip(pix.pixels()) {
            let c = s.demultiply();
            d.copy_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
        }
    }
    match &doc.crop {
        Some(c) => {
            let (x0, y0, x1, y1) = redact::pixels(c, base);
            crate::image::crop(&out, x0.into(), y0.into(), i64::from(x1) - i64::from(x0), i64::from(y1) - i64::from(y0))
        }
        None => out,
    }
}

fn draw(pix: &mut Pixmap, p: &Prim, t: &dyn TextRenderer) {
    let id = Transform::identity();
    match p {
        Prim::Path { cmds, fill, stroke, width, multiply } => {
            if let ([PathCmd::M(x, y)], Some(c)) = (cmds.as_slice(), stroke) {
                // 점 하나만 찍은 펜
                let r = width / 2.0;
                if let Some(dot) = path(&ellipse(&RectVm::new(x - r, y - r, *width, *width))) {
                    pix.fill_path(&dot, &paint(*c, *multiply), FillRule::Winding, id, None);
                }
                return;
            }
            let Some(path) = path(cmds) else { return };
            if let Some(c) = fill {
                pix.fill_path(&path, &paint(*c, *multiply), FillRule::Winding, id, None);
            }
            if let Some(c) = stroke {
                let s = Stroke {
                    width: *width as f32,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                };
                pix.stroke_path(&path, &paint(*c, *multiply), &s, id, None);
            }
        }
        Prim::Text { x, y, text, font, size, bold, color } => {
            let spec = TextSpec { text: text.clone(), font: font.clone(), size: *size, bold: *bold, color: *color };
            if let Some(i) = t.text(&spec)
                && let Some(src) = premul(&i.rgba, i.w, i.h)
            {
                pix.draw_pixmap(x.round() as i32, y.round() as i32, src.as_ref(), &PixmapPaint::default(), id, None);
            }
        }
        Prim::Patch { rect, image } => {
            let Some(f) = frames::get(image.id) else { return };
            // 섞지 않고 그대로 바꿔 쓴다: 반투명한 조각 아래로 원본이 비치면 안 된다.
            let Some(src) = premul(&f.rgba, f.w, f.h) else { return };
            let (x0, y0) = (rect.x as usize, rect.y as usize);
            let (stride, row) = (pix.width() as usize * 4, f.w as usize * 4);
            for (j, line) in src.data().chunks_exact(row).enumerate() {
                let at = (y0 + j) * stride + x0 * 4;
                pix.data_mut()[at..at + row].copy_from_slice(line);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 글자마다 `size/2` × `size` 상자를 그리는 가짜.
    pub struct Boxes;
    impl TextRenderer for Boxes {
        fn text(&self, s: &TextSpec) -> Option<std::sync::Arc<PixelImage>> {
            let n = s.text.chars().count().max(1) as f64;
            Some(std::sync::Arc::new(PixelImage::filled(
                (n * s.size / 2.0).ceil() as u32,
                s.size.ceil() as u32,
                1.0,
                s.color,
            )))
        }
    }

    const WHITE: [u8; 4] = [255; 4];
    const RED: [u8; 4] = [255, 0, 0, 255];

    fn base() -> PixelImage {
        PixelImage::filled(200, 150, 2.0, WHITE)
    }

    fn one(shape: Shape, style: Style) -> PixelImage {
        let mut d = Doc::default();
        d.add(shape, style);
        render(&base(), &d, &Boxes)
    }

    fn red(width: f64) -> Style {
        Style { color: RED, width, ..Default::default() }
    }

    #[test]
    fn fr_cap_030_every_tool_leaves_its_mark() {
        let r = RectVm::new(20.0, 20.0, 100.0, 60.0);
        let i = one(Shape::Line { a: (10.0, 50.0), b: (190.0, 50.0) }, red(6.0));
        assert_eq!((i.get(100, 50), i.get(100, 60)), (RED, WHITE));
        let i = one(Shape::Arrow { a: (10.0, 50.0), b: (150.0, 50.0) }, red(6.0));
        assert_eq!(i.get(130, 45), RED, "화살촉은 선보다 넓다");
        assert_eq!((i.get(60, 42), i.get(155, 50)), (WHITE, WHITE));
        let i = one(Shape::Rect { r }, red(4.0));
        assert_eq!((i.get(20, 50), i.get(70, 50)), (RED, WHITE));
        let i = one(Shape::Rect { r }, Style { fill: true, ..red(4.0) });
        assert_ne!(i.get(70, 50), WHITE);
        let i = one(Shape::Ellipse { r }, red(4.0));
        assert_eq!((i.get(20, 50), i.get(22, 22)), (RED, WHITE));
        let i = one(Shape::Text { at: (30.0, 30.0), text: "가나".into() }, red(20.0));
        assert_eq!((i.get(35, 35), i.get(55, 35)), (RED, WHITE));
        let i = one(Shape::Text { at: (30.0, 30.0), text: "가나".into() }, Style { fill: true, ..red(20.0) });
        assert_eq!((i.get(27, 28), i.get(35, 35)), (RED, WHITE), "배경을 채우면 글자는 대비색");
        let i = one(Shape::Bubble { r, tail: (70.0, 140.0), text: "말".into() }, red(12.0));
        assert_eq!((i.get(25, 25), i.get(70, 100), i.get(70, 50)), (RED, RED, WHITE));
        let i = one(Shape::Step { at: (50.0, 50.0) }, red(20.0));
        assert_eq!((i.get(50, 36), i.get(50, 50)), (RED, WHITE));
        let i = one(Shape::Pen { points: vec![(10.0, 10.0), (50.0, 50.0), (90.0, 10.0)] }, red(5.0));
        assert_eq!(i.get(50, 50), RED);
        let i = one(Shape::Pen { points: vec![(10.0, 10.0)] }, red(8.0));
        assert_eq!(i.get(10, 10), RED, "점 하나도 보인다");
    }

    #[test]
    fn highlighter_keeps_dark_text_readable() {
        let mut b = base();
        for x in 0..200 {
            b.set(x, 50, [0, 0, 0, 255]);
        }
        let mut d = Doc::default();
        d.add(
            Shape::Highlighter { points: vec![(10.0, 50.0), (190.0, 50.0)] },
            Style { color: [255, 230, 0, 255], width: 5.0, ..Default::default() },
        );
        let i = render(&b, &d, &Boxes);
        assert_eq!((i.get(100, 50), i.get(100, 55)), ([0, 0, 0, 255], [255, 230, 0, 255]));
    }

    #[test]
    fn fr_cap_036_export_has_no_original_pixels() {
        // 가린 곳만 다른 두 원본을 내보내면 결과가 완전히 같아야 한다.
        let mut a = PixelImage::filled(120, 80, 2.0, [250, 250, 250, 255]);
        let mut b = a.clone();
        for i in 0..12u32 {
            // 같은 칸(12 px) 안에서 자리만 다르다.
            a.set(24 + i, 24 + i, [0, 0, 0, 255]);
            b.set(35 - i, 24 + i, [0, 0, 0, 255]);
        }
        for style in [RedactStyle::Fill, RedactStyle::Pixelate, RedactStyle::Blur] {
            let mut d = Doc::default();
            d.add(
                Shape::Redact { r: RectVm::new(24.0, 24.0, 48.0, 24.0), style },
                Style { color: [0, 0, 0, 10], width: 1.0, ..Default::default() },
            );
            let (x, y) = (render(&a, &d, &Boxes), render(&b, &d, &Boxes));
            assert_eq!(x, y, "{style:?}");
            assert_ne!(x.get(30, 24), a.get(30, 24), "글자 옆 빈 곳도 바뀐다");
        }
        // 소수 좌표의 가장자리에도 원본이 섞이지 않는다.
        let mut d = Doc::default();
        d.add(Shape::Redact { r: RectVm::new(23.6, 23.4, 12.6, 13.0), style: RedactStyle::Fill }, red(1.0));
        assert_eq!(render(&a, &d, &Boxes), render(&b, &d, &Boxes));
    }

    #[test]
    fn fr_cap_038_crop_applies_only_on_export() {
        let mut b = base();
        b.set(60, 40, RED);
        let mut d = Doc::default();
        d.crop = Some(RectVm::new(50.0, 30.0, 40.0, 20.0));
        let i = render(&b, &d, &Boxes);
        assert_eq!((i.w, i.h, i.get(10, 10)), (40, 20, RED));
        assert_eq!((b.w, b.h), (200, 150));
    }

    #[test]
    fn untouched_image_is_exported_bit_for_bit() {
        let mut b = base();
        b.set(3, 3, [13, 77, 201, 3]);
        assert_eq!(render(&b, &Doc::default(), &Boxes), b);
    }
}
