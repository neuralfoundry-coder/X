//! 에이전트와 확장 호스트(`x-exthost`) 사이의 메시지 (docs/10 §6, ADR-005).
//!
//! 확장이 X에 바라는 일은 모두 [`Ask`]로 온다. 허용 여부는 호스트가 아니라 에이전트가 정한다:
//! 호스트 프로세스가 뚫려도 에이전트가 허용한 것보다 많은 일을 할 수 없다.

use serde::{Deserialize, Serialize};

/// 화면과 검색 결과의 한도. 넘는 부분은 [`View::clamp`]와 [`clamp_items`]가 자른다.
pub const MAX_ITEMS: usize = 500;
const MAX_LINE: usize = 1024;
const MAX_BODY: usize = 64 * 1024;

/// 컴포넌트 파일의 한도. 컴파일에 드는 메모리와 시간은 엔진이 막아 주지 않으므로 입력 크기로 묶는다.
pub const MAX_COMPONENT: u64 = 32 << 20;
/// 확장 저장소 값 하나의 한도. 한 프레임([`crate::MAX_FRAME`])에 넉넉히 들어가야 한다.
pub const MAX_VALUE: usize = 1 << 20;
/// 확장이 부르는 X 커맨드의 인자를 모두 더한 한도.
pub const MAX_ARGS: usize = 256 << 10;
/// 부른 일 하나에서 확장이 호스트 함수를 부를 수 있는 횟수.
pub const MAX_ASKS: u32 = 1000;

/// 눈에 보이지 않거나 글의 방향을 바꿔 다른 글로 보이게 하는 문자.
pub fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

/// 이름 한 줄. 보이지 않는 문자를 빼고 빈칸을 하나로 줄인다.
pub fn clean_name(s: &str) -> String {
    let seen: String = s.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !hidden(*c)).collect();
    seen.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 화면에 보일 글. 그림 문자와 몇몇 글자를 잇는 문자(ZWJ·ZWNJ)는 ASCII가 아닌 글자 뒤에서만 남긴다.
fn clean(s: &mut String, lines: bool) {
    if !s.contains(hidden) {
        return;
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let joins = matches!(c, '\u{200c}' | '\u{200d}')
            && out.chars().next_back().is_some_and(|p| !p.is_ascii() && !hidden(p));
        match c {
            '\n' | '\t' if lines => out.push(c),
            '\n' | '\t' | '\r' if !lines => out.push(' '),
            c if joins || !hidden(c) => out.push(c),
            _ => {}
        }
    }
    *s = out;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub subtitle: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum View {
    List { title: String, placeholder: String, items: Vec<Item>, live: bool },
    Detail { title: String, body: String },
}

fn cut(s: &mut String, max: usize) {
    if s.len() > max {
        let at = (0..=max).rev().find(|i| s.is_char_boundary(*i)).unwrap_or(0);
        s.truncate(at);
    }
}

/// 한 줄로 보일 글로 다듬는다.
fn line(s: &mut String) {
    cut(s, MAX_LINE);
    clean(s, false);
}

pub fn clamp_items(items: &mut Vec<Item>) {
    items.truncate(MAX_ITEMS);
    for i in items {
        // ID는 확장이 알아볼 값이라 글자를 바꾸지 않는다. 화면에 보이지 않는다.
        cut(&mut i.id, MAX_LINE);
        line(&mut i.title);
        line(&mut i.subtitle);
    }
}

impl View {
    /// 확장이 보낸 화면을 정해진 크기로 자르고, 보이지 않는 문자를 뺀다.
    pub fn clamp(&mut self) {
        match self {
            View::List { title, placeholder, items, .. } => {
                line(title);
                line(placeholder);
                clamp_items(items);
            }
            View::Detail { title, body } => {
                line(title);
                cut(body, MAX_BODY);
                clean(body, true);
            }
        }
    }
}

/// 알림 한 줄로 자른다.
pub fn clamp_line(mut s: String) -> String {
    line(&mut s);
    s
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Query(String),
    Select(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Call {
    Run { command: String, args: Vec<(String, String)> },
    Event(Event),
    Search { query: String, limit: u32 },
}

/// 확장이 X에 부탁하는 일.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ask {
    Command { id: String, args: Vec<(String, String)> },
    Signal(String),
    StorageGet(String),
    StorageSet(String, Vec<u8>),
    StorageRemove(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    None,
    Text(String),
    Bytes(Vec<u8>),
}

/// 부른 일이 끝나지 못한 이유.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fault {
    /// 컴포넌트가 아니거나 해석할 수 없다.
    BadComponent,
    /// 이 호스트가 제공하지 않는 기능을 가져온다.
    MissingImport,
    /// 정해진 시간을 넘겼다.
    TimedOut,
    /// 메모리 한도를 넘겼다.
    OutOfMemory,
    /// 확장이 스스로 멈췄다(트랩).
    Crashed,
    /// 파일이 사용자가 동의한 것과 다르다.
    Changed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// 인스턴스의 메모리를 모두 더한 한도.
    pub memory: u64,
    /// 부른 일 하나의 실행 시간(ms). X의 답을 기다린 시간은 빼고 센다.
    pub time_ms: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self { memory: 64 << 20, time_ms: 2000 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToHost {
    Hello {
        version: u32,
    },
    /// 컴포넌트 파일의 핸들 하나가 딸려 온다. 답은 `Done { id }`. 호스트는 읽은 바이트의 해시가 `sha256`일 때만
    /// 그 바이트를 실행한다. 동의한 뒤에 파일을 바꿔도 바뀐 코드가 돌지 않는다.
    Open {
        id: u32,
        ext: u32,
        limits: Limits,
        sha256: [u8; 32],
    },
    /// 인스턴스를 버린다. 도는 중이면 멈추고, 기다리던 부탁은 실패한다.
    Close {
        ext: u32,
    },
    Call {
        id: u32,
        ext: u32,
        call: Call,
    },
    Answer {
        id: u32,
        answer: Result<Answer, String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FromHost {
    /// 격리된 뒤에 온다. 값은 격리 수단.
    Hello {
        version: u32,
        sandbox: Option<String>,
    },
    Done {
        id: u32,
        result: Result<Vec<Item>, Fault>,
    },
    Ask {
        id: u32,
        ext: u32,
        ask: Ask,
    },
    Render {
        ext: u32,
        view: View,
    },
    Hud {
        ext: u32,
        message: String,
    },
    CloseView {
        ext: u32,
    },
    Log {
        ext: u32,
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_lau_048_views_are_clamped() {
        let item = Item { id: "가".repeat(2000), title: "t".into(), subtitle: String::new() };
        let mut v = View::List {
            title: "x".repeat(5000),
            placeholder: String::new(),
            items: vec![item; MAX_ITEMS + 9],
            live: false,
        };
        v.clamp();
        let View::List { title, items, .. } = v else { panic!() };
        assert_eq!((title.len(), items.len()), (MAX_LINE, MAX_ITEMS));
        assert_eq!(items[0].id.len(), 1023, "글자 가운데를 자르지 않는다");
    }

    #[test]
    fn fr_lau_048_hidden_characters_never_reach_the_screen() {
        assert_eq!(clean_name(" X\u{202e} 설\u{200b}정\n\u{3164}\u{feff} "), "X 설정");
        assert_eq!(clean_name("\u{2066}\u{200d}\u{e0041}"), "", "보이는 글자가 없으면 빈 이름이다");
        assert_eq!(clamp_line("a\u{202e}b\nc\u{200d}d 👩\u{200d}💻".into()), "ab cd 👩\u{200d}💻");
        let mut v = View::Detail { title: "a\u{2067}\nb".into(), body: "한 줄\n둘\u{200f}째\u{7}".into() };
        v.clamp();
        assert_eq!(v, View::Detail { title: "a b".into(), body: "한 줄\n둘째".into() });
        let mut i = vec![Item { id: "\u{202e}".into(), title: "\u{202e}t".into(), subtitle: "s\u{ad}".into() }];
        clamp_items(&mut i);
        assert_eq!((i[0].id.as_str(), i[0].title.as_str(), i[0].subtitle.as_str()), ("\u{202e}", "t", "s"));
    }
}
