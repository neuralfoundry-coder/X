//! 컨텍스트 엔진: 신호, 규칙, 프로필 (specs/09).
#![forbid(unsafe_code)]

pub mod catalog;
pub mod eval;
pub mod expr;
pub mod profiles;
pub mod rules;
pub mod store;
pub mod value;

pub use value::Value;
