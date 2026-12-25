//! 복구 장부와 모듈 상태 저장 인터페이스. 구현은 `x-store`(SQLite)에 있다.

use std::collections::BTreeMap;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 복구 장부 한 줄 (09 §6.1). 모듈이 시스템 상태를 바꾸기 전에 원래 값을 적는다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub module: String,
    pub kind: String,
    pub original: Value,
    pub applied_at: i64,
}

pub trait Ledger: Send + Sync {
    /// 원래 값을 적는다. 같은 (모듈, 종류)가 이미 있으면 **처음 값을 유지**한다.
    fn record(&self, module: &str, kind: &str, original: Value) -> Result<(), String>;
    fn entries(&self, module: &str) -> Vec<LedgerEntry>;
    fn all(&self) -> Vec<LedgerEntry>;
    /// 복구가 끝났거나 사용자가 원래대로 돌려놓았을 때 지운다.
    fn clear(&self, module: &str, kind: &str);
}

/// 모듈별 작은 상태 (세션 복원, 학습 등). 설정이 아니다.
pub trait StateStore: Send + Sync {
    fn get(&self, module: &str, key: &str) -> Option<Value>;
    fn set(&self, module: &str, key: &str, value: Value);
    fn remove(&self, module: &str, key: &str);
    /// 커맨드가 아닌 일을 활동 기록에 남긴다 (알림 발동 등). `what`은 커맨드 ID 꼴이다.
    fn log_activity(&self, _what: &str, _origin: &str, _status: &str, _message: Option<&str>) {}
    /// 지표 기록 저장소. 없으면 메모리에만 남는다.
    fn metrics(&self) -> Option<&dyn crate::metrics::MetricStore> {
        None
    }
    /// 입력 장치 표 (specs/07 §8.8). 없는 저장소는 `None`.
    fn input_devices(&self) -> Option<&dyn crate::input_store::InputDeviceStore> {
        None
    }
}

/// 메모리 구현 (테스트).
#[derive(Debug, Default)]
pub struct MemoryStore {
    ledger: Mutex<BTreeMap<(String, String), LedgerEntry>>,
    state: Mutex<BTreeMap<(String, String), Value>>,
    devices: Mutex<BTreeMap<String, crate::input_store::DeviceRecord>>,
}

impl crate::input_store::InputDeviceStore for MemoryStore {
    fn devices(&self) -> Vec<crate::input_store::DeviceRecord> {
        self.devices.lock().values().cloned().collect()
    }
    fn device_seen(&self, d: &crate::input_store::DeviceRecord) -> Result<(), String> {
        let mut m = self.devices.lock();
        let alias = m.get(&d.key).map_or(d.alias.clone(), |o| o.alias.clone());
        m.insert(d.key.clone(), crate::input_store::DeviceRecord { alias, ..d.clone() });
        Ok(())
    }
    fn set_device_alias(&self, key: &str, alias: Option<&str>) -> Result<bool, String> {
        Ok(self.devices.lock().get_mut(key).map(|d| d.alias = alias.map(String::from)).is_some())
    }
    fn forget_device(&self, key: &str) -> Result<bool, String> {
        Ok(self.devices.lock().remove(key).is_some())
    }
}

impl Ledger for MemoryStore {
    fn record(&self, module: &str, kind: &str, original: Value) -> Result<(), String> {
        self.ledger.lock().entry((module.into(), kind.into())).or_insert_with(|| LedgerEntry {
            module: module.into(),
            kind: kind.into(),
            original,
            applied_at: crate::unix_now(),
        });
        Ok(())
    }
    fn entries(&self, module: &str) -> Vec<LedgerEntry> {
        self.ledger.lock().values().filter(|e| e.module == module).cloned().collect()
    }
    fn all(&self) -> Vec<LedgerEntry> {
        self.ledger.lock().values().cloned().collect()
    }
    fn clear(&self, module: &str, kind: &str) {
        self.ledger.lock().remove(&(module.into(), kind.into()));
    }
}

impl StateStore for MemoryStore {
    fn get(&self, module: &str, key: &str) -> Option<Value> {
        self.state.lock().get(&(module.into(), key.into())).cloned()
    }
    fn set(&self, module: &str, key: &str, value: Value) {
        self.state.lock().insert((module.into(), key.into()), value);
    }
    fn remove(&self, module: &str, key: &str) {
        self.state.lock().remove(&(module.into(), key.into()));
    }
    fn input_devices(&self) -> Option<&dyn crate::input_store::InputDeviceStore> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_keeps_first_original() {
        let s = MemoryStore::default();
        s.record("input", "pointer", Value::from(0.3)).unwrap();
        s.record("input", "pointer", Value::from(0.9)).unwrap();
        assert_eq!(s.entries("input")[0].original, Value::from(0.3));
        s.clear("input", "pointer");
        assert!(s.entries("input").is_empty());
    }
}
