//! 훅 판정기의 누름·뗌 짝과 상태 전환 (specs/07 §8.3, §11).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use x_pal::input::*;
use x_pal::{DeviceClass, Rect};

fn button(button: u8, down: bool) -> RawEvent {
    RawEvent::MouseButton { button, down }
}

fn core(r: Resolved) -> (HookCore, rtrb::Consumer<HookMsg>, Arc<HookShared>) {
    let table = HookTable {
        input: Some(InputTable::by_class(r, r, r)),
        hotkeys: [(Chord { mods: Mods::CMD, key: Key::K }, 5)].into(),
        ..Default::default()
    };
    let shared = HookShared::new(table);
    let (tx, rx) = hook_queue();
    (HookCore::new(shared.clone(), tx, EmergencyCombo::BothShiftEsc), rx, shared)
}

fn with_button(i: usize, a: ButtonAction) -> Resolved {
    let mut r = Resolved::default();
    r.buttons[i] = a;
    r
}

fn drain(rx: &mut rtrb::Consumer<HookMsg>) -> Vec<HookMsg> {
    std::iter::from_fn(|| rx.pop().ok()).filter(|m| *m != HookMsg::CancelSmooth).collect()
}

/// FR-INP-061, §11: 누른 뒤에 표가 바뀌거나 소비자가 멈춰도 뗌은 누를 때 정한 동작으로 끝난다.
#[test]
fn fr_inp_061_release_matches_press_across_table_swap() {
    let (mut c, mut rx, shared) = core(with_button(3, ButtonAction::Act(9)));
    assert_eq!(c.on_event(&button(3, true), false, 1), Decision::Block);
    shared.table.store(Arc::new(HookTable::default()));
    assert_eq!(c.on_event(&button(3, false), false, 500_000), Decision::Block);
    let act = |down| HookMsg::ButtonAct { id: 9, down };
    assert_eq!(drain(&mut rx), [act(true), act(false)]);
    // 바뀐 표에서는 통과하고 그 뗌도 통과한다.
    shared.mark_drained(500_001);
    assert_eq!(c.on_event(&button(3, true), false, 500_002), Decision::Pass);
    assert_eq!(c.on_event(&button(3, false), false, 500_003), Decision::Pass);
}

/// FR-INP-069: 바꿔 누른 버튼을 코어가 먼저 뗐으면 물리 뗌은 삼킨다(두 번 떼지 않는다).
#[test]
fn fr_inp_069_remapped_button_is_not_released_twice() {
    let (mut c, _rx, shared) = core(with_button(3, ButtonAction::Remap(2)));
    c.on_event(&button(3, true), false, 1);
    assert_eq!(shared.held_buttons.swap(0, Ordering::AcqRel), 1 << 2);
    assert_eq!(c.on_event(&button(3, false), false, 2), Decision::Block);
    c.on_event(&button(3, true), false, 3);
    assert_eq!(c.on_event(&button(3, false), false, 4), Decision::ReplaceButton { button: 2 });
    assert_eq!(shared.held_buttons.load(Ordering::Acquire), 0);
}

/// FR-INP-069: 뗌을 큐에 넣지 못하면 "모두 떼기"를 요청한다.
#[test]
fn fr_inp_069_lost_release_requests_release_all() {
    let (mut c, mut rx, shared) = core(with_button(3, ButtonAction::Act(1)));
    c.on_event(&button(3, true), false, 1);
    while c.on_event(&RawEvent::KeyDown { key: Key::K, mods: Mods::CMD, repeat: true }, false, 2) == Decision::Block {}
    assert_eq!(c.on_event(&button(3, false), false, 3), Decision::Block);
    assert!(shared.release_needed.load(Ordering::Acquire));
    // 누를 때 함께 들어간 CancelSmooth 하나는 drain이 뺀다.
    assert_eq!(drain(&mut rx).len(), QUEUE_CAPACITY - 1);
}

/// FR-INP-054: 표가 잘못돼도 왼쪽·오른쪽 버튼은 건드리지 않는다.
#[test]
fn fr_inp_054_primary_buttons_always_pass() {
    let r = Resolved { buttons: [ButtonAction::Block; MAX_BUTTONS], ..Default::default() };
    let (mut c, _rx, _) = core(r);
    for b in [0, 1] {
        assert_eq!(c.on_event(&button(b, true), false, 1), Decision::Pass);
        assert_eq!(c.on_event(&button(b, false), false, 2), Decision::Pass);
    }
    assert_eq!(c.on_event(&button(2, true), false, 3), Decision::Block);
    assert_eq!(c.on_event(&button(200, true), false, 4), Decision::Pass);
}

/// 단축키는 뗌도 앱에 새지 않고 한 번 알린다 (누르고 있는 동안 방식).
#[test]
fn fr_cmd_hotkey_release_is_reported_once() {
    let (mut c, mut rx, _) = core(Resolved::default());
    let up = RawEvent::KeyUp { key: Key::K, mods: Mods::NONE };
    c.on_event(&RawEvent::KeyDown { key: Key::K, mods: Mods::CMD, repeat: false }, false, 1);
    assert_eq!(c.on_event(&up, false, 2), Decision::Block);
    assert_eq!(c.on_event(&up, false, 3), Decision::Pass);
    assert_eq!(drain(&mut rx), [HookMsg::Hotkey { slot: 5, repeat: false }, HookMsg::HotkeyReleased { slot: 5 }]);
}

/// FR-INP-043: 디스플레이가 바뀔 때만 알린다. 켜지 않으면 이동을 보지 않는다.
#[test]
fn fr_inp_043_display_change_is_reported_once() {
    let (mut c, mut rx, shared) = core(Resolved::default());
    let mut t = HookTable::clone(&shared.table.load());
    let input = t.input.as_mut().unwrap();
    input.displays = vec![(Rect::new(0, 0, 100, 100), 1), (Rect::new(100, 0, 100, 100), 2)];
    shared.table.store(Arc::new(t));
    let mut go = |x: f32| {
        let meta = EventMeta { x, y: 5.0, ..Default::default() };
        assert_eq!(c.on_event_with(&RawEvent::MouseMove, &meta, 1), Decision::Pass);
    };
    go(10.0);
    shared.track_display.store(true, Ordering::Release);
    for x in [10.0, 20.0, 150.0, 199.0, 99.0] {
        go(x);
    }
    let want = [1, 2, 1].map(|slot| HookMsg::DisplayChanged { slot });
    assert_eq!(drain(&mut rx), want);
}

/// FR-INP-034: 잠시 멈춤이면 스크롤과 버튼이 그대로 지나간다.
#[test]
fn fr_inp_034_suspended_passes() {
    let mut r = with_button(3, ButtonAction::Block);
    r.scroll.speed = 2.0;
    let (mut c, _rx, shared) = core(r);
    shared.suspended.store(true, Ordering::Release);
    let wheel = RawEvent::Scroll { dx: 0.0, dy: 1.0, continuous: false, device: DeviceClass::Mouse };
    assert_eq!(c.on_event(&wheel, false, 1), Decision::Pass);
    assert_eq!(c.on_event(&button(3, true), false, 2), Decision::Pass);
    shared.suspended.store(false, Ordering::Release);
    assert_eq!(c.on_event(&wheel, false, 3), Decision::ReplaceScroll { dx: 0.0, dy: 2.0 });
}
