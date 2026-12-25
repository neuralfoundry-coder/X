//! Linux 셸 (07 §8, ADR-004). 기능 로직은 없다. 뷰 모델을 그리고 의도를 코어에 돌려보낸다.
//!
//! [`logic`]은 화면 라이브러리를 모르는 계산(포인터 대조, 각도, 격자 편집, URL)이라 어느 OS에서나 시험한다.
#![forbid(unsafe_code)]

pub mod logic;

#[cfg(target_os = "linux")]
mod core;
#[cfg(target_os = "linux")]
mod tray;
#[cfg(target_os = "linux")]
mod ui;

#[cfg(target_os = "linux")]
pub use ui::run;
