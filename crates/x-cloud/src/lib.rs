//! X 서버와 이야기하는 유일한 곳. 서버 주소는 빌드할 때 `X_SERVICE_URL`로 들어오며,
//! 없으면 모든 호출이 [`NetError::NotConfigured`]로 끝난다. 받은 것은 서명이나 암호로 확인한 뒤에만 쓴다.
#![forbid(unsafe_code)]

pub mod compat;
pub mod http;
pub mod license;
#[cfg(feature = "mock-server")]
pub mod mock;
pub mod sync;
pub mod update;

pub use http::{Http, NetError, Service};
