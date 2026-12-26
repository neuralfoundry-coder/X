//! OS 알림 (specs/05 FR-MON-060, specs/06 FR-PWR-017).

use serde::{Deserialize, Serialize};

use crate::capability::*;
use crate::services::Listener;
use crate::unsupported::Unsupported;

/// 알림 한 건. 문자열은 이미 지역화돼 있다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    /// 같은 ID로 다시 보내면 앞의 알림을 바꾼다.
    pub id: String,
    pub title: String,
    pub body: String,
    /// 누르면 실행할 커맨드. 비어 있으면 아무 일도 하지 않는다.
    pub command: String,
    /// 커맨드 인자(JSON 객체). 비어 있으면 인자 없음.
    pub args_json: String,
}

/// 사용자가 누른 알림.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotificationClick {
    pub id: String,
    pub command: String,
    pub args_json: String,
}

pub trait Notifications: Send + Sync {
    fn capabilities(&self) -> Capability;
    /// 보낸다. 아직 권한을 묻지 않았으면 OS가 이때 사용자에게 묻는다.
    fn post(&self, n: &Notification) -> PalResult<()>;
    fn remove(&self, id: &str) -> PalResult<()>;
    /// 알림을 눌렀을 때.
    fn watch(&self, listener: Listener<NotificationClick>);
}

impl Notifications for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
    fn post(&self, _: &Notification) -> PalResult<()> {
        self::Notifications::capabilities(self).require()
    }
    fn remove(&self, _: &str) -> PalResult<()> {
        self::Notifications::capabilities(self).require()
    }
    fn watch(&self, _: Listener<NotificationClick>) {}
}
