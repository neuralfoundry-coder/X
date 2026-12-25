//! 스니펫 자동 확장의 판정 (FR-LAU-091, 093–097, §8.6). OS와 무관한 순수 계산이다.
//!
//! - 키 사본만 본다. 최근 입력은 가장 긴 키워드 길이만큼만 메모리에 두고, 로그나 디스크에 남기지 않는다.
//! - 키워드는 키 순서로 바꿔 두므로 자판 상태와 무관하게 접미 일치로 찾는다.
//! - 지운 글자 수가 화면과 다를 수 있으면 확장하지 않는다. 글자를 깨뜨리는 것보다 낫다.

use std::collections::HashMap;
use std::collections::VecDeque;

use x_pal::InputLayout;
use x_pal::input::{Key, Mods};

use crate::snippets::{Snippet, Trigger, graphemes};

/// 키 하나 (US 배열 위치와 Shift).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stroke {
    pub key: Key,
    pub shift: bool,
}

/// 키워드가 어느 자판에서 그대로 찍히는가.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    Latin,
    Hangul,
    /// 글자 없이 숫자와 문장 부호뿐.
    Neutral,
}

/// (키, 그냥, Shift). 글자 키는 따로 다룬다.
const SYMBOLS: &[(Key, char, char)] = &[
    (Key::Num1, '1', '!'),
    (Key::Num2, '2', '@'),
    (Key::Num3, '3', '#'),
    (Key::Num4, '4', '$'),
    (Key::Num5, '5', '%'),
    (Key::Num6, '6', '^'),
    (Key::Num7, '7', '&'),
    (Key::Num8, '8', '*'),
    (Key::Num9, '9', '('),
    (Key::Num0, '0', ')'),
    (Key::Minus, '-', '_'),
    (Key::Equal, '=', '+'),
    (Key::LeftBracket, '[', '{'),
    (Key::RightBracket, ']', '}'),
    (Key::Backslash, '\\', '|'),
    (Key::Semicolon, ';', ':'),
    (Key::Quote, '\'', '"'),
    (Key::Comma, ',', '<'),
    (Key::Period, '.', '>'),
    (Key::Slash, '/', '?'),
    (Key::Grave, '`', '~'),
];

const LETTERS: [Key; 26] = [
    Key::A,
    Key::B,
    Key::C,
    Key::D,
    Key::E,
    Key::F,
    Key::G,
    Key::H,
    Key::I,
    Key::J,
    Key::K,
    Key::L,
    Key::M,
    Key::N,
    Key::O,
    Key::P,
    Key::Q,
    Key::R,
    Key::S,
    Key::T,
    Key::U,
    Key::V,
    Key::W,
    Key::X,
    Key::Y,
    Key::Z,
];

fn letter(k: Key) -> Option<char> {
    LETTERS.iter().position(|l| *l == k).map(|i| (b'a' + i as u8) as char)
}

impl Stroke {
    fn is_letter(self) -> bool {
        letter(self.key).is_some()
    }

    fn of_ascii(c: char) -> Option<Self> {
        if c.is_ascii_alphabetic() {
            let i = (c.to_ascii_lowercase() as u8 - b'a') as usize;
            return Some(Self { key: LETTERS[i], shift: c.is_ascii_uppercase() });
        }
        SYMBOLS
            .iter()
            .find_map(|(k, a, b)| (*a == c).then_some((*k, false)).or((*b == c).then_some((*k, true))))
            .map(|(key, shift)| Self { key, shift })
    }

    /// 로마자 자판에서 찍히는 글자.
    fn latin(self) -> Option<char> {
        if let Some(c) = letter(self.key) {
            return Some(if self.shift { c.to_ascii_uppercase() } else { c });
        }
        SYMBOLS.iter().find(|(k, ..)| *k == self.key).map(|(_, a, b)| if self.shift { *b } else { *a })
    }
}

/// 키워드를 키 순서로 바꾼다. 칠 수 없는 글자, 공백, 로마자와 한글이 섞인 것은 `None`.
pub fn keystrokes(keyword: &str) -> Option<(Vec<Stroke>, Script)> {
    let mut out = Vec::new();
    let (mut latin, mut hangul) = (false, false);
    for c in keyword.chars() {
        if x_hangul::is_syllable(c) || x_hangul::is_compat_jamo(c) {
            hangul = true;
            for j in x_hangul::jamo(&c.to_string()).chars() {
                out.push(jamo_stroke(j)?);
            }
        } else {
            latin |= c.is_ascii_alphabetic();
            out.push(Stroke::of_ascii(c)?);
        }
    }
    if out.is_empty() || (latin && hangul) {
        return None;
    }
    let script = match (latin, hangul) {
        (true, _) => Script::Latin,
        (_, true) => Script::Hangul,
        _ => Script::Neutral,
    };
    Some((out, script))
}

fn jamo_stroke(j: char) -> Option<Stroke> {
    let target = j.to_string();
    LETTERS.iter().enumerate().find_map(|(i, k)| {
        let c = (b'a' + i as u8) as char;
        // 소문자 자리가 먼저다. Shift는 겹자음과 ㅒ·ㅖ에만 필요하다.
        let hit = |c: char| x_hangul::qwerty_to_jamo(&c.to_string()).as_deref() == Some(target.as_str());
        if hit(c) {
            Some(Stroke { key: *k, shift: false })
        } else if hit(c.to_ascii_uppercase()) {
            Some(Stroke { key: *k, shift: true })
        } else {
            None
        }
    })
}

/// 두벌식 상태에서 화면에 찍히는 글자. 입력기마다 합치는 방식이 다른 낱자 연속이면 `None`.
fn dubeolsik_text(strokes: &[Stroke]) -> Option<String> {
    const MERGE: [&str; 18] = [
        "ㅗㅏ", "ㅗㅐ", "ㅗㅣ", "ㅜㅓ", "ㅜㅔ", "ㅜㅣ", "ㅡㅣ", "ㄱㅅ", "ㄴㅈ", "ㄴㅎ", "ㄹㄱ", "ㄹㅁ", "ㄹㅂ", "ㄹㅅ",
        "ㄹㅌ", "ㄹㅍ", "ㄹㅎ", "ㅂㅅ",
    ];
    let mut out = String::new();
    let mut run = String::new();
    for s in strokes {
        if let Some(c) = letter(s.key) {
            let c = if s.shift { c.to_ascii_uppercase() } else { c };
            run.push_str(&x_hangul::qwerty_to_jamo(&c.to_string())?);
        } else {
            out.push_str(&x_hangul::compose(&run));
            run.clear();
            out.push(s.latin()?);
        }
    }
    out.push_str(&x_hangul::compose(&run));
    (!MERGE.iter().any(|m| out.contains(m))).then_some(out)
}

#[derive(Clone, Debug)]
struct Compiled {
    /// 스니펫 목록에서의 위치.
    index: usize,
    strokes: Vec<Stroke>,
    script: Script,
    immediate: bool,
}

/// 확장 후보. 키워드는 사용자가 정한 값이고 그 밖의 입력은 담지 않는다.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub index: usize,
    kw: Compiled,
    /// 구분 문자로 끝났으면 그 글자.
    delim: Option<char>,
    /// 키워드 바로 앞에 친 것이 글자 키였는가.
    after_letter: bool,
}

/// 실행할 치환.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub index: usize,
    /// 지울 글자 수 (자소 묶음).
    pub delete: usize,
    /// 지운 글자. 취소할 때 되돌린다 (FR-LAU-097).
    pub typed: String,
    /// 본문 뒤에 다시 넣을 구분 문자.
    pub delim: Option<char>,
}

/// 되돌리기 정보.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undo {
    pub typed: String,
    /// 넣은 글자 수 (자소 묶음).
    pub inserted: usize,
    /// 커서 뒤에 남은 글자 수.
    pub cursor_back: usize,
}

#[derive(Debug)]
pub enum KeyEvent {
    Expand(Candidate),
    Undo(Undo),
}

/// 키 사본을 받아 후보를 찾는 상태 기계.
#[derive(Debug, Default)]
pub struct Expander {
    /// 마지막 키 → 후보 (긴 것부터).
    by_last: HashMap<Stroke, Vec<Compiled>>,
    max: usize,
    buf: VecDeque<Stroke>,
    /// 버퍼에서 밀려난 마지막 키가 글자였는가.
    evicted_letter: bool,
    context: u32,
    undo: Option<Undo>,
}

impl Expander {
    pub fn new(snippets: &[Snippet]) -> Self {
        let mut e = Self::default();
        for (index, s) in snippets.iter().enumerate() {
            let Some((strokes, script)) = s.keyword.as_deref().and_then(keystrokes) else { continue };
            e.max = e.max.max(strokes.len());
            let Some(last) = strokes.last().copied() else { continue };
            let c = Compiled { index, script, strokes, immediate: s.expand == Trigger::Immediate };
            e.by_last.entry(last).or_default().push(c);
        }
        for v in e.by_last.values_mut() {
            v.sort_by_key(|c| std::cmp::Reverse(c.strokes.len()));
        }
        e
    }

    pub fn is_empty(&self) -> bool {
        self.by_last.is_empty()
    }

    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    /// 입력 위치가 바뀌었을 수 있다 (클릭, 포커스 변경).
    pub fn reset(&mut self) {
        self.buf.clear();
        self.evicted_letter = false;
        self.undo = None;
    }

    /// 확장이 끝난 뒤 부른다. 바로 다음 키가 Backspace면 취소한다.
    pub fn arm_undo(&mut self, u: Undo) {
        self.reset();
        self.undo = Some(u);
    }

    fn find(&self, immediate_only: bool) -> Option<(&Compiled, bool)> {
        let last = self.buf.back()?;
        self.by_last.get(last)?.iter().filter(|c| c.immediate || !immediate_only).find_map(|c| {
            let at = self.buf.len().checked_sub(c.strokes.len())?;
            if !self.buf.iter().skip(at).eq(c.strokes.iter()) {
                return None;
            }
            let after_letter = match at.checked_sub(1) {
                Some(p) => self.buf[p].is_letter(),
                None => self.evicted_letter,
            };
            Some((c, after_letter))
        })
    }

    pub fn on_key(&mut self, key: Key, mods: Mods, repeat: bool, context: u32) -> Option<KeyEvent> {
        if context != self.context {
            self.context = context;
            self.reset();
        }
        let undo = self.undo.take();
        if [Mods::CTRL, Mods::ALT, Mods::CMD].iter().any(|m| mods.contains(*m)) {
            self.reset();
            return None;
        }
        let shift = mods.contains(Mods::SHIFT);
        if key == Key::Backspace && !shift && !repeat && undo.is_some() {
            self.reset();
            return undo.map(KeyEvent::Undo);
        }
        let blank = match key {
            Key::Space => Some(' '),
            Key::Enter => Some('\n'),
            _ => None,
        };
        let stroke = Stroke { key, shift };
        let ch = blank.or_else(|| stroke.latin());
        // 화살표, Tab, Backspace, Esc 등은 입력 위치나 글자를 바꾼다.
        let Some(ch) = ch else {
            self.reset();
            return None;
        };
        // 이 키가 구분 문자로서 끝낸 키워드. 글자와 숫자는 구분 문자가 아니다.
        let by_delim = if ch.is_ascii_alphanumeric() {
            None
        } else {
            self.find(false).map(|(c, l)| (c.clone(), Some(ch), l))
        };
        if blank.is_some() {
            self.reset();
        } else {
            self.buf.push_back(stroke);
            while self.buf.len() > self.max {
                self.evicted_letter = self.buf.pop_front().is_some_and(Stroke::is_letter);
            }
        }
        let now = self.find(true).map(|(c, l)| (c.clone(), None, l));
        let (kw, delim, after_letter) = now.or(by_delim)?;
        Some(KeyEvent::Expand(Candidate { index: kw.index, kw, delim, after_letter }))
    }
}

impl Candidate {
    /// 지금 자판에서 치환해도 되는지, 몇 글자를 지울지 정한다.
    pub fn resolve(&self, layout: InputLayout, across_layouts: bool) -> Option<Plan> {
        let own = match self.kw.script {
            Script::Hangul => InputLayout::Dubeolsik,
            _ => InputLayout::Latin,
        };
        let effective = match layout {
            InputLayout::Other => return None,
            // 조합 상태를 알 수 없으면 구분 문자 방식으로만, 키워드 자신의 자판으로 본다 (§8.6).
            InputLayout::Unknown if self.delim.is_none() => return None,
            InputLayout::Unknown => own,
            l => l,
        };
        if !across_layouts && self.kw.script != Script::Neutral && effective != own {
            return None;
        }
        // 마지막 글자가 아직 조합 중인가. 그러면 구분 문자가 조합을 확정할 때까지 기다린다 (FR-LAU-093).
        let composing = effective == InputLayout::Dubeolsik && self.kw.strokes.last().is_some_and(|s| s.is_letter());
        match self.delim {
            None if composing => return None,
            // 즉시 방식은 마지막 글자에서 이미 처리했다.
            Some(_) if self.kw.immediate && !composing && layout != InputLayout::Unknown => return None,
            _ => {}
        }
        let typed = if effective == InputLayout::Dubeolsik {
            // 앞 글자와 한 음절로 합쳐질 수 있으면 지울 글자 수를 알 수 없다.
            // 자음+모음으로 시작하면 앞 음절에 붙어 있던 자음도 새 음절로 넘어온다.
            let first = self.kw.strokes.first().is_some_and(|s| s.is_letter());
            if self.after_letter && first && !starts_new_syllable(&self.kw.strokes) {
                return None;
            }
            dubeolsik_text(&self.kw.strokes)?
        } else {
            self.kw.strokes.iter().map(|s| s.latin()).collect::<Option<String>>()?
        };
        let delete = graphemes(&typed) + usize::from(self.delim.is_some());
        let mut original = typed;
        original.extend(self.delim);
        Some(Plan { index: self.index, delete, typed: original, delim: self.delim })
    }
}

fn starts_new_syllable(s: &[Stroke]) -> bool {
    let vowel = |s: &Stroke| {
        letter(s.key)
            .and_then(|c| x_hangul::qwerty_to_jamo(&c.to_string()))
            .and_then(|j| j.chars().next())
            .is_some_and(|c| !x_hangul::is_consonant(c))
    };
    s.len() >= 2 && s[1].is_letter() && !vowel(&s[0]) && vowel(&s[1])
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn sn(kw: &str, expand: Trigger) -> Snippet {
        Snippet { name: kw.into(), body: "본문".into(), keyword: Some(kw.into()), expand, ..Default::default() }
    }

    /// 키 이름 대신 US 배열 글자로 친다.
    fn feed(e: &mut Expander, s: &str) -> Vec<Candidate> {
        s.chars()
            .filter_map(|c| {
                let (key, shift) = match c {
                    ' ' => (Key::Space, false),
                    '\n' => (Key::Enter, false),
                    c => Stroke::of_ascii(c).map(|s| (s.key, s.shift)).unwrap(),
                };
                match e.on_key(key, if shift { Mods::SHIFT } else { Mods::NONE }, false, 0) {
                    Some(KeyEvent::Expand(c)) => Some(c),
                    _ => None,
                }
            })
            .collect()
    }

    fn plans(e: &mut Expander, s: &str, l: InputLayout) -> Vec<Plan> {
        feed(e, s).iter().filter_map(|c| c.resolve(l, true)).collect()
    }

    #[test]
    fn immediate_and_delimiter_fr_lau_091_094() {
        let mut e = Expander::new(&[sn(";addr", Trigger::Immediate), sn("sig", Trigger::Delimiter)]);
        let p = plans(&mut e, "hello ;addr", InputLayout::Latin);
        assert_eq!(p, vec![Plan { index: 0, delete: 5, typed: ";addr".into(), delim: None }]);
        for (d, ch) in [(" ", ' '), (".", '.'), ("\n", '\n')] {
            let p = plans(&mut e, &format!("sig{d}"), InputLayout::Latin);
            assert_eq!(p, vec![Plan { index: 1, delete: 4, typed: format!("sig{ch}"), delim: Some(ch) }]);
        }
        assert!(plans(&mut e, "sign ", InputLayout::Latin).is_empty(), "구분 문자 전에 이어지면 다른 낱말이다");
        // 대소문자(Shift)도 키의 일부다.
        assert!(plans(&mut e, ";Addr", InputLayout::Latin).is_empty());
    }

    #[test]
    fn never_during_composition_fr_lau_093() {
        let mut e = Expander::new(&[sn(";주소", Trigger::Delimiter), sn(";addr", Trigger::Immediate)]);
        // 조합이 확정되기 전에는 나오지 않는다.
        assert!(plans(&mut e, ";wnth", InputLayout::Dubeolsik).is_empty());
        // 받침이 붙어 다른 낱말이 되면 확장하지 않는다 (§11).
        assert!(plans(&mut e, "s ", InputLayout::Dubeolsik).is_empty());
        let p = plans(&mut e, ";wnth ", InputLayout::Dubeolsik);
        assert_eq!(p, vec![Plan { index: 0, delete: 4, typed: ";주소 ".into(), delim: Some(' ') }]);
        // 즉시 방식도 한글 상태에서는 확정될 때까지 기다린다.
        assert!(plans(&mut e, ";addr", InputLayout::Dubeolsik).is_empty());
        assert_eq!(plans(&mut e, " ", InputLayout::Dubeolsik)[0].typed, ";ㅁㅇㅇㄱ ");
        // 앞 음절과 합쳐질 수 있는 키워드는 건드리지 않는다. "가" + "ㅁㅇㅇㄱ"이면 "감ㅇㅇㄱ"이 된다.
        let mut e = Expander::new(&[sn("addr", Trigger::Delimiter)]);
        assert!(plans(&mut e, "rkaddr ", InputLayout::Dubeolsik).is_empty());
        assert_eq!(plans(&mut e, "addr ", InputLayout::Dubeolsik).len(), 1);
    }

    #[test]
    fn matches_across_layouts_fr_lau_095() {
        let s = [sn(";addr", Trigger::Immediate), sn("주소록", Trigger::Delimiter)];
        let mut e = Expander::new(&s);
        // 한글 키워드를 영문 상태에서
        assert_eq!(plans(&mut e, "wnthfhr ", InputLayout::Latin)[0].typed, "wnthfhr ");
        // 끄면 자기 자판에서만
        let c = feed(&mut e, "wnthfhr ");
        assert!(c[0].resolve(InputLayout::Latin, false).is_none());
        assert!(c[0].resolve(InputLayout::Dubeolsik, false).is_some());
        let c = feed(&mut e, ";addr ");
        assert!(c[0].resolve(InputLayout::Latin, false).is_some());
        assert!(c.iter().all(|c| c.resolve(InputLayout::Dubeolsik, false).is_none()));
    }

    #[test]
    fn unknown_layout_only_with_delimiter_fr_lau_093() {
        let mut e = Expander::new(&[sn(";addr", Trigger::Immediate)]);
        let c = feed(&mut e, ";addr ");
        assert_eq!(c.len(), 2);
        assert!(c[0].resolve(InputLayout::Unknown, true).is_none());
        assert_eq!(c[1].resolve(InputLayout::Unknown, true).unwrap().typed, ";addr ");
        assert!(c.iter().all(|c| c.resolve(InputLayout::Other, true).is_none()), "글자 수를 알 수 없는 입력기");
    }

    #[test]
    fn buffer_is_bounded_and_cleared_fr_lau_096() {
        let mut e = Expander::new(&[sn(";addr", Trigger::Immediate)]);
        feed(&mut e, "thequickbrownfox");
        assert_eq!(e.buffered(), 5, "가장 긴 키워드 길이만큼만");
        for (key, mods) in [
            (Key::Left, Mods::NONE),
            (Key::Tab, Mods::NONE),
            (Key::Backspace, Mods::NONE),
            (Key::C, Mods::CMD),
            (Key::Space, Mods::NONE),
        ] {
            feed(&mut e, ";add");
            e.on_key(key, mods, false, 0);
            assert_eq!(e.buffered(), 0, "{key:?}");
            assert!(feed(&mut e, "r").is_empty());
            e.reset();
        }
        // 활성 앱이 바뀌면 이어지지 않는다.
        feed(&mut e, ";add");
        assert!(e.on_key(Key::R, Mods::NONE, false, 1).is_none());
        // 키워드가 없으면 아무것도 두지 않는다.
        let mut e = Expander::new(&[]);
        feed(&mut e, "abc");
        assert!(e.is_empty() && e.buffered() == 0);
    }

    #[test]
    fn backspace_right_after_undoes_once_fr_lau_097() {
        let mut e = Expander::new(&[sn(";a", Trigger::Immediate)]);
        let u = Undo { typed: ";a".into(), inserted: 4, cursor_back: 0 };
        e.arm_undo(u.clone());
        assert!(matches!(e.on_key(Key::Backspace, Mods::NONE, false, 0), Some(KeyEvent::Undo(x)) if x == u));
        assert!(e.on_key(Key::Backspace, Mods::NONE, false, 0).is_none(), "한 번만");
        e.arm_undo(u.clone());
        e.on_key(Key::X, Mods::NONE, false, 0);
        assert!(e.on_key(Key::Backspace, Mods::NONE, false, 0).is_none(), "다른 키를 치면 취소할 수 없다");
        e.arm_undo(u);
        e.reset();
        assert!(e.on_key(Key::Backspace, Mods::NONE, false, 0).is_none());
    }

    #[test]
    fn longest_keyword_wins() {
        let mut e = Expander::new(&[sn("ddr", Trigger::Delimiter), sn(";addr", Trigger::Delimiter)]);
        assert_eq!(plans(&mut e, ";addr ", InputLayout::Latin)[0].index, 1);
    }

    /// 입력기를 흉내 낸 화면 글자.
    fn screen(s: &str, l: InputLayout) -> Option<String> {
        if l == InputLayout::Latin {
            return Some(s.to_string());
        }
        let strokes: Vec<Stroke> = s.chars().filter(|c| *c != ' ').map(|c| Stroke::of_ascii(c).unwrap()).collect();
        dubeolsik_text(&strokes)
    }

    proptest! {
        /// 무엇을 치다가 확장되든 앞 글은 그대로고 키워드만 본문으로 바뀐다 (§13 "중복·유실 없음").
        #[test]
        fn replacement_never_corrupts_text_fr_lau_093(
            prefix in "[a-z]{0,6}[;.]?",
            kw in "[;,]?[a-zRT]{1,6}[0-9]?",
            hangul in any::<bool>(),
            immediate in any::<bool>(),
        ) {
            let l = if hangul { InputLayout::Dubeolsik } else { InputLayout::Latin };
            let t = if immediate { Trigger::Immediate } else { Trigger::Delimiter };
            let mut e = Expander::new(&[sn(&kw, t)]);
            // 앞에서 확장이 끝난 자리와 겹치지 않게 키워드 전까지는 후보를 버린다.
            feed(&mut e, &prefix);
            for (i, c) in kw.chars().chain([' ']).enumerate() {
                let got = feed(&mut e, &c.to_string());
                let Some(p) = got.iter().find_map(|c| c.resolve(l, true)) else { continue };
                let typed_all: String = prefix.chars().chain(kw.chars().take(i + 1)).collect();
                let Some(before) = screen(&typed_all, l) else { break };
                let shown = if i == kw.chars().count() { format!("{before} ") } else { before };
                let n = shown.chars().count();
                prop_assert!(p.delete <= n);
                let kept: String = shown.chars().take(n - p.delete).collect();
                prop_assert!(shown.ends_with(&p.typed), "{shown:?} / {:?}", p.typed);
                // 남은 글은 키워드를 치지 않았을 때의 화면과 같다.
                let head = &typed_all[..typed_all.len() - kw.len().min(typed_all.len())];
                if i + 1 >= kw.len() {
                    prop_assert_eq!(Some(kept), screen(head, l));
                }
                break;
            }
        }
    }
}
