//! 신호 저장소 (specs/09 §4.1, §8.3). 안정화가 끝난 값만 내보내고, 같은 순간의 변화는 묶는다.
//!
//! 시각은 부르는 쪽이 준다(밀리초). 저장소는 타이머를 갖지 않는다.

use std::collections::BTreeMap;

use x_core::bus::Bounds;
use x_pal::Capability;

use crate::catalog;
use crate::eval::Snapshot;
use crate::value::Value;

/// 이 안에 함께 확정될 변화는 한 번에 묶어 평가한다.
const BATCH_MS: u64 = 50;

/// 확정된 변화 하나.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub id: String,
    pub from: Option<Value>,
    pub to: Option<Value>,
    /// 이 변화를 일으킨 것으로 보이는 규칙의 사슬 (FR-CTX-062).
    pub chain: Vec<String>,
}

#[derive(Clone, Debug)]
struct Pending {
    value: Option<Value>,
    due: u64,
    chain: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub value: Option<Value>,
    /// 유닉스 초.
    pub changed_at: i64,
    pub capability: Capability,
    settle_ms: u64,
    bounds: Bounds,
    /// 첫 값을 받았는가.
    seen: bool,
    pending: Option<Pending>,
}

#[derive(Clone, Debug, Default)]
pub struct SignalStore {
    entries: BTreeMap<String, Entry>,
    settle: BTreeMap<String, u64>,
}

impl Snapshot for SignalStore {
    fn value(&self, id: &str) -> Option<Value> {
        self.entries.get(id)?.value.clone()
    }
}

impl SignalStore {
    /// `[context.settle]` 덮어쓰기.
    pub fn set_settle(&mut self, by_id: BTreeMap<String, u64>) {
        self.settle = by_id;
        for (id, e) in &mut self.entries {
            e.settle_ms = Self::settle_of(&self.settle, id);
        }
    }

    fn settle_of(over: &BTreeMap<String, u64>, id: &str) -> u64 {
        over.get(id).copied().or_else(|| catalog::find(id).map(|s| s.settle_ms)).unwrap_or(0)
    }

    /// 참조하는 신호와 경계값을 바꾼다. 새로 참조된 신호를 돌려준다 (FR-CTX-004).
    pub fn set_refs(&mut self, refs: &BTreeMap<String, Bounds>) -> Vec<String> {
        self.entries.retain(|id, _| refs.contains_key(id));
        let mut added = Vec::new();
        for (id, b) in refs {
            if let Some(e) = self.entries.get_mut(id) {
                e.bounds = b.clone();
                continue;
            }
            added.push(id.clone());
            let entry = Entry {
                value: None,
                changed_at: 0,
                capability: Capability::available(),
                settle_ms: Self::settle_of(&self.settle, id),
                bounds: b.clone(),
                seen: false,
                pending: None,
            };
            self.entries.insert(id.clone(), entry);
        }
        added
    }

    pub fn contains(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.get(id)
    }

    pub fn bounds(&self, id: &str) -> Option<&Bounds> {
        self.entries.get(id).map(|e| &e.bounds)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Entry)> {
        self.entries.iter()
    }

    /// 아직 첫 값을 받지 못한, 쓸 수 있는 신호가 있는가 (FR-CTX-065).
    pub fn waiting_first(&self) -> bool {
        self.entries.values().any(|e| !e.seen && e.capability.is_available())
    }

    /// 사용 가능 상태를 바꾼다. 바뀌었으면 true. 쓸 수 없게 되면 값도 사라진다.
    pub fn set_capability(&mut self, id: &str, cap: Capability) -> bool {
        let Some(e) = self.entries.get_mut(id) else { return false };
        if e.capability == cap {
            return false;
        }
        if !cap.is_available() {
            e.value = None;
            e.pending = None;
            e.seen = false;
        }
        e.capability = cap;
        true
    }

    /// 원천이 본 값. 안정화 시간이 지나야 확정된다. 그 전에 되돌아오면 없던 일이다 (FR-CTX-060).
    pub fn offer(&mut self, id: &str, value: Option<Value>, now: u64, unix: i64, chain: &[String]) {
        let Some(e) = self.entries.get_mut(id) else { return };
        if value == e.value && e.seen {
            e.pending = None;
            return;
        }
        // 경계를 넘지 않은 수치 변화는 값만 바꾸고 알리지 않는다 (FR-CTX-005).
        if let (Some(a), Some(b)) = (e.value.as_ref().and_then(Value::num), value.as_ref().and_then(Value::num))
            && !e.bounds.crosses(a, b)
        {
            e.value = value;
            e.changed_at = unix;
            e.pending = None;
            return;
        }
        match &e.pending {
            Some(p) if p.value == value => {}
            // 첫 값은 기다리지 않는다.
            _ => {
                let due = if e.seen { now + e.settle_ms } else { now };
                e.pending = Some(Pending { value, due, chain: chain.to_vec() });
            }
        }
    }

    /// 확정할 때가 된 가장 이른 시각.
    pub fn next_due(&self) -> Option<u64> {
        self.entries.values().filter_map(|e| e.pending.as_ref().map(|p| p.due)).min()
    }

    /// 때가 된 변화를 확정한다. `all`이면 기다리는 것을 모두 확정한다 (깨어난 뒤).
    pub fn flush(&mut self, now: u64, unix: i64, all: bool) -> Vec<Change> {
        if !all && self.next_due().is_none_or(|d| d > now) {
            return vec![];
        }
        let mut out = Vec::new();
        for (id, e) in &mut self.entries {
            if !e.pending.as_ref().is_some_and(|p| all || p.due <= now + BATCH_MS) {
                continue;
            }
            let Some(p) = e.pending.take() else { continue };
            let from = std::mem::replace(&mut e.value, p.value);
            e.seen = true;
            e.changed_at = unix;
            out.push(Change { id: id.clone(), from, to: e.value.clone(), chain: p.chain });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(refs: &[(&str, Bounds)]) -> SignalStore {
        let mut s = SignalStore::default();
        s.set_refs(&refs.iter().map(|(k, b)| (k.to_string(), b.clone())).collect());
        s
    }

    #[test]
    fn fr_ctx_001_entry_keeps_value_time_and_capability() {
        let mut s = store(&[("env.power.source", Bounds::All)]);
        assert!(s.waiting_first());
        s.offer("env.power.source", Some(Value::str("ac")), 0, 100, &[]);
        assert_eq!(s.flush(0, 100, false).len(), 1);
        let e = s.get("env.power.source").unwrap();
        assert_eq!((e.value.clone(), e.changed_at, e.capability.is_available()), (Some(Value::str("ac")), 100, true));
        // 쓸 수 없게 되면 값도 믿지 않는다.
        assert!(s.set_capability("env.power.source", Capability::unsupported("x")));
        assert_eq!(s.value("env.power.source"), None);
    }

    #[test]
    fn fr_ctx_006_060_value_must_hold_for_the_settle_time() {
        let mut s = store(&[("env.power.source", Bounds::All)]);
        s.offer("env.power.source", Some(Value::str("ac")), 0, 0, &[]);
        s.flush(0, 0, false);
        s.offer("env.power.source", Some(Value::str("battery")), 1_000, 1, &[]);
        assert!(s.flush(2_900, 2, false).is_empty());
        s.offer("env.power.source", Some(Value::str("ac")), 2_950, 2, &[]);
        assert_eq!(s.next_due(), None);
        assert!(s.flush(10_000, 10, false).is_empty());
        s.offer("env.power.source", Some(Value::str("battery")), 11_000, 11, &[]);
        assert_eq!(s.flush(13_000, 13, false)[0].to, Some(Value::str("battery")));
    }

    #[test]
    fn fr_ctx_006_settle_can_be_overridden() {
        let mut s = store(&[("env.power.source", Bounds::All)]);
        s.set_settle([("env.power.source".to_string(), 7_000)].into());
        s.offer("env.power.source", Some(Value::str("ac")), 0, 0, &[]);
        s.flush(0, 0, false);
        s.offer("env.power.source", Some(Value::str("battery")), 0, 0, &[]);
        assert_eq!(s.next_due(), Some(7_000));
    }

    #[test]
    fn fr_ctx_005_numeric_change_inside_bounds_is_silent() {
        let mut s = store(&[("env.battery.percent", Bounds::At(vec![20.0, 25.0]))]);
        s.offer("env.battery.percent", Some(Value::Int(90)), 0, 0, &[]);
        s.flush(0, 0, false);
        s.offer("env.battery.percent", Some(Value::Int(40)), 1, 1, &[]);
        assert_eq!(s.next_due(), None);
        assert_eq!(s.value("env.battery.percent"), Some(Value::Int(40)));
        s.offer("env.battery.percent", Some(Value::Int(20)), 2, 2, &[]);
        assert_eq!(s.flush(2, 2, false).len(), 1);
    }

    #[test]
    fn fr_ctx_060_changes_due_together_are_one_batch() {
        let mut s = store(&[("env.display.count", Bounds::All), ("env.power.source", Bounds::All)]);
        s.offer("env.display.count", Some(Value::Int(1)), 0, 0, &[]);
        s.offer("env.power.source", Some(Value::str("battery")), 0, 0, &[]);
        assert_eq!(s.flush(0, 0, false).len(), 2);
        s.offer("env.display.count", Some(Value::Int(2)), 1_000, 1, &[]);
        s.offer("env.power.source", Some(Value::str("ac")), 2_020, 2, &[]);
        assert_eq!(s.flush(4_000, 4, false).len(), 2);
    }
}
