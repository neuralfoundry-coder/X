//! 글자·코드 인식의 순수 부분: 인식 언어 고르기, 낱말을 줄로 잇기, QR 해독.

use x_pal::{CodeHit, OcrLine, PixelImage, RectF};

/// Windows의 인식기는 한 번에 한 언어만 쓴다. 원하는 언어 중 지원하는 것을 고르되, 라틴 문자도 함께 읽는
/// 다른 문자 체계(한국어 등)를 영어보다 먼저 쓴다.
pub fn pick_language(wanted: &[String], supported: &[String]) -> Option<String> {
    let base = |s: &str| s.split('-').next().unwrap_or(s).to_ascii_lowercase();
    let hits: Vec<&String> = wanted
        .iter()
        .filter_map(|w| {
            let exact = supported.iter().find(|s| s.eq_ignore_ascii_case(w));
            exact.or_else(|| supported.iter().find(|s| base(s) == base(w)))
        })
        .collect();
    hits.iter().find(|s| base(s) != "en").or(hits.first()).map(|s| s.to_string())
}

/// 낱말을 빈칸으로 이어 한 줄을 만든다. 좌표는 `k`배 한다(인식할 때 줄인 만큼 되돌린다).
pub fn line(words: &[(String, RectF)], k: f64) -> OcrLine {
    let mut out = OcrLine::default();
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    let mut at = 0u32;
    for (t, r) in words {
        if !out.text.is_empty() {
            out.text.push(' ');
            at += 1;
        }
        let r = RectF::new(r.x * k, r.y * k, r.w * k, r.h * k);
        let n = t.chars().count() as u32;
        out.text.push_str(t);
        out.words.push((at, at + n, r));
        at += n;
        (x0, y0) = (x0.min(r.x), y0.min(r.y));
        (x1, y1) = (x1.max(r.x + r.w), y1.max(r.y + r.h));
    }
    if !out.words.is_empty() {
        out.rect = RectF::new(x0, y0, x1 - x0, y1 - y0);
    }
    out
}

/// 이미지 안의 QR 코드. Windows에는 바코드 인식 API가 없어 직접 푼다. 막대 바코드는 읽지 않는다.
pub fn codes(img: &PixelImage) -> Vec<CodeHit> {
    let (w, h) = (img.w as usize, img.h as usize);
    if w < 21 || h < 21 || img.rgba.len() < w * h * 4 {
        return Vec::new();
    }
    let mut p = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
        let [r, g, b, a] = img.get(x as u32, y as u32).map(u32::from);
        // 투명한 곳은 흰 바탕으로 본다.
        let l = (r * 299 + g * 587 + b * 114) / 1000;
        ((l * a + 255 * (255 - a)) / 255) as u8
    });
    p.detect_grids()
        .into_iter()
        .filter_map(|g| {
            let (_, text) = g.decode().ok()?;
            let (xs, ys) = (g.bounds.map(|p| f64::from(p.x)), g.bounds.map(|p| f64::from(p.y)));
            let (x0, y0) = (xs.iter().copied().fold(f64::MAX, f64::min), ys.iter().copied().fold(f64::MAX, f64::min));
            let (x1, y1) = (xs.iter().copied().fold(f64::MIN, f64::max), ys.iter().copied().fold(f64::MIN, f64::max));
            Some(CodeHit { text, kind: "qr".into(), rect: RectF::new(x0, y0, x1 - x0, y1 - y0) })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn fr_cap_066_korean_engine_is_preferred_over_english() {
        let s = v(&["en-US", "ko", "ja-JP"]);
        assert_eq!(pick_language(&v(&["en", "ko"]), &s).as_deref(), Some("ko"));
        assert_eq!(pick_language(&v(&["ko-KR"]), &s).as_deref(), Some("ko"));
        assert_eq!(pick_language(&v(&["en-GB"]), &s).as_deref(), Some("en-US"));
        assert_eq!(pick_language(&v(&["fr"]), &s), None);
    }

    #[test]
    fn fr_cap_066_words_join_into_a_line_with_character_ranges() {
        let l = line(
            &[("안녕".into(), RectF::new(1.0, 2.0, 10.0, 4.0)), ("World".into(), RectF::new(15.0, 1.0, 20.0, 6.0))],
            2.0,
        );
        assert_eq!(l.text, "안녕 World");
        assert_eq!(l.words.iter().map(|w| (w.0, w.1)).collect::<Vec<_>>(), [(0, 2), (3, 8)]);
        assert_eq!(l.rect, RectF::new(2.0, 2.0, 68.0, 12.0));
        assert_eq!(line(&[], 1.0), OcrLine::default());
    }

    #[test]
    fn fr_cap_067_qr_is_decoded_with_its_place() {
        let text = "https://example.com/가";
        let q = qrcode::QrCode::new(text).unwrap();
        let (n, m) = (q.width() as u32, q.to_colors());
        let (k, off) = (6, 40);
        let mut img = PixelImage::filled(n * k + 2 * off, n * k + 2 * off, 1.0, [255; 4]);
        for y in 0..n * k {
            for x in 0..n * k {
                if m[(y / k * n + x / k) as usize] == qrcode::Color::Dark {
                    img.set(x + off, y + off, [0, 0, 0, 255]);
                }
            }
        }
        let hits = codes(&img);
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].text.as_str(), hits[0].kind.as_str()), (text, "qr"));
        assert!((hits[0].rect.x - f64::from(off)).abs() < 8.0 && hits[0].rect.w > f64::from(n * k) * 0.8);
        assert!(codes(&PixelImage::filled(100, 100, 1.0, [255; 4])).is_empty());
        assert!(codes(&PixelImage::filled(5, 5, 1.0, [0; 4])).is_empty());
    }
}
