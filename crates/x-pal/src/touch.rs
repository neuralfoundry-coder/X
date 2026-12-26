//! 트랙패드 쓸기 단축키 (FR-CMD-019). 손가락 자리만 받아 셋 이상으로 쓴 방향을 알아낸다.
//! OS와 무관한 계산이라 여기 둔다. 손가락 자리는 어디에도 저장하거나 기록하지 않는다.

use serde::{Deserialize, Serialize};

use crate::input::Mods;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SwipeDir {
    Up,
    Down,
    Left,
    Right,
}

/// 수식키 + 손가락 수 + 방향. 두 손가락은 스크롤이라 쓰지 않는다.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SwipeChord {
    pub mods: Mods,
    pub fingers: u8,
    pub dir: SwipeDir,
}

pub const MIN_FINGERS: u8 = 3;
pub const MAX_FINGERS: u8 = 5;

/// 닿아 있는 손가락 하나. 자리는 포인트 단위이고 위가 크다.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Touch {
    pub id: u64,
    pub x: f64,
    pub y: f64,
}

/// 이만큼(포인트, 약 10 mm) 움직여야 쓸기로 본다.
const DISTANCE: f64 = 28.0;
/// 주된 방향이 다른 방향보다 이 배수만큼 커야 한다. 대각선은 어느 쪽도 아니다.
const DOMINANCE: f64 = 1.7;

/// 쓸기 판정. 손가락을 모두 뗄 때까지 한 번만 낸다.
#[derive(Debug, Default)]
pub struct SwipeRecognizer {
    /// 지금 손가락 구성의 시작 자리.
    origin: Vec<Touch>,
    done: bool,
}

impl SwipeRecognizer {
    /// 닿아 있는 손가락 전부를 넣는다. 쓸기가 되면 (손가락 수, 방향).
    pub fn feed(&mut self, touches: &[Touch]) -> Option<(u8, SwipeDir)> {
        if touches.is_empty() {
            *self = Self::default();
            return None;
        }
        if self.done {
            return None;
        }
        // 손가락이 늘거나 줄면 그 구성으로 다시 잰다.
        let same = self.origin.len() == touches.len() && touches.iter().all(|t| self.start(t.id).is_some());
        if !same {
            self.origin = touches.to_vec();
            return None;
        }
        let fingers = u8::try_from(touches.len()).ok().filter(|n| (MIN_FINGERS..=MAX_FINGERS).contains(n))?;
        let moves: Vec<(f64, f64)> =
            touches.iter().filter_map(|t| self.start(t.id).map(|o| (t.x - o.x, t.y - o.y))).collect();
        let n = moves.len() as f64;
        let (dx, dy) = moves.iter().fold((0.0, 0.0), |a, m| (a.0 + m.0 / n, a.1 + m.1 / n));
        let dir = if dx.abs() >= dy.abs() * DOMINANCE {
            if dx > 0.0 { SwipeDir::Right } else { SwipeDir::Left }
        } else if dy.abs() >= dx.abs() * DOMINANCE {
            if dy > 0.0 { SwipeDir::Up } else { SwipeDir::Down }
        } else {
            return None;
        };
        let along = |m: &(f64, f64)| match dir {
            SwipeDir::Right => m.0,
            SwipeDir::Left => -m.0,
            SwipeDir::Up => m.1,
            SwipeDir::Down => -m.1,
        };
        // 모든 손가락이 함께 가야 한다. 오므리거나 돌리는 동작은 평균만 커질 수 있다.
        if dx.hypot(dy) < DISTANCE || moves.iter().any(|m| along(m) < DISTANCE / 2.0) {
            return None;
        }
        self.done = true;
        Some((fingers, dir))
    }

    fn start(&self, id: u64) -> Option<&Touch> {
        self.origin.iter().find(|t| t.id == id)
    }
}

pub type SwipeSink = Box<dyn Fn(SwipeChord) + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn at(n: u64, dx: f64, dy: f64) -> Vec<Touch> {
        (0..n).map(|i| Touch { id: i, x: 40.0 * i as f64 + dx, y: 50.0 + dy }).collect()
    }

    fn swipe(n: u64, dx: f64, dy: f64) -> Vec<(u8, SwipeDir)> {
        let mut r = SwipeRecognizer::default();
        (0..=20).filter_map(|i| r.feed(&at(n, dx * i as f64 / 20.0, dy * i as f64 / 20.0))).collect()
    }

    #[test]
    fn fr_cmd_019_swipe_directions_and_finger_counts() {
        assert_eq!(swipe(3, 60.0, 0.0), [(3, SwipeDir::Right)], "길게 쓸어도 한 번");
        assert_eq!(swipe(4, -60.0, 5.0), [(4, SwipeDir::Left)]);
        assert_eq!(swipe(5, 0.0, 60.0), [(5, SwipeDir::Up)]);
        assert_eq!(swipe(3, 0.0, -60.0), [(3, SwipeDir::Down)]);
        for (n, dx, dy) in [(1, 90.0, 0.0), (2, 90.0, 0.0), (6, 90.0, 0.0), (3, 10.0, 0.0), (3, 60.0, 60.0)] {
            assert!(swipe(n, dx, dy).is_empty(), "{n} {dx} {dy}");
        }
    }

    #[test]
    fn fr_cmd_019_pinch_and_late_finger_are_not_swipes() {
        let mut r = SwipeRecognizer::default();
        r.feed(&at(3, 0.0, 0.0));
        let mut pinch = at(3, 0.0, 0.0);
        pinch[2].x += 200.0;
        assert_eq!(r.feed(&pinch), None, "한 손가락만 움직였다");
        // 두 손가락 스크롤 중에 셋째가 닿으면 그 자리부터 잰다.
        let mut r = SwipeRecognizer::default();
        r.feed(&at(2, 0.0, 0.0));
        r.feed(&at(2, 100.0, 0.0));
        assert_eq!(r.feed(&at(3, 100.0, 0.0)), None);
        assert_eq!(r.feed(&at(3, 140.0, 0.0)), Some((3, SwipeDir::Right)));
        assert_eq!(r.feed(&at(3, 10.0, 0.0)), None, "떼기 전에는 다시 내지 않는다");
        r.feed(&[]);
        r.feed(&at(3, 10.0, 0.0));
        assert_eq!(r.feed(&at(3, -40.0, 0.0)), Some((3, SwipeDir::Left)));
    }

    proptest! {
        /// 어떤 자리가 와도 멈추지 않고, 한 번 닿은 동안 최대 한 번만 낸다.
        #[test]
        fn fr_cmd_019_at_most_one_per_contact(
            frames in proptest::collection::vec(
                proptest::collection::vec((0u64..6, -500.0f64..500.0, -500.0f64..500.0), 1..7), 0..40)
        ) {
            let mut r = SwipeRecognizer::default();
            let n = frames.iter().filter(|f| {
                let t: Vec<Touch> = f.iter().map(|(id, x, y)| Touch { id: *id, x: *x, y: *y }).collect();
                r.feed(&t).is_some()
            }).count();
            prop_assert!(n <= 1);
        }
    }
}
