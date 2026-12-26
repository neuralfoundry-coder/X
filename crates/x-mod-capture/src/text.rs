//! 인식한 글자 다듬기 (FR-CAP-065, 068).

use x_pal::OcrLine;

/// 줄을 하나의 글로 만든다. `merge`면 문단 안의 줄바꿈을 없앤다: 줄 사이가 눈에 띄게 벌어진 곳만 문단으로 나눈다.
pub fn join(lines: &[OcrLine], merge: bool) -> String {
    let mut out = String::new();
    let mut prev: Option<&OcrLine> = None;
    for l in lines {
        let text = l.text.trim();
        if text.is_empty() {
            continue;
        }
        if let Some(p) = prev {
            let gap = l.rect.y - (p.rect.y + p.rect.h);
            let paragraph = gap > p.rect.h.min(l.rect.h) * 0.8 || gap < -p.rect.h;
            if !merge {
                out.push('\n');
            } else if paragraph {
                out.push_str("\n\n");
            } else if out.ends_with('-') && out.chars().rev().nth(1).is_some_and(|c| c.is_ascii_alphabetic()) {
                // 줄 끝에서 나뉜 영어 낱말을 잇는다.
                out.pop();
            } else {
                out.push(' ');
            }
        }
        out.push_str(text);
        prev = Some(l);
    }
    out
}

/// HUD에 보일 첫 줄.
pub fn first_line(s: &str, max: usize) -> String {
    let l = s.lines().next().unwrap_or("");
    if l.chars().count() <= max { l.to_string() } else { l.chars().take(max).chain(['…']).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use x_pal::RectF;

    fn line(t: &str, y: f64) -> OcrLine {
        OcrLine { text: t.into(), rect: RectF::new(0.0, y, 100.0, 10.0), words: vec![] }
    }

    #[test]
    fn fr_cap_068_keep_lines_or_merge_paragraphs() {
        let l = [line("첫 줄이", 0.0), line("이어지고 inter-", 12.0), line("esting", 24.0), line("새 문단", 60.0)];
        assert_eq!(join(&l, false), "첫 줄이\n이어지고 inter-\nesting\n새 문단");
        assert_eq!(join(&l, true), "첫 줄이 이어지고 interesting\n\n새 문단");
        assert_eq!(join(&[line(" ", 0.0)], true), "");
        assert_eq!(first_line("가나다라\n마", 3), "가나다…");
    }
}
