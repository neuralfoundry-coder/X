//! `x-inputd`의 판정 부분. OS를 모르므로 모든 규칙을 가짜 장치로 시험한다.
//!
//! 안전 규칙 (FR-INP-076–080):
//! - 변환할 설정이 있는 마우스만 그랩한다. 트랙패드와 키보드는 그랩하지 않는다.
//! - 버튼이 눌려 있는 동안에는 그랩하거나 풀지 않는다. 컴포지터가 뗌을 놓치기 때문이다.
//! - 에이전트의 생존 신호가 3초 끊기거나 소켓이 닫히면 모두 풀고, 눌린 채 합성한 것을 뗀다.
//! - 받은 표는 범위 검사를 통과해야 쓴다.
//! - 키와 클릭은 물리 버튼의 이벤트가 표의 동작을 일으킬 때만 낸다. 에이전트가 시켜서 내는 것은
//!   방금 굴린 물리 휠의 보간 스크롤뿐이고, 그 양도 휠이 정한다 (specs/07 §12).
#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
pub mod linux;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use x_ipc::inputd::*;
use x_pal::DeviceClass;
use x_pal::input::*;

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;
pub const REL_X: u16 = 0;
pub const REL_Y: u16 = 1;
pub const REL_HWHEEL: u16 = 6;
pub const REL_WHEEL: u16 = 8;
pub const REL_WHEEL_HI_RES: u16 = 11;
pub const REL_HWHEEL_HI_RES: u16 = 12;
pub const BTN_LEFT: u16 = 0x110;
/// 고해상도 휠의 한 줄.
const NOTCH: i32 = 120;
/// 누르자마자 떼는 조합의 번호. 표의 번호와 겹치지 않는다.
const TAP: u32 = u32::MAX;

/// evdev 이벤트 (종류, 번호, 값).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ev {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

pub const fn ev(kind: u16, code: u16, value: i32) -> Ev {
    Ev { kind, code, value }
}

/// 장치를 다루는 OS 부분.
pub trait Os {
    /// 장치를 독점하거나 놓는다.
    fn grab(&mut self, dev: u32, on: bool) -> std::io::Result<()>;
    /// 가상 장치로 한 묶음을 낸다. 끝의 `SYN`은 OS 부분이 붙인다.
    fn emit(&mut self, events: &[Ev]);
}

/// 새 장치의 정보.
#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub class: DeviceClass,
    /// [`device_id`]로 만든 식별자.
    pub id: String,
    /// 다른 프로그램이 만든 가상 장치 (FR-INP-068).
    pub synthetic: bool,
}

#[derive(Debug)]
struct Dev {
    class: DeviceClass,
    key: u64,
    grabbed: bool,
    /// 눌려 있는 버튼.
    down: BTreeSet<u16>,
    synthetic: bool,
}

/// 판정 상태. 이벤트 루프 하나가 소유한다.
pub struct Engine {
    core: HookCore,
    shared: Arc<HookShared>,
    queue: rtrb::Consumer<HookMsg>,
    devs: BTreeMap<u32, Dev>,
    /// 누르고 있는 수식키 (모든 키보드).
    mods: BTreeSet<Key>,
    /// 포인터가 움직인 거리의 합. 제스처는 차이만 본다.
    at: (f32, f32),
    connected: bool,
    /// 생존 신호가 끊겨 물러난 상태.
    expired: bool,
    idle: bool,
    alive_at: u64,
    event_at: u64,
    /// 가상 장치로 낸 뒤 아직 떼지 않은 키와 버튼.
    pressed: BTreeSet<u16>,
    /// 옛 휠 이벤트로 아직 내지 못한 고해상도 거리 (가로, 세로).
    rest: (i32, i32),
    /// 표가 허락한 조합. 없으면 에이전트가 누른다.
    chords: Option<BTreeMap<u32, Chord>>,
    /// 지금 눌러 둔 조합: 동작 번호 → 키 번호.
    held: BTreeMap<u32, Vec<u16>>,
    /// 보간 스크롤을 더 낼 수 있는 양(1/120 줄)과 만료 시각.
    wheel_left: (i32, u64),
    uinput: bool,
    out: Vec<FromDaemon>,
    buf: Vec<Ev>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").field("connected", &self.connected).finish_non_exhaustive()
    }
}

fn button_of(code: u16) -> Option<u8> {
    let n = code.checked_sub(BTN_LEFT)?;
    (n < MAX_BUTTONS as u16).then_some(n as u8)
}

fn code_of(button: u8) -> u16 {
    BTN_LEFT + u16::from(button)
}

fn mod_bit(k: Key) -> Mods {
    match k {
        Key::LeftShift | Key::RightShift => Mods::SHIFT,
        Key::LeftCtrl | Key::RightCtrl => Mods::CTRL,
        Key::LeftAlt | Key::RightAlt => Mods::ALT,
        Key::LeftCmd | Key::RightCmd => Mods::CMD,
        _ => Mods::NONE,
    }
}

impl Engine {
    pub fn new(uinput: bool) -> Self {
        let (core, shared, queue) = fresh(EmergencyCombo::default());
        Self {
            core,
            shared,
            queue,
            devs: BTreeMap::new(),
            mods: BTreeSet::new(),
            at: (0.0, 0.0),
            connected: false,
            expired: false,
            idle: false,
            alive_at: 0,
            event_at: 0,
            pressed: BTreeSet::new(),
            rest: (0, 0),
            chords: None,
            held: BTreeMap::new(),
            wheel_left: (0, 0),
            uinput,
            out: Vec::new(),
            buf: Vec::new(),
        }
    }

    /// 에이전트에 보낼 것들.
    pub fn take_out(&mut self) -> Vec<FromDaemon> {
        std::mem::take(&mut self.out)
    }

    /// 다음에 [`Self::tick`]을 불러야 할 시각. 유휴이거나 연결이 없으면 없다.
    pub fn deadline(&self) -> Option<u64> {
        if !self.connected || self.idle {
            return None;
        }
        let watchdog = (!self.expired).then_some(self.alive_at + WATCHDOG_US);
        [watchdog, Some(self.event_at + IDLE_US)].into_iter().flatten().min()
    }

    pub fn grabbed(&self) -> u32 {
        self.devs.values().filter(|d| d.grabbed).count() as u32
    }

    // ───────────── 연결 ─────────────

    /// 소켓이 닫혔다. 기다리지 않고 바로 푼다 (FR-INP-077).
    pub fn disconnected(&mut self, os: &mut dyn Os) {
        self.connected = false;
        self.release(os);
        self.out.clear();
    }

    /// 에이전트의 메시지. 오류면 연결을 끊어야 한다.
    pub fn message(&mut self, m: ToDaemon, now: u64, os: &mut dyn Os) -> Result<(), &'static str> {
        if !self.connected && !matches!(m, ToDaemon::Hello { .. }) {
            return Err("hello first");
        }
        match m {
            ToDaemon::Hello { protocol, combo, .. } => {
                let mice = self.devs.values().filter(|d| class_slot(d.class) == 0).count() as u32;
                self.out.push(FromDaemon::Ready { protocol: PROTOCOL, uinput: self.uinput, mice });
                if protocol != PROTOCOL {
                    return Err("protocol");
                }
                self.release(os);
                (self.core, self.shared, self.queue) = fresh(combo);
                (self.chords, self.wheel_left) = (None, (0, 0));
                self.core.prepare();
                (self.connected, self.expired, self.idle) = (true, false, false);
                (self.alive_at, self.event_at) = (now, now);
            }
            ToDaemon::Table(t) => {
                let generation = t.generation;
                match t.check() {
                    Ok(()) => {
                        self.chords.clone_from(&t.chords);
                        self.shared.table.store(Arc::new(t.into_table()));
                    }
                    Err(reason) => self.out.push(FromDaemon::Rejected { generation, reason: reason.into() }),
                }
                self.regrab(os);
            }
            ToDaemon::Context { app_slot, suspended } => {
                self.shared.set_active_app_slot(app_slot);
                self.shared.suspended.store(suspended, Ordering::Release);
            }
            ToDaemon::Alive { .. } => {
                self.alive_at = now;
                if std::mem::take(&mut self.expired) {
                    self.regrab(os);
                }
            }
            ToDaemon::Wheel { x, y } => self.smooth(x, y, now, os),
            ToDaemon::ReleaseSynth => self.release_pressed(os, false),
            ToDaemon::Resume => {
                self.shared.bypass.store(false, Ordering::Release);
                self.regrab(os);
            }
        }
        Ok(())
    }

    /// 물리 휠이 허락한 만큼만 스크롤을 낸다.
    fn smooth(&mut self, x: i32, y: i32, now: u64, os: &mut dyn Os) {
        // 물러난 상태에서는 아무것도 내지 않는다 (FR-INP-078).
        let (left, until) = self.wheel_left;
        if self.expired || !self.uinput || now >= until {
            return;
        }
        let x = x.clamp(-left, left);
        let left = left - x.abs();
        let y = y.clamp(-left, left);
        self.wheel_left.0 = left - y.abs();
        let mut b = Vec::new();
        self.wheel(&mut b, x, y);
        if !b.is_empty() {
            os.emit(&b);
        }
    }

    /// 표가 데몬에 맡긴 일이면 하고 참을 돌려준다.
    fn act(&mut self, m: HookMsg, now: u64, os: &mut dyn Os) -> bool {
        match m {
            HookMsg::SmoothScroll { dx, dy, .. } => {
                let add = ((dx.abs() + dy.abs()).min(100.0) * (WHEEL_PER_TICK * NOTCH) as f32) as i32;
                let left = if now < self.wheel_left.1 { self.wheel_left.0 } else { 0 };
                self.wheel_left = ((left + add).min(1000 * NOTCH), now + WHEEL_US);
                false
            }
            HookMsg::ButtonClick { button } => {
                os.emit(&[ev(EV_KEY, code_of(button), 1)]);
                os.emit(&[ev(EV_KEY, code_of(button), 0)]);
                true
            }
            HookMsg::ButtonAct { id, down: true } => {
                let Some(c) = self.chord(id) else { return false };
                self.press(id, c, os);
                true
            }
            HookMsg::ButtonAct { id, down: false } => self.lift(id, os) || self.chord(id).is_some(),
            HookMsg::ButtonTap { id } => {
                let Some(c) = self.chord(id) else { return false };
                self.press(TAP, c, os);
                self.lift(TAP, os)
            }
            HookMsg::Zoom { steps } if self.chords.is_some() => {
                let key = if steps > 0 { Key::Equal } else { Key::Minus };
                for _ in 0..steps.unsigned_abs() {
                    self.press(TAP, Chord { mods: Mods::CTRL, key }, os);
                    self.lift(TAP, os);
                }
                true
            }
            _ => false,
        }
    }

    fn chord(&self, id: u32) -> Option<Chord> {
        self.chords.as_ref()?.get(&id).copied()
    }

    fn press(&mut self, id: u32, c: Chord, os: &mut dyn Os) {
        self.lift(id, os);
        let mods = [
            (Mods::CTRL, Key::LeftCtrl),
            (Mods::ALT, Key::LeftAlt),
            (Mods::SHIFT, Key::LeftShift),
            (Mods::CMD, Key::LeftCmd),
        ];
        let keys = mods.iter().filter(|m| c.mods.contains(m.0)).map(|m| m.1).chain([c.key]);
        let codes: Vec<u16> = keys.filter_map(key_to_evdev).collect();
        // 다른 버튼의 조합이 이미 누르고 있는 키는 다시 누르지 않는다.
        let e: Vec<Ev> = codes.iter().filter(|c| self.pressed.insert(**c)).map(|c| ev(EV_KEY, *c, 1)).collect();
        if !e.is_empty() {
            os.emit(&e);
        }
        self.held.insert(id, codes);
    }

    /// 눌러 둔 조합을 뗀다. 눌러 둔 것이 없으면 거짓.
    fn lift(&mut self, id: u32, os: &mut dyn Os) -> bool {
        let Some(codes) = self.held.remove(&id) else { return false };
        let free = |c: &&u16| !self.held.values().any(|v| v.contains(c));
        let up: Vec<u16> = codes.iter().rev().filter(free).copied().collect();
        let e: Vec<Ev> = up.iter().filter(|c| self.pressed.remove(c)).map(|c| ev(EV_KEY, *c, 0)).collect();
        if !e.is_empty() {
            os.emit(&e);
        }
        true
    }

    // ───────────── 장치 ─────────────

    pub fn add(&mut self, id: u32, info: &DeviceInfo, os: &mut dyn Os) {
        let d = Dev {
            class: info.class,
            key: device_key(&info.id),
            grabbed: false,
            down: BTreeSet::new(),
            synthetic: info.synthetic,
        };
        self.devs.insert(id, d);
        self.regrab(os);
    }

    /// 장치가 빠졌다. 그 장치로 누르고 있던 버튼을 뗀다 (FR-INP-069).
    pub fn remove(&mut self, id: u32, os: &mut dyn Os) {
        let Some(d) = self.devs.remove(&id) else { return };
        if d.class == DeviceClass::Keyboard {
            // 어느 키보드의 수식키인지 나누지 않는다. 모두 뗀 것으로 본다.
            self.mods.clear();
        }
        if d.grabbed && !d.down.is_empty() {
            self.release_pressed(os, true);
        }
        self.report();
    }

    /// 이 장치에 바꿀 것이 있는가.
    fn wanted(&self, d: &Dev) -> bool {
        // 트랙패드와 키보드, 다른 프로그램의 가상 장치는 잡지 않는다 (FR-INP-068, 076).
        if !matches!(d.class, DeviceClass::Mouse | DeviceClass::Trackball) || d.synthetic {
            return false;
        }
        if !self.connected || self.expired || !self.uinput || self.shared.bypass.load(Ordering::Acquire) {
            return false;
        }
        let t = self.shared.table.load();
        if !t.mouse_hotkeys.is_empty() && !t.hotkeys_paused {
            return true;
        }
        let Some(i) = &t.input else { return false };
        let slot = i.devices.get(&d.key).copied().unwrap_or(i.class_default[class_slot(d.class)]);
        let cells = i.app_slots as usize * i.display_slots as usize;
        let start = slot as usize * cells;
        i.index.iter().skip(start).take(cells).any(|r| i.resolved.get(*r as usize).is_some_and(|r| !r.is_identity()))
    }

    /// 표와 상태에 맞춰 잡고 놓는다. 버튼이 눌린 장치는 모두 뗀 뒤에 다시 본다.
    fn regrab(&mut self, os: &mut dyn Os) {
        let ids: Vec<u32> = self.devs.keys().copied().collect();
        let mut any = false;
        for id in ids {
            let d = &self.devs[&id];
            let want = self.wanted(d);
            if want == d.grabbed || !d.down.is_empty() {
                continue;
            }
            if os.grab(id, want).is_ok() {
                any = true;
                if let Some(d) = self.devs.get_mut(&id) {
                    d.grabbed = want;
                }
            }
        }
        if any {
            self.report();
        }
    }

    fn report(&mut self) {
        if self.connected {
            let count = self.grabbed();
            self.out.push(FromDaemon::Grabbed { count });
        }
    }

    /// 모든 그랩을 바로 푼다 (FR-INP-078). 먼저 떼고 나서 놓아야 눌린 채로 남지 않는다.
    fn release(&mut self, os: &mut dyn Os) {
        self.release_pressed(os, true);
        self.rest = (0, 0);
        for (id, d) in &mut self.devs {
            if std::mem::take(&mut d.grabbed) {
                let _ = os.grab(*id, false);
            }
            d.down.clear();
        }
        self.report();
    }

    /// 가상 장치로 누른 것을 뗀다. `all`이 아니면 사용자가 지금 누르고 있는 버튼은 둔다.
    fn release_pressed(&mut self, os: &mut dyn Os, all: bool) {
        let remapped = self.shared.held_buttons.swap(0, Ordering::AcqRel);
        let mine = |c: u16| button_of(c).is_none_or(|b| remapped >> b & 1 == 1);
        let up: Vec<u16> = self.pressed.iter().copied().filter(|c| all || mine(*c)).collect();
        if !up.is_empty() {
            let e: Vec<Ev> = up.iter().rev().map(|c| ev(EV_KEY, *c, 0)).collect();
            os.emit(&e);
            self.pressed.retain(|c| !up.contains(c));
        }
        self.held.clear();
    }

    // ───────────── 이벤트 ─────────────

    /// 장치 하나에서 온 한 묶음(`SYN_REPORT`까지, `SYN`은 뺀다).
    pub fn frame(&mut self, id: u32, events: &[Ev], now: u64, os: &mut dyn Os) {
        self.event_at = now;
        if std::mem::take(&mut self.idle) {
            self.alive_at = now;
            self.out.push(FromDaemon::Active);
        }
        let Some(d) = self.devs.get(&id) else { return };
        let (class, key, grabbed) = (d.class, d.key, d.grabbed);
        if class == DeviceClass::Keyboard {
            events.iter().for_each(|e| self.keyboard(*e, now));
        } else {
            let mut buf = std::mem::take(&mut self.buf);
            buf.clear();
            self.pointer(id, class, key, grabbed, events, now, &mut buf);
            if grabbed && !buf.is_empty() {
                os.emit(&buf);
            }
            self.buf = buf;
        }
        self.drain(now, os);
        if self.shared.bypass.load(Ordering::Acquire) {
            if self.grabbed() > 0 {
                self.release(os);
            }
        } else if class != DeviceClass::Keyboard && self.devs.get(&id).is_some_and(|d| d.down.is_empty()) {
            // 버튼을 모두 뗀 지금이 미뤄 둔 그랩을 바꿀 때다.
            self.regrab(os);
        }
    }

    /// 수식키와 비상 해제에 필요한 키만 본다. 나머지는 읽고 버린다.
    fn keyboard(&mut self, e: Ev, now: u64) {
        if e.kind != EV_KEY {
            return;
        }
        let Some(key) = evdev_to_key(e.code) else { return };
        let down = e.value != 0;
        if mod_bit(key) != Mods::NONE {
            if down {
                self.mods.insert(key)
            } else {
                self.mods.remove(&key)
            };
            let mods = self.mod_state();
            self.core.on_event(&RawEvent::Modifier { key, down, mods }, false, now);
        } else if key == Key::Escape && down {
            self.core.on_event(&RawEvent::KeyDown { key, mods: self.mod_state(), repeat: e.value == 2 }, false, now);
        }
    }

    fn mod_state(&self) -> Mods {
        self.mods.iter().fold(Mods::NONE, |m, k| m | mod_bit(*k))
    }

    #[allow(clippy::too_many_arguments)]
    fn pointer(
        &mut self,
        id: u32,
        class: DeviceClass,
        key: u64,
        grabbed: bool,
        events: &[Ev],
        now: u64,
        out: &mut Vec<Ev>,
    ) {
        // 같은 회전이 옛 이벤트와 고해상도 이벤트로 함께 온다. 고해상도가 있으면 그것만 쓴다.
        let hi = |c: u16| events.iter().any(|e| e.kind == EV_REL && e.code == c);
        let (hi_y, hi_x) = (hi(REL_WHEEL_HI_RES), hi(REL_HWHEEL_HI_RES));
        let (mut wx, mut wy, mut moved) = (0, 0, false);
        for e in events {
            match (e.kind, e.code) {
                (EV_REL, REL_X) => {
                    self.at.0 += e.value as f32;
                    moved = true;
                    out.push(*e);
                }
                (EV_REL, REL_Y) => {
                    self.at.1 += e.value as f32;
                    moved = true;
                    out.push(*e);
                }
                (EV_REL, REL_WHEEL_HI_RES) => wy += e.value,
                (EV_REL, REL_HWHEEL_HI_RES) => wx += e.value,
                (EV_REL, REL_WHEEL) if !hi_y => wy += e.value * NOTCH,
                (EV_REL, REL_HWHEEL) if !hi_x => wx += e.value * NOTCH,
                (EV_REL, REL_WHEEL | REL_HWHEEL) => {}
                (EV_KEY, code) if e.value != 2 => {
                    let down = e.value != 0;
                    if let Some(d) = self.devs.get_mut(&id) {
                        if down {
                            d.down.insert(code)
                        } else {
                            d.down.remove(&code)
                        };
                    }
                    if grabbed {
                        self.button(class, key, code, down, now, out);
                    }
                }
                _ => out.push(*e),
            }
        }
        if !grabbed {
            return;
        }
        if moved {
            let held: Vec<u8> = self.devs[&id].down.iter().filter_map(|c| button_of(*c)).collect();
            for button in held.into_iter().filter(|b| *b >= FIRST_EXTRA_BUTTON) {
                let meta = self.meta(key);
                self.core.on_event_with(&RawEvent::ExtraButtonDrag { button }, &meta, now);
            }
        }
        if (wx, wy) != (0, 0) {
            self.scroll(class, key, wx, wy, now, out);
        }
    }

    fn meta(&self, device: u64) -> EventMeta {
        EventMeta { origin: EventOrigin::Hardware, mods: self.mod_state(), device, x: self.at.0, y: self.at.1 }
    }

    fn button(&mut self, _class: DeviceClass, key: u64, code: u16, down: bool, now: u64, out: &mut Vec<Ev>) {
        let to = match button_of(code) {
            None => Some(code),
            Some(button) => {
                let meta = self.meta(key);
                match self.core.on_event_with(&RawEvent::MouseButton { button, down }, &meta, now) {
                    Decision::Block => None,
                    Decision::ReplaceButton { button } => Some(code_of(button)),
                    _ => Some(code),
                }
            }
        };
        let Some(code) = to else { return };
        if down {
            self.pressed.insert(code)
        } else {
            self.pressed.remove(&code)
        };
        out.push(ev(EV_KEY, code, i32::from(down)));
    }

    fn scroll(&mut self, class: DeviceClass, key: u64, wx: i32, wy: i32, now: u64, out: &mut Vec<Ev>) {
        // 판정기의 규약: 위와 왼쪽이 양수. evdev는 위와 오른쪽이 양수다.
        let notch = NOTCH as f32;
        let raw = RawEvent::Scroll { dx: -wx as f32 / notch, dy: wy as f32 / notch, continuous: false, device: class };
        let meta = self.meta(key);
        let (x, y) = match self.core.on_event_with(&raw, &meta, now) {
            Decision::Block => return,
            // 다른 장치의 수식키를 뗀 것처럼 보이게 할 수는 없다. 값만 바꾼다.
            Decision::ReplaceScroll { dx, dy } | Decision::RewriteScroll { dx, dy, .. } => {
                ((-dx * notch).round() as i32, (dy * notch).round() as i32)
            }
            _ => (wx, wy),
        };
        self.wheel(out, x, y);
    }

    /// 고해상도 휠과, 한 줄이 찰 때마다 옛 휠 이벤트를 함께 낸다.
    fn wheel(&mut self, out: &mut Vec<Ev>, x: i32, y: i32) {
        for (v, rest, hi, lo) in
            [(x, &mut self.rest.0, REL_HWHEEL_HI_RES, REL_HWHEEL), (y, &mut self.rest.1, REL_WHEEL_HI_RES, REL_WHEEL)]
        {
            if v == 0 {
                continue;
            }
            // 방향이 바뀌면 남은 거리를 버린다.
            if i64::from(*rest) * i64::from(v) < 0 {
                *rest = 0;
            }
            *rest += v;
            out.push(ev(EV_REL, hi, v));
            let lines = *rest / NOTCH;
            *rest %= NOTCH;
            if lines != 0 {
                out.push(ev(EV_REL, lo, lines));
            }
        }
    }

    /// 판정 결과를 처리한다. 물리 이벤트를 넣은 직후에만 불리므로, 여기서 내는 키와 클릭은
    /// 모두 사용자가 방금 한 일에서 나온다. 직접 하지 않는 것은 에이전트에 보낸다.
    fn drain(&mut self, now: u64, os: &mut dyn Os) {
        while let Ok(m) = self.queue.pop() {
            if !self.act(m, now, os) {
                self.out.push(FromDaemon::Msg(m));
            }
        }
        self.shared.mark_drained(now);
        if self.shared.release_needed.swap(false, Ordering::AcqRel) {
            self.out.push(FromDaemon::Msg(HookMsg::ReleaseHeld));
        }
    }

    /// 시간이 지났다: 생존 신호 만료와 유휴.
    pub fn tick(&mut self, now: u64, os: &mut dyn Os) {
        if !self.connected || self.idle {
            return;
        }
        if now >= self.event_at + IDLE_US {
            self.idle = true;
            let s = self.shared.stats();
            self.out.push(FromDaemon::Stats {
                events: s.events,
                max_us: s.max_callback_ns / 1000,
                over_budget: s.over_budget,
            });
            self.shared.events.store(0, Ordering::Relaxed);
            self.shared.over_budget.store(0, Ordering::Relaxed);
            self.out.push(FromDaemon::Idle);
        } else if !self.expired && now >= self.alive_at + WATCHDOG_US {
            self.expired = true;
            self.release(os);
        }
    }

    pub fn record(&self, ns: u64) {
        self.shared.record_callback(ns);
    }
}

fn fresh(combo: EmergencyCombo) -> (HookCore, Arc<HookShared>, rtrb::Consumer<HookMsg>) {
    let shared = HookShared::new(HookTable::default());
    let (tx, rx) = hook_queue();
    (HookCore::new(shared.clone(), tx, combo), shared, rx)
}

#[cfg(test)]
mod tests;
