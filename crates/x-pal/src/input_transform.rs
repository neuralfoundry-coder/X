//! 입력 변환 판정 (specs/07 §8.3): 스킴을 풀어 둔 표, 추가 버튼·제스처, 수식키 스크롤.
//!
//! [`crate::input::HookCore`]가 훅 콜백에서 부른다. 여기의 모든 경로는 할당·락·I/O가 없다.
//! 표에는 스킴 이름도 조건도 없다. 커맨드와 키 조합은 코어가 정한 번호로만 들어 있다.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::geom::{Point, Rect};
use crate::input::{Chord, Decision, HookMsg, Mods, ScrollParams};
use crate::services::DeviceClass;

/// 다룰 수 있는 물리 버튼 수. 번호는 0부터이며 0 왼쪽, 1 오른쪽, 2 가운데다.
pub const MAX_BUTTONS: usize = 16;
/// 변환할 수 있는 첫 버튼. 왼쪽·오른쪽 버튼은 표에 있어도 건드리지 않는다 (FR-INP-054).
pub const FIRST_EXTRA_BUTTON: u8 = 2;
/// 연속 스크롤에서 확대·축소 한 단계로 치는 거리 (점).
const ZOOM_POINTS: f32 = 30.0;

/// 이벤트가 어디서 왔는가.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EventOrigin {
    #[default]
    Hardware,
    /// X가 합성했다. 아무것도 하지 않는다 (FR-INP-067).
    Own,
    /// 다른 프로그램이 합성했다(원격 제어, 자동화). 스크롤과 버튼을 변환하지 않는다 (FR-INP-068).
    Foreign,
}

/// 이벤트의 부가 정보. PAL이 콜백 안에서 할당 없이 채운다.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EventMeta {
    pub origin: EventOrigin,
    pub mods: Mods,
    /// 출처 장치 ([`device_key`]). 모르면 0.
    pub device: u64,
    /// 포인터의 전역 좌표 (논리 픽셀, 왼쪽 위 원점).
    pub x: f32,
    pub y: f32,
}

/// 장치 식별자를 훅이 비교할 수 있는 수로 바꾼다 (FNV-1a). 0은 "모름"이라 쓰지 않는다.
pub fn device_key(id: &str) -> u64 {
    let h = id.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    h.max(1)
}

/// 수식키를 누른 채 스크롤할 때의 동작 (FR-INP-031).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScrollModifier {
    #[default]
    None,
    Horizontal,
    Zoom,
    Fast(f32),
}

/// 버튼 하나의 동작.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ButtonAction {
    #[default]
    Pass,
    /// 비활성 (FR-INP-053).
    Block,
    /// 다른 마우스 버튼으로.
    Remap(u8),
    /// 코어가 실행한다(키 조합, 커맨드). 번호의 뜻은 표를 만든 쪽만 안다.
    Act(u32),
}

/// 제스처 버튼 (FR-INP-055). `dirs`는 위·아래·왼쪽·오른쪽의 동작 번호.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GestureRule {
    pub button: u8,
    pub threshold: f32,
    pub dirs: [Option<u32>; 4],
}

/// 콜백이 읽는 최종 값.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Resolved {
    pub scroll: ScrollParams,
    /// 보간 매개변수 번호. [`HookMsg::SmoothScroll`]에 그대로 실린다.
    pub profile: u32,
    /// Shift, Ctrl, Alt, Cmd 순서.
    pub modifiers: [ScrollModifier; 4],
    pub buttons: [ButtonAction; MAX_BUTTONS],
    pub gesture: Option<GestureRule>,
}

impl Resolved {
    pub fn is_identity(&self) -> bool {
        self.scroll.is_identity()
            && self.modifiers.iter().all(|m| *m == ScrollModifier::None)
            && self.buttons.iter().all(|b| *b == ButtonAction::Pass)
            && self.gesture.is_none()
    }
}

/// 장치를 특정하지 못했을 때 쓰는 앞쪽 세 칸: 마우스, 트랙패드, 그 밖.
pub const CLASS_SLOTS: usize = 3;

pub fn class_slot(c: DeviceClass) -> usize {
    match c {
        DeviceClass::Mouse | DeviceClass::Trackball => 0,
        DeviceClass::Trackpad => 1,
        _ => 2,
    }
}

/// 미리 풀어 둔 판정 테이블. (장치 칸 × 앱 칸 × 디스플레이 칸) → [`Resolved`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InputTable {
    /// 연결된 장치 → 장치 칸.
    pub devices: HashMap<u64, u16>,
    /// 장치를 모를 때 종류별로 쓸 칸. 그 종류의 장치가 하나뿐이면 그 장치의 칸이다.
    pub class_default: [u16; CLASS_SLOTS],
    pub device_slots: u16,
    /// 활성 앱 슬롯(입력 서비스가 정한 번호) → 앱 칸. 없으면 0("기타").
    pub apps: HashMap<u32, u16>,
    pub app_slots: u16,
    /// 디스플레이 영역 → 디스플레이 칸. 어디에도 없으면 0.
    pub displays: Vec<(Rect, u16)>,
    pub display_slots: u16,
    pub index: Vec<u16>,
    pub resolved: Vec<Resolved>,
    /// [`ButtonAction::Act`] 번호 가운데 키 조합인 것. 판정기는 쓰지 않는다. 합성까지 맡는
    /// 다른 프로세스(Linux의 `x-inputd`)가 받은 표 밖의 키를 내지 않게 하려고 함께 보낸다.
    #[serde(default)]
    pub chords: HashMap<u32, Chord>,
}

impl InputTable {
    pub fn display_slot(&self, x: f32, y: f32) -> u16 {
        let p = Point { x: x.floor() as i32, y: y.floor() as i32 };
        self.displays.iter().find(|(r, _)| r.contains_point(p)).map_or(0, |(_, s)| *s)
    }

    pub fn position(&self, device: u16, app: u16, display: u16) -> usize {
        (device as usize * self.app_slots as usize + app as usize) * self.display_slots as usize + display as usize
    }

    pub fn lookup(&self, class: DeviceClass, app_slot: u32, meta: &EventMeta) -> Option<&Resolved> {
        let dev = self.devices.get(&meta.device).copied().unwrap_or(self.class_default[class_slot(class)]);
        let app = self.apps.get(&app_slot).copied().unwrap_or(0);
        let disp = self.display_slot(meta.x, meta.y);
        self.resolved.get(*self.index.get(self.position(dev, app, disp))? as usize)
    }

    /// 조건 없이 종류만으로 정한 표 (장치 종류 세 칸, 앱·디스플레이 한 칸).
    pub fn by_class(mouse: Resolved, trackpad: Resolved, other: Resolved) -> Self {
        Self {
            class_default: [0, 1, 2],
            device_slots: 3,
            app_slots: 1,
            display_slots: 1,
            index: vec![0, 1, 2],
            resolved: vec![mouse, trackpad, other],
            ..Default::default()
        }
    }
}

/// 수식키 + 마우스 버튼 (FR-INP-057, FR-CMD-019).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MouseChord {
    pub mods: Mods,
    pub button: u8,
}

/// 누를 때 정한 동작. 뗄 때까지 바뀌지 않는다 (§11).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Held {
    #[default]
    None,
    Block,
    Remap(u8),
    Act(u32),
    Hotkey(u32),
    Gesture,
}

#[derive(Clone, Copy, Debug)]
struct GestureRun {
    rule: GestureRule,
    x: f32,
    y: f32,
    /// 임계 거리 안에서 뗐을 때의 동작.
    tap: ButtonAction,
    done: bool,
}

/// 버튼 하나를 판정한 결과: 콜백의 결정과 큐에 넣을 메시지.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Verdict {
    pub decision: Decision,
    pub msg: Option<HookMsg>,
    /// 지금부터 눌린 채로 남는 합성 버튼 (FR-INP-069).
    pub press: Option<u8>,
}

impl Verdict {
    const PASS: Verdict = Verdict { decision: Decision::Pass, msg: None, press: None };
    const BLOCK: Verdict = Verdict { decision: Decision::Block, msg: None, press: None };

    fn send(msg: HookMsg) -> Verdict {
        Verdict { decision: Decision::Block, msg: Some(msg), press: None }
    }
}

/// 훅 스레드가 소유하는 버튼 상태.
#[derive(Debug, Default)]
pub(crate) struct ButtonTracker {
    held: [Held; MAX_BUTTONS],
    gesture: Option<GestureRun>,
    zoom: f32,
}

impl ButtonTracker {
    /// 버튼을 눌렀다. `hotkey`는 수식키 조합에 배정된 단축키 슬롯.
    pub fn down(&mut self, button: u8, meta: &EventMeta, hotkey: Option<u32>, resolved: Option<&Resolved>) -> Verdict {
        let i = button as usize;
        if button < FIRST_EXTRA_BUTTON || i >= MAX_BUTTONS {
            return Verdict::PASS;
        }
        if let Some(slot) = hotkey {
            self.held[i] = Held::Hotkey(slot);
            return Verdict::send(HookMsg::Hotkey { slot, repeat: false });
        }
        self.held[i] = Held::None;
        let Some(r) = resolved else { return Verdict::PASS };
        if let Some(rule) = r.gesture
            && rule.button == button
        {
            self.held[i] = Held::Gesture;
            self.gesture = Some(GestureRun { rule, x: meta.x, y: meta.y, tap: r.buttons[i], done: false });
            return Verdict::BLOCK;
        }
        match r.buttons[i] {
            ButtonAction::Pass => Verdict::PASS,
            ButtonAction::Block => {
                self.held[i] = Held::Block;
                Verdict::BLOCK
            }
            ButtonAction::Remap(to) => {
                self.held[i] = Held::Remap(to);
                Verdict { decision: Decision::ReplaceButton { button: to }, msg: None, press: Some(to) }
            }
            ButtonAction::Act(id) => {
                self.held[i] = Held::Act(id);
                Verdict::send(HookMsg::ButtonAct { id, down: true })
            }
        }
    }

    /// 변환하지 않고 통과시킨 누름. 옛 상태가 뗌에 적용되지 않게 지운다.
    pub fn forget(&mut self, button: u8) {
        if let Some(h) = self.held.get_mut(button as usize) {
            *h = Held::None;
        }
    }

    /// 버튼을 뗐다. 누를 때 정한 동작으로 끝낸다. `still_pressed`는 바꿔 누른 버튼이 아직 눌려 있는지
    /// (코어가 먼저 뗐으면 거짓).
    pub fn up(&mut self, button: u8, still_pressed: impl FnOnce(u8) -> bool) -> Verdict {
        let Some(h) = self.held.get_mut(button as usize) else { return Verdict::PASS };
        match std::mem::take(h) {
            Held::None => Verdict::PASS,
            Held::Block => Verdict::BLOCK,
            Held::Remap(to) if still_pressed(to) => {
                Verdict { decision: Decision::ReplaceButton { button: to }, msg: None, press: None }
            }
            Held::Remap(_) => Verdict::BLOCK,
            Held::Act(id) => Verdict::send(HookMsg::ButtonAct { id, down: false }),
            Held::Hotkey(slot) => Verdict::send(HookMsg::HotkeyReleased { slot }),
            Held::Gesture => match self.gesture.take() {
                // 임계 거리 안에서 뗐다: 원래 동작을 한 번 낸다 (FR-INP-056).
                Some(GestureRun { done: false, tap, .. }) => match tap {
                    ButtonAction::Pass => Verdict::send(HookMsg::ButtonClick { button }),
                    ButtonAction::Remap(to) => Verdict::send(HookMsg::ButtonClick { button: to }),
                    ButtonAction::Act(id) => Verdict::send(HookMsg::ButtonTap { id }),
                    ButtonAction::Block => Verdict::BLOCK,
                },
                _ => Verdict::BLOCK,
            },
        }
    }

    /// 버튼을 누른 채 움직였다.
    pub fn drag(&mut self, button: u8, meta: &EventMeta) -> Verdict {
        match self.held.get(button as usize) {
            Some(Held::Remap(to)) => {
                Verdict { decision: Decision::ReplaceButton { button: *to }, msg: None, press: None }
            }
            Some(Held::Gesture) => {
                let Some(g) = self.gesture.as_mut().filter(|g| !g.done) else { return Verdict::PASS };
                let (dx, dy) = (meta.x - g.x, meta.y - g.y);
                if dx.abs().max(dy.abs()) < g.rule.threshold {
                    return Verdict::PASS;
                }
                g.done = true;
                let dir = match (dx.abs() > dy.abs(), dx < 0.0, dy < 0.0) {
                    (false, _, true) => 0,
                    (false, _, false) => 1,
                    (true, true, _) => 2,
                    (true, false, _) => 3,
                };
                // 이벤트는 통과시킨다. 포인터는 계속 움직여야 한다.
                Verdict {
                    decision: Decision::Pass,
                    msg: g.rule.dirs[dir].map(|id| HookMsg::ButtonTap { id }),
                    press: None,
                }
            }
            _ => Verdict::PASS,
        }
    }

    /// 스크롤 한 번 (FR-INP-020–033).
    pub fn scroll(
        &mut self,
        dx: f32,
        dy: f32,
        continuous: bool,
        meta: &EventMeta,
        now_us: u64,
        r: &Resolved,
    ) -> Verdict {
        let p = &r.scroll;
        let mut x = if p.invert_h { -dx } else { dx } * p.speed;
        let mut y = if p.invert_v { -dy } else { dy } * p.speed;
        let mut clear = Mods::NONE;
        let (mut horizontal, mut zoom) = (false, false);
        for (bit, action) in [Mods::SHIFT, Mods::CTRL, Mods::ALT, Mods::CMD].into_iter().zip(r.modifiers) {
            if action == ScrollModifier::None || !meta.mods.contains(bit) {
                continue;
            }
            clear = clear | bit;
            match action {
                ScrollModifier::Horizontal => horizontal = true,
                ScrollModifier::Zoom => zoom = true,
                ScrollModifier::Fast(f) => {
                    x *= f;
                    y *= f;
                }
                ScrollModifier::None => {}
            }
        }
        if zoom {
            let unit = if continuous { ZOOM_POINTS } else { 1.0 };
            // 방향이 바뀌면 남은 양을 버린다.
            if self.zoom * y < 0.0 {
                self.zoom = 0.0;
            }
            self.zoom += y / unit;
            let steps = self.zoom.trunc().clamp(-5.0, 5.0);
            self.zoom = self.zoom.fract();
            return if steps == 0.0 { Verdict::BLOCK } else { Verdict::send(HookMsg::Zoom { steps: steps as i8 }) };
        }
        self.zoom = 0.0;
        // OS가 이미 가로로 바꾼 이벤트(dy = 0)는 그대로 둔다.
        if horizontal && y != 0.0 {
            x += y;
            y = 0.0;
        }
        if p.is_identity() && clear == Mods::NONE {
            return Verdict::PASS;
        }
        let mods = Mods(meta.mods.0 & !clear.0);
        let changed = if clear == Mods::NONE {
            Decision::ReplaceScroll { dx: x, dy: y }
        } else {
            Decision::RewriteScroll { dx: x, dy: y, clear }
        };
        // 연속 입력(트랙패드)에는 보간을 하지 않는다 (FR-INP-027).
        if p.smooth && !continuous {
            // 큐에 넣지 못하면 호출한 쪽이 보간 없는 값으로 내보낸다.
            return Verdict {
                decision: changed,
                msg: Some(HookMsg::SmoothScroll { dx: x, dy: y, at_us: now_us, profile: r.profile, mods }),
                press: None,
            };
        }
        Verdict { decision: changed, msg: None, press: None }
    }
}
