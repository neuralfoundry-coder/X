//! 전역 단축키와 창 드래그 (X11). 필요한 조합만 동기 그랩으로 잡고, 판정은 [`HookCore`]가 한다.
//!
//! 통과할 키는 `ReplayKeyboard`로 되돌려 앱이 원래 순서대로 받는다. 스크롤과 추가 버튼은 여기서 다루지
//! 않는다: XInput2 앱은 부드러운 스크롤 값을 직접 받아 버튼 그랩으로는 막을 수 없다. `x-inputd`가 맡는다.
//! 비상 해제에 쓰는 키는 다른 앱이 키보드를 잡고 있어도 오는 원시 이벤트로 본다 (FR-INP-064).

use std::collections::HashSet;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use x_pal::drag::{PointerEvent, PointerPhase};
use x_pal::input::{Chord, Decision, EventMeta, EventOrigin, HookCore, HookMsg, Key, Mods, RawEvent, monotonic_us};
use x_pal::{PalResult, Point};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{self, XIEventMask};
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;

use super::{X11, err, key_of, keycode, mask_of, mods_of};

/// CapsLock과 NumLock은 조합에 넣지 않는다. 켜져 있어도 잡히게 네 가지를 모두 건다.
const LOCKS: [u16; 4] = [0, 1 << 1, 1 << 4, 1 << 1 | 1 << 4];
const ROOT_PTR: EventMask = EventMask::BUTTON_PRESS;

type Grab = (u8, u16);

pub struct Engine {
    x: Arc<X11>,
    /// 합성 키를 낸 연결. 자기 이벤트를 여기에 물어본다.
    own: Arc<X11>,
    keys: HashSet<Grab>,
    buttons: HashSet<Grab>,
    raw: XIEventMask,
    /// 지금 눌려 있는 키 (반복 입력을 가린다).
    down: HashSet<u8>,
    /// 순차 단축키의 다음 키를 기다리는 중: (마감 시각, 앞 번호, 첫 조합).
    pending: Option<(u64, u32, Chord)>,
    /// 마지막 원시 키가 우리가 낸 것이었는가. 원시 이벤트가 그랩 이벤트보다 먼저 온다.
    own_raw: HashSet<(u8, bool)>,
    /// 누른 채 움직임을 보는 왼쪽 버튼.
    tracking: bool,
    /// 수식키 드래그로 막고 있는 버튼.
    dragging: Option<u8>,
    /// 지금 눌린 수식키. 원시 이벤트에는 수식키 상태가 없다.
    held: HashSet<Key>,
    failed: HashSet<Grab>,
}

/// X의 버튼 번호 ↔ X11의 왼쪽(1)·오른쪽(3).
fn button_of(detail: u8) -> Option<u8> {
    match detail {
        1 => Some(0),
        3 => Some(1),
        _ => None,
    }
}

impl Engine {
    pub fn new(own: &Arc<X11>) -> PalResult<Self> {
        let x = own.another()?;
        // 반복 입력을 뗌 없이 받는다. 뗌이 오면 정말 뗀 것이다.
        if x.conn.xkb_use_extension(1, 0).map_err(err)?.reply().is_ok_and(|r| r.supported) {
            let flag = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
            let none = xkb::BoolCtrl::from(0u32);
            let kbd = u16::from(xkb::ID::USE_CORE_KBD);
            let _ = x.conn.xkb_per_client_flags(kbd, flag, flag, none, none, none).map_err(err)?.reply();
        }
        let map = x.conn.query_keymap().map_err(err)?.reply().map_err(err)?.keys;
        let held = (8..=255u8)
            .filter(|c| map[usize::from(*c) / 8] >> (c % 8) & 1 == 1)
            .filter_map(key_of)
            .filter(|k| k.is_modifier())
            .collect();
        Ok(Self {
            held,
            x,
            own: own.clone(),
            keys: HashSet::new(),
            buttons: HashSet::new(),
            raw: XIEventMask::from(0u32),
            down: HashSet::new(),
            pending: None,
            own_raw: HashSet::new(),
            tracking: false,
            dragging: None,
            failed: HashSet::new(),
        })
    }

    pub fn fd(&self) -> RawFd {
        self.x.conn.stream().as_raw_fd()
    }

    /// 표에 맞춰 그랩을 바꾼다. 비상 해제 중에는 하나도 잡지 않는다.
    pub fn refresh(&mut self, core: &HookCore) -> PalResult<()> {
        let shared = core.shared();
        let table = shared.table.load();
        let bypass = shared.bypass.load(Ordering::Acquire);
        let (mut keys, mut buttons) = (HashSet::new(), HashSet::new());
        let mut raw = XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_KEY_RELEASE;
        if !bypass {
            if !table.hotkeys_paused {
                for c in table.hotkeys.keys().chain(table.sequences.keys()) {
                    keys.extend(keycode(c.key).map(|k| (k, mask_of(c.mods))));
                }
            }
            if self.dragging.is_some() || self.tracking {
                // 드래그 중의 Esc는 수식키가 무엇이든 받는다.
                keys.extend(keycode(Key::Escape).map(|k| (k, u16::from(ModMask::ANY))));
            }
            if let Some((_, prefix, first)) = self.pending {
                // 이어질 키만 잡는다. "모든 키" 그랩은 다른 프로그램이 하나라도 잡고 있으면 통째로 실패한다.
                // 첫 조합의 수식키를 아직 떼지 않았을 수 있다.
                let all = mask_of(first.mods);
                let masks: Vec<u16> = (0..=all).filter(|m| m & !all == 0).collect();
                for k in table.sequence_next.keys().filter(|k| k.0 == prefix).filter_map(|k| keycode(k.1)) {
                    keys.extend(masks.iter().map(|m| (k, *m)));
                }
            }
            if let Some(m) = table.drag.modifier {
                buttons.extend([(1, mask_of(m)), (3, mask_of(m))]);
            }
            if table.drag.candidate {
                raw = raw | XIEventMask::RAW_BUTTON_PRESS | XIEventMask::RAW_BUTTON_RELEASE;
            }
            if table.key_copy || shared.observe.load(Ordering::Relaxed) {
                raw |= XIEventMask::RAW_BUTTON_PRESS;
            }
            if self.tracking || shared.track_display.load(Ordering::Relaxed) {
                raw |= XIEventMask::RAW_MOTION;
            }
        }
        drop(table);
        self.regrab_keys(keys)?;
        self.regrab_buttons(buttons)?;
        if raw != self.raw {
            self.x.select_xi(raw)?;
            self.raw = raw;
        }
        self.x.flush()
    }

    fn regrab_keys(&mut self, want: HashSet<Grab>) -> PalResult<()> {
        if want == self.keys {
            return Ok(());
        }
        let any = u16::from(ModMask::ANY);
        let c = &self.x.conn;
        // "모든 키"나 "모든 수식키"를 풀면 같은 키의 다른 그랩도 풀린다. 넓은 것을 먼저 풀고 나머지를 다시 건다.
        let wide = self.keys.difference(&want).any(|g| g.1 == any);
        let gone: Vec<Grab> =
            if wide { self.keys.drain().collect() } else { self.keys.difference(&want).copied().collect() };
        for g in &gone {
            for l in if g.1 == any { &LOCKS[..1] } else { &LOCKS[..] } {
                c.ungrab_key(g.0, self.x.root, ModMask::from(g.1 | l)).map_err(err)?;
            }
            self.keys.remove(g);
            self.failed.remove(g);
        }
        let add: Vec<Grab> = want.difference(&self.keys).copied().collect();
        for g in add {
            let mut ok = true;
            for l in if g.1 == any { &LOCKS[..1] } else { &LOCKS[..] } {
                let r = c.grab_key(false, self.x.root, ModMask::from(g.1 | l), g.0, GrabMode::ASYNC, GrabMode::SYNC);
                ok &= r.map_err(err)?.check().is_ok();
            }
            if !ok && self.failed.insert(g) {
                tracing::warn!("다른 앱이 이미 잡은 단축키가 있다");
            }
            self.keys.insert(g);
        }
        Ok(())
    }

    fn regrab_buttons(&mut self, want: HashSet<Grab>) -> PalResult<()> {
        let c = &self.x.conn;
        for g in self.buttons.difference(&want) {
            for l in LOCKS {
                c.ungrab_button(ButtonIndex::from(g.0), self.x.root, ModMask::from(g.1 | l)).map_err(err)?;
            }
        }
        for g in want.difference(&self.buttons) {
            for l in LOCKS {
                let m = ModMask::from(g.1 | l);
                let ev = ROOT_PTR | EventMask::BUTTON_RELEASE | EventMask::BUTTON_MOTION;
                let r = c.grab_button(
                    false,
                    self.x.root,
                    ev,
                    GrabMode::SYNC,
                    GrabMode::ASYNC,
                    x11rb::NONE,
                    x11rb::NONE,
                    ButtonIndex::from(g.0),
                    m,
                );
                if r.map_err(err)?.check().is_err() {
                    tracing::warn!("창 드래그 조합을 다른 앱이 쓰고 있다");
                }
            }
        }
        self.buttons = want;
        Ok(())
    }

    /// 쌓인 이벤트를 모두 처리한다. 오류면 연결이 끊긴 것이다.
    ///
    /// 처리하면서 서버의 답을 기다리면 그사이 온 이벤트가 연결 안의 큐로 들어간다. 소켓은 비어 있어
    /// `poll`이 깨우지 못하므로, 아무것도 하지 않은 바퀴가 나올 때까지 돈다.
    pub fn pump(&mut self, core: &mut HookCore) -> PalResult<()> {
        while self.pump_once(core)? {}
        Ok(())
    }

    fn pump_once(&mut self, core: &mut HookCore) -> PalResult<bool> {
        let (mut moved, mut busy) = (false, false);
        while let Some(e) = self.x.conn.poll_for_event().map_err(err)? {
            busy = true;
            let t0 = std::time::Instant::now();
            let was = self.shape();
            let motion = matches!(e, Event::XinputRawMotion(_));
            moved |= motion;
            if !motion {
                // 버튼 사이의 이동 순서를 지킨다.
                if std::mem::take(&mut moved) {
                    self.motion(core)?;
                }
                self.event(core, &e)?;
            }
            core.shared().record_callback(t0.elapsed().as_nanos() as u64);
            if self.shape() != was || core.shared().bypass.load(Ordering::Acquire) && !self.keys.is_empty() {
                self.refresh(core)?;
            }
        }
        if moved {
            // 밀린 이동은 마지막 위치 한 번으로 합친다.
            self.motion(core)?;
        }
        if self.pending.is_some_and(|p| monotonic_us() > p.0) {
            self.pending = None;
            self.refresh(core)?;
            busy = true;
        }
        self.x.flush()?;
        Ok(busy)
    }

    fn shape(&self) -> (bool, bool, bool) {
        (self.pending.is_some(), self.tracking, self.dragging.is_some())
    }

    /// 다음에 깨어나야 할 시각.
    pub fn deadline(&self) -> Option<u64> {
        self.pending.map(|p| p.0)
    }

    fn event(&mut self, core: &mut HookCore, e: &Event) -> PalResult<()> {
        let now = monotonic_us();
        match e {
            Event::XinputRawKeyPress(r) => self.raw_key(core, r, true, now),
            Event::XinputRawKeyRelease(r) => self.raw_key(core, r, false, now),
            Event::KeyPress(k) => self.key(core, k, true, now)?,
            Event::KeyRelease(k) => self.key(core, k, false, now)?,
            Event::XinputRawButtonPress(b) if self.dragging.is_none() => {
                let p = self.x.pointer()?;
                let mods = mods_of(p.mask);
                self.watch_button(core, b.detail, mods, now);
                if b.detail != 1 || !core.shared().table.load().drag.candidate {
                    return Ok(());
                }
                // 수식키 드래그의 조합이면 그랩 이벤트가 따로 온다.
                if core.shared().table.load().drag.modifier != Some(mods) {
                    self.start_tracking(core, Point { x: p.root_x.into(), y: p.root_y.into() }, mods, now);
                }
            }
            Event::XinputRawButtonRelease(b) if b.detail == 1 && self.tracking => {
                let p = self.x.pointer()?;
                self.tracking = false;
                let at = Point { x: p.root_x.into(), y: p.root_y.into() };
                core.on_pointer(
                    &PointerEvent { phase: PointerPhase::Up, button: 0, at, mods: mods_of(p.mask) },
                    false,
                    now,
                );
            }
            Event::ButtonPress(b) => {
                let at = Point { x: b.root_x.into(), y: b.root_y.into() };
                let mods = mods_of(b.state);
                let d = match button_of(b.detail) {
                    Some(button) => {
                        core.on_pointer(&PointerEvent { phase: PointerPhase::Down, button, at, mods }, false, now)
                    }
                    None => Decision::Pass,
                };
                if d == Decision::Block {
                    self.dragging = button_of(b.detail);
                    self.x.conn.allow_events(Allow::ASYNC_POINTER, b.time).map_err(err)?;
                } else {
                    self.x.conn.allow_events(Allow::REPLAY_POINTER, b.time).map_err(err)?;
                    // 이 앱에서는 수식키 드래그를 쓰지 않는다. 평범한 드래그로 본다.
                    self.tracking = b.detail == 1 && core.shared().table.load().drag.candidate;
                }
            }
            Event::MotionNotify(m) => {
                if let Some(button) = self.dragging {
                    let at = Point { x: m.root_x.into(), y: m.root_y.into() };
                    core.on_pointer(
                        &PointerEvent { phase: PointerPhase::Drag, button, at, mods: mods_of(m.state) },
                        false,
                        now,
                    );
                }
            }
            Event::ButtonRelease(b) if self.dragging.is_some() && self.dragging == button_of(b.detail) => {
                let button = self.dragging.take().unwrap_or(0);
                let at = Point { x: b.root_x.into(), y: b.root_y.into() };
                core.on_pointer(
                    &PointerEvent { phase: PointerPhase::Up, button, at, mods: mods_of(b.state) },
                    false,
                    now,
                );
            }
            _ => {}
        }
        Ok(())
    }

    fn start_tracking(&mut self, core: &mut HookCore, at: Point, mods: Mods, now: u64) {
        core.on_pointer(&PointerEvent { phase: PointerPhase::Down, button: 0, at, mods }, false, now);
        self.tracking = true;
    }

    fn motion(&mut self, core: &mut HookCore) -> PalResult<()> {
        let (p, now) = (self.x.pointer()?, monotonic_us());
        let (x, y) = (i32::from(p.root_x), i32::from(p.root_y));
        if self.tracking {
            let ev = PointerEvent { phase: PointerPhase::Drag, button: 0, at: Point { x, y }, mods: mods_of(p.mask) };
            core.on_pointer(&ev, false, now);
        }
        let meta = EventMeta { x: x as f32, y: y as f32, ..Default::default() };
        core.on_event_with(&RawEvent::MouseMove, &meta, now);
        Ok(())
    }

    /// 그랩하지 않은 키의 사본. 그랩한 키는 판정기가 스스로 넘긴다 (FR-LAU-096, FR-CAP-060).
    fn watch_key(&self, core: &mut HookCore, code: u8, key: Key, repeat: bool, now: u64) {
        let sides = [
            (Mods::SHIFT, [Key::LeftShift, Key::RightShift]),
            (Mods::CTRL, [Key::LeftCtrl, Key::RightCtrl]),
            (Mods::ALT, [Key::LeftAlt, Key::RightAlt]),
            (Mods::CMD, [Key::LeftCmd, Key::RightCmd]),
        ];
        let on = |k: &[Key; 2]| k.iter().any(|k| self.held.contains(k));
        let mods = sides.iter().filter(|(_, k)| on(k)).fold(Mods::NONE, |a, (m, _)| a | *m);
        let any = u16::from(ModMask::ANY);
        if self.pending.is_some() || [mask_of(mods), any].iter().any(|m| self.keys.contains(&(code, *m))) {
            return;
        }
        let s = core.shared().clone();
        let (t, context) = (s.table.load(), s.context.load(Ordering::Acquire));
        if t.key_copy && !t.key_copy_excluded.contains(&((context & 0xFFFF_FFFF) as u32)) {
            core.deliver(HookMsg::Key { key, mods, repeat, context: (context >> 32) as u32 }, now);
        }
        if !repeat && s.observe.load(Ordering::Relaxed) {
            core.deliver(HookMsg::ObservedKey { key, mods }, now);
        }
    }

    fn watch_button(&self, core: &mut HookCore, detail: u32, mods: Mods, now: u64) {
        // 4–7은 스크롤이다.
        if (4..=7).contains(&detail) || core.shared().bypass.load(Ordering::Acquire) {
            return;
        }
        let s = core.shared().clone();
        let t = s.table.load();
        if t.key_copy {
            core.deliver(HookMsg::KeyReset, now);
        }
        // 수식키 드래그로 막는 누름은 판정기가 관찰한다.
        if s.observe.load(Ordering::Relaxed) && t.drag.modifier != Some(mods) {
            core.deliver(HookMsg::ObservedClick, now);
        }
    }

    /// 원시 키. 판정에는 양쪽 Shift와 Esc만 쓴다. 어떤 키인지는 기록하지 않는다.
    fn raw_key(&mut self, core: &mut HookCore, r: &xinput::RawKeyPressEvent, down: bool, now: u64) {
        let Ok(code) = u8::try_from(r.detail) else { return };
        if self.own.take_own(code, down) {
            self.own_raw.insert((code, down));
            return;
        }
        self.own_raw.remove(&(code, down));
        let Some(key) = key_of(code) else { return };
        if key.is_modifier() {
            if down {
                self.held.insert(key)
            } else {
                self.held.remove(&key)
            };
        }
        let repeat = r.flags.contains(xinput::KeyEventFlags::KEY_REPEAT);
        match key {
            Key::LeftShift | Key::RightShift => {
                core.on_event(&RawEvent::Modifier { key, down, mods: Mods::NONE }, false, now);
            }
            // Esc를 단축키로 잡고 있으면 그랩 이벤트로 한 번 더 온다. 두 번 세지 않는다.
            Key::Escape if down && !self.keys.iter().any(|g| Some(g.0) == keycode(key)) && self.pending.is_none() => {
                core.on_event(&RawEvent::KeyDown { key, mods: Mods::NONE, repeat }, false, now);
            }
            // 순차 단축키를 기다리다 상관없는 키가 왔다. 앱은 이미 받았고, 기다림만 거둔다.
            _ if down && !key.is_modifier() && self.pending.is_some_and(|p| Some(p.2.key) != Some(key)) => {
                let p = self.pending.map_or(0, |p| p.1);
                let t = core.shared().table.load();
                if !t.sequence_next.contains_key(&(p, key)) && !self.keys.iter().any(|g| g.0 == code) {
                    core.on_event(&RawEvent::KeyDown { key, mods: Mods::NONE, repeat }, false, now);
                    self.pending = None;
                }
            }
            _ if down && !key.is_modifier() && !core.shared().bypass.load(Ordering::Acquire) => {
                self.watch_key(core, code, key, repeat, now);
            }
            _ => {}
        }
    }

    fn key(&mut self, core: &mut HookCore, k: &KeyPressEvent, down: bool, now: u64) -> PalResult<()> {
        let mods = mods_of(k.state);
        // 뗌은 우리가 막은 누름의 짝일 때만 여기로 온다.
        let own = down && self.own_raw.contains(&(k.detail, true));
        let meta = EventMeta {
            origin: if own { EventOrigin::Own } else { EventOrigin::Hardware },
            mods,
            ..Default::default()
        };
        let mut d = Decision::Pass;
        if let Some(key) = key_of(k.detail) {
            let ev = if down {
                RawEvent::KeyDown { key, mods, repeat: !self.down.insert(k.detail) }
            } else {
                self.down.remove(&k.detail);
                RawEvent::KeyUp { key, mods }
            };
            d = core.on_event_with(&ev, &meta, now);
            if down && !own && !key.is_modifier() {
                let t = core.shared().table.load();
                let starts =
                    d == Decision::Block && t.sequences.contains_key(&Chord { mods, key }) && self.pending.is_none();
                let repeating = matches!(ev, RawEvent::KeyDown { repeat: true, .. });
                let chord = Chord { mods, key };
                self.pending = match (starts, repeating && d == Decision::Block) {
                    (true, _) => t.sequences.get(&chord).map(|p| (now + t.sequence_timeout_us, *p, chord)),
                    // 첫 조합을 누르고 있어 생긴 반복이다. 계속 기다린다.
                    (false, true) => self.pending,
                    _ => None,
                };
            }
        }
        let mode = match (down, d) {
            (true, Decision::Pass) => {
                // 되돌린 키의 뗌은 여기로 오지 않는다.
                self.down.remove(&k.detail);
                Allow::REPLAY_KEYBOARD
            }
            // 다음 키를 앱에 되돌릴 수 있도록 한 이벤트씩 멈춰 받는다.
            _ if self.pending.is_some() => Allow::SYNC_KEYBOARD,
            _ => Allow::ASYNC_KEYBOARD,
        };
        self.x.conn.allow_events(mode, k.time).map_err(err)?;
        Ok(())
    }
}
