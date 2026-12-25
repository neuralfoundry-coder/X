//! 본 적 있는 입력 장치의 저장 인터페이스 (specs/07 §8.8). 구현은 `x-store`에 있다.

use serde::{Deserialize, Serialize};

/// 장치 한 대. `key`는 제조사:제품[:일련번호]라 꽂는 자리가 바뀌어도 같다.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub key: String,
    pub name: String,
    /// `mouse` | `trackpad` | `trackball` | `unknown`
    pub class: String,
    pub alias: Option<String>,
    /// 유닉스 초.
    pub last_seen: i64,
}

pub trait InputDeviceStore: Send + Sync {
    fn devices(&self) -> Vec<DeviceRecord>;
    /// 본 장치를 적는다. 이미 있으면 이름·종류·시각만 고치고 별칭은 둔다.
    fn device_seen(&self, d: &DeviceRecord) -> Result<(), String>;
    /// 별칭을 정하거나(`Some`) 지운다. 모르는 장치면 거짓.
    fn set_device_alias(&self, key: &str, alias: Option<&str>) -> Result<bool, String>;
    /// 목록에서 지운다. 모르는 장치면 거짓.
    fn forget_device(&self, key: &str) -> Result<bool, String>;
}
