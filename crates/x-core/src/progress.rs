//! 오래 걸리는 커맨드의 진행률과 취소 (FR-CMD-034).
//!
//! 디스패처가 호출마다 하나를 만들어 `InvocationContext`에 싣는다. 디스패처를 거치지 않은 호출에서는
//! 아무 일도 하지 않으므로 핸들러는 있는지 따지지 않고 부른다.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Notify;
use x_i18n::LocalizedText;

/// 진행 상황 한 번.
#[derive(Clone, Debug, PartialEq)]
pub struct ProgressUpdate {
    /// 0–1. 전체 양을 모르면 `None`.
    pub fraction: Option<f32>,
    pub text: Option<LocalizedText>,
}

pub type ProgressFn = Box<dyn Fn(ProgressUpdate) + Send + Sync>;

struct Inner {
    report: ProgressFn,
    cancelled: AtomicBool,
    notify: Notify,
}

/// 진행률 보고와 취소 확인 손잡이.
#[derive(Clone, Default)]
pub struct Progress(Option<Arc<Inner>>);

impl std::fmt::Debug for Progress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Progress").field(&self.0.is_some()).finish()
    }
}

/// 손잡이는 호출의 내용이 아니므로 비교에서 뺀다.
impl PartialEq for Progress {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Progress {
    pub fn new(report: ProgressFn) -> Self {
        Self(Some(Arc::new(Inner { report, cancelled: AtomicBool::new(false), notify: Notify::new() })))
    }

    /// 진행률을 알린다. 범위를 벗어난 값은 잘라 쓴다.
    pub fn report(&self, fraction: Option<f32>, text: Option<LocalizedText>) {
        if let Some(i) = &self.0 {
            let fraction = fraction.filter(|f| f.is_finite()).map(|f| f.clamp(0.0, 1.0));
            (i.report)(ProgressUpdate { fraction, text });
        }
    }

    pub fn cancel(&self) {
        if let Some(i) = &self.0 {
            i.cancelled.store(true, Ordering::SeqCst);
            i.notify.notify_waiters();
        }
    }

    /// 취소 요청이 왔는가. 핸들러는 단계 사이에서 확인하고 `CommandError::Cancelled`로 끝낸다.
    pub fn is_cancelled(&self) -> bool {
        self.0.as_ref().is_some_and(|i| i.cancelled.load(Ordering::SeqCst))
    }

    /// 취소될 때까지 기다린다. `select!`의 한 갈래로 쓴다.
    pub async fn cancelled(&self) {
        let Some(i) = &self.0 else { return std::future::pending().await };
        loop {
            let n = i.notify.notified();
            tokio::pin!(n);
            n.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            n.await;
        }
    }
}
