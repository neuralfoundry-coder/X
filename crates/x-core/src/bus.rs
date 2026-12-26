//! 신호 저장소와 이벤트 버스. 신호 ID는 `env.<…>` 또는 `<모듈>.<…>` (18 §8.3).

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::RwLock;
use serde_json::Value;
use tokio::sync::broadcast;

/// 코어 이벤트.
#[derive(Clone, Debug, PartialEq)]
pub enum CoreEvent {
    Signal {
        id: String,
        value: Value,
    },
    ModuleState {
        module: String,
        state: String,
    },
    CommandRun {
        command: String,
        origin: String,
        ok: bool,
    },
    /// 사용자 쪽 표면(규칙과 코어 내부가 아닌 곳)의 호출이 실제로 실행한 커맨드.
    /// 프리셋, 매크로, 반복은 풀어서 하나씩 알린다 (FR-CTX-067).
    UserChanged {
        command: String,
    },
    /// 누르고 있는 동안 유지하는 호출(단축키, `mode = "hold"` 버튼)의 키를 뗐다 (FR-INP-052).
    CommandReleased {
        command: String,
    },
    /// 입력 비상 해제가 걸렸다.
    InputBypassed,
    InputResumed,
    ConfigChanged,
    /// 규칙이 참조하는 경계값이 바뀌었다 ([`SignalBus::boundaries`]).
    Boundaries {
        id: String,
    },
}

/// 신호의 어떤 변화를 누군가 기다리는가 (FR-CTX-005).
#[derive(Clone, Debug, PartialEq)]
pub enum Bounds {
    /// 모든 변화.
    All,
    /// 이 값들을 넘거나 닿거나 떠날 때만.
    At(Vec<f64>),
}

impl Bounds {
    pub fn merge(&mut self, other: Bounds) {
        match (&mut *self, other) {
            (Bounds::At(a), Bounds::At(b)) => {
                a.extend(b);
                a.sort_by(f64::total_cmp);
                a.dedup();
            }
            _ => *self = Bounds::All,
        }
    }

    /// 값이 `a`에서 `b`로 바뀌면 어느 비교든 결과가 달라질 수 있는가.
    pub fn crosses(&self, a: f64, b: f64) -> bool {
        match self {
            Bounds::All => a != b,
            Bounds::At(v) => v.iter().any(|t| a.total_cmp(t) != b.total_cmp(t)),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SignalBus {
    values: Arc<RwLock<BTreeMap<String, Value>>>,
    bounds: Arc<RwLock<BTreeMap<String, Bounds>>>,
    tx: broadcast::Sender<CoreEvent>,
}

impl Default for SignalBus {
    fn default() -> Self {
        Self::new()
    }
}

impl SignalBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self { values: Arc::default(), bounds: Arc::default(), tx }
    }

    /// 값이 바뀐 경우에만 알린다.
    pub fn set(&self, id: &str, value: Value) {
        {
            let mut v = self.values.write();
            if v.get(id) == Some(&value) {
                return;
            }
            v.insert(id.to_string(), value.clone());
        }
        let _ = self.tx.send(CoreEvent::Signal { id: id.to_string(), value });
    }

    pub fn get(&self, id: &str) -> Option<Value> {
        self.values.read().get(id).cloned()
    }

    pub fn list(&self, prefix: &str) -> Vec<(String, Value)> {
        self.values
            .read()
            .range(prefix.to_string()..)
            .take_while(|(k, _)| k.starts_with(prefix))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// 값을 없앤다 (모듈이 꺼졌을 때, FR-CTX-003). 구독자는 `null`을 받는다.
    pub fn remove(&self, id: &str) {
        if self.values.write().remove(id).is_some() {
            let _ = self.tx.send(CoreEvent::Signal { id: id.to_string(), value: Value::Null });
        }
    }

    /// 이 신호를 참조하는 규칙의 경계값. `None`이면 아무도 보지 않으므로 계산하지 않아도 된다.
    pub fn boundaries(&self, id: &str) -> Option<Bounds> {
        self.bounds.read().get(id).cloned()
    }

    /// 경계값을 등록하거나 지운다 (컨텍스트 엔진).
    pub fn set_boundaries(&self, id: &str, bounds: Option<Bounds>) {
        {
            let mut all = self.bounds.write();
            if all.get(id) == bounds.as_ref() {
                return;
            }
            match bounds {
                Some(b) => all.insert(id.to_string(), b),
                None => all.remove(id),
            };
        }
        let _ = self.tx.send(CoreEvent::Boundaries { id: id.to_string() });
    }

    pub fn emit(&self, ev: CoreEvent) {
        let _ = self.tx.send(ev);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CoreEvent> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_only_notifies_on_change() {
        let bus = SignalBus::new();
        let mut rx = bus.subscribe();
        bus.set("power.awake.active", Value::Bool(true));
        bus.set("power.awake.active", Value::Bool(true));
        bus.set("power.awake.display", Value::Bool(false));
        assert!(matches!(rx.try_recv(), Ok(CoreEvent::Signal { id, .. }) if id == "power.awake.active"));
        assert!(matches!(rx.try_recv(), Ok(CoreEvent::Signal { id, .. }) if id == "power.awake.display"));
        assert!(rx.try_recv().is_err());
        assert_eq!(bus.list("power.awake").len(), 2);
    }

    #[test]
    fn bounds_cross_only_at_thresholds() {
        let b = Bounds::At(vec![20.0, 25.0]);
        assert!(!b.crosses(50.0, 30.0));
        assert!(b.crosses(26.0, 25.0));
        assert!(b.crosses(20.0, 19.0));
        assert!(!b.crosses(19.0, 3.0));
        assert!(Bounds::All.crosses(1.0, 2.0));
    }
}
