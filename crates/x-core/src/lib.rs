//! X 코어 런타임 (07 §5, §6).
//!
//! - [`command`]: 커맨드 정의, 호출, 결과 타입 (specs/10 §8.2)
//! - [`args`]: 인자 스키마와 타입별 파서 (specs/10 §8.2–8.3)
//! - [`module`]: 모듈 계약 (07 §5.1)
//! - [`manager`]: 수명주기, 지연 로드, 패닉 격리 (07 §5.2–5.4)
//! - [`bus`]: 신호 저장소와 이벤트 버스
//! - [`scheduler`]: 타이머 코얼레싱 (07 §6)
//! - [`sampler`]: 지표를 나눠 읽는 공유 샘플러 (07 §6)
//! - [`accounting`]: 모듈별 리소스 회계 (07 §5.5)
//! - [`signal`]: 신호의 타입과 등록부 (specs/09 §9)
//! - [`store`]: 복구 장부와 모듈 상태 저장 인터페이스 (07 §5.1)
#![forbid(unsafe_code)]

pub mod accounting;
pub mod args;
pub mod bus;
pub mod command;
pub mod ext_view;
pub mod input_store;
pub mod manager;
pub mod metrics;
pub mod module;
pub mod progress;
pub mod sampler;
pub mod scheduler;
pub mod signal;
pub mod store;
pub mod tasks;

pub use command::*;
pub use module::*;
pub use progress::{Progress, ProgressUpdate};

/// 단조 시계 (µs). 프로세스 시작 기준.
pub fn monotonic_us() -> u64 {
    x_pal::input::monotonic_us()
}

/// 벽시계 (유닉스 초).
pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
