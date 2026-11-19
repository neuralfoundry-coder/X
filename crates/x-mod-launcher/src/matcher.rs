//! 퍼지 매칭 (specs/01 §8.3, FR-LAU-024, 030–033).
//!
//! 단계 점수: 접두 > 단어 경계 > 머리글자 > 연속 부분 문자열 > 흩어진 부분열.
//! 흩어진 부분열의 세부 점수만 `nucleo-matcher`에 맡긴다. 구현을 바꿔도 같은 순서를
//! 내도록 단계 경계는 이 파일이 정한다.

use std::cell::RefCell;

use nucleo_matcher::{Config, Utf32Str};
use x_hangul::{FormKind, QueryForm, SearchKeys};

/// 후보 문자열의 매칭용 표현. 색인할 때 한 번 만든다.
#[derive(Clone, Debug, Default)]
pub struct Prepared {
    pub keys: SearchKeys,
    /// 공백을 뺀 원문 (공백 유무 무시).
    pub compact: String,
    /// 단어 머리글자열 ("visual studio code" → "vsc").
    pub acronym: String,
    /// 원문에서 단어가 시작하는 바이트 위치.
    word_starts: Vec<usize>,
    /// 원문·자모·초성 글자 수.
    text_len: usize,
    jamo_len: usize,
    cho_len: usize,
}

/// 질의에서 만든 형태 목록.
#[derive(Clone, Debug, Default)]
pub struct PreparedQuery {
    pub raw: String,
    pub forms: Vec<QueryForm>,
    /// 형태별 (공백 뺀 문자열, 글자 수). 후보마다 다시 만들지 않으려고 미리 둔다.
    prepped: Vec<(String, usize)>,
}

impl PreparedQuery {
    pub fn is_empty(&self) -> bool {
        self.forms.is_empty()
    }
}

/// 일치 결과.
#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    /// 0–1, 형태 배율까지 곱한 값.
    pub score: f32,
    pub tier: Tier,
    /// 원문 키 기준 강조 위치(글자 인덱스, 시작–끝 반열린 구간). 원문 형태일 때만 채운다.
    pub ranges: Vec<(u32, u32)>,
    pub form: FormKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Subsequence,
    Substring,
    Acronym,
    WordBoundary,
    Prefix,
}

impl Tier {
    /// 단계별 점수 구간 [하한, 상한).
    fn band(self) -> (f32, f32) {
        match self {
            Tier::Prefix => (0.9, 1.0),
            Tier::WordBoundary => (0.8, 0.9),
            Tier::Acronym => (0.7, 0.8),
            Tier::Substring => (0.6, 0.7),
            Tier::Subsequence => (0.3, 0.55),
        }
    }
}

pub trait Matcher: Send + Sync {
    /// 색인 시 한 번. 후보 문자열을 매칭용 표현으로 바꾼다.
    fn prepare(&self, text: &str) -> Prepared;
    /// 질의마다 한 번.
    fn prepare_query(&self, query: &str, layout_correction: bool, choseong: bool) -> PreparedQuery;
    /// 일치하면 0–1 점수와 일치 위치를 돌려준다.
    fn score(&self, query: &PreparedQuery, item: &Prepared) -> Option<Match>;
}

/// 단계 점수 + nucleo 부분열 점수.
#[derive(Debug, Default)]
pub struct TieredMatcher;

/// nucleo 매처와 재사용 버퍼 (스레드마다 하나).
type NucleoScratch = (nucleo_matcher::Matcher, Vec<char>, Vec<char>, Vec<u32>);

thread_local! {
    static NUCLEO: RefCell<NucleoScratch> =
        RefCell::new((nucleo_matcher::Matcher::new(Config::DEFAULT), Vec::new(), Vec::new(), Vec::new()));
}

impl Matcher for TieredMatcher {
    fn prepare(&self, text: &str) -> Prepared {
        let keys = SearchKeys::new(text);
        let mut word_starts = Vec::new();
        let mut acronym = String::new();
        let mut prev: Option<char> = None;
        for (i, c) in keys.text.char_indices() {
            let boundary = match prev {
                None => true,
                Some(p) => {
                    (!p.is_alphanumeric() && c.is_alphanumeric())
                        || (p.is_ascii_digit() != c.is_ascii_digit() && c.is_alphanumeric())
                }
            };
            if boundary && !c.is_whitespace() {
                word_starts.push(i);
                acronym.push(c);
            }
            prev = Some(c);
        }
        Prepared {
            compact: keys.text.chars().filter(|c| !c.is_whitespace()).collect(),
            text_len: keys.text.chars().count(),
            jamo_len: keys.jamo.chars().count(),
            cho_len: keys.choseong.chars().count(),
            keys,
            acronym,
            word_starts,
        }
    }

    fn prepare_query(&self, query: &str, layout_correction: bool, choseong: bool) -> PreparedQuery {
        let forms = x_hangul::query_forms(query, layout_correction, choseong);
        let prepped = forms
            .iter()
            .map(|f| (f.text.chars().filter(|c| !c.is_whitespace()).collect(), f.text.chars().count()))
            .collect();
        PreparedQuery { raw: query.to_string(), forms, prepped }
    }

    fn score(&self, query: &PreparedQuery, item: &Prepared) -> Option<Match> {
        let mut best: Option<Match> = None;
        for (form, (compact, nlen)) in query.forms.iter().zip(&query.prepped) {
            let nlen = *nlen;
            let m = match form.kind {
                FormKind::Text => score_text(&form.text, compact, nlen, item),
                FormKind::Jamo => {
                    if item.keys.jamo.is_empty() {
                        None
                    } else {
                        score_plain(&form.text, nlen, &item.keys.jamo, item.jamo_len)
                    }
                }
                FormKind::Choseong => {
                    if item.keys.choseong.is_empty() {
                        None
                    } else {
                        score_plain(&form.text, nlen, &item.keys.choseong, item.cho_len)
                    }
                }
            };
            if let Some((tier, s, ranges)) = m {
                let score = s * form.multiplier;
                if best.as_ref().is_none_or(|b| score > b.score) {
                    let ranges = if form.kind == FormKind::Text && form.multiplier >= 1.0 {
                        ranges
                    } else if form.kind == FormKind::Choseong {
                        choseong_ranges(&ranges, &item.keys.text)
                    } else {
                        Vec::new()
                    };
                    best = Some(Match { score, tier, ranges, form: form.kind });
                }
            }
        }
        best
    }
}

/// 단계 안에서의 위치: 질의가 후보를 많이 덮을수록 높다.
fn in_band(tier: Tier, needle_len: usize, hay_len: usize) -> f32 {
    let (lo, hi) = tier.band();
    let cover = if hay_len == 0 { 0.0 } else { (needle_len as f32 / hay_len as f32).min(1.0) };
    lo + (hi - lo - 0.001) * cover
}

type Scored = (Tier, f32, Vec<(u32, u32)>);

fn char_pos(s: &str, byte: usize) -> u32 {
    s[..byte].chars().count() as u32
}

/// 원문 키: 단어 경계와 머리글자 정보를 쓴다.
fn score_text(needle: &str, compact_needle: &str, nlen: usize, item: &Prepared) -> Option<Scored> {
    let hay = item.keys.text.as_str();
    if needle.is_empty() || hay.is_empty() {
        return None;
    }
    let hlen = item.text_len;
    if hay.starts_with(needle) {
        return Some((Tier::Prefix, in_band(Tier::Prefix, nlen, hlen), vec![(0, nlen as u32)]));
    }
    for &ws in item.word_starts.iter().skip(1) {
        if hay[ws..].starts_with(needle) {
            let s = char_pos(hay, ws);
            return Some((
                Tier::WordBoundary,
                in_band(Tier::WordBoundary, nlen, hlen),
                vec![(s, s + nlen as u32)],
            ));
        }
    }
    let clen = compact_needle.chars().count();
    if clen >= 2 && item.acronym.starts_with(compact_needle) {
        let ranges = item
            .word_starts
            .iter()
            .take(clen)
            .map(|&b| {
                let s = char_pos(hay, b);
                (s, s + 1)
            })
            .collect();
        return Some((Tier::Acronym, in_band(Tier::Acronym, nlen, hlen), ranges));
    }
    // 공백 유무 무시: "kakaotalk" ↔ "kakao talk"
    if clen > 1 && item.compact.starts_with(compact_needle) {
        return Some((Tier::WordBoundary, in_band(Tier::WordBoundary, nlen, hlen), Vec::new()));
    }
    if let Some(b) = hay.find(needle) {
        let s = char_pos(hay, b);
        return Some((Tier::Substring, in_band(Tier::Substring, nlen, hlen), vec![(s, s + nlen as u32)]));
    }
    if clen > 1 && item.compact.contains(compact_needle) {
        return Some((Tier::Substring, in_band(Tier::Substring, nlen, hlen), Vec::new()));
    }
    subsequence(compact_needle, clen, hay)
}

/// 자모·초성 키: 단어 정보 없이 접두 > 부분 문자열 > 부분열.
fn score_plain(needle: &str, nlen: usize, hay: &str, hlen: usize) -> Option<Scored> {
    if needle.is_empty() {
        return None;
    }
    if hay.starts_with(needle) {
        return Some((Tier::Prefix, in_band(Tier::Prefix, nlen, hlen), vec![(0, nlen as u32)]));
    }
    if let Some(b) = hay.find(needle) {
        let s = char_pos(hay, b);
        return Some((Tier::Substring, in_band(Tier::Substring, nlen, hlen), vec![(s, s + nlen as u32)]));
    }
    subsequence(needle, nlen, hay)
}

fn is_subsequence(needle: &str, hay: &str) -> bool {
    let mut it = hay.chars();
    needle.chars().filter(|c| !c.is_whitespace()).all(|n| it.any(|h| h == n))
}

fn subsequence(needle: &str, nlen: usize, hay: &str) -> Option<Scored> {
    if nlen < 2 || !is_subsequence(needle, hay) {
        return None;
    }
    NUCLEO.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (m, hb, nb, idx) = &mut *guard;
        idx.clear();
        let h = Utf32Str::new(hay, hb);
        let n = Utf32Str::new(needle, nb);
        let raw = m.fuzzy_indices(h, n, idx)?;
        let norm = (raw as f32 / (nlen as f32 * 36.0)).clamp(0.0, 1.0);
        let (lo, hi) = Tier::Subsequence.band();
        let ranges = idx.iter().map(|&i| (i, i + 1)).collect();
        Some((Tier::Subsequence, lo + (hi - lo - 0.001) * norm, ranges))
    })
}

/// 초성열 위치 → 원문 글자 위치 (초성열은 공백을 뺀다).
fn choseong_ranges(ranges: &[(u32, u32)], text: &str) -> Vec<(u32, u32)> {
    let map: Vec<u32> =
        text.chars().enumerate().filter(|(_, c)| !c.is_whitespace()).map(|(i, _)| i as u32).collect();
    ranges
        .iter()
        .filter_map(|&(s, e)| {
            let a = *map.get(s as usize)?;
            let b = *map.get(e.saturating_sub(1) as usize)?;
            Some((a, b + 1))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(q: &str, t: &str) -> Option<Match> {
        let m = TieredMatcher;
        m.score(&m.prepare_query(q, true, true), &m.prepare(t))
    }

    #[test]
    fn tiers_fr_lau_024() {
        assert_eq!(s("goo", "Google Chrome").unwrap().tier, Tier::Prefix);
        assert_eq!(s("chr", "Google Chrome").unwrap().tier, Tier::WordBoundary);
        assert_eq!(s("vsc", "Visual Studio Code").unwrap().tier, Tier::Acronym);
        assert_eq!(s("ogle", "Google Chrome").unwrap().tier, Tier::Substring);
        assert_eq!(s("gc", "Google Chrome").unwrap().tier, Tier::Acronym);
        assert_eq!(s("gglchr", "Google Chrome").unwrap().tier, Tier::Subsequence);
        assert!(s("xyz", "Google Chrome").is_none());
        let p = s("goo", "Google Chrome").unwrap().score;
        let w = s("chr", "Google Chrome").unwrap().score;
        let sub = s("ogle", "Google Chrome").unwrap().score;
        assert!(p > w && w > sub);
    }

    #[test]
    fn ignores_case_space_diacritics() {
        assert!(s("CAFE", "Café").is_some());
        assert_eq!(s("kakaotalk", "Kakao Talk").unwrap().tier, Tier::WordBoundary);
    }

    #[test]
    fn korean_forms_fr_lau_030_033() {
        assert_eq!(s("ㅋㅋㅇ", "카카오톡").unwrap().tier, Tier::Prefix);
        assert_eq!(s("캌", "카카오톡").unwrap().tier, Tier::Prefix);
        assert_eq!(s("zkzkdh", "카카오톡").unwrap().tier, Tier::Prefix);
        assert!(s("zkzkdh", "카카오톡").unwrap().score < s("카카오", "카카오톡").unwrap().score);
        assert_eq!(s("초개ㅡㄷ", "Google Chrome").unwrap().tier, Tier::WordBoundary);
        assert_eq!(s("ㅋㅋㅇ", "카카오톡").unwrap().ranges, vec![(0, 3)]);
    }
}
