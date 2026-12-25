//! 에이전트와 확장 호스트(`x-exthost`) 사이의 메시지 (docs/10 §6, ADR-005).
//!
//! 확장이 X에 바라는 일은 모두 [`Ask`]로 온다. 허용 여부는 호스트가 아니라 에이전트가 정한다:
//! 호스트 프로세스가 뚫려도 에이전트가 허용한 것보다 많은 일을 할 수 없다.

use serde::{Deserialize, Serialize};

/// 화면과 검색 결과의 한도. 넘는 부분은 [`View::clamp`]와 [`clamp_items`]가 자른다.
pub const MAX_ITEMS: usize = 500;
const MAX_LINE: usize = 1024;
const MAX_BODY: usize = 64 * 1024;

/// 컴포넌트 파일의 한도.
pub const MAX_COMPONENT: u64 = 64 << 20;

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

pub fn clamp_items(items: &mut Vec<Item>) {
    items.truncate(MAX_ITEMS);
    for i in items {
        for s in [&mut i.id, &mut i.title, &mut i.subtitle] {
            cut(s, MAX_LINE);
        }
    }
}

impl View {
    /// 확장이 보낸 화면을 정해진 크기로 자른다.
    pub fn clamp(&mut self) {
        match self {
            View::List { title, placeholder, items, .. } => {
                cut(title, MAX_LINE);
                cut(placeholder, MAX_LINE);
                clamp_items(items);
            }
            View::Detail { title, body } => {
                cut(title, MAX_LINE);
                cut(body, MAX_BODY);
            }
        }
    }
}

/// 알림 한 줄로 자른다.
pub fn clamp_line(mut s: String) -> String {
    cut(&mut s, MAX_LINE);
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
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
    /// 컴포넌트 파일의 핸들 하나가 딸려 온다. 답은 `Done { id }`.
    Open {
        id: u32,
        ext: u32,
        limits: Limits,
    },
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
}
