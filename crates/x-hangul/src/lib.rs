//! 한글 검색 지원 (specs/01 §4.3, §8.3).
//!
//! 색인 키:
//! - 정규화한 원문 (NFC, 소문자)
//! - 자모열: 두벌식 타건 단위로 푼 자모 (`카카오톡` → `ㅋㅏㅋㅏㅇㅗㅌㅗㄱ`). 겹모음·겹받침도
//!   타건 단위로 풀어서 입력 중인 글자("캌")가 접두어로 맞는다.
//! - 초성열 (`ㅋㅋㅇㅌ`)
//!
//! 질의 형태:
//! - 초성 질의 (`ㅋㅋㅇ`, 섞인 `카ㅋㅇ`)
//! - 영문 자판으로 친 한글 (`zkzkdh` → `ㅋㅏㅋㅏㅇㅗ`)
//! - 한글 자판으로 친 영문 (`초개ㅡㄷ` → `chrome`)
#![forbid(unsafe_code)]

use unicode_normalization::UnicodeNormalization;

const SBASE: u32 = 0xAC00;
const SCOUNT: u32 = 11172;
const NCOUNT: u32 = 588;
const TCOUNT: u32 = 28;

/// 초성 19 (호환 자모).
const CHO: [char; 19] =
    ['ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ', 'ㅊ', 'ㅋ', 'ㅌ', 'ㅍ', 'ㅎ'];
/// 중성 21, 타건 단위.
const JUNG: [&str; 21] = [
    "ㅏ", "ㅐ", "ㅑ", "ㅒ", "ㅓ", "ㅔ", "ㅕ", "ㅖ", "ㅗ", "ㅗㅏ", "ㅗㅐ", "ㅗㅣ", "ㅛ", "ㅜ", "ㅜㅓ", "ㅜㅔ", "ㅜㅣ",
    "ㅠ", "ㅡ", "ㅡㅣ", "ㅣ",
];
/// 종성 28 (0은 없음), 타건 단위.
const JONG: [&str; 28] = [
    "", "ㄱ", "ㄲ", "ㄱㅅ", "ㄴ", "ㄴㅈ", "ㄴㅎ", "ㄷ", "ㄹ", "ㄹㄱ", "ㄹㅁ", "ㄹㅂ", "ㄹㅅ", "ㄹㅌ", "ㄹㅍ", "ㄹㅎ",
    "ㅁ", "ㅂ", "ㅂㅅ", "ㅅ", "ㅆ", "ㅇ", "ㅈ", "ㅊ", "ㅋ", "ㅌ", "ㅍ", "ㅎ",
];

/// 두벌식 배열: (영문 키, 자모).
const DUBEOL: [(char, char); 33] = [
    ('q', 'ㅂ'),
    ('w', 'ㅈ'),
    ('e', 'ㄷ'),
    ('r', 'ㄱ'),
    ('t', 'ㅅ'),
    ('y', 'ㅛ'),
    ('u', 'ㅕ'),
    ('i', 'ㅑ'),
    ('o', 'ㅐ'),
    ('p', 'ㅔ'),
    ('a', 'ㅁ'),
    ('s', 'ㄴ'),
    ('d', 'ㅇ'),
    ('f', 'ㄹ'),
    ('g', 'ㅎ'),
    ('h', 'ㅗ'),
    ('j', 'ㅓ'),
    ('k', 'ㅏ'),
    ('l', 'ㅣ'),
    ('z', 'ㅋ'),
    ('x', 'ㅌ'),
    ('c', 'ㅊ'),
    ('v', 'ㅍ'),
    ('b', 'ㅠ'),
    ('n', 'ㅜ'),
    ('m', 'ㅡ'),
    ('Q', 'ㅃ'),
    ('W', 'ㅉ'),
    ('E', 'ㄸ'),
    ('R', 'ㄲ'),
    ('T', 'ㅆ'),
    ('O', 'ㅒ'),
    ('P', 'ㅖ'),
];

/// 겹자모 → 타건 (호환 자모로 따로 입력된 경우).
fn split_compat(c: char) -> Option<&'static str> {
    Some(match c {
        'ㅘ' => "ㅗㅏ",
        'ㅙ' => "ㅗㅐ",
        'ㅚ' => "ㅗㅣ",
        'ㅝ' => "ㅜㅓ",
        'ㅞ' => "ㅜㅔ",
        'ㅟ' => "ㅜㅣ",
        'ㅢ' => "ㅡㅣ",
        'ㄳ' => "ㄱㅅ",
        'ㄵ' => "ㄴㅈ",
        'ㄶ' => "ㄴㅎ",
        'ㄺ' => "ㄹㄱ",
        'ㄻ' => "ㄹㅁ",
        'ㄼ' => "ㄹㅂ",
        'ㄽ' => "ㄹㅅ",
        'ㄾ' => "ㄹㅌ",
        'ㄿ' => "ㄹㅍ",
        'ㅀ' => "ㄹㅎ",
        'ㅄ' => "ㅂㅅ",
        _ => return None,
    })
}

pub fn is_syllable(c: char) -> bool {
    (SBASE..SBASE + SCOUNT).contains(&(c as u32))
}

/// 호환 자모 (ㄱ–ㅣ).
pub fn is_compat_jamo(c: char) -> bool {
    ('\u{3131}'..='\u{3163}').contains(&c)
}

pub fn is_consonant(c: char) -> bool {
    ('\u{3131}'..='\u{314E}').contains(&c)
}

pub fn has_hangul(s: &str) -> bool {
    s.chars().any(|c| is_syllable(c) || is_compat_jamo(c))
}

/// NFC + 소문자. 공백은 하나로 모은다. 분음 기호는 원문 비교에서 지운다 (FR-LAU-024).
pub fn normalize(s: &str) -> String {
    let nfc: String = s.nfc().collect();
    let mut out = String::with_capacity(nfc.len());
    let mut space = false;
    for c in nfc.chars() {
        if c.is_whitespace() {
            if !space && !out.is_empty() {
                out.push(' ');
            }
            space = true;
            continue;
        }
        space = false;
        out.extend(c.to_lowercase());
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// 라틴 분음 기호 제거 (é → e). 한글은 건드리지 않는다.
pub fn strip_diacritics(s: &str) -> String {
    s.nfd().filter(|c| !('\u{0300}'..='\u{036F}').contains(c)).collect::<String>().nfc().collect()
}

/// 타건 단위 자모열. 한글이 아닌 글자는 소문자로 그대로 둔다.
pub fn jamo(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for c in s.nfc() {
        push_jamo(c, &mut out);
    }
    out
}

fn push_jamo(c: char, out: &mut String) {
    if is_syllable(c) {
        let code = c as u32 - SBASE;
        out.push(CHO[(code / NCOUNT) as usize]);
        out.push_str(JUNG[((code % NCOUNT) / TCOUNT) as usize]);
        out.push_str(JONG[(code % TCOUNT) as usize]);
    } else if let Some(s) = split_compat(c) {
        out.push_str(s);
    } else {
        out.extend(c.to_lowercase());
    }
}

/// 초성열. 한글 음절은 초성, 그 밖의 글자는 그대로(소문자). 공백은 지운다.
pub fn choseong(s: &str) -> String {
    s.nfc()
        .filter(|c| !c.is_whitespace())
        .flat_map(|c| {
            if is_syllable(c) {
                let code = c as u32 - SBASE;
                vec![CHO[(code / NCOUNT) as usize]]
            } else {
                c.to_lowercase().collect()
            }
        })
        .collect()
}

/// 초성 질의 형태. 맨 자음이 하나 이상 있고 모든 글자가 한글(음절 또는 자음)일 때만.
/// `ㅋㅋㅇ` → `ㅋㅋㅇ`, `카ㅋㅇ` → `ㅋㅋㅇ`.
pub fn choseong_query(q: &str) -> Option<String> {
    let chars: Vec<char> = q.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.is_empty() || !chars.iter().any(|c| is_consonant(*c)) {
        return None;
    }
    if !chars.iter().all(|c| is_syllable(*c) || is_consonant(*c)) {
        return None;
    }
    Some(choseong(q))
}

/// 영문 자판으로 친 한글을 자모열로 (`zkzkdh` → `ㅋㅏㅋㅏㅇㅗ`).
/// 영문 글자가 아닌 것이 섞이면 `None`.
pub fn qwerty_to_jamo(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut any = false;
    for c in s.chars() {
        if c.is_whitespace() {
            continue;
        }
        let k = DUBEOL
            .iter()
            .find(|(k, _)| *k == c)
            .or_else(|| DUBEOL.iter().find(|(k, _)| *k == c.to_ascii_lowercase()))?;
        out.push(k.1);
        any = true;
    }
    any.then_some(out)
}

/// 한글 자판으로 친 영문을 영문으로 (`초개ㅡㄷ` → `chrome`).
pub fn hangul_to_qwerty(s: &str) -> Option<String> {
    if !has_hangul(s) {
        return None;
    }
    let mut out = String::new();
    for j in jamo(s).chars() {
        if j.is_whitespace() {
            out.push(' ');
            continue;
        }
        if j.is_ascii() {
            out.push(j);
            continue;
        }
        let k = DUBEOL.iter().find(|(_, v)| *v == j)?;
        out.push(k.0.to_ascii_lowercase());
    }
    Some(out)
}

/// 자모열을 음절로 다시 조합한다 (표시용). 두벌식 오토마타의 단순판.
pub fn compose(jamo_seq: &str) -> String {
    let chars: Vec<char> = jamo_seq.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let cho_idx = |c: char| CHO.iter().position(|x| *x == c);
    let jung_idx = |s: &str| JUNG.iter().position(|x| *x == s);
    let jong_idx = |s: &str| JONG.iter().position(|x| *x == s);
    let is_vowel = |c: char| ('\u{314F}'..='\u{3163}').contains(&c);
    while i < chars.len() {
        let c = chars[i];
        let (Some(l), true) = (cho_idx(c), i + 1 < chars.len() && is_vowel(chars[i + 1])) else {
            out.push(c);
            i += 1;
            continue;
        };
        // 중성: 겹모음 우선
        let mut j = i + 1;
        let mut v = jung_idx(&chars[j].to_string()).unwrap_or(0);
        if j + 1 < chars.len() && is_vowel(chars[j + 1]) {
            let two: String = [chars[j], chars[j + 1]].iter().collect();
            if let Some(v2) = jung_idx(&two) {
                v = v2;
                j += 1;
            }
        }
        j += 1;
        // 종성: 뒤에 모음이 오면 다음 음절의 초성으로 넘긴다.
        let mut t = 0;
        let next_is_vowel = |k: usize| k < chars.len() && is_vowel(chars[k]);
        if j < chars.len() && !is_vowel(chars[j]) && !next_is_vowel(j + 1) {
            if j + 1 < chars.len() && !is_vowel(chars[j + 1]) && !next_is_vowel(j + 2) {
                let two: String = [chars[j], chars[j + 1]].iter().collect();
                if let Some(t2) = jong_idx(&two) {
                    t = t2;
                    j += 2;
                }
            }
            if t == 0
                && let Some(t1) = jong_idx(&chars[j].to_string())
            {
                t = t1;
                j += 1;
            }
        }
        let code = SBASE + (l as u32) * NCOUNT + (v as u32) * TCOUNT + t as u32;
        out.push(char::from_u32(code).unwrap_or(c));
        i = j;
    }
    out
}

/// 한 항목의 검색 키 묶음.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchKeys {
    pub text: String,
    pub jamo: String,
    pub choseong: String,
}

impl SearchKeys {
    pub fn new(s: &str) -> Self {
        let text = strip_diacritics(&normalize(s));
        let hangul = has_hangul(&text);
        Self {
            jamo: if hangul { jamo(&text) } else { String::new() },
            choseong: if hangul { choseong(&text) } else { String::new() },
            text,
        }
    }
}

/// 질의에서 만든 형태와 배율 (specs/01 §8.3).
#[derive(Clone, Debug, PartialEq)]
pub struct QueryForm {
    pub kind: FormKind,
    pub text: String,
    pub multiplier: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormKind {
    /// 원문 키와 비교.
    Text,
    /// 자모 키와 비교.
    Jamo,
    /// 초성 키와 비교.
    Choseong,
}

/// 질의 → 비교할 형태 목록.
/// `layout_correction`, `choseong_enabled`는 설정 (`launcher.search.*`).
pub fn query_forms(q: &str, layout_correction: bool, choseong_enabled: bool) -> Vec<QueryForm> {
    let text = strip_diacritics(&normalize(q));
    if text.is_empty() {
        return Vec::new();
    }
    let mut forms = vec![QueryForm { kind: FormKind::Text, text: text.clone(), multiplier: 1.0 }];
    if has_hangul(&text) {
        forms.push(QueryForm { kind: FormKind::Jamo, text: jamo(&text), multiplier: 1.0 });
        if choseong_enabled && let Some(c) = choseong_query(&text) {
            forms.push(QueryForm { kind: FormKind::Choseong, text: c, multiplier: 0.9 });
        }
        if layout_correction && let Some(en) = hangul_to_qwerty(&text) {
            forms.push(QueryForm { kind: FormKind::Text, text: en, multiplier: 0.8 });
        }
    } else if layout_correction {
        // Shift로 치는 글자(ㅆ, ㅖ 등)가 있으므로 대소문자를 지우기 전 글로 바꾼다.
        // Caps Lock이 켜져 있었을 수도 있어 소문자로 본 해석도 함께 둔다.
        let shifted = qwerty_to_jamo(q);
        let plain = qwerty_to_jamo(&text).filter(|p| Some(p) != shifted.as_ref());
        for j in shifted.into_iter().chain(plain) {
            forms.push(QueryForm { kind: FormKind::Jamo, text: j, multiplier: 0.8 });
        }
    }
    forms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jamo_and_choseong() {
        assert_eq!(jamo("카카오톡"), "ㅋㅏㅋㅏㅇㅗㅌㅗㄱ");
        assert_eq!(choseong("카카오톡"), "ㅋㅋㅇㅌ");
        assert_eq!(jamo("과"), "ㄱㅗㅏ");
        assert_eq!(jamo("닭"), "ㄷㅏㄹㄱ");
        assert_eq!(jamo("Chrome"), "chrome");
    }

    #[test]
    fn partial_syllable_is_prefix() {
        assert!(jamo("카카오톡").starts_with(&jamo("캌")));
    }

    #[test]
    fn shifted_keys_survive_correction_fr_lau_033() {
        let jamo_forms = |q: &str| -> Vec<String> {
            query_forms(q, true, true).into_iter().filter(|f| f.kind == FormKind::Jamo).map(|f| f.text).collect()
        };
        assert!(jamo_forms("rPtksrl").contains(&jamo("계산기")));
        assert!(jamo_forms("skfTl").contains(&jamo("날씨")));
        assert!(jamo_forms("ZKZKDH").contains(&jamo("카카오")), "Caps Lock");
        assert_eq!(jamo_forms("zkzkdh").len(), 1);
    }

    #[test]
    fn layout_conversion() {
        assert_eq!(qwerty_to_jamo("zkzkdh").as_deref(), Some("ㅋㅏㅋㅏㅇㅗ"));
        assert_eq!(hangul_to_qwerty("초개ㅡㄷ").as_deref(), Some("chrome"));
        assert_eq!(qwerty_to_jamo("ab1"), None);
    }

    #[test]
    fn choseong_queries() {
        assert_eq!(choseong_query("ㅋㅋㅇ").as_deref(), Some("ㅋㅋㅇ"));
        assert_eq!(choseong_query("카ㅋㅇ").as_deref(), Some("ㅋㅋㅇ"));
        assert_eq!(choseong_query("카카"), None);
        assert_eq!(choseong_query("aㅋ"), None);
    }

    #[test]
    fn compose_roundtrip_simple() {
        for w in ["카카오톡", "한글", "닭갈비", "과자", "왼쪽 절반", "앉아"] {
            assert_eq!(compose(&jamo(w)), w, "{w}");
        }
        assert_eq!(compose("ㅋㅏㅋㅏㅇㅗ"), "카카오");
    }

    #[test]
    fn normalization() {
        assert_eq!(normalize("  Hello   World "), "hello world");
        assert_eq!(strip_diacritics("café"), "cafe");
        // NFD 한글도 NFC로
        let nfd: String = "한글".nfd().collect();
        assert_eq!(normalize(&nfd), "한글");
    }

    #[test]
    fn forms() {
        let f = query_forms("zkzkdh", true, true);
        assert!(f.iter().any(|f| f.kind == FormKind::Jamo && f.text == "ㅋㅏㅋㅏㅇㅗ" && f.multiplier == 0.8));
        let f = query_forms("ㅋㅋㅇ", true, true);
        assert!(f.iter().any(|f| f.kind == FormKind::Choseong));
        let f = query_forms("초개ㅡㄷ", true, true);
        assert!(f.iter().any(|f| f.kind == FormKind::Text && f.text == "chrome"));
    }

    proptest::proptest! {
        #[test]
        fn jamo_of_syllables_recomposes(s in "[가-힣]{1,6}") {
            // 받침 뒤 모음 시작 음절이 없으므로(모든 음절이 자음으로 시작) 항상 복원된다.
            proptest::prop_assert_eq!(compose(&jamo(&s)), s);
        }
    }
}
