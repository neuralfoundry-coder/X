//! 부하 애니메이션 아이콘의 속도 결정 (specs/05 §8.4).

use x_pal::OsKind;
use x_viewmodel::sheet::RunnerVm;

/// X가 그린 캐릭터 (FR-MON-082). 그림은 `design/runner`에서 만든다.
pub const CHARACTERS: [&str; 3] = ["tumble", "hopper", "orbit"];

/// 설정값 `default`는 첫 캐릭터다.
pub fn character(name: &str) -> Option<&'static str> {
    if name == "default" {
        return Some(CHARACTERS[0]);
    }
    CHARACTERS.into_iter().find(|c| *c == name)
}

const EDGES: [f64; 4] = [10.0, 30.0, 55.0, 80.0];
const FPS: [f32; 5] = [2.0, 5.0, 9.0, 14.0, 20.0];
const FPS_LINUX: [f32; 5] = [1.0, 2.0, 4.0, 6.0, 8.0];
const HYSTERESIS: f64 = 3.0;

/// 다섯 단계. 경계에 3%p 히스테리시스를 두고, 두 번 연속 같은 단계일 때만 바꾼다 (FR-MON-081).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Steps {
    pub step: usize,
    pending: Option<usize>,
}

impl Steps {
    fn target(&self, load: f64) -> usize {
        let up = EDGES.iter().filter(|e| load >= **e + HYSTERESIS).count();
        let down = EDGES.iter().filter(|e| load >= **e - HYSTERESIS).count();
        // 경계 근처(±3%p)에서는 지금 단계를 지킨다.
        self.step.clamp(up, down)
    }

    pub fn update(&mut self, load: f64) -> usize {
        let t = self.target(load);
        if t == self.step {
            self.pending = None;
        } else if self.pending == Some(t) {
            self.step = t;
            self.pending = None;
        } else {
            self.pending = Some(t);
        }
        self.step
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Conditions {
    /// 화면이 꺼졌거나 잠겼다.
    pub hidden: bool,
    /// 배터리 전원이거나 저전력이다.
    pub saving: bool,
    pub reduce_motion: bool,
}

/// 지금 그릴 것 (FR-MON-084).
pub fn view(character: &str, step: usize, load: Option<f64>, max_fps: u32, os: OsKind, c: Conditions) -> RunnerVm {
    let table = if os == OsKind::Linux { FPS_LINUX } else { FPS };
    let mut cap = max_fps as f32;
    if c.saving {
        cap /= 2.0;
    }
    let still = c.reduce_motion || load.is_none();
    RunnerVm {
        active: true,
        character: character.into(),
        fps: if c.hidden || still { 0.0 } else { table[step.min(4)].min(cap) },
        still,
        // 0.1 단위로만 바뀌게 해 다시 그리기를 줄인다.
        load: if still { ((load.unwrap_or(0.0) / 10.0).round() / 10.0).clamp(0.0, 1.0) as f32 } else { 0.0 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn fr_mon_081_five_steps_with_hysteresis() {
        let mut s = Steps::default();
        let settle = |s: &mut Steps, v| {
            s.update(v);
            s.update(v)
        };
        assert_eq!(settle(&mut s, 5.0), 0);
        assert_eq!(settle(&mut s, 12.0), 0, "경계 위 3%p까지는 지킨다");
        assert_eq!(settle(&mut s, 13.0), 1);
        assert_eq!(settle(&mut s, 8.0), 1);
        assert_eq!(settle(&mut s, 6.9), 0);
        assert_eq!(settle(&mut s, 99.0), 4);
        // 한 번 튄 값으로는 바뀌지 않는다.
        s.update(2.0);
        assert_eq!(s.update(99.0), 4);
        assert_eq!(s.update(2.0), 4);
    }

    #[test]
    fn fr_mon_084_stops_and_slows() {
        let v = |c| view("orbit", 4, Some(95.0), 20, OsKind::Macos, c);
        assert_eq!(v(Conditions::default()).fps, 20.0);
        assert_eq!(v(Conditions { saving: true, ..Default::default() }).fps, 10.0);
        assert_eq!(v(Conditions { hidden: true, ..Default::default() }).fps, 0.0);
        let r = v(Conditions { reduce_motion: true, ..Default::default() });
        assert!(r.still && r.fps == 0.0 && r.load == 1.0);
        assert_eq!(view("orbit", 4, Some(95.0), 20, OsKind::Linux, Conditions::default()).fps, 8.0);
        assert!(view("orbit", 0, None, 20, OsKind::Macos, Conditions::default()).still);
    }

    #[test]
    fn fr_mon_082_three_characters() {
        assert_eq!(character("default"), Some("tumble"));
        assert_eq!(character("cat"), None);
        assert!(CHARACTERS.len() >= 3);
    }

    proptest! {
        /// 경계에서 3%p 안을 오가는 값은 단계를 바꾸지 못한다.
        #[test]
        fn no_flapping_near_an_edge(edge in 0usize..4, start in 0usize..2, d in prop::collection::vec(-2.99f64..2.99, 1..50)) {
            let mut s = Steps { step: edge + start, pending: None };
            for x in d {
                prop_assert_eq!(s.update(EDGES[edge] + x), edge + start);
            }
        }
    }
}
