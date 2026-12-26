//! 시작 표식, 연속 크래시 감지와 안전 모드 (07 §10), 감시 스레드.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 5분 안에 3회 크래시하면 안전 모드.
pub const CRASH_WINDOW_S: i64 = 300;
pub const CRASH_LIMIT: usize = 3;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct LaunchState {
    /// 정상 종료 없이 끝난 실행의 시작 시각.
    pub crashes: Vec<i64>,
    /// 크래시 직전에 로드 중이던 모듈.
    pub loading: Option<String>,
    /// 안전 모드에서 마지막으로 다시 켠 모듈. 정상 종료하면 지운다.
    #[serde(default)]
    pub trying: Option<String>,
}

#[derive(Debug)]
pub struct LaunchInfo {
    pub crashed: bool,
    pub safe_mode: bool,
    pub reason: Option<String>,
    pub suspect: Option<String>,
    /// 안전 모드로 들어오며 되돌린 모듈.
    pub reverted: Vec<String>,
    /// 안전 모드에서 다시 켠 뒤 크래시한 모듈. 시작하면서 이 모듈만 끈다.
    pub blamed: Option<String>,
}

fn running_marker(data: &Path) -> PathBuf {
    data.join("running")
}

fn state_file(data: &Path) -> PathBuf {
    data.join("launches.json")
}

/// 시작할 때 부른다. 표식으로 직전 실행의 크래시 여부를 판단한다.
pub fn on_start(data: &Path, safe_mode_marker: &Path) -> LaunchInfo {
    let now = x_core::unix_now();
    let mut st: LaunchState =
        fs::read(state_file(data)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let crashed = running_marker(data).exists();
    if crashed {
        st.crashes.push(now);
    }
    st.crashes.retain(|t| now - t <= CRASH_WINDOW_S);
    let forced = safe_mode_marker.exists();
    if forced {
        let _ = fs::remove_file(safe_mode_marker);
    }
    let trying = st.trying.take().filter(|_| crashed);
    let blamed = trying.map(|t| st.loading.clone().unwrap_or(t));
    let safe = forced || blamed.is_some() || st.crashes.len() >= CRASH_LIMIT;
    let reason = if forced {
        Some("safe_mode.reason.requested".to_string())
    } else if safe {
        Some("safe_mode.reason.crashes".to_string())
    } else {
        None
    };
    let suspect = st.loading.take();
    let _ = fs::write(state_file(data), serde_json::to_vec(&st).unwrap_or_default());
    let _ = fs::write(running_marker(data), now.to_string());
    LaunchInfo { crashed, safe_mode: safe, reason, suspect, reverted: Vec::new(), blamed }
}

/// 로드 중인 모듈을 적어 둔다. 로드하다 크래시하면 다음 시작에서 의심 모듈로 표시한다 (FR-SET-103).
pub fn set_loading(data: &Path, module: &str, start: bool) {
    update(data, |st| {
        if start {
            st.loading = Some(module.to_string());
        } else if st.loading.as_deref() == Some(module) {
            st.loading = None;
        }
    });
}

/// 안전 모드에서 모듈을 다시 켜기 직전에 적는다.
pub fn set_trying(data: &Path, module: &str) {
    update(data, |st| st.trying = Some(module.into()));
}

fn update(data: &Path, f: impl FnOnce(&mut LaunchState)) {
    static LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _g = LOCK.lock();
    let mut st: LaunchState =
        fs::read(state_file(data)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    f(&mut st);
    let _ = fs::write(state_file(data), serde_json::to_vec(&st).unwrap_or_default());
}

/// 정상 종료 시.
pub fn on_clean_exit(data: &Path) {
    update(data, |st| st.trying = None);
    let _ = fs::remove_file(running_marker(data));
}

/// 안전 모드를 벗어나면 크래시 기록을 지운다.
pub fn clear_crashes(data: &Path) {
    let _ = fs::write(state_file(data), serde_json::to_vec(&LaunchState::default()).unwrap_or_default());
}

/// 감시 스레드 (07 §10 "x-agent 멈춤"). 코어 런타임이 2초 넘게 응답하지 않으면
/// 훅을 제거하고 "bypassed" 표식을 남긴 뒤 스스로 종료해 재시작되게 한다.
pub fn spawn_watchdog(runtime: &tokio::runtime::Handle, on_hang: impl Fn() + Send + 'static) -> Arc<AtomicU64> {
    let beat = Arc::new(AtomicU64::new(x_core::monotonic_us()));
    let b = beat.clone();
    runtime.spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            b.store(x_core::monotonic_us(), Ordering::Relaxed);
        }
    });
    let b = beat.clone();
    std::thread::Builder::new()
        .name("x-watchdog".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let age = x_core::monotonic_us().saturating_sub(b.load(Ordering::Relaxed));
                if age > 2_500_000 {
                    on_hang();
                    std::process::abort();
                }
            }
        })
        .expect("감시 스레드");
    beat
}
