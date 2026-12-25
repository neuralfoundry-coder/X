//! 능력 보고 (08 §2.2).

use serde::{Deserialize, Serialize};
use x_i18n::LocalizedText;

/// 지금 이 환경에서 무엇이 가능한가.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Capability<T = ()> {
    Available(T),
    /// 권한, 설치, 설정으로 해결할 수 있다.
    Blocked {
        reason: LocalizedText,
        remedy: Remedy,
    },
    /// 이 환경에서는 방법이 없다.
    Unsupported {
        reason: LocalizedText,
    },
}

impl Capability<()> {
    pub const fn available() -> Self {
        Capability::Available(())
    }
}

impl<T> Capability<T> {
    pub fn is_available(&self) -> bool {
        matches!(self, Capability::Available(_))
    }

    pub fn unsupported(key: &str) -> Self {
        Capability::Unsupported { reason: LocalizedText::new(key) }
    }

    pub fn blocked(key: &str, remedy: Remedy) -> Self {
        Capability::Blocked { reason: LocalizedText::new(key), remedy }
    }

    /// 값 없이 상태만 남긴다.
    pub fn status(&self) -> Capability<()> {
        match self {
            Capability::Available(_) => Capability::Available(()),
            Capability::Blocked { reason, remedy } => {
                Capability::Blocked { reason: reason.clone(), remedy: remedy.clone() }
            }
            Capability::Unsupported { reason } => Capability::Unsupported { reason: reason.clone() },
        }
    }

    /// 가능하지 않으면 [`PalError`]로 바꾼다.
    pub fn require(&self) -> Result<(), PalError> {
        match self {
            Capability::Available(_) => Ok(()),
            Capability::Blocked { reason, remedy } => {
                Err(PalError::Blocked { reason: reason.clone(), remedy: remedy.clone() })
            }
            Capability::Unsupported { reason } => Err(PalError::Unsupported { reason: reason.clone() }),
        }
    }
}

/// 해결 방법.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Remedy {
    GrantPermission(Permission),
    InstallCompanion(Companion),
    ChangeSystemSetting(String),
    UpgradeOs { min: String },
    Manual(LocalizedText),
}

/// X가 요청할 수 있는 OS 권한 (08 §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Permission {
    Accessibility,
    InputMonitoring,
    ScreenRecording,
    FullDiskAccess,
    Automation,
    Notifications,
    Microphone,
    Camera,
    /// Wi-Fi 이름을 읽는 데 필요하다 (specs/09 §4.2).
    Location,
}

impl Permission {
    pub fn id(self) -> &'static str {
        match self {
            Permission::Accessibility => "accessibility",
            Permission::InputMonitoring => "input-monitoring",
            Permission::ScreenRecording => "screen-recording",
            Permission::FullDiskAccess => "full-disk-access",
            Permission::Automation => "automation",
            Permission::Notifications => "notifications",
            Permission::Microphone => "microphone",
            Permission::Camera => "camera",
            Permission::Location => "location",
        }
    }
}

/// 동반 구성 요소.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Companion {
    PrivilegedHelper,
    GnomeShellExtension,
    KwinScript,
    InputDaemon,
}

/// PAL 호출 실패.
#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "error", content = "detail", rename_all = "snake_case")]
pub enum PalError {
    #[error("unsupported: {}", reason.key)]
    Unsupported { reason: LocalizedText },
    #[error("blocked: {}", reason.key)]
    Blocked { reason: LocalizedText, remedy: Remedy },
    #[error("not found")]
    NotFound,
    #[error("timed out")]
    Timeout,
    /// 대상이 요청을 거부했다(크기 고정 창 등).
    #[error("rejected: {}", reason.key)]
    Rejected { reason: LocalizedText },
    /// OS 호출 실패. 메시지에 개인정보(창 제목, 경로)를 넣지 않는다.
    #[error("os error: {0}")]
    Os(String),
}

impl PalError {
    pub fn unsupported(key: &str) -> Self {
        PalError::Unsupported { reason: LocalizedText::new(key) }
    }
}

pub type PalResult<T> = Result<T, PalError>;

#[cfg(test)]
mod tests {
    use super::*;

    /// 내부 태그 열거형이 모든 변형을 직렬화할 수 있다 (제어 API 응답).
    #[test]
    fn serializes() {
        for e in [PalError::Os("x".into()), PalError::NotFound, PalError::unsupported("k")] {
            serde_json::to_string(&e).unwrap();
        }
        serde_json::to_string(&Capability::available()).unwrap();
        serde_json::to_string(&Capability::<()>::blocked("k", Remedy::GrantPermission(Permission::Accessibility)))
            .unwrap();
    }
}
