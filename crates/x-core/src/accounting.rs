//! 모듈별 리소스 회계 (07 §5.5). 리소스 영수증과 성능 회귀 감시의 원천.

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::Mutex;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ModuleUsage {
    pub invocations: u64,
    /// 핸들러 실행 시간 합 (ns).
    pub handler_ns: u64,
    /// 타이머·이벤트로 깨어난 횟수.
    pub wakeups: u64,
    pub pal_calls: u64,
    pub panics: u64,
    pub tasks_spawned: u64,
}

#[derive(Debug, Default)]
pub struct Accounting {
    modules: Mutex<BTreeMap<String, ModuleUsage>>,
}

impl Accounting {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn account(self: &Arc<Self>, module: &str) -> ModuleAccount {
        ModuleAccount { acc: self.clone(), module: module.to_string() }
    }

    pub fn snapshot(&self) -> BTreeMap<String, ModuleUsage> {
        self.modules.lock().clone()
    }

    pub fn get(&self, module: &str) -> ModuleUsage {
        self.modules.lock().get(module).copied().unwrap_or_default()
    }

    fn update(&self, module: &str, f: impl FnOnce(&mut ModuleUsage)) {
        f(self.modules.lock().entry(module.to_string()).or_default());
    }
}

/// 모듈 하나의 회계 손잡이.
#[derive(Clone, Debug)]
pub struct ModuleAccount {
    acc: Arc<Accounting>,
    module: String,
}

impl ModuleAccount {
    pub fn invocation(&self, ns: u64) {
        self.acc.update(&self.module, |u| {
            u.invocations += 1;
            u.handler_ns += ns;
        });
    }
    pub fn wakeup(&self) {
        self.acc.update(&self.module, |u| u.wakeups += 1);
    }
    pub fn pal_call(&self) {
        self.acc.update(&self.module, |u| u.pal_calls += 1);
    }
    pub fn panic(&self) {
        self.acc.update(&self.module, |u| u.panics += 1);
    }
    pub fn task(&self) {
        self.acc.update(&self.module, |u| u.tasks_spawned += 1);
    }
    pub fn module(&self) -> &str {
        &self.module
    }
}
