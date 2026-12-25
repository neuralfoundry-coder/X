//! 민감 정보 찾기와 가리기 (FR-CAP-036, 084, 086). 검사는 기기 안에서만 한다.

use regex::Regex;
use x_pal::{OcrLine, PixelImage, RectF};
use x_viewmodel::capture::RectVm;

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    /// `email`, `card`, `phone`, `api-key`, `custom`.
    pub kind: String,
    pub rect: RectVm,
}

#[derive(Debug)]
pub struct Detector {
    rules: Vec<(String, Regex)>,
}

fn builtin(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "email" => r"[A-Za-z0-9._%+\-]+@[A-Za-z0-9\-]+(?:\.[A-Za-z0-9\-]+)*\.[A-Za-z]{2,}",
        "card" => r"\b\d(?:[ \-]?\d){12,18}\b",
        "phone" => {
            r"(?:\+\d{1,3}[ \-.]?\(?\d{1,4}\)?(?:[ \-.]?\d{2,4}){2,3}|\b0\d{1,2}[ \-.)]{0,2}\d{3,4}[ \-.]?\d{4}\b|\(\d{3}\) ?\d{3}[\-. ]\d{4}\b|\b1[568]\d{2}[ \-]\d{4}\b)"
        }
        "api-key" => {
            r"(?:\b(?:sk|pk|rk)[-_][A-Za-z0-9_\-]{16,}|\bAKIA[0-9A-Z]{16}\b|\bgh[pousr]_[A-Za-z0-9]{30,}|\bgithub_pat_[A-Za-z0-9_]{20,}|\bxox[abprs]-[A-Za-z0-9\-]{10,}|\bAIza[A-Za-z0-9_\-]{30,}|\beyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]+|\b[A-Za-z0-9_\-]{32,}\b)"
        }
        _ => return None,
    })
}

/// 카드 번호 검사 숫자.
fn luhn(s: &str) -> bool {
    let d: Vec<u32> = s.chars().filter_map(|c| c.to_digit(10)).collect();
    let sum: u32 =
        d.iter().rev().enumerate().map(|(i, v)| if i % 2 == 0 { *v } else { (v * 2) / 10 + (v * 2) % 10 }).sum();
    (13..=19).contains(&d.len()) && sum.is_multiple_of(10) && d.iter().any(|v| *v != 0)
}

impl Detector {
    /// 틀린 정규식은 빼고 그 목록을 돌려준다.
    pub fn new(patterns: &[String], custom: &[String]) -> (Self, Vec<String>) {
        let mut rules = Vec::new();
        let mut bad = Vec::new();
        for p in patterns {
            match builtin(p) {
                Some(r) => rules.push((p.clone(), Regex::new(r).expect("내장 패턴은 유효해야 한다"))),
                None => bad.push(p.clone()),
            }
        }
        for c in custom {
            match regex::RegexBuilder::new(c).size_limit(1 << 20).build() {
                Ok(r) => rules.push(("custom".into(), r)),
                Err(_) => bad.push(c.clone()),
            }
        }
        (Self { rules }, bad)
    }

    /// 한 줄에서 찾은 (종류, 바이트 범위). 앞 규칙과 겹치는 것은 뺀다.
    pub fn find(&self, text: &str) -> Vec<(String, std::ops::Range<usize>)> {
        let mut out: Vec<(String, std::ops::Range<usize>)> = Vec::new();
        for (kind, re) in &self.rules {
            for m in re.find_iter(text).filter(|m| !m.is_empty()) {
                let ok = match kind.as_str() {
                    "card" => luhn(m.as_str()),
                    // 접두어 없는 긴 문자열은 숫자와 글자가 섞여야 키로 본다.
                    "api-key" => {
                        m.as_str().chars().any(|c| c.is_ascii_digit()) && m.as_str().chars().any(char::is_alphabetic)
                    }
                    _ => true,
                };
                if ok && !out.iter().any(|(_, r)| r.start < m.end() && m.start() < r.end) {
                    out.push((kind.clone(), m.range()));
                }
            }
        }
        out
    }

    pub fn suggest(&self, lines: &[OcrLine]) -> Vec<Hit> {
        let mut out = Vec::new();
        for l in lines {
            for (kind, r) in self.find(&l.text) {
                let (a, b) = (l.text[..r.start].chars().count() as u32, l.text[..r.end].chars().count() as u32);
                let rect = l
                    .words
                    .iter()
                    .filter(|(s, e, _)| *s < b && a < *e)
                    .map(|(_, _, w)| rect(w))
                    .reduce(|x, y| x.union(&y))
                    // 낱말 위치를 모르면 줄 전체를 가린다. 덜 가리는 것보다 낫다.
                    .unwrap_or_else(|| rect(&l.rect));
                out.push(Hit { kind, rect: rect.inflate(3.0) });
            }
        }
        out
    }
}

fn rect(r: &RectF) -> RectVm {
    RectVm::new(r.x, r.y, r.w, r.h)
}

/// 이미지 픽셀 범위로 바꾼다. 걸친 픽셀은 모두 포함한다.
pub fn pixels(r: &RectVm, img: &PixelImage) -> (u32, u32, u32, u32) {
    let c = |v: f64, max: u32| v.clamp(0.0, max.into()) as u32;
    (c(r.x.floor(), img.w), c(r.y.floor(), img.h), c(r.right().ceil(), img.w), c(r.bottom().ceil(), img.h))
}

/// 모자이크 칸 크기. 작은 칸은 글자를 되짚을 수 있어 아래로 내려가지 않게 한다.
pub fn block(strength: f64, scale: f32) -> u32 {
    (strength.max(6.0) * f64::from(scale.max(1.0))).round() as u32
}

/// 영역을 칸 평균으로 바꾼 조각. 칸 안의 원본 정보는 평균 하나만 남는다.
pub fn pixelated(img: &PixelImage, r: &RectVm, block: u32) -> PixelImage {
    let (x0, y0, x1, y1) = pixels(r, img);
    let mut out = PixelImage::new(x1 - x0, y1 - y0, img.scale);
    let b = block.max(2);
    for by in (0..out.h).step_by(b as usize) {
        for bx in (0..out.w).step_by(b as usize) {
            let (ex, ey) = ((bx + b).min(out.w), (by + b).min(out.h));
            let (mut s, mut n) = ([0u64; 4], 0u64);
            for y in by..ey {
                for x in bx..ex {
                    for (t, v) in s.iter_mut().zip(img.get(x0 + x, y0 + y)) {
                        *t += u64::from(v);
                    }
                    n += 1;
                }
            }
            let c = s.map(|v| (v / n) as u8);
            for y in by..ey {
                for x in bx..ex {
                    out.set(x, y, c);
                }
            }
        }
    }
    out
}

/// 흐림. 먼저 칸 평균으로 정보를 버린 뒤 그 결과만 부드럽게 한다: 흐림을 되돌려도 칸 평균까지만 나온다.
pub fn blurred(img: &PixelImage, r: &RectVm, block: u32) -> PixelImage {
    let mut p = pixelated(img, r, block);
    for _ in 0..2 {
        box_blur(&mut p, (block / 2).max(1) as i64);
    }
    p
}

fn box_blur(p: &mut PixelImage, r: i64) {
    let (w, h) = (i64::from(p.w), i64::from(p.h));
    for horizontal in [true, false] {
        let src = p.clone();
        let (lines, len) = if horizontal { (h, w) } else { (w, h) };
        let at = |l: i64, i: i64| if horizontal { (i as u32, l as u32) } else { (l as u32, i as u32) };
        for l in 0..lines {
            let px = |i: i64| {
                let (x, y) = at(l, i.clamp(0, len - 1));
                src.get(x, y)
            };
            let mut sum = [0i64; 4];
            for i in -r..=r {
                for (s, v) in sum.iter_mut().zip(px(i)) {
                    *s += i64::from(v);
                }
            }
            for i in 0..len {
                let (x, y) = at(l, i);
                p.set(x, y, sum.map(|v| (v / (2 * r + 1)) as u8));
                for ((s, a), b) in sum.iter_mut().zip(px(i + r + 1)).zip(px(i - r)) {
                    *s += i64::from(a) - i64::from(b);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Detector {
        Detector::new(&["email", "card", "phone", "api-key"].map(String::from), &[]).0
    }

    #[test]
    fn fr_cap_084_finds_each_kind() {
        let d = all();
        let kinds = |t: &str| d.find(t).into_iter().map(|(k, r)| (k, t[r].to_string())).collect::<Vec<_>>();
        assert_eq!(kinds("문의: hong.gil@example.co.kr 로"), [("email".into(), "hong.gil@example.co.kr".to_string())]);
        assert_eq!(kinds("4111 1111 1111 1111"), [("card".into(), "4111 1111 1111 1111".to_string())]);
        assert!(kinds("4111 1111 1111 1112").is_empty(), "검사 숫자가 틀리면 카드가 아니다");
        for t in ["010-1234-5678", "02-123-4567", "+82 10-1234-5678", "(415) 555-2671", "01012345678"] {
            assert_eq!(kinds(t).first().map(|k| k.0.as_str()), Some("phone"), "{t}");
        }
        for t in ["sk-abcdefghijklmnop1234", "AKIAIOSFODNN7EXAMPLE", "9f86d081884c7d659a2feaa0c55ad015"] {
            assert_eq!(kinds(t).first().map(|k| k.0.as_str()), Some("api-key"), "{t}");
        }
        assert!(kinds("2026-03-04 640 × 360 총 1,234,567원").is_empty());
    }

    #[test]
    fn fr_cap_084_suggestion_covers_only_matching_words() {
        let w = |s, e, x: f64| (s, e, RectF::new(x, 10.0, 40.0, 12.0));
        let line = OcrLine {
            text: "메일 a@b.com 끝".into(),
            rect: RectF::new(0.0, 10.0, 200.0, 12.0),
            words: vec![w(0, 2, 0.0), w(3, 10, 50.0), w(11, 12, 100.0)],
        };
        assert_eq!(all().suggest(std::slice::from_ref(&line))[0].rect, RectVm::new(47.0, 7.0, 46.0, 18.0));
        let no_words = OcrLine { words: vec![], ..line };
        assert_eq!(all().suggest(&[no_words])[0].rect.w, 206.0);
    }

    #[test]
    fn fr_cap_086_custom_patterns_and_bad_ones() {
        let (d, bad) = Detector::new(&["nope".into()], &[r"사번 \d{6}".into(), "(".into()]);
        assert_eq!(bad, ["nope", "("]);
        assert_eq!(d.find("사번 123456")[0].0, "custom");
    }

    #[test]
    fn fr_cap_036_pixelate_keeps_only_block_average() {
        // 칸 안에서 픽셀을 섞은 두 그림은 가린 뒤 구분할 수 없어야 한다.
        let mut a = PixelImage::filled(32, 32, 1.0, [255, 255, 255, 255]);
        let mut b = a.clone();
        for i in 0..8 {
            a.set(i, i, [0, 0, 0, 255]);
            b.set(7 - i, i, [0, 0, 0, 255]);
        }
        assert_ne!(a, b);
        let r = RectVm::new(0.0, 0.0, 32.0, 32.0);
        assert_eq!(pixelated(&a, &r, 8), pixelated(&b, &r, 8));
        assert_eq!(blurred(&a, &r, 8), blurred(&b, &r, 8), "흐림도 칸 평균보다 많은 정보를 남기지 않는다");
        assert_ne!(blurred(&a, &r, 8), pixelated(&a, &r, 8));
        assert_eq!(block(1.0, 2.0), 12, "강도를 낮춰도 최소 칸이 있다");
        let edge = pixelated(&a, &RectVm::new(-5.0, 30.2, 10.0, 50.0), 8);
        assert_eq!((edge.w, edge.h), (5, 2));
    }
}
