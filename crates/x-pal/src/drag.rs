//! 훅 콜백 안의 드래그 판정 (specs/02 §8.2). 할당·락 없이 상태 하나만 바꾼다.
//!
//! 두 가지를 다룬다.
//! 1. 드래그 후보: 왼쪽 버튼을 누른 채 4 px 이상 움직이면 누름 한 번에 한 번만 알린다. 이벤트는 막지 않는다.
//! 2. 수식키 드래그: 정한 수식키와 함께 누른 버튼을 앱에 넘기지 않고 이동을 알린다.

use std::collections::HashSet;

use crate::geom::Point;
use crate::input::{Decision, Mods};

/// 드래그로 보기 시작하는 거리 (FR-WIN-033).
pub const DRAG_THRESHOLD: i32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerPhase {
    Down,
    Drag,
    Up,
}

/// 위치가 있는 왼쪽(0)·오른쪽(1) 버튼 이벤트. 드래그 구독이 있을 때만 PAL이 만든다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointerEvent {
    pub phase: PointerPhase,
    pub button: u8,
    pub at: Point,
    pub mods: Mods,
}

/// 드래그 구독. 판정 테이블의 일부다.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DragTable {
    /// 왼쪽 버튼 드래그 후보를 알린다.
    pub candidate: bool,
    /// 수식키 드래그의 조합. 정확히 같을 때만 버튼을 막는다.
    pub modifier: Option<Mods>,
    /// 수식키 드래그를 쓰지 않는 앱 슬롯.
    pub modifier_ignore: HashSet<u32>,
    /// 이동 알림 사이의 최소 간격 (디스플레이 한 프레임, FR-WIN-057).
    pub min_move_us: u64,
}

impl DragTable {
    /// PAL이 드래그 이벤트를 구독해야 하는가.
    pub fn active(&self) -> bool {
        self.candidate || self.modifier.is_some()
    }
}

/// 코어로 넘기는 드래그 알림.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DragMsg {
    /// 왼쪽 버튼을 누른 채 문턱 넘게 움직였다. 누름마다 한 번.
    Candidate { start: Point, at: Point },
    /// 수식키 드래그 시작.
    Grab { button: u8, at: Point },
    /// 수식키 드래그 이동. `min_move_us`보다 자주 오지 않는다.
    Move { at: Point },
    /// 후보나 수식키 드래그의 버튼을 뗐다.
    End { at: Point },
    /// 드래그 중 Esc.
    Cancel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Idle,
    Pressed(Point),
    Dragging,
    Grabbed {
        button: u8,
        last_us: u64,
    },
    /// Esc로 취소했다. 막던 버튼은 뗄 때까지 계속 막는다.
    Cancelled {
        block: Option<u8>,
    },
}

/// 훅 스레드가 소유하는 드래그 상태.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DragTracker {
    state: State,
}

impl DragTracker {
    pub fn idle(&self) -> bool {
        self.state == State::Idle
    }

    pub fn reset(&mut self) {
        self.state = State::Idle;
    }

    pub fn step(
        &mut self,
        t: &DragTable,
        app: u32,
        ev: &PointerEvent,
        now_us: u64,
        mut push: impl FnMut(DragMsg) -> bool,
    ) -> Decision {
        match (ev.phase, self.state) {
            // 막고 있는 동안 누른 다른 버튼은 건드리지 않는다.
            (PointerPhase::Down, State::Grabbed { button, .. }) if button != ev.button => Decision::Pass,
            (PointerPhase::Down, _) => {
                self.state = State::Idle;
                if t.modifier == Some(ev.mods) && ev.button <= 1 && !t.modifier_ignore.contains(&app) {
                    // 큐가 차서 알리지 못하면 막지 않는다. 막기만 하면 클릭이 사라진다.
                    if !push(DragMsg::Grab { button: ev.button, at: ev.at }) {
                        return Decision::Pass;
                    }
                    self.state = State::Grabbed { button: ev.button, last_us: now_us };
                    return Decision::Block;
                }
                if t.candidate && ev.button == 0 {
                    self.state = State::Pressed(ev.at);
                }
                Decision::Pass
            }
            (PointerPhase::Drag, State::Pressed(start)) if ev.button == 0 => {
                let far = (ev.at.x - start.x).abs() >= DRAG_THRESHOLD || (ev.at.y - start.y).abs() >= DRAG_THRESHOLD;
                if far && push(DragMsg::Candidate { start, at: ev.at }) {
                    self.state = State::Dragging;
                }
                Decision::Pass
            }
            (PointerPhase::Drag, State::Grabbed { button, last_us }) if button == ev.button => {
                if now_us.saturating_sub(last_us) >= t.min_move_us && push(DragMsg::Move { at: ev.at }) {
                    self.state = State::Grabbed { button, last_us: now_us };
                }
                Decision::Block
            }
            (PointerPhase::Up, State::Grabbed { button, .. }) if button == ev.button => {
                self.state = State::Idle;
                push(DragMsg::End { at: ev.at });
                Decision::Block
            }
            (PointerPhase::Up, State::Dragging) if ev.button == 0 => {
                self.state = State::Idle;
                push(DragMsg::End { at: ev.at });
                Decision::Pass
            }
            (PointerPhase::Up, State::Pressed(_)) if ev.button == 0 => {
                self.state = State::Idle;
                Decision::Pass
            }
            (phase, State::Cancelled { block }) => {
                if phase == PointerPhase::Up {
                    self.state = State::Idle;
                }
                if block == Some(ev.button) { Decision::Block } else { Decision::Pass }
            }
            _ => Decision::Pass,
        }
    }

    /// 드래그 중이면 취소를 알린다. 수식키 드래그 중의 Esc는 앱에 넘기지 않는다 (FR-WIN-035).
    pub fn escape(&mut self, mut push: impl FnMut(DragMsg) -> bool) -> Option<Decision> {
        let block = match self.state {
            State::Dragging => None,
            State::Grabbed { button, .. } => Some(button),
            _ => return None,
        };
        push(DragMsg::Cancel);
        self.state = State::Cancelled { block };
        Some(if block.is_some() { Decision::Block } else { Decision::Pass })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::input::*;

    const MOD: Mods = Mods(2 | 4);

    fn ev(phase: PointerPhase, button: u8, x: i32, y: i32, mods: Mods) -> PointerEvent {
        PointerEvent { phase, button, at: Point { x, y }, mods }
    }

    fn setup(drag: DragTable) -> (HookCore, rtrb::Consumer<HookMsg>, Arc<HookShared>) {
        let shared = HookShared::new(HookTable { drag, ..Default::default() });
        let (p, c) = hook_queue();
        (HookCore::new(shared.clone(), p, EmergencyCombo::BothShiftEsc), c, shared)
    }

    fn drain(rx: &mut rtrb::Consumer<HookMsg>) -> Vec<DragMsg> {
        std::iter::from_fn(|| rx.pop().ok())
            .map(|m| match m {
                HookMsg::Drag(d) => d,
                other => panic!("{other:?}"),
            })
            .collect()
    }

    /// FR-WIN-033: 4 px 넘게 움직였을 때 누름마다 한 번만 알리고, 누르는 것만으로는 아무 일도 없다.
    #[test]
    fn fr_win_033_candidate_once_per_press() {
        use PointerPhase::*;
        let (mut core, mut rx, _) = setup(DragTable { candidate: true, ..Default::default() });
        let n = Mods::NONE;
        for (e, want) in [
            (ev(Down, 0, 100, 100, n), 0),
            (ev(Drag, 0, 103, 101, n), 0),
            (ev(Drag, 0, 104, 101, n), 1),
            (ev(Drag, 0, 300, 300, n), 0),
            (ev(Up, 0, 300, 300, n), 1),
            // 클릭만 하면 조용하다.
            (ev(Down, 0, 1, 1, n), 0),
            (ev(Up, 0, 1, 1, n), 0),
        ] {
            assert_eq!(core.on_pointer(&e, false, 1), Decision::Pass, "네이티브 드래그는 막지 않는다");
            assert_eq!(drain(&mut rx).len(), want, "{e:?}");
        }
    }

    /// FR-WIN-055, 057: 조합이 정확히 맞을 때만 막고, 이동은 프레임당 한 번으로 합친다.
    #[test]
    fn fr_win_055_modifier_drag_blocks_and_throttles() {
        use PointerPhase::*;
        let t = DragTable { modifier: Some(MOD), min_move_us: 8_000, ..Default::default() };
        let (mut core, mut rx, shared) = setup(t);
        assert_eq!(core.on_pointer(&ev(Down, 0, 0, 0, Mods::CTRL), false, 0), Decision::Pass);
        assert_eq!(core.on_pointer(&ev(Down, 0, 5, 5, MOD), false, 1_000), Decision::Block);
        for i in 1..=16u64 {
            let d = core.on_pointer(&ev(Drag, 0, 5 + i as i32, 5, MOD), false, 1_000 + i * 1_000);
            assert_eq!(d, Decision::Block);
        }
        // 수식키를 먼저 떼도 버튼을 뗄 때까지 이어진다.
        assert_eq!(core.on_pointer(&ev(Up, 0, 40, 5, Mods::NONE), false, 18_000), Decision::Block);
        let at = |x| Point { x, y: 5 };
        assert_eq!(
            drain(&mut rx),
            [
                DragMsg::Grab { button: 0, at: at(5) },
                DragMsg::Move { at: at(13) },
                DragMsg::Move { at: at(21) },
                DragMsg::End { at: at(40) },
            ]
        );
        // 예외 앱에서는 막지 않는다.
        shared.table.store(Arc::new(HookTable {
            drag: DragTable { modifier: Some(MOD), modifier_ignore: [7].into(), ..Default::default() },
            ..Default::default()
        }));
        shared.mark_drained(19_000);
        shared.set_active_app_slot(7);
        assert_eq!(core.on_pointer(&ev(Down, 1, 5, 5, MOD), false, 20_000), Decision::Pass);
        assert!(drain(&mut rx).is_empty());
    }

    /// FR-WIN-035: 드래그 중 Esc는 취소를 알린다. 드래그가 아니면 Esc를 건드리지 않는다.
    #[test]
    fn fr_win_035_escape_cancels_only_while_dragging() {
        use PointerPhase::*;
        let t = DragTable { candidate: true, modifier: Some(MOD), ..Default::default() };
        let (mut core, mut rx, _) = setup(t);
        let esc = RawEvent::KeyDown { key: Key::Escape, mods: Mods::NONE, repeat: false };
        assert_eq!(core.on_event(&esc, false, 1), Decision::Pass);
        assert!(drain(&mut rx).is_empty());
        core.on_pointer(&ev(Down, 0, 0, 0, Mods::NONE), false, 2);
        core.on_pointer(&ev(Drag, 0, 9, 0, Mods::NONE), false, 3);
        assert_eq!(core.on_event(&esc, false, 4), Decision::Pass);
        core.on_pointer(&ev(Up, 0, 9, 0, Mods::NONE), false, 5);
        assert_eq!(drain(&mut rx).last(), Some(&DragMsg::Cancel), "취소 뒤에는 End를 보내지 않는다");
        // 수식키 드래그: Esc와 남은 버튼 이벤트가 앱으로 새지 않는다.
        core.on_pointer(&ev(Down, 1, 0, 0, MOD), false, 6);
        assert_eq!(core.on_event(&esc, false, 7), Decision::Block);
        assert_eq!(core.on_pointer(&ev(Drag, 1, 9, 9, MOD), false, 8), Decision::Block);
        assert_eq!(core.on_pointer(&ev(Up, 1, 9, 9, MOD), false, 9), Decision::Block);
        assert_eq!(core.on_pointer(&ev(Down, 1, 0, 0, Mods::NONE), false, 10), Decision::Pass);
    }

    /// 비상 해제와 소비자 정체에서는 드래그도 막지 않는다 (07 §6.1).
    #[test]
    fn bypass_and_stall_release_modifier_drag() {
        use PointerPhase::*;
        let (mut core, _rx, shared) = setup(DragTable { modifier: Some(MOD), ..Default::default() });
        assert_eq!(core.on_pointer(&ev(Down, 0, 0, 0, MOD), false, 1), Decision::Block);
        assert_eq!(core.on_pointer(&ev(Drag, 0, 9, 0, MOD), false, STALL_US + 2), Decision::Pass);
        shared.mark_drained(STALL_US + 3);
        assert_eq!(core.on_pointer(&ev(Down, 0, 0, 0, MOD), true, STALL_US + 4), Decision::Pass, "합성 이벤트");
        shared.bypass.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(core.on_pointer(&ev(Down, 0, 0, 0, MOD), false, STALL_US + 5), Decision::Pass);
    }
}
