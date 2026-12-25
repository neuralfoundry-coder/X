//! 외부 제어 API (07 §9.2, specs/10 §8.8): 사용자 전용 Unix 도메인 소켓 위의 JSON-RPC 2.0.
//!
//! - 줄 단위 JSON (한 줄에 메시지 하나).
//! - 런타임 디렉터리 0700, 소켓 0600, 연결마다 상대 uid가 우리 uid와 같은지 확인한다.
//! - 메서드의 뜻은 [`ControlHandler`] 구현(에이전트)이 정한다. `events.subscribe`만 서버가
//!   [`ControlHandler::subscribe`]로 받아 `{"method":"event"}` 알림 줄을 흘려보낸다.
//! - Windows 명명된 파이프는 아직 없다.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(unix)]
mod client;
#[cfg(unix)]
mod server;

#[cfg(unix)]
pub use client::{ClientError, ControlClient, Notification};
#[cfg(unix)]
pub use server::{ControlHandler, ControlServer, Peer};

/// 구독 메서드 이름.
pub const SUBSCRIBE_METHOD: &str = "events.subscribe";
/// 서버가 보내는 알림의 메서드 이름.
pub const EVENT_METHOD: &str = "event";
/// 오래 걸리는 커맨드의 진행 알림: `{"run", "fraction", "text"}` (specs/10 §8.8).
pub const PROGRESS_METHOD: &str = "progress";

/// JSON-RPC 오류 객체.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("rpc error {code}: {message}")]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    /// 커맨드가 실패함. `data`에 `{"exit_code": n, ...}`을 넣는다.
    pub const COMMAND_FAILED: i64 = 1;

    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
    pub fn method_not_found(method: &str) -> Self {
        Self::new(Self::METHOD_NOT_FOUND, format!("method not found: {method}"))
    }
    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self::new(Self::INVALID_PARAMS, msg)
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(Self::INTERNAL_ERROR, msg)
    }
    /// `data.exit_code` (xctl 종료 코드).
    pub fn exit_code(&self) -> Option<i32> {
        self.data.as_ref()?.get("exit_code")?.as_i64().map(|n| n as i32)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Request {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Response {
    pub jsonrpc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
    pub id: Value,
}

impl Response {
    pub fn ok(id: Value, result: Value) -> Self {
        Self { jsonrpc: "2.0".into(), result: Some(result), error: None, id }
    }
    pub fn err(id: Value, e: RpcError) -> Self {
        Self { jsonrpc: "2.0".into(), result: None, error: Some(e), id }
    }
}
