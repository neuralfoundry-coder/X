//! 입력 허브 (07 §6, §6.1).
//!
//! 전역 훅은 X에서 가장 위험한 부분이다. 콜백 안의 판정 로직은 OS와 무관하므로 여기에
//! 한 번만 쓰고 각 OS의 PAL은 네이티브 이벤트를 [`RawEvent`]로 바꿔 [`HookCore::on_event`]를
//! 부른다. 이렇게 하면 안전 규칙이 세 OS에서 같고 가짜 PAL로 시험할 수 있다.
//!
//! 콜백 규칙 (07 §6.1, FR-INP-060–069):
//! 1. 블로킹, 할당, I/O, 락 대기를 하지 않는다. 여기의 모든 경로는 원자 연산,
//!    `ArcSwap::load`(잠금 없음), 고정 크기 큐 push만 쓴다.
//! 2. 첫 단계는 비상 해제 판정이다. 판정 테이블, 설정, 코어에 의존하지 않는다.
//! 3. 판정 테이블은 원자적으로 교체한다.
//! 4. 큐가 가득 찼거나 소비자가 100 ms 넘게 비우지 않으면 모든 변환을 멈추고 통과시킨다.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};

use crate::capability::{Capability, PalError, PalResult};
use crate::drag::{DragMsg, DragTable, DragTracker, PointerEvent};
use crate::services::DeviceClass;

pub use crate::input_transform::*;

// ───────────────────────────── 키와 조합 ─────────────────────────────

/// 물리 키 위치 (US 배열 기준 이름). 단축키는 기본적으로 물리 키 기준이다(specs/10 §11).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u16)]
pub enum Key {
    A = 1,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Num0,
    Num1,
    Num2,
    Num3,
    Num4,
    Num5,
    Num6,
    Num7,
    Num8,
    Num9,
    Left,
    Right,
    Up,
    Down,
    Enter,
    Space,
    Backspace,
    Tab,
    Escape,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    Minus,
    Equal,
    LeftBracket,
    RightBracket,
    Backslash,
    Semicolon,
    Quote,
    Comma,
    Period,
    Slash,
    Grave,
    LeftShift,
    RightShift,
    LeftCtrl,
    RightCtrl,
    LeftAlt,
    RightAlt,
    LeftCmd,
    RightCmd,
    CapsLock,
    Fn,
}

impl Key {
    const NAMED: &'static [(&'static str, Key)] = &[
        ("Left", Key::Left),
        ("Right", Key::Right),
        ("Up", Key::Up),
        ("Down", Key::Down),
        ("Enter", Key::Enter),
        ("Return", Key::Enter),
        ("Space", Key::Space),
        ("Backspace", Key::Backspace),
        ("Tab", Key::Tab),
        ("Esc", Key::Escape),
        ("Escape", Key::Escape),
        ("Delete", Key::Delete),
        ("Home", Key::Home),
        ("End", Key::End),
        ("PageUp", Key::PageUp),
        ("PageDown", Key::PageDown),
        ("-", Key::Minus),
        ("=", Key::Equal),
        ("[", Key::LeftBracket),
        ("]", Key::RightBracket),
        ("\\", Key::Backslash),
        (";", Key::Semicolon),
        ("'", Key::Quote),
        (",", Key::Comma),
        (".", Key::Period),
        ("/", Key::Slash),
        ("`", Key::Grave),
        ("←", Key::Left),
        ("→", Key::Right),
        ("↑", Key::Up),
        ("↓", Key::Down),
    ];

    /// 설정 파일 표기(`Left`, `A`, `1`, `F5`, `/`)를 키로.
    pub fn parse(s: &str) -> Option<Key> {
        if let Some((_, k)) = Self::NAMED.iter().find(|(n, _)| n.eq_ignore_ascii_case(s)) {
            return Some(*k);
        }
        let mut chars = s.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            if c.is_ascii_alphabetic() {
                return Self::from_u16(Key::A as u16 + (c.to_ascii_uppercase() as u16 - 'A' as u16));
            }
            if c.is_ascii_digit() {
                return Self::from_u16(Key::Num0 as u16 + (c as u16 - '0' as u16));
            }
        }
        if let Some(n) = s.strip_prefix(['F', 'f']).and_then(|n| n.parse::<u16>().ok())
            && (1..=24).contains(&n)
        {
            return Self::from_u16(Key::F1 as u16 + n - 1);
        }
        None
    }

    pub fn from_u16(v: u16) -> Option<Key> {
        ALL_KEYS.iter().copied().find(|k| *k as u16 == v)
    }

    /// 설정 파일 표기.
    pub fn name(self) -> String {
        let v = self as u16;
        if (Key::A as u16..=Key::Z as u16).contains(&v) {
            return ((b'A' + (v - Key::A as u16) as u8) as char).to_string();
        }
        if (Key::Num0 as u16..=Key::Num9 as u16).contains(&v) {
            return ((b'0' + (v - Key::Num0 as u16) as u8) as char).to_string();
        }
        if (Key::F1 as u16..=Key::F24 as u16).contains(&v) {
            return format!("F{}", v - Key::F1 as u16 + 1);
        }
        Self::NAMED
            .iter()
            .find(|(n, k)| *k == self && n.is_ascii())
            .map(|(n, _)| (*n).to_string())
            .unwrap_or_else(|| format!("{self:?}"))
    }

    pub fn is_modifier(self) -> bool {
        (self as u16) >= Key::LeftShift as u16
    }
}

const ALL_KEYS: &[Key] = {
    use Key::*;
    &[
        A,
        B,
        C,
        D,
        E,
        F,
        G,
        H,
        I,
        J,
        K,
        L,
        M,
        N,
        O,
        P,
        Q,
        R,
        S,
        T,
        U,
        V,
        W,
        X,
        Y,
        Z,
        Num0,
        Num1,
        Num2,
        Num3,
        Num4,
        Num5,
        Num6,
        Num7,
        Num8,
        Num9,
        Left,
        Right,
        Up,
        Down,
        Enter,
        Space,
        Backspace,
        Tab,
        Escape,
        Delete,
        Home,
        End,
        PageUp,
        PageDown,
        F1,
        F2,
        F3,
        F4,
        F5,
        F6,
        F7,
        F8,
        F9,
        F10,
        F11,
        F12,
        F13,
        F14,
        F15,
        F16,
        F17,
        F18,
        F19,
        F20,
        F21,
        F22,
        F23,
        F24,
        Minus,
        Equal,
        LeftBracket,
        RightBracket,
        Backslash,
        Semicolon,
        Quote,
        Comma,
        Period,
        Slash,
        Grave,
        LeftShift,
        RightShift,
        LeftCtrl,
        RightCtrl,
        LeftAlt,
        RightAlt,
        LeftCmd,
        RightCmd,
        CapsLock,
        Fn,
    ]
};

/// 수식키 비트. macOS의 Option은 `ALT`, Windows 키·Super는 `CMD`로 둔다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Mods(pub u8);

impl Mods {
    pub const NONE: Mods = Mods(0);
    pub const CMD: Mods = Mods(1);
    pub const CTRL: Mods = Mods(2);
    pub const ALT: Mods = Mods(4);
    pub const SHIFT: Mods = Mods(8);

    pub const fn union(self, o: Mods) -> Mods {
        Mods(self.0 | o.0)
    }
    pub const fn contains(self, o: Mods) -> bool {
        self.0 & o.0 == o.0
    }
}

impl std::ops::BitOr for Mods {
    type Output = Mods;
    fn bitor(self, o: Mods) -> Mods {
        self.union(o)
    }
}

/// 수식키 + 키.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Chord {
    pub mods: Mods,
    pub key: Key,
}

// ───────────────────────────── 이벤트와 판정 ─────────────────────────────

/// 네이티브 이벤트를 정규화한 것. 할당 없는 `Copy` 타입이다.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RawEvent {
    KeyDown {
        key: Key,
        mods: Mods,
        repeat: bool,
    },
    KeyUp {
        key: Key,
        mods: Mods,
    },
    /// 수식키 상태 변화. 좌우 Shift 구분을 위해 키를 담는다.
    Modifier {
        key: Key,
        down: bool,
        mods: Mods,
    },
    /// `continuous`는 트랙패드처럼 픽셀 단위 연속 스크롤.
    Scroll {
        dx: f32,
        dy: f32,
        continuous: bool,
        device: DeviceClass,
    },
    MouseMove,
    MouseButton {
        button: u8,
        down: bool,
    },
    /// 추가 버튼(가운데 이상)을 누른 채 움직임 (FR-INP-055). 좌표는 [`EventMeta`]에 있다.
    ExtraButtonDrag {
        button: u8,
    },
}

/// 콜백이 OS에 돌려줄 결정.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Decision {
    Pass,
    Block,
    /// 스크롤 값을 바꿔 통과.
    ReplaceScroll {
        dx: f32,
        dy: f32,
    },
    /// 수식키 동작을 적용한 스크롤 (FR-INP-031). 축이 바뀔 수 있고 `clear`의 수식키 표시를 뺀다.
    RewriteScroll {
        dx: f32,
        dy: f32,
        clear: Mods,
    },
    /// 다른 마우스 버튼으로 바꿔 통과 (FR-INP-053).
    ReplaceButton {
        button: u8,
    },
}

/// 큐로 코어에 넘기는 사본. `Copy`라 넣을 때 할당이 없다.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum HookMsg {
    Hotkey {
        slot: u32,
        repeat: bool,
    },
    /// 순차 단축키의 첫 조합이 눌렸다 (FR-CMD-018).
    SequenceStart {
        prefix: u32,
    },
    /// 부드러운 스크롤 합성 요청 (FR-INP-024). 값은 줄(틱) 단위.
    SmoothScroll {
        dx: f32,
        dy: f32,
        at_us: u64,
        /// 보간 매개변수 번호 ([`Resolved::profile`]).
        profile: u32,
        /// 합성 이벤트에 남길 수식키.
        mods: Mods,
    },
    /// 부드러운 스크롤 취소 조건 (FR-INP-029).
    CancelSmooth,
    /// 누른 키의 사본 (스니펫 자동 확장, specs/01 §8.6). 이벤트는 그대로 통과한다.
    /// `context`는 활성 앱이 바뀔 때마다 달라진다.
    Key {
        key: Key,
        mods: Mods,
        repeat: bool,
        context: u32,
    },
    /// 마우스 버튼을 눌렀다. 입력 위치가 바뀌었을 수 있다.
    KeyReset,
    /// 비상 해제가 걸렸다 (07 §6.1 규칙 7).
    Bypassed,
    /// OS가 훅을 끊었다가 PAL이 재설치했다 (FR-INP-062).
    HookReinstalled,
    /// 녹화의 키·클릭 시각화용 관찰 (FR-CAP-060). [`HookShared::observe`]가 켜진 동안만 온다.
    ObservedKey {
        key: Key,
        mods: Mods,
    },
    ObservedClick,
    /// 가로챈 단축키(키보드·마우스 버튼)를 뗐다.
    HotkeyReleased {
        slot: u32,
    },
    /// 버튼에 배정한 동작의 누름과 뗌 (FR-INP-051, 052).
    ButtonAct {
        id: u32,
        down: bool,
    },
    /// 배정한 동작을 한 번 (제스처, FR-INP-055).
    ButtonTap {
        id: u32,
    },
    /// 원래 클릭을 다시 낸다 (FR-INP-056).
    ButtonClick {
        button: u8,
    },
    /// 확대(양수)·축소(음수) 단계 (FR-INP-031).
    Zoom {
        steps: i8,
    },
    /// 포인터가 다른 디스플레이로 갔다. 값은 [`InputTable::displays`]의 칸 (FR-INP-043).
    DisplayChanged {
        slot: u16,
    },
    /// 뗌을 큐에 넣지 못했다. 눌린 채 남은 합성 입력을 모두 뗀다 (FR-INP-069).
    ReleaseHeld,
    /// 창 드래그 (specs/02 §8.2).
    Drag(DragMsg),
}

/// 스크롤 방향 설정. 값은 "최종 방향"이다 (FR-INP-023).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScrollDirection {
    #[default]
    System,
    Natural,
    Standard,
}

/// 장치 종류별 스크롤 변환 파라미터. 판정 테이블 생성 시 OS의 현재 방향과 합쳐
/// `invert_*` 불리언으로 미리 계산한다.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScrollParams {
    pub invert_v: bool,
    pub invert_h: bool,
    pub speed: f32,
    pub smooth: bool,
}

impl ScrollParams {
    pub const IDENTITY: ScrollParams = ScrollParams { invert_v: false, invert_h: false, speed: 1.0, smooth: false };

    pub fn is_identity(&self) -> bool {
        !self.invert_v && !self.invert_h && (self.speed - 1.0).abs() < f32::EPSILON && !self.smooth
    }
}

impl Default for ScrollParams {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// 미리 컴파일한 판정 테이블. 설정이 바뀌면 코어가 새로 만들어 원자적으로 교체한다.
#[derive(Clone, Debug, Default)]
pub struct HookTable {
    /// 단축키 → 코어가 정한 슬롯 번호.
    pub hotkeys: HashMap<Chord, u32>,
    /// 순차 단축키: 첫 조합 → 앞 번호, (앞 번호, 다음 키) → 슬롯.
    pub sequences: HashMap<Chord, u32>,
    pub sequence_next: HashMap<(u32, Key), u32>,
    /// 다음 키를 기다리는 시간.
    pub sequence_timeout_us: u64,
    /// `command.hotkeys.pause` 상태.
    pub hotkeys_paused: bool,
    /// 앱 슬롯별 통과시킬 조합 (FR-CMD-024, FR-WIN-012). `None` 조합은 전부.
    pub passthrough: HashSet<(u32, Option<Chord>)>,
    /// 키 사본을 코어에 넘기는가 (스니펫 자동 확장이 켜졌을 때만).
    pub key_copy: bool,
    /// 키 사본을 넘기지 않을 앱 슬롯 (FR-LAU-096).
    pub key_copy_excluded: HashSet<u32>,
    /// 수식키 + 마우스 버튼 단축키 (FR-INP-057).
    pub mouse_hotkeys: HashMap<MouseChord, u32>,
    /// 입력 모듈의 변환 표. 바꿀 것이 없으면 `None`.
    pub input: Option<InputTable>,
    /// 창 드래그 구독 (창 모듈).
    pub drag: DragTable,
}

impl HookTable {
    /// 이벤트를 바꾸거나 막는 구독이 하나라도 있는가. 없으면 훅을 제거한다(07 §6.1 규칙 6).
    pub fn needs_hook(&self) -> bool {
        !self.hotkeys.is_empty()
            || !self.sequences.is_empty()
            || !self.mouse_hotkeys.is_empty()
            || self.input.is_some()
            || self.drag.active()
            || self.key_copy
    }
}

/// 비상 해제 조합 (FR-INP-064, 065). 끌 수 없고 후보 중에서만 고른다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmergencyCombo {
    /// 양쪽 Shift를 누른 채 Esc.
    #[default]
    #[serde(rename = "both-shift-esc")]
    BothShiftEsc,
    /// Esc 다섯 번 (2초 안).
    #[serde(rename = "esc-x5")]
    EscFive,
}

/// 훅 스레드와 코어가 나누는 상태. 모두 원자 값이다.
#[derive(Debug)]
pub struct HookShared {
    pub table: ArcSwap<HookTable>,
    /// 비상 해제 플래그. 켜지면 모든 이벤트를 그대로 통과시킨다.
    pub bypass: AtomicBool,
    /// 녹화 중에만 켠다. 키와 클릭을 큐에 복사할 뿐 판정에는 영향이 없다 (FR-CAP-060).
    pub observe: AtomicBool,
    /// (세대 << 32) | 활성 앱 슬롯. 코어가 활성 앱이 바뀔 때 갱신한다.
    pub context: AtomicU64,
    /// 소비자가 마지막으로 큐를 비운 시각 (µs, 단조 시계).
    pub drained_at_us: AtomicU64,
    /// 큐에 들어간 뒤 아직 비워지지 않은 가장 오래된 항목의 시각. 0이면 비어 있음.
    pub oldest_pending_us: AtomicU64,
    pub reinstall_count: AtomicU32,
    pub events: AtomicU64,
    pub over_budget: AtomicU64,
    pub max_callback_ns: AtomicU64,
    pub dropped: AtomicU64,
    /// 합성 스레드가 아직 처리하지 않은 가장 오래된 요청의 시각. 0이면 비어 있음 (FR-INP-066).
    pub synth_pending_us: AtomicU64,
    /// 바꿔 누른 채 남아 있는 버튼 비트 (FR-INP-069).
    pub held_buttons: AtomicU32,
    /// 뗌을 큐에 넣지 못했다. 소비자가 큐를 비운 뒤 확인한다.
    pub release_needed: AtomicBool,
    /// 스크롤·버튼 변환을 잠시 멈춤 (전체 화면 앱, FR-INP-034).
    pub suspended: AtomicBool,
    /// 포인터가 있는 디스플레이를 따라간다. 켜져 있을 때만 포인터 이동을 구독한다 (FR-INP-043).
    pub track_display: AtomicBool,
    /// 장치 조건이 있다. 켜져 있을 때만 PAL이 이벤트의 출처 장치를 알아낸다 (FR-INP-003).
    pub track_device: AtomicBool,
}

/// 훅과 코어가 함께 쓰는 단조 시계 (µs). 같은 원점을 써야 정체 판정과 시각 비교가 맞는다.
/// 첫 호출 이후에는 할당 없이 읽는다.
pub fn monotonic_us() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// 스크롤 규약: `dy` 양수는 위로(macOS 기본), 휠은 줄 단위, 연속 입력은 포인트 단위.
/// 소비자가 이 시간 넘게 큐를 비우지 않으면 변환을 멈춘다 (FR-INP-066).
pub const STALL_US: u64 = 100_000;
/// 콜백 한 번의 예산 (07 §6.1 규칙 4).
pub const CALLBACK_BUDGET_NS: u64 = 200_000;
/// 큐 크기.
pub const QUEUE_CAPACITY: usize = 1024;

impl HookShared {
    pub fn new(table: HookTable) -> Arc<Self> {
        Arc::new(Self {
            table: ArcSwap::from_pointee(table),
            bypass: AtomicBool::new(false),
            observe: AtomicBool::new(false),
            context: AtomicU64::new(0),
            drained_at_us: AtomicU64::new(0),
            oldest_pending_us: AtomicU64::new(0),
            reinstall_count: AtomicU32::new(0),
            events: AtomicU64::new(0),
            over_budget: AtomicU64::new(0),
            max_callback_ns: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            synth_pending_us: AtomicU64::new(0),
            held_buttons: AtomicU32::new(0),
            release_needed: AtomicBool::new(false),
            suspended: AtomicBool::new(false),
            track_display: AtomicBool::new(false),
            track_device: AtomicBool::new(false),
        })
    }

    pub fn set_active_app_slot(&self, slot: u32) {
        let generation = (self.context.load(Ordering::Relaxed) >> 32).wrapping_add(1);
        self.context.store((generation << 32) | slot as u64, Ordering::Release);
    }

    /// 코어가 큐를 비운 뒤 부른다.
    pub fn mark_drained(&self, now_us: u64) {
        self.drained_at_us.store(now_us, Ordering::Release);
        self.oldest_pending_us.store(0, Ordering::Release);
    }

    /// 합성 스레드에 일을 넘길 때 부른다.
    pub fn synth_queued(&self, now_us: u64) {
        let _ = self.synth_pending_us.compare_exchange(0, now_us.max(1), Ordering::AcqRel, Ordering::Relaxed);
    }

    /// 합성 스레드가 받은 일을 모두 처리한 뒤 부른다.
    pub fn synth_drained(&self) {
        self.synth_pending_us.store(0, Ordering::Release);
    }

    /// 소비자나 합성 스레드가 100 ms 넘게 멈췄는가 (FR-INP-066).
    fn stalled(&self, oldest: &AtomicU64, now_us: u64) -> bool {
        let t = oldest.load(Ordering::Acquire);
        t != 0 && now_us.saturating_sub(t) > STALL_US
    }

    /// 콜백 처리 시간을 기록한다. PAL이 콜백 끝에서 부른다.
    pub fn record_callback(&self, elapsed_ns: u64) {
        self.events.fetch_add(1, Ordering::Relaxed);
        if elapsed_ns > CALLBACK_BUDGET_NS {
            self.over_budget.fetch_add(1, Ordering::Relaxed);
        }
        self.max_callback_ns.fetch_max(elapsed_ns, Ordering::Relaxed);
    }

    pub fn stats(&self) -> HookStats {
        HookStats {
            events: self.events.load(Ordering::Relaxed),
            over_budget: self.over_budget.load(Ordering::Relaxed),
            max_callback_ns: self.max_callback_ns.load(Ordering::Relaxed),
            reinstalls: self.reinstall_count.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            bypassed: self.bypass.load(Ordering::Acquire),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookStats {
    pub events: u64,
    pub over_budget: u64,
    pub max_callback_ns: u64,
    pub reinstalls: u32,
    pub dropped: u64,
    pub bypassed: bool,
}

/// 훅 스레드가 소유하는 판정기. 훅 스레드 하나만 쓰므로 내부 필드는 원자 값이 아니어도 된다.
pub struct HookCore {
    shared: Arc<HookShared>,
    producer: rtrb::Producer<HookMsg>,
    combo: EmergencyCombo,
    left_shift: bool,
    right_shift: bool,
    esc_presses: [u64; 5],
    esc_index: usize,
    /// 순차 단축키의 다음 키를 기다리는 중: (앞 번호, 첫 조합, 마감 시각).
    pending: Option<(u32, Chord, u64)>,
    drag: DragTracker,
    waker: Option<std::thread::Thread>,
    /// 가로챈 단축키 중 아직 떼지 않은 것. 슬롯이 없으면(순차 단축키의 첫 키) 알리지 않는다.
    blocked_keys: [Option<(Key, Option<u32>)>; 8],
    buttons: ButtonTracker,
    display: Option<u16>,
}

impl std::fmt::Debug for HookCore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookCore").field("combo", &self.combo).finish_non_exhaustive()
    }
}

/// 큐를 만든다. 생산자는 훅 스레드, 소비자는 코어가 갖는다.
pub fn hook_queue() -> (rtrb::Producer<HookMsg>, rtrb::Consumer<HookMsg>) {
    rtrb::RingBuffer::new(QUEUE_CAPACITY)
}

/// 활성 앱이 이 조합을 직접 받기로 했는가 (FR-CMD-024).
fn passes(t: &HookTable, app: u32, c: Chord) -> bool {
    t.passthrough.contains(&(app, None)) || t.passthrough.contains(&(app, Some(c)))
}

impl HookCore {
    /// 비상 해제 조합은 설치 시점에 굽는다 (FR-INP-064).
    pub fn new(shared: Arc<HookShared>, producer: rtrb::Producer<HookMsg>, combo: EmergencyCombo) -> Self {
        Self {
            shared,
            producer,
            combo,
            left_shift: false,
            right_shift: false,
            esc_presses: [0; 5],
            esc_index: 0,
            pending: None,
            drag: DragTracker::default(),
            waker: None,
            blocked_keys: [None; 8],
            buttons: ButtonTracker::default(),
            display: None,
        }
    }

    /// 스레드마다 한 번 생기는 할당(표를 읽는 손잡이, 단조 시계)을 미리 끝낸다.
    /// PAL이 훅 스레드에서 콜백을 켜기 전에 부른다.
    pub fn prepare(&self) {
        let _ = monotonic_us();
        drop(self.shared.table.load());
    }

    /// 큐에 넣은 뒤 깨울 소비자 스레드. `unpark`는 할당하거나 락을 기다리지 않는다.
    pub fn with_waker(mut self, consumer: std::thread::Thread) -> Self {
        self.waker = Some(consumer);
        self
    }

    pub fn shared(&self) -> &Arc<HookShared> {
        &self.shared
    }

    /// 비상 해제 조합. 판정의 일부를 다른 프로세스에 맡기는 PAL이 같은 조합을 넘겨준다.
    pub fn combo(&self) -> EmergencyCombo {
        self.combo
    }

    /// 콜백 본체. `synthetic`은 X가 합성한 이벤트 표식이 있는지 (FR-INP-067).
    /// `now_us`는 단조 시계.
    pub fn on_event(&mut self, ev: &RawEvent, synthetic: bool, now_us: u64) -> Decision {
        let origin = if synthetic { EventOrigin::Own } else { EventOrigin::Hardware };
        self.on_event_with(ev, &EventMeta { origin, ..Default::default() }, now_us)
    }

    /// 수식키·출처 장치·좌표를 함께 받는 본체.
    pub fn on_event_with(&mut self, ev: &RawEvent, meta: &EventMeta, now_us: u64) -> Decision {
        // (1) 비상 해제 판정. 테이블·설정·코어에 의존하지 않는다.
        if self.shared.bypass.load(Ordering::Acquire) {
            return Decision::Pass;
        }
        if self.check_emergency(ev, now_us) {
            self.shared.bypass.store(true, Ordering::Release);
            // 실패해도 상관없다: 코어는 플래그를 직접 확인한다.
            let _ = self.producer.push(HookMsg::Bypassed);
            if let Some(w) = &self.waker {
                w.unpark();
            }
            return Decision::Pass;
        }
        // (2) X가 합성한 이벤트는 다시 변환하지 않는다.
        if meta.origin == EventOrigin::Own {
            return Decision::Pass;
        }
        // (3) 포인터 이동은 조회 없이 통과. 디스플레이 조건이 있는 포인터 설정이 있을 때만 위치를 본다.
        if matches!(ev, RawEvent::MouseMove) {
            if self.shared.track_display.load(Ordering::Relaxed) {
                self.track_display(meta, now_us);
            }
            return Decision::Pass;
        }
        if self.shared.observe.load(Ordering::Relaxed) {
            match *ev {
                RawEvent::KeyDown { key, mods, repeat: false } => {
                    self.push(HookMsg::ObservedKey { key, mods }, now_us);
                }
                RawEvent::MouseButton { down: true, .. } => {
                    self.push(HookMsg::ObservedClick, now_us);
                }
                _ => {}
            }
        }
        // 누를 때 정한 동작은 소비자가 멈췄거나 표가 바뀌어도 뗄 때까지 끝낸다.
        if let Some(d) = self.finish_held(ev, meta, now_us) {
            return d;
        }
        // 소비자가 멈췄으면 변환하지 않는다 (FR-INP-066).
        if self.shared.stalled(&self.shared.oldest_pending_us, now_us) {
            if let RawEvent::MouseButton { button, down: true } = *ev {
                self.buttons.forget(button);
            }
            return Decision::Pass;
        }
        // (4) 테이블과 문맥 단어를 한 번씩 읽는다.
        let table = self.shared.table.load();
        let context = self.shared.context.load(Ordering::Acquire);
        let app_slot = (context & 0xFFFF_FFFF) as u32;
        // 키 사본. 차단하지 않으며 제외 앱에서는 넘기지 않는다 (FR-LAU-096).
        if table.key_copy && !table.key_copy_excluded.contains(&app_slot) {
            match *ev {
                RawEvent::KeyDown { key, mods, repeat } => {
                    self.push(HookMsg::Key { key, mods, repeat, context: (context >> 32) as u32 }, now_us);
                }
                RawEvent::MouseButton { down: true, .. } => {
                    self.push(HookMsg::KeyReset, now_us);
                }
                _ => {}
            }
        }

        match *ev {
            RawEvent::KeyDown { key, mods, repeat } => {
                if key == Key::Escape
                    && let Some(d) = self.drag_escape(now_us)
                {
                    return d;
                }
                if table.hotkeys_paused {
                    self.pending = None;
                    return Decision::Pass;
                }
                let chord = Chord { mods, key };
                if let Some((prefix, first, deadline)) = self.pending
                    && now_us <= deadline
                {
                    // 첫 조합을 누르고 있어 생긴 반복 입력은 삼키고 계속 기다린다.
                    if repeat && chord == first {
                        return Decision::Block;
                    }
                    self.pending = None;
                    // 첫 조합의 수식키를 아직 떼지 않았어도 받는다.
                    if first.mods.contains(mods)
                        && let Some(&slot) = table.sequence_next.get(&(prefix, key))
                        && self.push(HookMsg::Hotkey { slot, repeat: false }, now_us)
                    {
                        self.remember_key(key, Some(slot));
                        return Decision::Block;
                    }
                    // 해당 없는 키면 취소하고 평소대로 처리한다. 삼킨 첫 키는 재생하지 않는다.
                }
                self.pending = None;
                if let Some(&prefix) = table.sequences.get(&chord) {
                    if repeat || passes(&table, app_slot, chord) {
                        return Decision::Pass;
                    }
                    if !self.push(HookMsg::SequenceStart { prefix }, now_us) {
                        return Decision::Pass;
                    }
                    self.remember_key(key, None);
                    self.pending = Some((prefix, chord, now_us + table.sequence_timeout_us));
                    return Decision::Block;
                }
                let Some(&slot) = table.hotkeys.get(&chord) else {
                    return Decision::Pass;
                };
                if passes(&table, app_slot, chord) {
                    return Decision::Pass;
                }
                if self.push(HookMsg::Hotkey { slot, repeat }, now_us) {
                    if !repeat {
                        self.remember_key(key, Some(slot));
                    }
                    Decision::Block
                } else {
                    Decision::Pass
                }
            }
            RawEvent::Scroll { dx, dy, continuous, device } => {
                let Some(r) = self.transform(&table, device, app_slot, meta, now_us) else {
                    return Decision::Pass;
                };
                let v = self.buttons.scroll(dx, dy, continuous, meta, now_us, r);
                match v.msg {
                    Some(m) if self.push(m, now_us) => Decision::Block,
                    _ => v.decision,
                }
            }
            RawEvent::MouseButton { button, down: true } => {
                // 버튼을 누르면 진행 중인 부드러운 스크롤을 멈춘다 (FR-INP-029).
                if table.input.is_some() {
                    self.push(HookMsg::CancelSmooth, now_us);
                }
                self.extra_button_down(&table, button, app_slot, meta, now_us)
            }
            _ => Decision::Pass,
        }
    }

    /// PAL이 끌기 이벤트까지 구독해야 하는가. 설치할 때 한 번 본다.
    pub fn wants_drag(&self) -> bool {
        self.shared.table.load().drag.active()
    }

    /// 위치가 있는 버튼 이벤트. PAL은 드래그 구독이 있을 때 [`Self::on_event`]보다 먼저 부르고,
    /// `Pass`일 때만 이어서 `on_event`를 부른다. 할당과 락이 없다.
    pub fn on_pointer(&mut self, ev: &PointerEvent, synthetic: bool, now_us: u64) -> Decision {
        let oldest = self.shared.oldest_pending_us.load(Ordering::Acquire);
        let stalled = oldest != 0 && now_us.saturating_sub(oldest) > STALL_US;
        if synthetic {
            return Decision::Pass;
        }
        if stalled || self.shared.bypass.load(Ordering::Acquire) {
            if !self.drag.idle() {
                self.drag.reset();
                self.push(HookMsg::Drag(DragMsg::Cancel), now_us);
            }
            return Decision::Pass;
        }
        let table = self.shared.table.load();
        if !table.drag.active() && self.drag.idle() {
            return Decision::Pass;
        }
        let app = (self.shared.context.load(Ordering::Acquire) & 0xFFFF_FFFF) as u32;
        let mut drag = self.drag;
        let d = drag.step(&table.drag, app, ev, now_us, |m| self.push(HookMsg::Drag(m), now_us));
        self.drag = drag;
        // 막은 누름은 `on_event`로 이어지지 않으므로 여기서 관찰한다.
        if d == Decision::Block
            && ev.phase == crate::drag::PointerPhase::Down
            && self.shared.observe.load(Ordering::Relaxed)
        {
            self.push(HookMsg::ObservedClick, now_us);
        }
        d
    }

    fn drag_escape(&mut self, now_us: u64) -> Option<Decision> {
        let mut drag = self.drag;
        let d = drag.escape(|m| self.push(HookMsg::Drag(m), now_us));
        self.drag = drag;
        d
    }

    /// 다른 프로세스나 OS 중개자가 판정한 결과를 큐에 넣는다 (Linux의 `x-inputd`, 단축키 포털).
    /// 비상 해제는 이 프로세스의 플래그에도 반영한다.
    pub fn deliver(&mut self, msg: HookMsg, now_us: u64) -> bool {
        if msg == HookMsg::Bypassed {
            self.shared.bypass.store(true, Ordering::Release);
        }
        self.push(msg, now_us)
    }

    /// OS가 훅을 끊었다가 다시 설치했을 때 PAL이 부른다.
    pub fn on_reinstalled(&mut self, now_us: u64) {
        self.shared.reinstall_count.fetch_add(1, Ordering::Relaxed);
        self.push(HookMsg::HookReinstalled, now_us);
    }

    /// 변환할 표의 행. 변환하면 안 되는 상황이면 `None`.
    fn transform<'t>(
        &self,
        table: &'t HookTable,
        class: DeviceClass,
        app_slot: u32,
        meta: &EventMeta,
        now_us: u64,
    ) -> Option<&'t Resolved> {
        if meta.origin == EventOrigin::Foreign
            || self.shared.suspended.load(Ordering::Relaxed)
            || self.shared.stalled(&self.shared.synth_pending_us, now_us)
        {
            return None;
        }
        table.input.as_ref()?.lookup(class, app_slot, meta)
    }

    /// 추가 버튼(가운데 이상)을 눌렀을 때. 왼쪽·오른쪽 버튼은 언제나 통과한다.
    fn extra_button_down(
        &mut self,
        table: &HookTable,
        button: u8,
        app_slot: u32,
        meta: &EventMeta,
        now_us: u64,
    ) -> Decision {
        if button < FIRST_EXTRA_BUTTON {
            return Decision::Pass;
        }
        let chord = MouseChord { mods: meta.mods, button };
        let hotkey = table.mouse_hotkeys.get(&chord).copied().filter(|_| {
            meta.origin == EventOrigin::Hardware
                && !table.hotkeys_paused
                && !table.passthrough.contains(&(app_slot, None))
        });
        let resolved = self.transform(table, DeviceClass::Mouse, app_slot, meta, now_us);
        let v = self.buttons.down(button, meta, hotkey, resolved);
        if let Some(m) = v.msg
            && !self.push(m, now_us)
        {
            self.buttons.forget(button);
            return Decision::Pass;
        }
        if let Some(b) = v.press {
            self.shared.held_buttons.fetch_or(1 << b, Ordering::AcqRel);
        }
        v.decision
    }

    /// 가로챈 키·버튼의 뗌과 끌기. 해당이 없으면 `None`.
    fn finish_held(&mut self, ev: &RawEvent, meta: &EventMeta, now_us: u64) -> Option<Decision> {
        let v = match *ev {
            RawEvent::KeyDown { key, repeat: false, .. } => {
                // 뗌을 놓쳤던 키다. 다음 뗌을 잘못 삼키지 않게 지운다.
                self.take_key(key);
                return None;
            }
            RawEvent::KeyUp { key, .. } => {
                if let Some(slot) = self.take_key(key)? {
                    self.push(HookMsg::HotkeyReleased { slot }, now_us);
                }
                return Some(Decision::Block);
            }
            RawEvent::ExtraButtonDrag { button } => self.buttons.drag(button, meta),
            RawEvent::MouseButton { button, down: false } => {
                let shared = &self.shared;
                self.buttons.up(button, |b| shared.held_buttons.fetch_and(!(1 << b), Ordering::AcqRel) & (1 << b) != 0)
            }
            _ => return None,
        };
        if let Some(m) = v.msg
            && !self.push(m, now_us)
            && matches!(m, HookMsg::ButtonAct { .. } | HookMsg::HotkeyReleased { .. })
        {
            self.shared.release_needed.store(true, Ordering::Release);
        }
        Some(v.decision)
    }

    fn remember_key(&mut self, key: Key, slot: Option<u32>) {
        if let Some(e) = self.blocked_keys.iter_mut().find(|e| e.is_none()) {
            *e = Some((key, slot));
        }
    }

    fn take_key(&mut self, key: Key) -> Option<Option<u32>> {
        let e = self.blocked_keys.iter_mut().find(|e| e.is_some_and(|(k, _)| k == key))?;
        e.take().map(|(_, slot)| slot)
    }

    /// 포인터가 있는 디스플레이가 바뀌면 알린다 (FR-INP-043).
    fn track_display(&mut self, meta: &EventMeta, now_us: u64) {
        let table = self.shared.table.load();
        let Some(slot) = table.input.as_ref().map(|t| t.display_slot(meta.x, meta.y)) else { return };
        if self.display != Some(slot) && self.push(HookMsg::DisplayChanged { slot }, now_us) {
            self.display = Some(slot);
        }
    }

    fn push(&mut self, msg: HookMsg, now_us: u64) -> bool {
        match self.producer.push(msg) {
            Ok(()) => {
                let _ = self.shared.oldest_pending_us.compare_exchange(
                    0,
                    now_us.max(1),
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                );
                if let Some(w) = &self.waker {
                    w.unpark();
                }
                true
            }
            Err(_) => {
                self.shared.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    fn check_emergency(&mut self, ev: &RawEvent, now_us: u64) -> bool {
        match *ev {
            RawEvent::Modifier { key: Key::LeftShift, down, .. } => {
                self.left_shift = down;
                false
            }
            RawEvent::Modifier { key: Key::RightShift, down, .. } => {
                self.right_shift = down;
                false
            }
            RawEvent::KeyDown { key: Key::Escape, repeat: false, .. } => match self.combo {
                EmergencyCombo::BothShiftEsc => self.left_shift && self.right_shift,
                EmergencyCombo::EscFive => {
                    self.esc_presses[self.esc_index] = now_us;
                    self.esc_index = (self.esc_index + 1) % 5;
                    let oldest = self.esc_presses[self.esc_index];
                    oldest != 0 && now_us - oldest <= 2_000_000
                }
            },
            _ => false,
        }
    }
}

/// OS별 훅 설치. 훅 스레드에서 [`HookCore`]를 돌린다.
pub trait InputHub: Send + Sync {
    /// 이벤트 탭을 설치할 수 있는가 (입력 모니터링·접근성 권한, Wayland 등).
    fn capabilities(&self) -> Capability;
    /// 훅을 설치하고 판정기를 넘긴다. 이미 설치돼 있으면 교체한다.
    fn install(&self, core: HookCore) -> PalResult<()>;
    /// 훅을 제거한다. 판정할 구독이 없을 때 부른다.
    fn uninstall(&self);
    fn installed(&self) -> bool;
    /// 스크롤 이벤트 합성. 합성 표식을 붙여 다시 변환되지 않게 한다 (FR-INP-067).
    fn synthesize_scroll(&self, dx_px: f64, dy_px: f64) -> PalResult<()>;
    /// 멈출 때 눌린 채 남은 합성 키·버튼을 모두 놓는다 (FR-INP-069).
    fn release_synthesized(&self);
    /// 수식키 표시를 정해 스크롤을 합성한다. `mods`에 없는 수식키는 눌려 있어도 표시하지 않는다 (FR-INP-031).
    fn synthesize_scroll_with(&self, dx_px: f64, dy_px: f64, _mods: Mods) -> PalResult<()> {
        self.synthesize_scroll(dx_px, dy_px)
    }
    /// 키 조합을 누르거나 뗀다 (FR-INP-051).
    fn synthesize_chord(&self, _chord: Chord, _down: bool) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// 포인터 위치에서 마우스 버튼을 한 번 누르고 뗀다 (FR-INP-056).
    fn synthesize_click(&self, _button: u8) -> PalResult<()> {
        Err(PalError::unsupported("pal.common.unsupported"))
    }
    /// 트랙패드 쓸기를 듣는다 (FR-CMD-019). `None`이면 그만둔다. 알리기만 하고 시스템 제스처를 막지 않는다.
    fn watch_swipes(&self, sink: Option<crate::touch::SwipeSink>) -> PalResult<()> {
        if sink.is_some() { Err(PalError::unsupported("pal.input.swipe_unsupported")) } else { Ok(()) }
    }
    /// 훅이 설치돼 있고 OS가 끊지 않았는가. 잠자기에서 깨어난 뒤 한 번 확인한다 (§11).
    fn alive(&self) -> bool {
        self.installed()
    }
    /// 판정 테이블, 활성 앱, 일시 정지가 바뀌었다. 훅이 모든 이벤트를 받는 OS는 할 일이 없다.
    /// 필요한 키만 잡는 X11과 표를 다른 프로세스에 넘기는 `x-inputd`가 쓴다. 블로킹하지 않는다.
    fn refresh(&self) {}
    /// 지금 표의 입력 변환을 실제로 할 수 있는가 (FR-INP-081). 단축키만 되는 환경이 있다.
    fn transform_capabilities(&self) -> Capability {
        Capability::available()
    }
    /// 포인터가 있는 디스플레이의 한 프레임 (FR-INP-028). 모르면 `None`.
    fn frame_interval_us(&self) -> Option<u64> {
        None
    }
    /// 포인터 아래 창의 식별자 (FR-INP-029). 모르면 `None`.
    fn window_under_pointer(&self) -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(table: HookTable) -> (HookCore, rtrb::Consumer<HookMsg>, Arc<HookShared>) {
        let shared = HookShared::new(table);
        let (p, c) = hook_queue();
        (HookCore::new(shared.clone(), p, EmergencyCombo::BothShiftEsc), c, shared)
    }

    fn mouse_scroll(p: ScrollParams) -> InputTable {
        let r = Resolved { scroll: p, ..Default::default() };
        InputTable::by_class(r, Resolved::default(), Resolved::default())
    }

    fn left_half() -> Chord {
        Chord { mods: Mods::CTRL | Mods::ALT, key: Key::Left }
    }

    fn table_with_hotkey() -> HookTable {
        let mut t = HookTable::default();
        t.hotkeys.insert(left_half(), 7);
        t
    }

    fn kd(key: Key, mods: Mods) -> RawEvent {
        RawEvent::KeyDown { key, mods, repeat: false }
    }

    #[test]
    fn fr_cap_060_observes_only_while_recording() {
        let (mut core, mut rx, shared) = setup(table_with_hotkey());
        let click = RawEvent::MouseButton { button: 0, down: true };
        assert_eq!(core.on_event(&kd(Key::Up, Mods::CTRL), false, 1), Decision::Pass);
        core.on_event(&click, false, 2);
        assert!(rx.pop().is_err(), "녹화 중이 아니면 키를 큐에 넣지 않는다");
        shared.observe.store(true, Ordering::Relaxed);
        assert_eq!(core.on_event(&kd(Key::Up, Mods::CTRL), false, 3), Decision::Pass);
        assert_eq!(rx.pop().unwrap(), HookMsg::ObservedKey { key: Key::Up, mods: Mods::CTRL });
        core.on_event(&click, false, 4);
        assert_eq!(rx.pop().unwrap(), HookMsg::ObservedClick);
        // 단축키 판정은 그대로다.
        assert_eq!(core.on_event(&kd(Key::Left, Mods::CTRL | Mods::ALT), false, 5), Decision::Block);
    }

    /// 창 드래그가 막은 누름도 한 번만 관찰하고, 통과한 누름은 `on_event`가 한 번 관찰한다.
    #[test]
    fn fr_cap_060_observes_clicks_taken_by_window_drag() {
        use crate::drag::{PointerEvent, PointerPhase};
        let mut t = table_with_hotkey();
        t.drag.modifier = Some(Mods::CTRL);
        let (mut core, mut rx, shared) = setup(t);
        shared.observe.store(true, Ordering::Relaxed);
        for mods in [Mods::CTRL, Mods::NONE] {
            let ev = PointerEvent { phase: PointerPhase::Down, button: 0, at: crate::Point { x: 5, y: 5 }, mods };
            let d = core.on_pointer(&ev, false, 1);
            assert_eq!(d == Decision::Block, mods == Mods::CTRL);
            if d == Decision::Pass {
                core.on_event(&RawEvent::MouseButton { button: 0, down: true }, false, 1);
            }
            core.on_pointer(&PointerEvent { phase: PointerPhase::Up, ..ev }, false, 2);
            let seen = std::iter::from_fn(|| rx.pop().ok()).filter(|m| *m == HookMsg::ObservedClick).count();
            assert_eq!(seen, 1, "{mods:?}");
        }
    }

    #[test]
    fn hotkey_is_blocked_and_enqueued() {
        let (mut core, mut rx, _) = setup(table_with_hotkey());
        assert_eq!(core.on_event(&kd(Key::Left, Mods::CTRL | Mods::ALT), false, 10), Decision::Block);
        assert_eq!(rx.pop().unwrap(), HookMsg::Hotkey { slot: 7, repeat: false });
        assert_eq!(core.on_event(&kd(Key::Left, Mods::CTRL), false, 11), Decision::Pass);
    }

    /// 스니펫용 키 사본: 켰을 때만, 제외 앱에서는 넘기지 않고, 이벤트는 막지 않는다.
    #[test]
    fn fr_lau_096_key_copy_passes_and_respects_exclusion() {
        let mut t = table_with_hotkey();
        t.key_copy = true;
        t.key_copy_excluded.insert(9);
        let (mut core, mut rx, shared) = setup(t);
        shared.set_active_app_slot(1);
        assert_eq!(core.on_event(&kd(Key::A, Mods::NONE), false, 10), Decision::Pass);
        assert!(matches!(rx.pop().unwrap(), HookMsg::Key { key: Key::A, context: 1, .. }));
        // X가 합성한 이벤트는 사본도 만들지 않는다.
        core.on_event(&kd(Key::A, Mods::NONE), true, 11);
        assert!(rx.pop().is_err());
        shared.set_active_app_slot(9);
        assert_eq!(core.on_event(&kd(Key::A, Mods::NONE), false, 12), Decision::Pass);
        assert!(rx.pop().is_err());
        assert!(HookTable { key_copy: true, ..Default::default() }.needs_hook());
        assert!(!HookTable::default().needs_hook());
    }

    /// FR-CMD-018: 첫 조합 뒤 다음 키로 실행한다. 시간이 지나거나 다른 키가 오면 취소하고 그 키는 통과시킨다.
    #[test]
    fn fr_cmd_018_sequence() {
        let first = Chord { mods: Mods::CTRL, key: Key::W };
        let mut t = HookTable { sequence_timeout_us: 1_500_000, ..Default::default() };
        t.sequences.insert(first, 0);
        t.sequence_next.insert((0, Key::L), 3);
        assert!(t.needs_hook());
        let (mut core, mut rx, shared) = setup(t.clone());
        let start = kd(Key::W, Mods::CTRL);
        // 수식키를 누른 채여도, 뗀 뒤여도 된다. 첫 키의 반복 입력은 삼킨다.
        for (at, mods) in [(1, Mods::NONE), (10_000, Mods::CTRL)] {
            assert_eq!(core.on_event(&start, false, at), Decision::Block);
            assert_eq!(rx.pop().unwrap(), HookMsg::SequenceStart { prefix: 0 });
            let held = RawEvent::KeyDown { key: Key::W, mods: Mods::CTRL, repeat: true };
            assert_eq!(core.on_event(&held, false, at + 1), Decision::Block);
            assert_eq!(core.on_event(&kd(Key::L, mods), false, at + 2), Decision::Block);
            assert_eq!(rx.pop().unwrap(), HookMsg::Hotkey { slot: 3, repeat: false });
            shared.mark_drained(at + 3);
        }
        // 다른 키: 취소되고, 이어서 L을 눌러도 실행되지 않는다.
        core.on_event(&start, false, 20_000);
        assert_eq!(core.on_event(&kd(Key::Q, Mods::NONE), false, 20_001), Decision::Pass);
        assert_eq!(core.on_event(&kd(Key::L, Mods::NONE), false, 20_002), Decision::Pass);
        shared.mark_drained(20_003);
        // 시간 초과
        core.on_event(&start, false, 30_000);
        shared.mark_drained(30_001);
        assert_eq!(core.on_event(&kd(Key::L, Mods::NONE), false, 1_530_001), Decision::Pass);
        // 앱별 통과와 일시 정지
        t.passthrough.insert((9, None));
        shared.table.store(Arc::new(t.clone()));
        shared.set_active_app_slot(9);
        assert_eq!(core.on_event(&start, false, 1_600_000), Decision::Pass);
        shared.set_active_app_slot(1);
        core.on_event(&start, false, 1_600_001);
        shared.mark_drained(1_600_002);
        t.hotkeys_paused = true;
        shared.table.store(Arc::new(t));
        assert_eq!(core.on_event(&kd(Key::L, Mods::NONE), false, 1_600_003), Decision::Pass);
    }

    /// 15 §4.1-5: 비상 해제 키는 UI 없이 모든 변환을 끈다.
    #[test]
    fn emergency_release_stops_all_interception() {
        let mut t = table_with_hotkey();
        t.input = Some(mouse_scroll(ScrollParams { invert_v: true, ..ScrollParams::IDENTITY }));
        let (mut core, mut rx, shared) = setup(t);
        let m = Mods::SHIFT;
        core.on_event(&RawEvent::Modifier { key: Key::LeftShift, down: true, mods: m }, false, 1);
        core.on_event(&RawEvent::Modifier { key: Key::RightShift, down: true, mods: m }, false, 2);
        // 조합 자체도 통과한다.
        assert_eq!(core.on_event(&kd(Key::Escape, m), false, 3), Decision::Pass);
        assert!(shared.bypass.load(Ordering::Acquire));
        assert_eq!(rx.pop().unwrap(), HookMsg::Bypassed);
        // 이후 단축키와 스크롤 변환이 모두 멈춘다.
        assert_eq!(core.on_event(&kd(Key::Left, Mods::CTRL | Mods::ALT), false, 4), Decision::Pass);
        let scroll = RawEvent::Scroll { dx: 0.0, dy: 1.0, continuous: false, device: DeviceClass::Mouse };
        assert_eq!(core.on_event(&scroll, false, 5), Decision::Pass);
        // 같은 조합을 다시 눌러도 켜지지 않는다.
        core.on_event(&kd(Key::Escape, m), false, 6);
        assert!(shared.bypass.load(Ordering::Acquire));
    }

    #[test]
    fn single_shift_esc_is_not_emergency() {
        let (mut core, _rx, shared) = setup(HookTable::default());
        core.on_event(&RawEvent::Modifier { key: Key::LeftShift, down: true, mods: Mods::SHIFT }, false, 1);
        core.on_event(&kd(Key::Escape, Mods::SHIFT), false, 2);
        assert!(!shared.bypass.load(Ordering::Acquire));
    }

    #[test]
    fn esc_five_times_within_two_seconds() {
        let shared = HookShared::new(HookTable::default());
        let (p, _c) = hook_queue();
        let mut core = HookCore::new(shared.clone(), p, EmergencyCombo::EscFive);
        for i in 0..4 {
            core.on_event(&kd(Key::Escape, Mods::NONE), false, 1 + i * 300_000);
            assert!(!shared.bypass.load(Ordering::Acquire));
        }
        core.on_event(&kd(Key::Escape, Mods::NONE), false, 1_300_000);
        assert!(shared.bypass.load(Ordering::Acquire));
    }

    /// FR-INP-066: 소비자가 100 ms 넘게 멈추면 변환하지 않고 통과시킨다.
    #[test]
    fn stalled_consumer_passes_through() {
        let (mut core, _rx, _) = setup(table_with_hotkey());
        assert_eq!(core.on_event(&kd(Key::Left, Mods::CTRL | Mods::ALT), false, 1_000), Decision::Block);
        // 소비자가 비우지 않은 채 100 ms 넘게 지남
        assert_eq!(core.on_event(&kd(Key::Left, Mods::CTRL | Mods::ALT), false, 1_000 + STALL_US + 1), Decision::Pass);
    }

    #[test]
    fn drained_consumer_resumes() {
        let (mut core, mut rx, shared) = setup(table_with_hotkey());
        core.on_event(&kd(Key::Left, Mods::CTRL | Mods::ALT), false, 1_000);
        rx.pop().unwrap();
        shared.mark_drained(2_000);
        assert_eq!(core.on_event(&kd(Key::Left, Mods::CTRL | Mods::ALT), false, 1_000 + STALL_US + 5), Decision::Block);
    }

    #[test]
    fn full_queue_passes_instead_of_blocking() {
        let (mut core, _rx, shared) = setup(table_with_hotkey());
        let mut last = Decision::Block;
        for i in 0..(QUEUE_CAPACITY as u64 + 5) {
            last = core.on_event(&kd(Key::Left, Mods::CTRL | Mods::ALT), false, 1 + i);
        }
        assert_eq!(last, Decision::Pass);
        assert!(shared.stats().dropped > 0);
    }

    #[test]
    fn synthetic_events_are_not_transformed() {
        let input = Some(mouse_scroll(ScrollParams { invert_v: true, ..ScrollParams::IDENTITY }));
        let (mut core, _rx, _) = setup(HookTable { input, ..Default::default() });
        let scroll = RawEvent::Scroll { dx: 0.0, dy: 1.0, continuous: false, device: DeviceClass::Mouse };
        assert_eq!(core.on_event(&scroll, true, 1), Decision::Pass);
        assert_eq!(core.on_event(&scroll, false, 2), Decision::ReplaceScroll { dx: 0.0, dy: -1.0 });
    }

    #[test]
    fn app_passthrough_exception() {
        let mut t = table_with_hotkey();
        t.passthrough.insert((3, Some(left_half())));
        let (mut core, _rx, shared) = setup(t);
        shared.set_active_app_slot(3);
        assert_eq!(core.on_event(&kd(Key::Left, Mods::CTRL | Mods::ALT), false, 1), Decision::Pass);
        shared.set_active_app_slot(4);
        assert_eq!(core.on_event(&kd(Key::Left, Mods::CTRL | Mods::ALT), false, 2), Decision::Block);
    }

    #[test]
    fn smooth_scroll_blocks_wheel_but_not_trackpad() {
        let smooth = Resolved { scroll: ScrollParams { smooth: true, ..ScrollParams::IDENTITY }, ..Default::default() };
        let input = Some(InputTable::by_class(smooth, smooth, smooth));
        let (mut core, mut rx, _) = setup(HookTable { input, ..Default::default() });
        let wheel = RawEvent::Scroll { dx: 0.0, dy: 2.0, continuous: false, device: DeviceClass::Mouse };
        assert_eq!(core.on_event(&wheel, false, 10), Decision::Block);
        assert!(matches!(rx.pop().unwrap(), HookMsg::SmoothScroll { dy, .. } if dy == 2.0));
        let pad = RawEvent::Scroll { dx: 0.0, dy: 2.0, continuous: true, device: DeviceClass::Trackpad };
        assert_eq!(core.on_event(&pad, false, 11), Decision::ReplaceScroll { dx: 0.0, dy: 2.0 });
    }

    #[test]
    fn key_parse_roundtrip() {
        for k in ALL_KEYS {
            if k.is_modifier() {
                continue;
            }
            assert_eq!(Key::parse(&k.name()), Some(*k), "{k:?}");
        }
        assert_eq!(Key::parse("left"), Some(Key::Left));
        assert_eq!(Key::parse("f12"), Some(Key::F12));
    }
}
