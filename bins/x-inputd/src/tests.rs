use super::*;
use proptest::prelude::*;

/// 가짜 장치: 그랩 상태와 가상 장치로 나온 것을 기록한다.
#[derive(Default)]
struct Fake {
    grabs: BTreeMap<u32, bool>,
    out: Vec<Ev>,
    /// 가상 장치에서 눌려 있는 것.
    down: BTreeSet<u16>,
}

impl Os for Fake {
    fn grab(&mut self, d: u32, on: bool) -> std::io::Result<()> {
        assert_ne!(self.grabs.insert(d, on).unwrap_or(false), on, "같은 요청을 두 번 하지 않는다");
        Ok(())
    }
    fn emit(&mut self, e: &[Ev]) {
        for x in e.iter().filter(|x| x.kind == EV_KEY) {
            if x.value == 0 {
                self.down.remove(&x.code)
            } else {
                self.down.insert(x.code)
            };
        }
        self.out.extend(e);
    }
}

impl Fake {
    fn has(&self, d: u32) -> bool {
        self.grabs.get(&d).copied().unwrap_or(false)
    }
    fn take(&mut self) -> Vec<Ev> {
        std::mem::take(&mut self.out)
    }
}

const MOUSE: u32 = 1;
const PAD: u32 = 2;
const KBD: u32 = 3;
const OTHER: u32 = 4;
const SEC: u64 = 1_000_000;

fn info(class: DeviceClass, id: &str) -> DeviceInfo {
    DeviceInfo { class, id: id.into(), synthetic: false }
}

fn start() -> (Engine, Fake) {
    let (mut e, mut os) = (Engine::new(true), Fake::default());
    e.add(MOUSE, &info(DeviceClass::Mouse, "m"), &mut os);
    e.add(PAD, &info(DeviceClass::Trackpad, "p"), &mut os);
    e.add(KBD, &info(DeviceClass::Keyboard, "k"), &mut os);
    e.message(ToDaemon::Hello { protocol: PROTOCOL, nonce: 0, combo: EmergencyCombo::BothShiftEsc }, SEC, &mut os)
        .unwrap();
    (e, os)
}

fn table(mouse: Resolved) -> WireTable {
    // 트랙패드에도 같은 변환을 준다. 그래도 잡지 않아야 한다.
    WireTable {
        generation: 1,
        input: Some(InputTable::by_class(mouse, mouse, Resolved::default())),
        ..Default::default()
    }
}

fn invert() -> Resolved {
    Resolved { scroll: ScrollParams { invert_v: true, ..ScrollParams::IDENTITY }, ..Default::default() }
}

fn send(e: &mut Engine, os: &mut Fake, t: WireTable) {
    e.message(ToDaemon::Table(t), SEC, os).unwrap();
}

fn msgs(e: &mut Engine) -> Vec<HookMsg> {
    e.take_out().into_iter().filter_map(|m| if let FromDaemon::Msg(m) = m { Some(m) } else { None }).collect()
}

fn key(k: Key, v: i32) -> Ev {
    ev(EV_KEY, key_to_evdev(k).unwrap(), v)
}

const SIDE: u16 = BTN_LEFT + 3;

#[test]
fn fr_inp_076_grabs_only_mice_that_need_it() {
    let (mut e, mut os) = start();
    assert_eq!(e.grabbed(), 0, "바꿀 것이 없으면 잡지 않는다");
    send(&mut e, &mut os, table(Resolved::default()));
    assert_eq!(e.grabbed(), 0);
    send(&mut e, &mut os, table(invert()));
    assert!(os.has(MOUSE) && !os.has(PAD) && !os.has(KBD));
    // 다른 프로그램의 가상 장치는 잡지 않는다 (FR-INP-068).
    e.add(OTHER, &DeviceInfo { synthetic: true, ..info(DeviceClass::Mouse, "v") }, &mut os);
    assert!(!os.has(OTHER));
    // 나중에 꽂은 마우스도 잡는다.
    e.add(9, &info(DeviceClass::Mouse, "m2"), &mut os);
    assert!(os.has(9));
    send(&mut e, &mut os, WireTable::default());
    assert_eq!(e.grabbed(), 0);
}

#[test]
fn fr_inp_075_wheel_is_transformed_and_the_rest_passes() {
    let (mut e, mut os) = start();
    send(&mut e, &mut os, table(invert()));
    e.frame(MOUSE, &[ev(EV_REL, REL_X, 3), ev(EV_KEY, BTN_LEFT, 1)], SEC, &mut os);
    assert_eq!(os.take(), [ev(EV_REL, REL_X, 3), ev(EV_KEY, BTN_LEFT, 1)]);
    e.frame(MOUSE, &[ev(EV_KEY, BTN_LEFT, 0)], SEC, &mut os);
    os.take();
    // 옛 이벤트만 주는 마우스와 고해상도 마우스.
    e.frame(MOUSE, &[ev(EV_REL, REL_WHEEL, 1)], SEC, &mut os);
    assert_eq!(os.take(), [ev(EV_REL, REL_WHEEL_HI_RES, -120), ev(EV_REL, REL_WHEEL, -1)]);
    e.frame(MOUSE, &[ev(EV_REL, REL_WHEEL_HI_RES, 60)], SEC, &mut os);
    assert_eq!(os.take(), [ev(EV_REL, REL_WHEEL_HI_RES, -60)]);
    e.frame(MOUSE, &[ev(EV_REL, REL_WHEEL_HI_RES, 60), ev(EV_REL, REL_WHEEL, 1)], SEC, &mut os);
    assert_eq!(os.take(), [ev(EV_REL, REL_WHEEL_HI_RES, -60), ev(EV_REL, REL_WHEEL, -1)], "두 번 세지 않는다");
    // 가로 휠은 방향이 그대로다.
    e.frame(MOUSE, &[ev(EV_REL, REL_HWHEEL, 1)], SEC, &mut os);
    assert_eq!(os.take(), [ev(EV_REL, REL_HWHEEL_HI_RES, 120), ev(EV_REL, REL_HWHEEL, 1)]);
    // 잡지 않은 트랙패드의 이벤트는 내보내지 않는다. 컴포지터가 이미 받았다.
    e.frame(PAD, &[ev(EV_REL, REL_X, 5)], SEC, &mut os);
    assert!(os.take().is_empty());
}

#[test]
fn smooth_scroll_and_buttons_go_to_the_agent() {
    let (mut e, mut os) = start();
    let mut r = Resolved { scroll: ScrollParams { smooth: true, ..ScrollParams::IDENTITY }, ..Default::default() };
    r.buttons[3] = ButtonAction::Act(5);
    r.buttons[2] = ButtonAction::Remap(4);
    send(&mut e, &mut os, table(r));
    e.take_out();
    e.frame(MOUSE, &[ev(EV_REL, REL_WHEEL, -1)], SEC, &mut os);
    assert!(os.take().is_empty());
    assert!(matches!(msgs(&mut e)[..], [HookMsg::SmoothScroll { dy: -1.0, .. }]));
    e.frame(MOUSE, &[ev(EV_KEY, SIDE, 1)], SEC, &mut os);
    e.frame(MOUSE, &[ev(EV_KEY, SIDE, 0)], SEC, &mut os);
    assert!(os.take().is_empty());
    assert!(
        msgs(&mut e).ends_with(&[HookMsg::ButtonAct { id: 5, down: true }, HookMsg::ButtonAct { id: 5, down: false }])
    );
    e.frame(MOUSE, &[ev(EV_KEY, BTN_LEFT + 2, 1)], SEC, &mut os);
    e.frame(MOUSE, &[ev(EV_KEY, BTN_LEFT + 2, 0)], SEC, &mut os);
    assert_eq!(os.take(), [ev(EV_KEY, BTN_LEFT + 4, 1), ev(EV_KEY, BTN_LEFT + 4, 0)]);
    // 에이전트가 보간한 스크롤을 낸다.
    e.message(ToDaemon::Wheel { x: 0, y: -90 }, SEC, &mut os).unwrap();
    e.message(ToDaemon::Wheel { x: 0, y: -40 }, SEC, &mut os).unwrap();
    let hi = |v| ev(EV_REL, REL_WHEEL_HI_RES, v);
    assert_eq!(os.take(), [hi(-90), hi(-40), ev(EV_REL, REL_WHEEL, -1)]);
}

/// 옆 버튼에 Ctrl+C, 바퀴 버튼에 제스처를 배정한 표.
fn copy_on_side() -> WireTable {
    let mut r = invert();
    r.buttons[3] = ButtonAction::Act(5);
    r.buttons[4] = ButtonAction::Act(6);
    r.buttons[5] = ButtonAction::Act(7);
    r.modifiers[2] = ScrollModifier::Zoom;
    let c = |key| Chord { mods: Mods::CTRL, key };
    WireTable { chords: Some([(5, c(Key::C)), (6, c(Key::V))].into()), ..table(r) }
}

/// 소켓으로는 아무 키도 낼 수 없다. 키는 물리 버튼이 표의 동작을 일으킬 때만 나온다 (specs/07 §12).
#[test]
fn fr_inp_080_keys_come_only_from_physical_buttons() {
    let (mut e, mut os) = start();
    send(&mut e, &mut os, copy_on_side());
    e.take_out();
    // 물리 휠이 돌지 않았으면 스크롤도 낼 수 없다.
    e.message(ToDaemon::Wheel { x: 50, y: 5000 }, SEC, &mut os).unwrap();
    assert!(os.take().is_empty());

    let (ctrl, c, v) = (Key::LeftCtrl, Key::C, Key::V);
    e.frame(MOUSE, &[ev(EV_KEY, SIDE, 1)], SEC, &mut os);
    assert_eq!(os.take(), [key(ctrl, 1), key(c, 1)]);
    // 두 조합이 겹쳐도 함께 쓰는 수식키는 마지막에 뗀다.
    e.frame(MOUSE, &[ev(EV_KEY, SIDE + 1, 1)], SEC, &mut os);
    assert_eq!(os.take(), [key(v, 1)]);
    // 누르고 있는 동안 표가 바뀌어도 누른 것을 뗀다.
    send(&mut e, &mut os, table(invert()));
    e.frame(MOUSE, &[ev(EV_KEY, SIDE, 0)], SEC, &mut os);
    e.frame(MOUSE, &[ev(EV_KEY, SIDE + 1, 0)], SEC, &mut os);
    assert_eq!(os.take(), [key(c, 0), key(v, 0), key(ctrl, 0)]);
    assert!(msgs(&mut e).iter().all(|m| !matches!(m, HookMsg::ButtonAct { .. })), "에이전트가 또 누르지 않는다");

    // 표에 조합이 없는 동작은 에이전트의 일이다.
    send(&mut e, &mut os, copy_on_side());
    e.frame(MOUSE, &[ev(EV_KEY, SIDE + 2, 1)], SEC, &mut os);
    assert!(os.take().is_empty() && msgs(&mut e).contains(&HookMsg::ButtonAct { id: 7, down: true }));
    e.frame(MOUSE, &[ev(EV_KEY, SIDE + 2, 0)], SEC, &mut os);

    // Alt+휠은 확대·축소다. 이 표는 방향을 뒤집으므로 위로 굴리면 Ctrl+-다.
    e.frame(KBD, &[key(Key::LeftAlt, 1)], SEC, &mut os);
    e.frame(MOUSE, &[ev(EV_REL, REL_WHEEL, 1)], SEC, &mut os);
    assert_eq!(os.take(), [key(ctrl, 1), key(Key::Minus, 1), key(Key::Minus, 0), key(ctrl, 0)]);
    assert!(os.down.is_empty());
}

#[test]
fn smooth_scroll_is_limited_by_the_physical_wheel() {
    let (mut e, mut os) = start();
    let r = Resolved { scroll: ScrollParams { smooth: true, ..ScrollParams::IDENTITY }, ..Default::default() };
    send(&mut e, &mut os, table(r));
    e.frame(MOUSE, &[ev(EV_REL, REL_WHEEL, 1)], SEC, &mut os);
    let sum = |os: &mut Fake| -> i32 { os.take().iter().filter(|e| e.code == REL_WHEEL_HI_RES).map(|e| e.value).sum() };
    for _ in 0..100 {
        e.message(ToDaemon::Wheel { x: 0, y: i32::MIN + 1 }, SEC, &mut os).unwrap();
    }
    assert_eq!(sum(&mut os), -WHEEL_PER_TICK * NOTCH);
    e.message(ToDaemon::Alive { seq: 1 }, 3 * SEC, &mut os).unwrap();
    e.frame(MOUSE, &[ev(EV_REL, REL_WHEEL, 1)], 3 * SEC, &mut os);
    e.message(ToDaemon::Wheel { x: 0, y: 120 }, 3 * SEC + WHEEL_US - 1, &mut os).unwrap();
    assert_eq!(sum(&mut os), 120);
    e.message(ToDaemon::Wheel { x: 0, y: 120 }, 3 * SEC + WHEEL_US, &mut os).unwrap();
    assert_eq!(sum(&mut os), 0, "휠이 멈추고 나면 끝난다");
}

#[test]
fn mouse_hotkeys_use_keyboard_modifiers() {
    let (mut e, mut os) = start();
    let t = WireTable { mouse_hotkeys: vec![(MouseChord { mods: Mods::CTRL, button: 3 }, 8)], ..Default::default() };
    send(&mut e, &mut os, t);
    assert!(os.has(MOUSE));
    e.take_out();
    e.frame(MOUSE, &[ev(EV_KEY, SIDE, 1)], SEC, &mut os);
    e.frame(MOUSE, &[ev(EV_KEY, SIDE, 0)], SEC, &mut os);
    assert_eq!(os.take().len(), 2);
    e.frame(KBD, &[key(Key::RightCtrl, 1)], SEC, &mut os);
    e.frame(MOUSE, &[ev(EV_KEY, SIDE, 1)], SEC, &mut os);
    e.frame(MOUSE, &[ev(EV_KEY, SIDE, 0)], SEC, &mut os);
    assert!(os.take().is_empty());
    assert_eq!(msgs(&mut e), [HookMsg::Hotkey { slot: 8, repeat: false }, HookMsg::HotkeyReleased { slot: 8 }]);
}

#[test]
fn fr_inp_077_078_watchdog_and_closed_socket_release_everything() {
    let (mut e, mut os) = start();
    send(&mut e, &mut os, copy_on_side());
    e.frame(MOUSE, &[ev(EV_KEY, BTN_LEFT, 1)], SEC, &mut os);
    e.frame(MOUSE, &[ev(EV_KEY, SIDE, 1)], SEC, &mut os);
    assert_eq!(os.down.len(), 3);
    let end = e.deadline().unwrap();
    assert_eq!(end, SEC + WATCHDOG_US);
    e.tick(end - 1, &mut os);
    assert!(os.has(MOUSE));
    e.tick(end, &mut os);
    assert!(!os.has(MOUSE) && os.down.is_empty(), "버튼을 누르고 있어도 떼고 놓는다");
    // 물러난 뒤에는 합성도 하지 않는다.
    os.take();
    e.message(ToDaemon::Wheel { x: 0, y: 120 }, end, &mut os).unwrap();
    assert!(os.take().is_empty());
    // 신호가 돌아오면 다시 잡는다.
    e.message(ToDaemon::Alive { seq: 2 }, end + SEC, &mut os).unwrap();
    assert!(os.has(MOUSE));

    e.frame(MOUSE, &[ev(EV_KEY, SIDE, 1)], end + SEC, &mut os);
    assert_eq!(os.down.len(), 2);
    e.disconnected(&mut os);
    assert!(!os.has(MOUSE) && os.down.is_empty());
    assert!(e.take_out().is_empty() && e.deadline().is_none());
    // 다시 연결하면 새 표를 받을 때까지 아무것도 잡지 않는다.
    e.message(ToDaemon::Hello { protocol: PROTOCOL, nonce: 0, combo: EmergencyCombo::BothShiftEsc }, end, &mut os)
        .unwrap();
    assert!(!os.has(MOUSE));
    send(&mut e, &mut os, table(invert()));
    assert!(os.has(MOUSE));
}

#[test]
fn fr_inp_077_idle_stops_the_timers() {
    let (mut e, mut os) = start();
    send(&mut e, &mut os, table(invert()));
    for s in 2..=11 {
        e.message(ToDaemon::Alive { seq: s }, s * SEC, &mut os).unwrap();
        e.tick(s * SEC, &mut os);
    }
    assert_eq!(e.take_out().last(), Some(&FromDaemon::Idle));
    assert_eq!(e.deadline(), None);
    // 유휴 동안에는 신호가 없어도 놓지 않는다.
    e.tick(500 * SEC, &mut os);
    assert!(os.has(MOUSE));
    e.frame(MOUSE, &[ev(EV_REL, REL_X, 1)], 600 * SEC, &mut os);
    assert_eq!(e.take_out(), [FromDaemon::Active]);
    assert_eq!(e.deadline(), Some(603 * SEC));
}

#[test]
fn grabs_wait_until_buttons_are_up() {
    let (mut e, mut os) = start();
    e.frame(MOUSE, &[ev(EV_KEY, BTN_LEFT, 1)], SEC, &mut os);
    send(&mut e, &mut os, table(invert()));
    assert!(!os.has(MOUSE), "컴포지터가 뗌을 놓치지 않게 기다린다");
    e.frame(MOUSE, &[ev(EV_KEY, BTN_LEFT, 0)], SEC, &mut os);
    assert!(os.has(MOUSE));
    assert!(os.take().is_empty(), "잡기 전의 클릭은 다시 내지 않는다");
    e.frame(MOUSE, &[ev(EV_KEY, BTN_LEFT, 1)], SEC, &mut os);
    send(&mut e, &mut os, WireTable::default());
    assert!(os.has(MOUSE));
    e.frame(MOUSE, &[ev(EV_KEY, BTN_LEFT, 0)], SEC, &mut os);
    assert!(!os.has(MOUSE) && os.down.is_empty());
}

#[test]
fn fr_inp_064_emergency_combo_works_inside_the_daemon() {
    let (mut e, mut os) = start();
    send(&mut e, &mut os, table(invert()));
    e.take_out();
    for k in [Key::LeftShift, Key::RightShift, Key::Escape] {
        e.frame(KBD, &[key(k, 1)], SEC, &mut os);
    }
    assert!(!os.has(MOUSE));
    assert!(msgs(&mut e).contains(&HookMsg::Bypassed));
    // 새 표가 와도 풀라고 할 때까지 잡지 않는다.
    send(&mut e, &mut os, table(invert()));
    e.message(ToDaemon::Alive { seq: 1 }, SEC, &mut os).unwrap();
    assert!(!os.has(MOUSE));
    e.message(ToDaemon::Resume, SEC, &mut os).unwrap();
    assert!(os.has(MOUSE));
}

#[test]
fn fr_inp_080_bad_tables_keep_the_old_one() {
    let (mut e, mut os) = start();
    send(&mut e, &mut os, table(invert()));
    e.take_out();
    let mut bad = table(invert());
    bad.generation = 9;
    bad.input.as_mut().unwrap().index[0] = 77;
    send(&mut e, &mut os, bad);
    assert!(matches!(&e.take_out()[..], [FromDaemon::Rejected { generation: 9, .. }]));
    e.frame(MOUSE, &[ev(EV_REL, REL_WHEEL, 1)], SEC, &mut os);
    assert_eq!(os.take()[0].value, -120);
    // 인사 없이 온 메시지와 다른 판은 연결을 끊는다.
    let mut e = Engine::new(true);
    assert!(e.message(ToDaemon::Resume, 0, &mut os).is_err());
    assert!(e.message(ToDaemon::Hello { protocol: 99, nonce: 0, combo: EmergencyCombo::EscFive }, 0, &mut os).is_err());
}

#[test]
fn fr_inp_069_unplugged_mouse_lets_go_of_buttons() {
    let (mut e, mut os) = start();
    let mut r = Resolved::default();
    r.buttons[3] = ButtonAction::Remap(2);
    send(&mut e, &mut os, table(r));
    e.frame(MOUSE, &[ev(EV_KEY, SIDE, 1)], SEC, &mut os);
    assert_eq!(os.down, BTreeSet::from([BTN_LEFT + 2]));
    // 사용자가 누르고 있는 평범한 버튼은 두고, 바꿔 누른 것만 뗀다.
    e.frame(MOUSE, &[ev(EV_KEY, BTN_LEFT, 1)], SEC, &mut os);
    e.message(ToDaemon::ReleaseSynth, SEC, &mut os).unwrap();
    assert_eq!(os.down, BTreeSet::from([BTN_LEFT]));
    e.remove(MOUSE, &mut os);
    assert!(os.down.is_empty());
}

#[test]
fn without_uinput_nothing_is_grabbed() {
    let (mut e, mut os) = (Engine::new(false), Fake::default());
    e.add(MOUSE, &info(DeviceClass::Mouse, "m"), &mut os);
    e.message(ToDaemon::Hello { protocol: PROTOCOL, nonce: 0, combo: EmergencyCombo::BothShiftEsc }, 1, &mut os)
        .unwrap();
    assert!(matches!(e.take_out()[0], FromDaemon::Ready { uinput: false, mice: 1, .. }));
    send(&mut e, &mut os, table(invert()));
    assert!(!os.has(MOUSE));
}

proptest! {
    /// 어떤 순서로 일이 일어나도, 끊기면 잡은 장치도 눌린 버튼도 남지 않는다.
    #[test]
    fn nothing_stays_held_after_disconnect(steps in proptest::collection::vec((0u8..9, 0u16..6, any::<bool>()), 0..80)) {
        let (mut e, mut os) = start();
        let mut now = SEC;
        for (what, n, on) in steps {
            now += 300_000;
            match what {
                0 => send(&mut e, &mut os, table(invert())),
                1 => {
                    let mut r = Resolved::default();
                    r.buttons[2 + n as usize] = if on { ButtonAction::Remap(n as u8) } else { ButtonAction::Act(1) };
                    send(&mut e, &mut os, table(r));
                }
                2 => send(&mut e, &mut os, WireTable::default()),
                3 | 4 => e.frame(MOUSE, &[ev(EV_KEY, BTN_LEFT + n, i32::from(on))], now, &mut os),
                5 => send(&mut e, &mut os, copy_on_side()),
                6 => e.tick(now, &mut os),
                7 => e.message(ToDaemon::Alive { seq: 1 }, now, &mut os).unwrap(),
                _ if on => e.remove(MOUSE, &mut os),
                _ => {
                    os.grabs.remove(&MOUSE);
                    e.remove(MOUSE, &mut os);
                    e.add(MOUSE, &info(DeviceClass::Mouse, "m"), &mut os);
                }
            }
            e.take_out();
        }
        e.disconnected(&mut os);
        prop_assert_eq!(e.grabbed(), 0);
        prop_assert!(os.down.is_empty(), "{:?}", os.down);
    }
}
