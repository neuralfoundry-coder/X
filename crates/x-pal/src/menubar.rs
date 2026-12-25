//! 메뉴바 항목 열거·숨김·클릭 대행 (specs/03 §8).
//!
//! 안정 코어(`x-mod-menubar`)는 OS를 모르고 [`Backend`]가 보고하는 능력만 본다.
//! 구현은 공개 API로 할 수 있는 것만 `Available`로 보고한다. 비공개 API는 ADR-011을 따른다.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::capability::*;
use crate::geom::{DisplayId, Rect};
use crate::services::Listener;
use crate::unsupported::Unsupported;

/// 항목 식별자: 소유 앱 + 앱 안의 식별자 (FR-MNB-025). 글자로는 `앱#항목`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ItemKey {
    pub app: String,
    pub item: String,
}

impl ItemKey {
    pub fn new(app: impl Into<String>, item: impl Into<String>) -> Self {
        Self { app: app.into(), item: item.into() }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let (app, item) = s.split_once('#')?;
        (!app.is_empty() && !item.is_empty()).then(|| Self::new(app, item))
    }
}

impl fmt::Display for ItemKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.app, self.item)
    }
}

/// 구역. 구분선 방식에서는 구분선을 기준으로 한 위치다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Zone {
    AlwaysHidden,
    Hidden,
    #[default]
    Shown,
}

/// 메뉴바 항목 하나. 제목은 개인 정보일 수 있어 `Debug`에 나오지 않는다 (specs/03 §12).
#[derive(Clone, PartialEq)]
pub struct BarItem {
    pub key: ItemKey,
    pub app_name: String,
    pub title: Option<String>,
    /// 전역 좌표 (왼쪽 위 원점).
    pub frame: Rect,
    pub zone: Zone,
    /// 지금 화면에 보이는가. X가 숨기지 않았는데 거짓이면 OS가 가린 것이다.
    pub visible: bool,
    /// OS가 고정한 항목이거나 X 자신의 항목. 옮기거나 숨기지 않는다 (FR-MNB-026).
    pub locked: bool,
    /// 앱이 고유 식별자를 준다. 거짓이면 순번으로 구분한다 (§11).
    pub stable: bool,
}

impl fmt::Debug for BarItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BarItem")
            .field("key", &self.key)
            .field("frame", &self.frame)
            .field("zone", &self.zone)
            .field("visible", &self.visible)
            .field("locked", &self.locked)
            .finish_non_exhaustive()
    }
}

/// 메뉴바의 현재 상태. 항목은 왼쪽에서 오른쪽 순서다.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BarSnapshot {
    pub items: Vec<BarItem>,
    /// X의 숨김 구분선이 있는가.
    pub divider: bool,
    /// X의 항상 숨김 구분선이 있는가.
    pub always_divider: bool,
}

/// 적용할 모습. 백엔드는 이 상태가 되도록 만든다.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BarPlan {
    pub divider: bool,
    pub always_divider: bool,
    /// 지금 보이지 않아야 하는 항목.
    pub hide: Vec<ItemKey>,
    /// 왼쪽부터의 배치. 없으면 순서를 건드리지 않는다 (`reorder` 능력 필요).
    pub layout: Option<Vec<(ItemKey, Zone)>>,
}

/// 되돌릴 원래 모습. 복구 장부에 그대로 적는다 (FR-MNB-080).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BarOriginal {
    pub order: Vec<ItemKey>,
    /// X가 손대기 전부터 보이지 않던 항목. 복원 때 그대로 둔다.
    pub hidden: Vec<ItemKey>,
    pub backend: String,
    pub os_build: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClickButton {
    #[default]
    Left,
    Right,
    AltLeft,
}

/// 디스플레이 하나의 메뉴바 영역.
#[derive(Clone, Debug, PartialEq)]
pub struct BarArea {
    pub display: DisplayId,
    pub frame: Rect,
    /// 노치가 가리는 구간.
    pub notch: Option<Rect>,
    /// 앱 메뉴가 끝나는 x. 모르면 `None`.
    pub menu_end: Option<i32>,
    /// 항목을 더 펼칠 수 있는 빈 폭(pt). 모르면 `None`.
    pub free_width: Option<i32>,
    /// 전체 화면이나 자동 숨김으로 메뉴바가 안 보이면 거짓.
    pub visible: bool,
    /// 포인터가 있는 디스플레이인가.
    pub pointer: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClickMods {
    pub alt: bool,
    pub shift: bool,
}

/// 메뉴바 영역의 포인터 움직임. 좌표는 코어로 넘기지 않는다.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BarPointer {
    /// `empty`는 항목이 없는 빈 곳인가.
    Enter {
        empty: bool,
    },
    Leave,
    /// 빈 곳 클릭.
    Click(ClickMods),
    /// 양수면 펼치는 방향.
    Scroll(f64),
}

#[derive(Clone, Debug, PartialEq)]
pub enum BarEvent {
    /// 항목이 나타났거나 사라졌거나 옮겨졌다.
    ItemsChanged,
    DividerClicked(ClickMods),
    /// 사용자가 구분선을 메뉴바 밖으로 끌어냈다.
    DividerRemoved,
    MenuOpened(ItemKey),
    MenuClosed(ItemKey),
    Pointer(BarPointer),
    /// 메뉴바 영역이나 보이는 상태가 바뀌었다.
    AreasChanged,
    /// 접근성 권한이 바뀌었다 (철회 포함).
    CapabilityChanged,
}

/// 능력별 보고 (specs/03 §8.2).
#[derive(Clone, Debug, PartialEq)]
pub struct BarCaps {
    pub hide: Capability,
    pub enumerate: Capability,
    pub reorder: Capability,
    /// 쓸 수 있으면 값은 지원하는 클릭 종류다.
    pub activate: Capability<Vec<ClickButton>>,
    pub image: Capability,
    pub decorate: Capability,
    /// 항목 간격 조절 (FR-MNB-064).
    pub spacing: Capability,
    /// 메뉴바 영역의 포인터 관찰 (FR-MNB-032–034).
    pub pointer: Capability,
}

impl BarCaps {
    pub fn none(reason: &str) -> Self {
        let c = || Capability::unsupported(reason);
        Self {
            hide: c(),
            enumerate: c(),
            reorder: c(),
            activate: Capability::Unsupported { reason: x_i18n::LocalizedText::new(reason) },
            image: c(),
            decorate: c(),
            spacing: c(),
            pointer: c(),
        }
    }
}

/// 어떤 방식으로 도는가. 호환 표는 (백엔드, OS 버전, 빌드)를 본다 (08 §6).
#[derive(Clone, Debug, PartialEq)]
pub struct Backend {
    /// `none`이면 다른 앱 항목을 다루지 못한다.
    pub id: String,
    pub os_version: [u32; 3],
    pub os_build: String,
    pub caps: BarCaps,
    /// X 프로세스가 사라지면 OS가 스스로 되돌리는가.
    pub volatile: bool,
    pub private_api: bool,
    /// 항목마다 따로 숨길 수 있는가. 거짓이면 구분선 방식이라 `reorder`가 있어야 구역을 바꾼다.
    pub per_item: bool,
    /// 클릭 대행 때 포인터가 잠깐 움직이는가 (FR-MNB-053).
    pub moves_pointer: bool,
}

impl Backend {
    pub fn none(reason: &str) -> Self {
        Self {
            id: "none".into(),
            os_version: [0; 3],
            os_build: String::new(),
            caps: BarCaps::none(reason),
            volatile: true,
            private_api: false,
            per_item: false,
            moves_pointer: false,
        }
    }
}

pub trait MenuBarItems: Send + Sync {
    /// 다른 앱 항목을 하나라도 다룰 수 있는가. 자세한 것은 [`MenuBarItems::backend`].
    fn capabilities(&self) -> Capability;
    fn backend(&self) -> Backend;
    fn areas(&self) -> PalResult<Vec<BarArea>>;
    fn snapshot(&self) -> PalResult<BarSnapshot>;
    fn apply(&self, plan: &BarPlan) -> PalResult<()>;
    /// 구분선을 없애고 X가 숨긴 항목을 모두 보이게 한다. 모듈 상태에 의존하지 않는다.
    fn restore(&self, original: &BarOriginal) -> PalResult<()>;
    fn activate(&self, key: &ItemKey, button: ClickButton) -> PalResult<()>;
    /// 항목 그림(PNG). 메뉴바 영역만 캡처한다.
    fn image(&self, key: &ItemKey) -> PalResult<Vec<u8>>;
    /// 항목 간격(pt). `None`은 OS 기본값.
    fn spacing(&self) -> PalResult<Option<i32>>;
    fn set_spacing(&self, pt: Option<i32>) -> PalResult<()>;
    /// OS의 메뉴바·트레이 설정 화면을 연다 (FR-MNB-010).
    fn open_os_settings(&self) -> PalResult<()>;
    fn watch(&self, f: Listener<BarEvent>);
}

const REASON: &str = "pal.common.unsupported";

fn err<T>() -> PalResult<T> {
    Err(PalError::unsupported(REASON))
}

impl MenuBarItems for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
    fn backend(&self) -> Backend {
        Backend::none(REASON)
    }
    fn areas(&self) -> PalResult<Vec<BarArea>> {
        err()
    }
    fn snapshot(&self) -> PalResult<BarSnapshot> {
        err()
    }
    fn apply(&self, _: &BarPlan) -> PalResult<()> {
        err()
    }
    fn restore(&self, _: &BarOriginal) -> PalResult<()> {
        err()
    }
    fn activate(&self, _: &ItemKey, _: ClickButton) -> PalResult<()> {
        err()
    }
    fn image(&self, _: &ItemKey) -> PalResult<Vec<u8>> {
        err()
    }
    fn spacing(&self) -> PalResult<Option<i32>> {
        err()
    }
    fn set_spacing(&self, _: Option<i32>) -> PalResult<()> {
        err()
    }
    fn open_os_settings(&self) -> PalResult<()> {
        err()
    }
    fn watch(&self, _: Listener<BarEvent>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_mnb_025_key_round_trips() {
        let k = ItemKey::new("com.example.vpn", "status#1");
        assert_eq!(ItemKey::parse(&k.to_string()), Some(k));
        assert_eq!(ItemKey::parse("no-separator"), None);
        assert_eq!(ItemKey::parse("#0"), None);
    }

    #[test]
    fn debug_hides_title() {
        let i = BarItem {
            key: ItemKey::new("a", "0"),
            app_name: "앱".into(),
            title: Some("비밀 회의".into()),
            frame: Rect::new(0, 0, 1, 1),
            zone: Zone::Shown,
            visible: true,
            locked: false,
            stable: true,
        };
        assert!(!format!("{i:?}").contains("비밀"));
    }
}
