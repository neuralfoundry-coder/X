//! 되돌리기 (FR-CMD-032, 033, 038, 039). 사용자 스택은 최근 50개, 재시작 시 비운다.
//! 규칙이 실행한 것은 표(token)로 따로 들고 있다가 규칙이 이탈할 때 쓴다.

use std::collections::{BTreeMap, VecDeque};

use parking_lot::Mutex;
use x_core::{CommandId, CommandSpec, Undo, UndoSupport};

pub const UNDO_CAPACITY: usize = 50;
/// 규칙이 찾아가지 않은 표가 끝없이 쌓이지 않게 하는 상한.
pub const RULE_UNDO_CAPACITY: usize = 500;

/// 되돌리기의 주인.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoOwner {
    User,
    Rule(String),
}

#[derive(Debug)]
pub struct UndoEntry {
    pub command: CommandId,
    pub owner: UndoOwner,
    pub undo: Undo,
}

#[derive(Debug)]
struct RuleEntry {
    entry: UndoEntry,
    /// 이 커맨드가 바꾼 대상.
    touches: Touches,
    /// 그 뒤에 사용자가 같은 대상을 바꿨다. 되돌리면 사용자의 값을 덮어쓴다.
    superseded: bool,
}

/// 커맨드가 바꾸는 대상: 같은 묶음(`모듈.그룹`)이거나 선언한 신호가 겹치면 같은 대상으로 본다.
#[derive(Clone, Debug)]
struct Touches {
    groups: Vec<String>,
    signals: Vec<String>,
    /// 자기 요청만 없애는 되돌리기는 사용자의 값을 건드리지 않으므로 무효가 되지 않는다.
    owner_scoped: bool,
}

impl Touches {
    fn of(specs: &[CommandSpec]) -> Self {
        let group = |s: &CommandSpec| {
            let id = s.id.as_str();
            id.rsplit_once('.').map_or(id, |(g, _)| g).to_string()
        };
        Self {
            groups: specs.iter().map(group).collect(),
            signals: specs.iter().flat_map(|s| s.affects_signals.clone()).collect(),
            owner_scoped: !specs.is_empty() && specs.iter().all(|s| s.undo == UndoSupport::OwnerScoped),
        }
    }

    fn overlaps(&self, o: &Touches) -> bool {
        self.groups.iter().any(|g| o.groups.contains(g)) || self.signals.iter().any(|s| o.signals.contains(s))
    }
}

/// 표로 꺼낸 결과.
#[derive(Debug)]
pub enum RuleUndo {
    Run(UndoEntry),
    /// 사용자가 손으로 바꿨으므로 그대로 둔다.
    Superseded,
}

#[derive(Debug, Default)]
pub struct UndoStack {
    entries: Mutex<VecDeque<UndoEntry>>,
    rules: Mutex<(u64, BTreeMap<u64, RuleEntry>)>,
}

impl UndoStack {
    pub fn push(&self, command: CommandId, undo: Undo) {
        let mut e = self.entries.lock();
        e.push_back(UndoEntry { command, owner: UndoOwner::User, undo });
        while e.len() > UNDO_CAPACITY {
            e.pop_front();
        }
    }

    /// 꺼낸 항목을 제자리에 돌려놓는다.
    pub fn restore(&self, entry: UndoEntry) {
        self.entries.lock().push_back(entry);
    }

    pub fn pop(&self) -> Option<UndoEntry> {
        self.entries.lock().pop_back()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        self.entries.lock().clear();
    }

    /// 규칙의 되돌리기를 맡기고 표를 받는다. `targets`는 실제로 실행된 커맨드들이다(매크로면 여럿).
    pub fn hold(&self, rule: &str, command: CommandId, targets: &[CommandSpec], undo: Undo) -> u64 {
        let mut g = self.rules.lock();
        g.0 += 1;
        let token = g.0;
        let entry = UndoEntry { command, owner: UndoOwner::Rule(rule.to_string()), undo };
        g.1.insert(token, RuleEntry { entry, touches: Touches::of(targets), superseded: false });
        while g.1.len() > RULE_UNDO_CAPACITY {
            g.1.pop_first();
        }
        token
    }

    pub fn take(&self, token: u64) -> Option<RuleUndo> {
        let e = self.rules.lock().1.remove(&token)?;
        Some(if e.superseded { RuleUndo::Superseded } else { RuleUndo::Run(e.entry) })
    }

    /// 실패해서 다시 시도할 수 있게 같은 표로 돌려놓는다.
    pub fn put_back(&self, token: u64, targets: &[CommandSpec], entry: UndoEntry) {
        self.rules.lock().1.insert(token, RuleEntry { entry, touches: Touches::of(targets), superseded: false });
    }

    /// 사용자가 이 커맨드로 값을 바꿨다. 같은 대상을 바꾼 규칙의 되돌리기를 무효로 한다.
    pub fn user_changed(&self, spec: &CommandSpec) {
        let t = Touches::of(std::slice::from_ref(spec));
        for e in self.rules.lock().1.values_mut() {
            if !e.touches.owner_scoped && e.touches.overlaps(&t) {
                e.superseded = true;
            }
        }
    }

    pub fn held(&self) -> usize {
        self.rules.lock().1.len()
    }
}
