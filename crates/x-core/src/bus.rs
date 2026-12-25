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
    /// 누르고 있는 동안 유지하는 호출(단축키, `mode = "hold"` 버튼)의 키를 뗐다 (FR-INP-052).
    CommandReleased {
        command: String,
    },
    /// 입력 비상 해제가 걸렸다.
    InputBypassed,
    InputResumed,
    ConfigChanged,
}

#[derive(Clone, Debug)]
pub struct SignalBus {
    values: Arc<RwLock<BTreeMap<String, Value>>>,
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
        Self { values: Arc::default(), tx }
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
}
