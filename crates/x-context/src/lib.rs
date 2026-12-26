//! 컨텍스트 엔진: 신호, 규칙, 프로필 (specs/09).
#![forbid(unsafe_code)]

pub mod cards;
pub mod catalog;
pub mod clock;
pub mod edit;
pub mod engine;
pub mod eval;
mod exec;
pub mod expr;
pub mod gallery;
pub mod host;
pub mod profiles;
pub mod rules;
pub mod sim;
pub mod sources;
pub mod store;
pub mod ui;
pub mod value;

pub use engine::{Engine, Settings};
pub use value::Value;
