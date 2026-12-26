//! 활성화·갱신·해제 (FR-SET-093, 094). 받은 토큰은 [`x_license::Verifier`]로 확인하기 전에는 쓰지 않는다.

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{NetError, Service};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub activated_at: i64,
}

fn token(v: &serde_json::Value) -> Result<String, NetError> {
    v["token"].as_str().map(String::from).ok_or(NetError::BadResponse)
}

pub fn activate(s: &Service, key: &str, device_id: &str, device_name: &str) -> Result<String, NetError> {
    let body = json!({ "key": key, "device": { "id": device_id, "name": device_name } });
    token(&s.post("/v1/license/activate", None, &body)?)
}

pub fn refresh(s: &Service, current: &str) -> Result<String, NetError> {
    token(&s.post("/v1/license/refresh", Some(current), &json!({}))?)
}

/// 이 기기나 다른 기기의 활성화를 푼다.
pub fn deactivate(s: &Service, current: &str, device_id: &str) -> Result<(), NetError> {
    s.post("/v1/license/deactivate", Some(current), &json!({ "device_id": device_id })).map(drop)
}

pub fn devices(s: &Service, current: &str) -> Result<Vec<Device>, NetError> {
    let v = s.post("/v1/license/devices", Some(current), &json!({}))?;
    serde_json::from_value(v["devices"].clone()).map_err(|_| NetError::BadResponse)
}
