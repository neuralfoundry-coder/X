//! 이 기기의 다른 프로그램·시스템 설정과 맞물리는 조회 (specs/10 FR-CMD-022, 045, 키 배열 기준 단축키).
//! 모두 읽기만 한다.

use serde::{Deserialize, Serialize};
use x_i18n::LocalizedText;

use crate::capability::*;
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
}
