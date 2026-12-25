//! 캡처 화면의 픽셀 처리: BGRA 변환, 크기 맞추기, 녹화에 그리는 웹캠·물결·키 표기. OS를 부르지 않는다.

use std::collections::VecDeque;

use x_pal::{PixelImage, Rect, RectF, VideoCodec, WebcamShape, WebcamSpec};

/// 물결이 퍼지는 시간과 키 표기가 남는 시간.
const RIPPLE_S: f64 = 0.5;
const KEYS_S: f64 = 1.5;
const RIPPLE_BGR: [u8; 3] = [0, 191, 255];

/// 위 줄부터 담은 BGRA. 녹화 화면은 알파를 쓰지 않는다.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Frame {
    pub fn new(w: u32, h: u32) -> Self {
        Self { w, h, px: vec![0; w as usize * h as usize * 4] }
    }

    /// 줄마다 여백이 있는 원본에서 `crop`만 꺼낸다. 원본을 벗어난 부분은 잘린다.
    pub fn from_rows(src: &[u8], stride: usize, w: u32, h: u32, crop: Option<Rect>) -> Option<Self> {
        let c = crop.unwrap_or(Rect::new(0, 0, w as i32, h as i32));
        let (x0, y0) = (c.x.clamp(0, w as i32) as usize, c.y.clamp(0, h as i32) as usize);
        let x1 = c.x.saturating_add(c.w).clamp(0, w as i32) as usize;
        let y1 = c.y.saturating_add(c.h).clamp(0, h as i32) as usize;
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let mut px = Vec::with_capacity((x1 - x0) * (y1 - y0) * 4);
        for y in y0..y1 {
            px.extend_from_slice(src.get(y * stride + x0 * 4..y * stride + x1 * 4)?);
        }
        Some(Self { w: (x1 - x0) as u32, h: (y1 - y0) as u32, px })
    }

    /// 알파가 곱해진 BGRA → 곱하지 않은 RGBA.
    pub fn into_image(self, scale: f32) -> PixelImage {
        let mut px = self.px;
        for p in px.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            let a = u32::from(p[3]);
            if a != 0 && a != 255 {
                for c in &mut p[..3] {
                    *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        PixelImage { w: self.w, h: self.h, scale, rgba: px }
    }

    fn blend(&mut self, x: i64, y: i64, bgr: [u8; 3], a: f64) {
        if x < 0 || y < 0 || x >= i64::from(self.w) || y >= i64::from(self.h) || a <= 0.0 {
            return;
        }
        let i = (y as usize * self.w as usize + x as usize) * 4;
        let a = a.min(1.0);
        for (d, s) in self.px[i..i + 3].iter_mut().zip(bgr) {
            *d = (f64::from(*d) + (f64::from(s) - f64::from(*d)) * a).round() as u8;
        }
    }

    /// `(x, y, r)` 원의 둘레를 두께 `width`로 그린다.
    fn ring(&mut self, x: f64, y: f64, r: f64, width: f64, bgr: [u8; 3], alpha: f64) {
        let o = r + width / 2.0 + 1.0;
        for py in (y - o).floor() as i64..=(y + o).ceil() as i64 {
            for px in (x - o).floor() as i64..=(x + o).ceil() as i64 {
                let d = (px as f64 + 0.5 - x).hypot(py as f64 + 0.5 - y);
                self.blend(px, py, bgr, ((width / 2.0 + 0.5) - (d - r).abs()).clamp(0.0, 1.0) * alpha);
            }
        }
    }
}

/// 둥근 사각형이 이 픽셀을 덮는 정도 (0–1).
fn cover(r: RectF, corner: f64, x: i64, y: i64) -> f64 {
    let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    let qx = (x as f64 + 0.5 - cx).abs() - r.w / 2.0 + corner;
    let qy = (y as f64 + 0.5 - cy).abs() - r.h / 2.0 + corner;
    let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - corner;
    (0.5 - d).clamp(0.0, 1.0)
}

fn span(from: f64, len: f64) -> std::ops::Range<i64> {
    from.floor() as i64..(from + len).ceil() as i64
}

/// 인코더가 받는 크기: 긴 변을 줄이고 짝수로 맞춘다. HEVC는 8K까지.
pub fn fit_size(w: f64, h: f64, codec: VideoCodec) -> (u32, u32) {
    let max = if codec == VideoCodec::H264 { 4096.0 } else { 8192.0 };
    let k = (max / w.max(h)).min(1.0);
    let even = |v: f64| (((v * k / 2.0).round() as u32) * 2).max(2);
    (even(w), even(h))
}

/// 비율을 지켜 `w`×`h` 안에 놓는다. 남는 곳은 검은색이다(녹화 중 창 크기가 바뀔 때).
pub fn fit_into(src: Frame, w: u32, h: u32) -> Frame {
    if (src.w, src.h) == (w, h) || src.w == 0 || src.h == 0 {
        return src;
    }
    let k = (f64::from(w) / f64::from(src.w)).min(f64::from(h) / f64::from(src.h));
    // 비율이 거의 같으면(짝수 맞춤) 띠를 만들지 않는다.
    let side = |s: u32, max: u32| {
        let v = (f64::from(s) * k).round() as u32;
        if max - v.min(max) <= 2 { max } else { v.max(1) }
    };
    let (dw, dh) = (side(src.w, w), side(src.h, h));
    let img = resize(&src.px, src.w, src.h, dw, dh);
    if (dw, dh) == (w, h) {
        return Frame { w, h, px: img };
    }
    let mut out = Frame::new(w, h);
    let (ox, oy) = (((w - dw) / 2) as usize, ((h - dh) / 2) as usize);
    for y in 0..dh as usize {
        let row = dw as usize * 4;
        let at = ((oy + y) * w as usize + ox) * 4;
        out.px[at..at + row].copy_from_slice(&img[y * row..][..row]);
    }
    out
}

/// 네 바이트 픽셀의 크기 바꾸기. 줄일 때는 덮는 픽셀의 평균, 늘릴 때는 가장 가까운 픽셀이다.
pub fn resize(px: &[u8], w: u32, h: u32, dw: u32, dh: u32) -> Vec<u8> {
    let steps = |s: u32, d: u32| -> Vec<(usize, usize)> {
        (0..u64::from(d))
            .map(|i| {
                let a = i * u64::from(s) / u64::from(d);
                let b = ((i + 1) * u64::from(s) / u64::from(d)).max(a + 1);
                (a as usize, b as usize)
            })
            .collect()
    };
    let (xs, ys) = (steps(w, dw), steps(h, dh));
    let row = w as usize * 4;
    let mut out = Vec::with_capacity(dw as usize * dh as usize * 4);
    for (y0, y1) in ys {
        for &(x0, x1) in &xs {
            let mut sum = [0u32; 4];
            for y in y0..y1 {
                for p in px[y * row + x0 * 4..y * row + x1 * 4].as_chunks::<4>().0 {
                    sum.iter_mut().zip(p).for_each(|(s, v)| *s += u32::from(*v));
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            out.extend(sum.map(|s| ((s + n / 2) / n) as u8));
        }
    }
    out
}

/// 화면에 잠깐 그리는 것. 좌표는 0–1 비율이다.
#[derive(Debug, Default)]
pub struct Effects {
    ripples: Vec<(f64, f64, f64)>,
    keys: VecDeque<(f64, String)>,
    label: Option<(String, PixelImage)>,
}

impl Effects {
    pub fn click(&mut self, t: f64, x: f64, y: f64) {
        if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
            self.ripples.push((t, x, y));
        }
    }
    pub fn key(&mut self, t: f64, k: String) {
        // 이어 누른 키는 한 줄에 여섯 개까지 보인다.
        self.keys.push_back((t, k));
        while self.keys.len() > 6 {
            self.keys.pop_front();
        }
    }
    pub fn expire(&mut self, t: f64) {
        self.ripples.retain(|r| t - r.0 < RIPPLE_S);
        if self.keys.back().is_some_and(|k| t - k.0 >= KEYS_S) {
            self.keys.clear();
            self.label = None;
        }
    }
    pub fn live(&self) -> bool {
        !self.ripples.is_empty() || !self.keys.is_empty()
    }

    /// `text`는 (글자, 크기)를 흰 글자 이미지로 만든다. 같은 표기는 다시 만들지 않는다.
    pub fn draw(&mut self, f: &mut Frame, t: f64, text: impl FnOnce(&str, f64) -> Option<PixelImage>) {
        let (w, h) = (f64::from(f.w), f64::from(f.h));
        let unit = w.min(h);
        for (t0, x, y) in &self.ripples {
            let k = ((t - t0) / RIPPLE_S).clamp(0.0, 1.0);
            f.ring(x * w, y * h, unit * (0.008 + 0.022 * k), unit * 0.004, RIPPLE_BGR, 1.0 - k);
        }
        if self.keys.is_empty() {
            return;
        }
        let label = self.keys.iter().map(|k| k.1.as_str()).collect::<Vec<_>>().join("  ");
        if self.label.as_ref().is_none_or(|(l, _)| *l != label) {
            self.label = text(&label, (unit * 0.045).max(14.0)).map(|i| (label, i));
        }
        let Some((_, img)) = &self.label else { return };
        let (tw, th) = (f64::from(img.w), f64::from(img.h));
        let pad = th * 0.4;
        let (bw, bh) = (tw + 2.0 * pad, th + pad);
        let b = RectF::new((w - bw) / 2.0, h - h * 0.06 - bh, bw, bh);
        for y in span(b.y, b.h) {
            for x in span(b.x, b.w) {
                f.blend(x, y, [0; 3], cover(b, bh * 0.25, x, y) * 0.65);
            }
        }
        let (ox, oy) = ((b.x + pad).round() as i64, (b.y + pad / 2.0).round() as i64);
        for (i, p) in img.rgba.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (i % img.w as usize, i / img.w as usize);
            f.blend(ox + x as i64, oy + y as i64, [p[2], p[1], p[0]], f64::from(p[3]) / 255.0);
        }
    }
}

/// 웹캠 화면을 원이나 둥근 사각형으로 얹는다. 짧은 변을 꽉 채우고 넘치는 부분은 자른다.
pub fn draw_webcam(f: &mut Frame, s: &WebcamSpec, cam: &Frame) {
    if cam.w == 0 || cam.h == 0 {
        return;
    }
    let (w, h) = (f64::from(f.w), f64::from(f.h));
    let side = s.size * w.min(h);
    let pad = 0.02 * w.min(h);
    // 가장자리를 넘지 않게 당긴다.
    let x = (s.cx * w - side / 2.0).clamp(pad, (w - side - pad).max(pad));
    let y = (s.cy * h - side / 2.0).clamp(pad, (h - side - pad).max(pad));
    let r = RectF::new(x, y, side, side);
    let corner = if s.shape == WebcamShape::Circle { side / 2.0 } else { side * 0.12 };
    let (iw, ih) = (f64::from(cam.w), f64::from(cam.h));
    let k = iw.min(ih) / side;
    for py in span(r.y, r.h) {
        for px in span(r.x, r.w) {
            let a = cover(r, corner, px, py);
            if a <= 0.0 {
                continue;
            }
            let mut u = px as f64 + 0.5 - (r.x + side / 2.0);
            if s.mirror {
                u = -u;
            }
            let v = py as f64 + 0.5 - (r.y + side / 2.0);
            let cx = (iw / 2.0 + u * k).clamp(0.0, iw - 1.0) as usize;
            let cy = (ih / 2.0 + v * k).clamp(0.0, ih - 1.0) as usize;
            let i = (cy * cam.w as usize + cx) * 4;
            f.blend(px, py, [cam.px[i], cam.px[i + 1], cam.px[i + 2]], a);
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn solid(w: u32, h: u32, c: [u8; 4]) -> Frame {
        Frame { w, h, px: c.repeat((w * h) as usize) }
    }
    fn at(f: &Frame, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * f.w + x) * 4) as usize;
        [f.px[i], f.px[i + 1], f.px[i + 2]]
    }

    #[test]
    fn fr_cap_001_region_is_cut_from_padded_rows() {
        // 2×2, 줄마다 4바이트 여백.
        let src = [1, 1, 1, 255, 2, 2, 2, 255, 0, 0, 0, 0, 3, 3, 3, 255, 4, 4, 4, 255, 0, 0, 0, 0];
        let f = Frame::from_rows(&src, 12, 2, 2, Some(Rect::new(1, 0, 9, 2))).unwrap();
        assert_eq!((f.w, f.h), (1, 2));
        assert_eq!((at(&f, 0, 0), at(&f, 0, 1)), ([2; 3], [4; 3]));
        assert!(Frame::from_rows(&src, 12, 2, 2, Some(Rect::new(5, 0, 1, 1))).is_none());
    }

    #[test]
    fn premultiplied_bgra_becomes_straight_rgba() {
        let i = Frame { w: 2, h: 1, px: vec![10, 20, 64, 128, 1, 2, 3, 255] }.into_image(1.5);
        assert_eq!(i.get(0, 0), [128, 40, 20, 128]);
        assert_eq!((i.get(1, 0), i.scale), ([3, 2, 1, 255], 1.5));
    }

    #[test]
    fn resized_window_keeps_its_shape() {
        let f = fit_into(solid(100, 100, [9, 9, 9, 255]), 200, 100);
        assert_eq!((at(&f, 20, 50), at(&f, 100, 50)), ([0; 3], [9; 3]));
        // 짝수로 맞추느라 생긴 한 픽셀 차이에는 띠를 넣지 않는다.
        let f = fit_into(solid(101, 101, [9, 9, 9, 255]), 100, 102);
        assert!(f.px.as_chunks::<4>().0.iter().all(|p| p[0] == 9));
    }

    #[test]
    fn fr_cap_059_webcam_is_masked_and_mirrored() {
        let mut cam = solid(40, 20, [200, 0, 0, 255]);
        for y in 0..20 {
            for x in 20..40 {
                cam.px[(y * 40 + x) * 4..][..3].copy_from_slice(&[0, 0, 200]);
            }
        }
        let s = WebcamSpec { shape: WebcamShape::Circle, cx: 0.5, cy: 0.5, size: 0.5, mirror: true };
        let mut f = solid(100, 100, [0, 0, 0, 255]);
        draw_webcam(&mut f, &s, &cam);
        assert_eq!((at(&f, 40, 50), at(&f, 60, 50)), ([0, 0, 200], [200, 0, 0]), "좌우가 바뀐다");
        assert_eq!(at(&f, 27, 27), [0; 3], "원 밖은 그대로");
        // 구석에 두어도 화면 밖으로 나가지 않는다.
        let mut f = solid(100, 100, [0, 0, 0, 255]);
        draw_webcam(&mut f, &WebcamSpec { cx: 1.0, cy: 1.0, mirror: false, ..s }, &cam);
        assert_ne!(at(&f, 73, 73), [0; 3]);
        assert_eq!(at(&f, 99, 73), [0; 3]);
    }

    #[test]
    fn fr_cap_060_ripples_and_keys_are_drawn_then_expire() {
        let mut fx = Effects::default();
        fx.click(1.0, 0.5, 0.5);
        fx.click(1.0, 1.5, 0.5);
        fx.key(1.0, "Ctrl+C".into());
        let label = |s: &str, size: f64| {
            assert_eq!((s, size), ("Ctrl+C", 14.0));
            Some(PixelImage::filled(20, 10, 1.0, [255; 4]))
        };
        let mut f = solid(200, 200, [0, 0, 0, 255]);
        fx.draw(&mut f, 1.0, label);
        assert!(at(&f, 100, 98)[2] > 0 || at(&f, 101, 98)[2] > 0, "물결");
        assert_eq!(at(&f, 100, 181), [255; 3], "글자");
        fx.expire(1.6);
        assert!(fx.live(), "키는 더 오래 남는다");
        fx.expire(2.6);
        assert!(!fx.live());
        let mut g = solid(200, 200, [0, 0, 0, 255]);
        fx.draw(&mut g, 2.6, |_, _| panic!("그릴 것이 없다"));
        assert_eq!(g, solid(200, 200, [0, 0, 0, 255]));
    }

    proptest! {
        #[test]
        fn fr_cap_051_sizes_are_even_capped_and_keep_ratio(w in 2.0f64..20_000.0, h in 2.0f64..20_000.0) {
            for (c, max) in [(VideoCodec::H264, 4096), (VideoCodec::Hevc, 8192)] {
                let (a, b) = fit_size(w, h, c);
                prop_assert!(a % 2 == 0 && b % 2 == 0 && a <= max && b <= max && a >= 2 && b >= 2);
                if a > 100 && b > 100 {
                    prop_assert!((f64::from(a) / f64::from(b) / (w / h) - 1.0).abs() < 0.03);
                }
            }
        }

        #[test]
        fn resize_fills_every_pixel(w in 1u32..12, h in 1u32..12, dw in 1u32..20, dh in 1u32..20, v in any::<u8>()) {
            let out = resize(&solid(w, h, [v; 4]).px, w, h, dw, dh);
            prop_assert_eq!(out, vec![v; (dw * dh * 4) as usize]);
        }

        #[test]
        fn fit_into_always_gives_the_encoder_size(w in 1u32..60, h in 1u32..60, dw in 1u32..60, dh in 1u32..60) {
            let f = fit_into(solid(w, h, [7; 4]), dw, dh);
            prop_assert_eq!((f.w, f.h, f.px.len()), (dw, dh, (dw * dh * 4) as usize));
        }
    }
}
