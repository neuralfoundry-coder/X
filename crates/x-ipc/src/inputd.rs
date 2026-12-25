//! `x-agent` ↔ `x-inputd` (Linux, specs/07 §8.6).
//!
//! 길이(u32 LE) + JSON 한 덩이. 받는 쪽은 [`MAX_FRAME`]보다 큰 것을 읽지 않는다.
//! `x-inputd`는 여기 있는 것만 받고, 표는 [`WireTable::check`]를 통과해야 쓴다 (FR-INP-080).

use std::collections::BTreeMap;
use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};
use x_pal::input::{
    ButtonAction, Chord, EmergencyCombo, HookMsg, HookTable, InputTable, Key, MAX_BUTTONS, MouseChord, ScrollModifier,
};

pub const PROTOCOL: u32 = 2;
pub const MAX_FRAME: usize = 1 << 20;
/// `$XDG_RUNTIME_DIR` 아래의 소켓 이름.
pub const SOCKET: &str = "x-inputd.sock";
/// 데몬이 만드는 가상 장치의 이름. 장치 목록에서 뺀다.
pub const VIRTUAL_NAME: &str = "X virtual input";
/// 생존 신호 간격과 만료 (FR-INP-077).
pub const ALIVE_US: u64 = 1_000_000;
pub const WATCHDOG_US: u64 = 3_000_000;
/// 이만큼 입력이 없으면 양쪽 모두 타이머를 세운다.
pub const IDLE_US: u64 = 10_000_000;

/// 장치 식별자. 같은 제품을 여러 개 꽂아도 꽂은 자리로 나뉜다. 에이전트와 데몬이 같은 식으로 만든다.
pub fn device_id(vendor: u16, product: u16, phys: &str) -> String {
    format!("{vendor:04x}:{product:04x}:{phys}")
}

/// 물리 휠 한 줄이 허락하는 보간 스크롤의 줄 수. 설정에서 고를 수 있는 가장 큰 거리(5줄 × 10배)보다 조금 크다.
pub const WHEEL_PER_TICK: i32 = 60;
/// 물리 휠이 멈춘 뒤 보간 스크롤을 받는 시간.
pub const WHEEL_US: u64 = 3_000_000;

/// 판정 테이블 중 `x-inputd`가 쓰는 부분. 키보드 단축키는 담지 않는다(키보드는 그랩하지 않는다).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WireTable {
    pub generation: u64,
    pub input: Option<InputTable>,
    pub mouse_hotkeys: Vec<(MouseChord, u32)>,
    pub hotkeys_paused: bool,
    /// 모든 조합을 그대로 받는 앱의 슬롯.
    pub passthrough_apps: Vec<u32>,
    /// 데몬이 직접 누를 조합: 동작 번호 → 조합. 물리 버튼이 그 동작을 일으킬 때만 낸다.
    /// 없으면 에이전트가 화면 서버로 누른다(X11).
    pub chords: Option<BTreeMap<u32, Chord>>,
}

/// 표가 가질 수 있는 가장 큰 칸 수. 장치 32 × 앱 64 × 디스플레이 8.
const MAX_CELLS: usize = 32 * 64 * 8;

impl WireTable {
    /// `keys`면 조합을 데몬이 누른다.
    pub fn from_table(t: &HookTable, generation: u64, keys: bool) -> Self {
        let mut mouse_hotkeys: Vec<_> = t.mouse_hotkeys.iter().map(|(c, s)| (*c, *s)).collect();
        mouse_hotkeys.sort_unstable();
        let mut passthrough_apps: Vec<u32> =
            t.passthrough.iter().filter(|(_, c)| c.is_none()).map(|(a, _)| *a).collect();
        passthrough_apps.sort_unstable();
        // 데몬은 포인터의 화면 위치를 모른다. 디스플레이 조건은 "그 밖"의 값을 쓴다.
        let input = t.input.clone().map(|i| InputTable { displays: Vec::new(), chords: Default::default(), ..i });
        let chords =
            keys.then(|| t.input.iter().flat_map(|i| &i.chords).map(|(id, c)| (*id, *c)).collect::<BTreeMap<_, _>>());
        Self { generation, input, mouse_hotkeys, hotkeys_paused: t.hotkeys_paused, passthrough_apps, chords }
    }

    pub fn into_table(self) -> HookTable {
        HookTable {
            input: self.input,
            mouse_hotkeys: self.mouse_hotkeys.into_iter().collect(),
            hotkeys_paused: self.hotkeys_paused,
            passthrough: self.passthrough_apps.into_iter().map(|a| (a, None)).collect(),
            ..Default::default()
        }
    }

    /// 범위 검사. 틀리면 이유를 돌려주고 표를 쓰지 않는다.
    pub fn check(&self) -> Result<(), &'static str> {
        let chords = self.chords.as_ref().map_or(0, BTreeMap::len);
        if self.mouse_hotkeys.len() > 256 || self.passthrough_apps.len() > 1024 || chords > 256 {
            return Err("too many entries");
        }
        if self.mouse_hotkeys.iter().any(|(c, _)| c.button as usize >= MAX_BUTTONS) {
            return Err("button out of range");
        }
        let Some(t) = &self.input else { return Ok(()) };
        let cells = t.device_slots as usize * t.app_slots as usize * t.display_slots as usize;
        if cells == 0 || cells > MAX_CELLS || t.index.len() != cells || t.resolved.len() > MAX_CELLS {
            return Err("table shape");
        }
        if t.index.iter().any(|i| *i as usize >= t.resolved.len()) {
            return Err("index out of range");
        }
        let slots_ok = t.class_default.iter().chain(t.devices.values()).all(|s| *s < t.device_slots)
            && t.apps.values().all(|s| *s < t.app_slots)
            && t.displays.iter().all(|(_, s)| *s < t.display_slots);
        if !slots_ok || t.devices.len() > 256 || t.apps.len() > 1024 || t.displays.len() > 64 {
            return Err("slot out of range");
        }
        for r in &t.resolved {
            let factor = |v: f32| v.is_finite() && (0.0..=100.0).contains(&v);
            let modifiers = r.modifiers.iter().all(|m| !matches!(m, ScrollModifier::Fast(f) if !factor(*f)));
            let buttons = r.buttons.iter().all(|b| !matches!(b, ButtonAction::Remap(n) if *n as usize >= MAX_BUTTONS));
            let gesture = r.gesture.is_none_or(|g| {
                (g.button as usize) < MAX_BUTTONS && g.threshold.is_finite() && (1.0..=10_000.0).contains(&g.threshold)
            });
            if !factor(r.scroll.speed) || !modifiers || !buttons || !gesture {
                return Err("value out of range");
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToDaemon {
    /// 첫 메시지. [`FromDaemon::Challenge`]의 값을 되돌려야 한다.
    Hello {
        protocol: u32,
        nonce: u64,
        combo: EmergencyCombo,
    },
    Table(WireTable),
    /// 활성 앱 슬롯과 일시 정지 (FR-INP-034).
    Context {
        app_slot: u32,
        suspended: bool,
    },
    Alive {
        seq: u64,
    },
    /// 보간한 스크롤 (1/120 줄, 위와 오른쪽이 양수). 방금 굴린 물리 휠이 허락한 만큼만 낸다.
    /// 키나 클릭을 내라는 요청은 없다. 그것은 [`WireTable`]과 물리 버튼이 정한다.
    Wheel {
        x: i32,
        y: i32,
    },
    /// 눌린 채 합성한 것을 모두 뗀다 (FR-INP-069).
    ReleaseSynth,
    /// 사용자가 비상 해제를 풀었다.
    Resume,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FromDaemon {
    /// 연결을 받아들였다. 이 값은 지금 살아 있는 상대만 안다.
    Challenge {
        nonce: u64,
    },
    /// 연결을 받지 않았다. 바로 끊는다.
    Refused {
        reason: String,
    },
    Ready {
        protocol: u32,
        uinput: bool,
        mice: u32,
    },
    Idle,
    Active,
    /// 표를 받지 않았다.
    Rejected {
        generation: u64,
        reason: String,
    },
    Msg(HookMsg),
    /// 지금 그랩한 장치 수.
    Grabbed {
        count: u32,
    },
    Stats {
        events: u64,
        max_us: u64,
        over_budget: u64,
    },
}

pub fn write_frame<T: Serialize>(w: &mut impl Write, m: &T) -> io::Result<()> {
    let body = serde_json::to_vec(m).map_err(io::Error::other)?;
    if body.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut buf = Vec::with_capacity(body.len() + 4);
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(&body);
    w.write_all(&buf)
}

pub fn read_frame<T: for<'de> Deserialize<'de>>(r: &mut impl Read) -> io::Result<T> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// 비차단 소켓에서 조각조각 온 덩이를 모은다.
#[derive(Debug, Default)]
pub struct FrameBuf(Vec<u8>);

impl FrameBuf {
    pub fn push(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    /// 다 온 덩이 하나. 잘못된 덩이면 연결을 끊어야 한다.
    pub fn take<T: for<'de> Deserialize<'de>>(&mut self) -> io::Result<Option<T>> {
        let Some(head) = self.0.first_chunk::<4>() else { return Ok(None) };
        let len = u32::from_le_bytes(*head) as usize;
        if len > MAX_FRAME {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
        }
        if self.0.len() < len + 4 {
            return Ok(None);
        }
        let r = serde_json::from_slice(&self.0[4..len + 4]).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
        self.0.drain(..len + 4);
        r.map(Some)
    }
}

/// evdev 키 번호 (linux/input-event-codes.h). X11의 키 번호는 여기에 8을 더한 값이다.
const KEYS: &[(Key, u16)] = {
    use Key::*;
    &[
        (Escape, 1),
        (Num1, 2),
        (Num2, 3),
        (Num3, 4),
        (Num4, 5),
        (Num5, 6),
        (Num6, 7),
        (Num7, 8),
        (Num8, 9),
        (Num9, 10),
        (Num0, 11),
        (Minus, 12),
        (Equal, 13),
        (Backspace, 14),
        (Tab, 15),
        (Q, 16),
        (W, 17),
        (E, 18),
        (R, 19),
        (T, 20),
        (Y, 21),
        (U, 22),
        (I, 23),
        (O, 24),
        (P, 25),
        (LeftBracket, 26),
        (RightBracket, 27),
        (Enter, 28),
        (LeftCtrl, 29),
        (A, 30),
        (S, 31),
        (D, 32),
        (F, 33),
        (G, 34),
        (H, 35),
        (J, 36),
        (K, 37),
        (L, 38),
        (Semicolon, 39),
        (Quote, 40),
        (Grave, 41),
        (LeftShift, 42),
        (Backslash, 43),
        (Z, 44),
        (X, 45),
        (C, 46),
        (V, 47),
        (B, 48),
        (N, 49),
        (M, 50),
        (Comma, 51),
        (Period, 52),
        (Slash, 53),
        (RightShift, 54),
        (LeftAlt, 56),
        (Space, 57),
        (CapsLock, 58),
        (F1, 59),
        (F2, 60),
        (F3, 61),
        (F4, 62),
        (F5, 63),
        (F6, 64),
        (F7, 65),
        (F8, 66),
        (F9, 67),
        (F10, 68),
        (F11, 87),
        (F12, 88),
        (RightCtrl, 97),
        (RightAlt, 100),
        (Home, 102),
        (Up, 103),
        (PageUp, 104),
        (Left, 105),
        (Right, 106),
        (End, 107),
        (Down, 108),
        (PageDown, 109),
        (Delete, 111),
        (LeftCmd, 125),
        (RightCmd, 126),
        (F13, 183),
        (F14, 184),
        (F15, 185),
        (F16, 186),
        (F17, 187),
        (F18, 188),
        (F19, 189),
        (F20, 190),
        (F21, 191),
        (F22, 192),
        (F23, 193),
        (F24, 194),
        (Fn, 464),
    ]
};

pub fn key_to_evdev(k: Key) -> Option<u16> {
    KEYS.iter().find(|(x, _)| *x == k).map(|(_, c)| *c)
}

pub fn evdev_to_key(code: u16) -> Option<Key> {
    KEYS.iter().find(|(_, c)| *c == code).map(|(k, _)| *k)
}

#[cfg(test)]
mod tests {
    use super::*;
    use x_pal::input::{CLASS_SLOTS, Resolved, ScrollParams};

    fn table() -> InputTable {
        let invert = ScrollParams { invert_v: true, ..ScrollParams::IDENTITY };
        let mut t = InputTable::by_class(
            Resolved { scroll: invert, ..Default::default() },
            Default::default(),
            Default::default(),
        );
        t.devices.insert(x_pal::input::device_key("046d:c08b:x"), 0);
        t
    }

    #[test]
    fn fr_inp_080_only_tables_in_range_pass() {
        let ok = WireTable { generation: 3, input: Some(table()), ..Default::default() };
        assert_eq!(ok.check(), Ok(()));
        assert_eq!(WireTable::default().check(), Ok(()));
        let bad = |f: fn(&mut InputTable)| {
            let mut t = table();
            f(&mut t);
            WireTable { input: Some(t), ..Default::default() }.check().is_err()
        };
        assert!(bad(|t| t.index[1] = 9));
        assert!(bad(|t| t.index.truncate(2)));
        assert!(bad(|t| t.app_slots = 0));
        assert!(bad(|t| t.class_default[0] = CLASS_SLOTS as u16));
        assert!(bad(|t| t.resolved[0].scroll.speed = f32::INFINITY));
        assert!(bad(|t| t.resolved[0].scroll.speed = -1.0));
        assert!(bad(|t| t.resolved[0].buttons[3] = ButtonAction::Remap(99)));
        let many = (0..300).map(|i| (i, Chord { mods: x_pal::input::Mods::NONE, key: Key::A })).collect();
        assert!(WireTable { chords: Some(many), ..Default::default() }.check().is_err());
        assert!(bad(|t| (t.device_slots, t.app_slots, t.display_slots) = (u16::MAX, u16::MAX, u16::MAX)));
    }

    #[test]
    fn tables_survive_the_wire() {
        let chord = MouseChord { mods: x_pal::input::Mods::ALT, button: 3 };
        let t = HookTable {
            input: Some(table()),
            mouse_hotkeys: [(chord, 7)].into(),
            passthrough: [(5, None)].into(),
            ..Default::default()
        };
        let m = ToDaemon::Table(WireTable::from_table(&t, 1, true));
        let mut buf = Vec::new();
        write_frame(&mut buf, &m).unwrap();
        let ToDaemon::Table(got) = read_frame(&mut buf.as_slice()).unwrap() else { panic!() };
        let back = got.into_table();
        assert_eq!(back.input, t.input);
        assert_eq!(back.mouse_hotkeys, t.mouse_hotkeys);
        assert_eq!(back.passthrough, t.passthrough);

        // 한 바이트씩 와도 같다.
        let mut fb = FrameBuf::default();
        let mut got = None;
        for b in &buf {
            assert!(got.is_none());
            fb.push(&[*b]);
            got = fb.take::<ToDaemon>().unwrap();
        }
        assert_eq!(got, Some(m));
    }

    #[test]
    fn oversized_and_garbage_frames_are_refused() {
        let mut fb = FrameBuf::default();
        fb.push(&u32::MAX.to_le_bytes());
        assert!(fb.take::<ToDaemon>().is_err());
        assert!(read_frame::<ToDaemon>(&mut u32::MAX.to_le_bytes().as_slice()).is_err());
        let mut fb = FrameBuf::default();
        fb.push(&[2, 0, 0, 0, b'{', b'x']);
        assert!(fb.take::<ToDaemon>().is_err());
    }

    #[test]
    fn key_codes_are_unique_and_complete() {
        let mut codes: Vec<u16> = KEYS.iter().map(|k| k.1).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), KEYS.len());
        for v in 1..=Key::Fn as u16 {
            let k = Key::from_u16(v).unwrap();
            assert_eq!(key_to_evdev(k).and_then(evdev_to_key), Some(k), "{k:?}");
        }
    }
}
