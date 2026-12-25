//! 모듈별 비동기 작업 집합. 패닉 격리와 리소스 회계의 단위다 (07 §5.4).

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures::FutureExt;
use parking_lot::Mutex;
use tokio::task::AbortHandle;

use crate::accounting::ModuleAccount;

/// 패닉이 나면 부르는 콜백 (모듈 관리자가 Faulted로 보낸다).
pub type PanicHook = Arc<dyn Fn(&str, String) + Send + Sync>;

#[derive(Clone)]
pub struct TaskSet {
    module: &'static str,
    handles: Arc<Mutex<Vec<AbortHandle>>>,
    on_panic: PanicHook,
    account: ModuleAccount,
    runtime: tokio::runtime::Handle,
}

impl std::fmt::Debug for TaskSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskSet").field("module", &self.module).finish_non_exhaustive()
    }
}

pub fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic".to_string()
    }
}

impl TaskSet {
    pub fn new(
        module: &'static str,
        on_panic: PanicHook,
        account: ModuleAccount,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        Self { module, handles: Arc::default(), on_panic, account, runtime }
    }

    /// 모듈 작업을 띄운다. 패닉은 경계에서 잡아 모듈만 Faulted로 보낸다.
    pub fn spawn<F>(&self, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.account.task();
        let module = self.module;
        let on_panic = self.on_panic.clone();
        let account = self.account.clone();
        let h = self.runtime.spawn(async move {
            if let Err(p) = AssertUnwindSafe(account.meter(fut)).catch_unwind().await {
                account.panic();
                on_panic(module, panic_message(p.as_ref()));
            }
        });
        let mut hs = self.handles.lock();
        hs.retain(|h| !h.is_finished());
        hs.push(h.abort_handle());
    }

    pub fn abort_all(&self) {
        for h in self.handles.lock().drain(..) {
            h.abort();
        }
    }

    pub fn live(&self) -> usize {
        let mut hs = self.handles.lock();
        hs.retain(|h| !h.is_finished());
        hs.len()
    }
}
