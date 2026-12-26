//! 이 기기의 다른 프로그램·시스템 설정과 맞물리는 조회 (specs/10 FR-CMD-022, 045, 키 배열 기준 단축키).
//! 모두 읽기만 한다.

use std::path::Path;

use serde::{Deserialize, Serialize};
use x_i18n::LocalizedText;

use crate::capability::*;
use crate::compat::GatedBackend;
use crate::input::Chord;
use crate::unsupported::Unsupported;

/// 제어 소켓에 연결한 프로세스.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessIdentity {
    /// 심볼릭 링크를 푼 실행 파일 경로.
    pub path: String,
    /// 앱 번들에 함께 들어 있고 서명이 온전한 우리 명령줄 도구인가.
    pub own_cli: bool,
}

/// OS가 쓰는 단축키 하나.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SystemShortcut {
    pub name: LocalizedText,
    pub chord: Chord,
}

/// 자판 배열. 여기에 없는 배열은 `Us`로 본다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyLayout {
    #[default]
    Us,
    Dvorak,
    Colemak,
    /// 독일어 등 Y와 Z가 바뀐 배열.
    Qwertz,
    /// 프랑스어.
    Azerty,
}

pub trait Host: Send + Sync {
    fn capabilities(&self) -> Capability;
    fn identify(&self, pid: i32) -> PalResult<ProcessIdentity>;
    /// 지금 켜져 있는 OS 단축키.
    fn system_shortcuts(&self) -> PalResult<Vec<SystemShortcut>>;
    fn key_layout(&self) -> KeyLayout;
    /// 암호 입력란처럼 OS가 키 입력을 가리는 상태인가 (specs/10 §8.4).
    fn secure_input(&self) -> bool;
    /// 앱 번들에 적힌 버전 (가져오기 형식의 확인 범위, FR-SET-022).
    fn app_version(&self, app_path: &str) -> Option<String>;
    fn os_version(&self) -> Option<String>;

    /// 호환 표가 켜고 끄는 읽기 백엔드 (08 §6). 메뉴바는 자기 [`crate::Backend`]로 따로 알린다.
    fn gated_backends(&self) -> Vec<GatedBackend> {
        Vec::new()
    }
    /// 코어의 결정. 부르기 전에는 내장 표를 따른다.
    fn allow_backend(&self, _id: &str, _on: bool) {}

    /// 다른 앱 제어의 대상 앱별 상태 (FR-SET-034). 모르면 `Unsupported`.
    fn app_control(&self, _apps: &[String]) -> PalResult<crate::app_control::AppControl> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// 그 앱을 제어하도록 허용하는 OS의 흐름을 시작한다 (FR-SET-035).
    fn request_app_control(&self, _app_id: &str) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }

    /// 로그인할 때 X를 시작하는가 (FR-SET-007).
    fn autostart(&self) -> PalResult<bool>;
    fn set_autostart(&self, on: bool) -> PalResult<()>;

    /// 받아 둔 앱으로 지금 앱을 바꾸고 지금 앱은 `keep`에 남긴다. 새 앱의 서명이 온전하고 지금 앱과
    /// 같은 서명자일 때만 바꾼다. 다음 실행부터 적용된다 (FR-SET-091).
    fn install_update(&self, package: &Path, keep: &Path) -> PalResult<()>;
    /// `keep`에 남긴 이전 앱으로 되돌린다 (FR-SET-104).
    fn restore_previous(&self, keep: &Path) -> PalResult<()>;

    /// OS에 등록한 것을 지운다: 로그인 시 실행, URL 스킴, 파일 관리자 확장 (FR-SET-112).
    /// 항목별 이름과 결과를 준다.
    fn unregister_components(&self) -> Vec<(LocalizedText, PalResult<()>)>;
}

impl Host for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
    fn identify(&self, _: i32) -> PalResult<ProcessIdentity> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn system_shortcuts(&self) -> PalResult<Vec<SystemShortcut>> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn key_layout(&self) -> KeyLayout {
        KeyLayout::Us
    }
    fn secure_input(&self) -> bool {
        false
    }
    fn app_version(&self, _: &str) -> Option<String> {
        None
    }
    fn os_version(&self) -> Option<String> {
        None
    }
    fn autostart(&self) -> PalResult<bool> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn set_autostart(&self, _: bool) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn install_update(&self, _: &Path, _: &Path) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn restore_previous(&self, _: &Path) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    fn unregister_components(&self) -> Vec<(LocalizedText, PalResult<()>)> {
        Vec::new()
    }
}
