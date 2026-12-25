//! 스크롤 캡처 이어 붙이기 (FR-CAP-007).
//!
//! 두 프레임의 줄을 견주어 얼마나 밀렸는지 찾는다. 두 프레임에서 같은 자리에 그대로 있는 위·아래 줄은
//! 고정 머리글·바닥글로 보고 견줄 때와 붙일 때 뺀다. 확신할 수 없으면 붙이지 않고 멈춘다.

use x_pal::PixelImage;

/// 결과 높이 상한 (픽셀).
pub const MAX_HEIGHT: u32 = 32_000;
/// 겹쳐야 하는 최소 줄 수.
const MIN_OVERLAP: usize = 24;
/// 한 줄을 요약하는 표본 수.
const SAMPLES: usize = 96;
/// 같은 줄로 보는 평균 차이.
const SAME: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// 새로 붙인 줄 수.
    Added(u32),
    /// 화면이 움직이지 않았다(끝에 닿음).
    Still,
    /// 겹치는 곳을 찾지 못했다.
    Lost,
    /// 높이 상한에 닿았다.
    Full,
}

type Row = [u8; SAMPLES];

fn rows(img: &PixelImage) -> Vec<Row> {
    let w = img.w as usize;
    // 오른쪽 끝의 스크롤 막대는 견주지 않는다.
    let (x0, x1) = (w * 2 / 100, (w * 95 / 100).max(w * 2 / 100 + 1));
    img.rgba
        .chunks_exact(w * 4)
        .map(|line| {
            let mut r = [0u8; SAMPLES];
            for (i, v) in r.iter_mut().enumerate() {
                let x = (x0 + (x1 - x0) * i / SAMPLES).min(w - 1);
                let p = &line[x * 4..x * 4 + 3];
                *v = ((u32::from(p[0]) * 77 + u32::from(p[1]) * 151 + u32::from(p[2]) * 28) >> 8) as u8;
            }
            r
        })
        .collect()
}

fn diff(a: &Row, b: &Row) -> f64 {
    a.iter().zip(b).map(|(x, y)| f64::from(x.abs_diff(*y))).sum::<f64>() / SAMPLES as f64
}

/// 무늬가 있는 줄인가. 빈 줄은 어디에나 맞으므로 근거로 삼지 않는다.
fn busy(r: &Row) -> bool {
    let (lo, hi) = r.iter().fold((255u8, 0u8), |(l, h), v| (l.min(*v), h.max(*v)));
    hi - lo > 8
}

#[derive(Debug)]
pub struct Stitcher {
    /// 머리글과 지금까지 이어 붙인 본문 (바닥글 제외).
    canvas: Vec<u8>,
    w: u32,
    h: u32,
    scale: f32,
    last: PixelImage,
    last_rows: Vec<Row>,
    header: usize,
    footer: usize,
    started: bool,
}

impl Stitcher {
    pub fn new(first: PixelImage) -> Self {
        Self {
            canvas: Vec::new(),
            w: first.w,
            h: first.h,
            scale: first.scale,
            last_rows: rows(&first),
            last: first,
            header: 0,
            footer: 0,
            started: false,
        }
    }

    pub fn height(&self) -> u32 {
        if self.started { (self.canvas.len() / (self.w as usize * 4) + self.footer) as u32 } else { self.h }
    }

    pub fn push(&mut self, next: PixelImage) -> Step {
        if (next.w, next.h) != (self.w, self.h) {
            return Step::Lost;
        }
        let new = rows(&next);
        let n = new.len();
        let same = |i: usize| diff(&self.last_rows[i], &new[i]) < SAME;
        if (0..n).all(same) {
            return Step::Still;
        }
        // 처음 움직였을 때 고정된 위·아래를 정한다.
        let (mut header, mut footer) = (self.header, self.footer);
        if !self.started {
            header = (0..n).take_while(|&i| same(i)).count();
            footer = (0..n).rev().take_while(|&i| same(i)).count();
            // 본문의 빈 여백까지 머리글로 삼지 않는다.
            while header > 0 && !busy(&new[header - 1]) {
                header -= 1;
            }
            while footer > 0 && !busy(&new[n - footer]) {
                footer -= 1;
            }
            if n - header - footer < MIN_OVERLAP * 2 {
                (header, footer) = (0, 0);
            }
        }
        let body = n - header - footer;
        let (old, fresh) = (&self.last_rows[header..n - footer], &new[header..n - footer]);
        let mut best: Option<(usize, f64)> = None;
        for d in 1..=body.saturating_sub(MIN_OVERLAP) {
            let len = body - d;
            // 표본 줄로 먼저 거른다.
            if (0..8).any(|k| diff(&old[d + len * k / 8], &fresh[len * k / 8]) > SAME * 8.0) {
                continue;
            }
            let evidence = (0..len).filter(|&i| busy(&fresh[i])).count();
            if evidence < 6 {
                continue;
            }
            let score = (0..len).map(|i| diff(&old[d + i], &fresh[i])).sum::<f64>() / len as f64;
            if score < SAME && best.is_none_or(|(_, s)| score + 0.05 < s) {
                best = Some((d, score));
            }
        }
        let Some((d, _)) = best else { return Step::Lost };
        let stride = self.w as usize * 4;
        if !self.started {
            self.started = true;
            (self.header, self.footer) = (header, footer);
            self.canvas = self.last.rgba[..(n - footer) * stride].to_vec();
        }
        let room = (MAX_HEIGHT as usize).saturating_sub(self.canvas.len() / stride + footer);
        let take = d.min(room);
        let from = (n - footer - d) * stride;
        self.canvas.extend_from_slice(&next.rgba[from..from + take * stride]);
        self.last = next;
        self.last_rows = new;
        if take < d { Step::Full } else { Step::Added(d as u32) }
    }

    pub fn finish(self) -> PixelImage {
        if !self.started {
            return self.last;
        }
        let stride = self.w as usize * 4;
        let mut rgba = self.canvas;
        rgba.extend_from_slice(&self.last.rgba[(self.h as usize - self.footer) * stride..]);
        PixelImage { w: self.w, h: (rgba.len() / stride) as u32, scale: self.scale, rgba }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// 줄마다 다른 글자 모양 무늬가 있는 긴 문서.
    fn page(h: u32) -> PixelImage {
        let mut p = PixelImage::filled(200, h, 2.0, [255, 255, 255, 255]);
        for y in 0..h {
            // 20줄마다 6줄은 빈 줄이다.
            if y % 20 >= 14 {
                continue;
            }
            for x in 10..180 {
                let v = (u64::from(y / 2 + 1).wrapping_mul(0x9E37_79B9) ^ u64::from(x / 5).wrapping_mul(0x85EB_CA6B))
                    .wrapping_mul(0xC2B2_AE35);
                if (v >> 17) & 3 == 0 {
                    p.set(x, y, [20, 20, 20, 255]);
                }
            }
        }
        p
    }

    fn view(p: &PixelImage, top: u32, h: u32, header: u32, footer: u32) -> PixelImage {
        let mut v = crate::image::crop(p, 0, top.into(), p.w.into(), h.into());
        for y in (0..header).chain(h - footer..h) {
            for x in 0..v.w {
                v.set(x, y, if (x / 7 + y / 3) % 2 == 0 { [0, 0, 180, 255] } else { [240, 240, 240, 255] });
            }
        }
        // 움직이는 스크롤 막대
        for y in 0..20 {
            v.set(197, (top / 10 + y).min(h - 1), [128, 128, 128, 255]);
        }
        v
    }

    #[test]
    fn fr_cap_007_stitches_to_the_original() {
        let p = page(1500);
        let mut s = Stitcher::new(view(&p, 0, 400, 0, 0));
        let mut top = 0;
        for d in [150u32, 200, 90, 260, 300, 100] {
            top += d;
            assert_eq!(s.push(view(&p, top, 400, 0, 0)), Step::Added(d));
        }
        assert_eq!(s.push(view(&p, top, 400, 0, 0)), Step::Still);
        let out = s.finish();
        assert_eq!(out.h, top + 400);
        for y in 0..out.h {
            for x in 0..190 {
                assert_eq!(out.get(x, y), p.get(x, y), "({x},{y})");
            }
        }
    }

    #[test]
    fn fr_cap_007_fixed_header_and_footer_appear_once() {
        let p = page(1200);
        let mut s = Stitcher::new(view(&p, 0, 400, 40, 30));
        for top in [150, 300, 450] {
            assert_eq!(s.push(view(&p, top, 400, 40, 30)), Step::Added(150));
        }
        let out = s.finish();
        assert_eq!(out.h, 850);
        let blue = |y: u32| (0..190).filter(|&x| out.get(x, y) == [0, 0, 180, 255]).count() > 50;
        assert_eq!((0..850).filter(|&y| blue(y)).count(), 70, "머리글과 바닥글은 한 번씩만");
        assert_eq!(out.get(50, 500), p.get(50, 500));
    }

    #[test]
    fn fr_cap_007_unrelated_frame_stops_without_garbage() {
        let p = page(1500);
        let mut s = Stitcher::new(view(&p, 0, 400, 0, 0));
        assert_eq!(s.push(view(&p, 200, 400, 0, 0)), Step::Added(200));
        assert_eq!(s.push(view(&p, 900, 400, 0, 0)), Step::Lost, "겹치지 않으면 붙이지 않는다");
        assert_eq!(s.push(PixelImage::filled(200, 400, 2.0, [255; 4])), Step::Lost, "빈 화면은 근거가 없다");
        assert_eq!(s.finish().h, 600, "거기까지의 결과는 남는다");
    }

    #[test]
    fn fr_cap_007_height_is_capped() {
        let p = page(34_000);
        let mut s = Stitcher::new(view(&p, 0, 800, 0, 0));
        let mut top = 0;
        loop {
            top += 700;
            match s.push(view(&p, top, 800, 0, 0)) {
                Step::Added(_) => {}
                e => {
                    assert_eq!(e, Step::Full);
                    break;
                }
            }
        }
        assert_eq!(s.finish().h, MAX_HEIGHT);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(24))]
        #[test]
        fn fr_cap_007_any_scroll_amounts(ds in proptest::collection::vec(1u32..250, 1..5)) {
            let p = page(1500);
            let mut s = Stitcher::new(view(&p, 0, 300, 0, 0));
            let mut top = 0;
            for d in ds {
                top += d;
                prop_assert_eq!(s.push(view(&p, top, 300, 0, 0)), Step::Added(d));
            }
            let out = s.finish();
            prop_assert_eq!(out.h, top + 300);
            prop_assert!((0..out.h).all(|y| out.get(60, y) == p.get(60, y)));
        }
    }
}
