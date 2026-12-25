//! 되돌리기 스택 (FR-CMD-032, 033, 038, 039). 최근 50개, 재시작 시 비운다.

use std::collections::VecDeque;

use parking_lot::Mutex;
use x_core::{CommandId, Undo};

pub const UNDO_CAPACITY: usize = 50;

#[derive(Debug)]
pub struct UndoEntry {
    pub command: CommandId,
    pub undo: Undo,
}

#[derive(Debug, Default)]
pub struct UndoStack {
    entries: Mutex<VecDeque<UndoEntry>>,
}

impl UndoStack {
    pub fn push(&self, command: CommandId, undo: Undo) {
        let mut e = self.entries.lock();
        e.push_back(UndoEntry { command, undo });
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
}
