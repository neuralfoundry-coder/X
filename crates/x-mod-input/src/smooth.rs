//! 부드러운 스크롤 보간 (specs/07 §8.4, FR-INP-024–030).
//!
//! 순수 함수로만 이루어져 있다. 합성 스레드([`crate::synth`])가 이 함수들을 프레임마다 부른다.
//!
//! - 새 입력: `목표 += 칸 수 × step × 증폭`. 증폭은 직전 입력과의 간격이 `duration` 이상이면 1,
//!   한 프레임 이하이면 `gain`, 그 사이는 선형이다.
//! - 보간은 새 입력마다 지금 위치에서 다시 시작한다:
//!   `위치(t) = 시작 + (목표 − 시작) × ease((t − t0) ÷ duration)`.
//! - 프레임마다 `위치(지금) − 위치(직전)`을 정수 픽셀로 내보내고 소수부는 누적해 넘긴다(FR-INP-030).
//! - 반대 방향 입력은 남은 거리를 버리고 새로 시작한다(FR-INP-029).

use serde::{Deserialize, Serialize};

/// 한 프레임 (120 Hz). 증폭 판정과 합성 주기에 쓴다.
pub const FRAME_US: u64 = 8_333;

/// 보간 곡선 (FR-INP-026).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Easing {
    #[default]
    ExpoOut,
    CubicOut,
    QuadOut,
    Linear,
}

impl Easing {
    /// `x`는 0–1. 끝점에서 정확히 0과 1을 돌려준다.
    pub fn apply(self, x: f64) -> f64 {
        if x.is_nan() || x <= 0.0 {
            return 0.0;
        }
        if x >= 1.0 {
            return 1.0;
        }
        match self {
            Easing::ExpoOut => 1.0 - 2f64.powf(-10.0 * x),
            Easing::CubicOut => 1.0 - (1.0 - x).powi(3),
            Easing::QuadOut => 1.0 - (1.0 - x).powi(2),
            Easing::Linear => x,
        }
    }
}

/// 사용자가 조절하는 값 (FR-INP-025).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SmoothParams {
    /// 휠 한 칸의 거리 (px).
    pub step: f64,
    /// 빠르게 돌릴 때의 최대 증폭.
    pub gain: f64,
    /// 한 칸이 끝나는 시간 (µs).
    pub duration_us: u64,
    pub easing: Easing,
}

impl Default for SmoothParams {
    fn default() -> Self {
        Self { step: 40.0, gain: 2.5, duration_us: 300_000, easing: Easing::ExpoOut }
    }
}

/// 직전 입력과의 간격에 따른 증폭. `None`이면 첫 입력.
pub fn gain_factor(gap_us: Option<u64>, p: &SmoothParams) -> f64 {
    let Some(gap) = gap_us else { return 1.0 };
    if gap >= p.duration_us || p.duration_us <= FRAME_US {
        return 1.0;
    }
    if gap <= FRAME_US {
        return p.gain;
    }
    let t = (gap - FRAME_US) as f64 / (p.duration_us - FRAME_US) as f64;
    p.gain + (1.0 - p.gain) * t
}

/// 한 축의 보간 상태. 좌표는 상태가 만들어진 뒤의 누적 거리다.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Axis {
    pub start: f64,
    pub target: f64,
    /// 마지막으로 계산한 위치.
    pub pos: f64,
    /// 지금까지 내보낸 거리 (정수).
    pub emitted: f64,
    /// 요청한 거리의 합 (버린 거리는 뺀다).
    pub requested: f64,
}

impl Axis {
    fn eval(&self, frac: f64, easing: Easing) -> f64 {
        self.start + (self.target - self.start) * easing.apply(frac)
    }

    /// 아직 내보내지 않은 소수부.
    pub fn carry(&self) -> f64 {
        self.pos - self.emitted
    }

    /// 목표까지 남은 거리.
    pub fn remaining(&self) -> f64 {
        self.target - self.pos
    }

    fn rebase(&mut self) {
        let base = self.emitted;
        self.start -= base;
        self.target -= base;
        self.pos -= base;
        self.emitted = 0.0;
        self.requested -= base;
    }
}

/// 보간 상태 전체.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SmoothState {
    pub params: SmoothParams,
    pub x: Axis,
    pub y: Axis,
    /// 지금 보간의 시작 시각 (합성 스레드 시계, µs).
    pub t0_us: u64,
    /// 직전 입력 시각 (훅 시계, µs). 증폭 판정용.
    pub last_input_at: Option<u64>,
    pub active: bool,
    /// 이번 보간에서 아직 내보낸 프레임이 없다 (FR-INP-028).
    first: bool,
}

impl SmoothState {
    pub fn new(params: SmoothParams) -> Self {
        Self {
            params,
            x: Axis::default(),
            y: Axis::default(),
            t0_us: 0,
            last_input_at: None,
            active: false,
            first: false,
        }
    }

    fn frac(&self, now_us: u64) -> f64 {
        if self.params.duration_us == 0 {
            return 1.0;
        }
        now_us.saturating_sub(self.t0_us) as f64 / self.params.duration_us as f64
    }

    fn current(&self, now_us: u64) -> (f64, f64) {
        if !self.active {
            return (self.x.pos, self.y.pos);
        }
        let f = self.frac(now_us);
        let e = self.params.easing;
        (self.x.eval(f, e), self.y.eval(f, e))
    }
}

/// 휠 입력을 더한다. `dx_ticks`, `dy_ticks`는 방향·배율을 적용한 칸 수다.
/// `input_at_us`는 훅 시각(증폭 판정), `now_us`는 합성 스레드 시각(보간 시작)이다.
pub fn add_input(mut s: SmoothState, dx_ticks: f64, dy_ticks: f64, input_at_us: u64, now_us: u64) -> SmoothState {
    let (cx, cy) = s.current(now_us);
    let gap = s.last_input_at.map(|l| input_at_us.saturating_sub(l));
    let factor = gain_factor(gap, &s.params);
    let step = s.params.step;
    for (axis, cur, ticks) in [(&mut s.x, cx, dx_ticks), (&mut s.y, cy, dy_ticks)] {
        axis.pos = cur;
        let amount = ticks * step * factor;
        let remaining = axis.target - cur;
        // 반대 방향 입력: 남은 거리를 버린다 (FR-INP-029).
        if amount != 0.0 && remaining != 0.0 && amount.signum() != remaining.signum() {
            axis.target = cur;
            axis.requested -= remaining;
        }
        axis.start = cur;
        axis.target += amount;
        axis.requested += amount;
    }
    s.first |= !s.active;
    s.t0_us = now_us;
    s.last_input_at = Some(input_at_us);
    s.active = s.x.target != s.x.pos || s.y.target != s.y.pos;
    s
}

/// 한 프레임 진행. 내보낼 정수 거리와 새 상태를 돌려준다.
pub fn step(mut s: SmoothState, now_us: u64) -> ((f64, f64), SmoothState) {
    if !s.active {
        return ((0.0, 0.0), s);
    }
    let done = now_us.saturating_sub(s.t0_us) >= s.params.duration_us;
    let (px, py) = if done { (s.x.target, s.y.target) } else { s.current(now_us) };
    let mut out = [0.0; 2];
    for (i, (axis, p)) in [(&mut s.x, px), (&mut s.y, py)].into_iter().enumerate() {
        axis.pos = p;
        // trunc는 단조 함수라 한 보간 안에서 부호가 바뀌지 않는다.
        let mut want = p.trunc();
        let dir = (axis.target - axis.start).signum();
        // 첫 프레임이 1 px에 못 미치면 1 px을 앞당겨 낸다. 느린 설정에서도 첫 움직임이 한 프레임을 넘기지 않는다.
        if s.first && want == axis.emitted && (axis.target - axis.emitted) * dir >= 1.0 {
            want = axis.emitted + dir;
        }
        // 앞당겨 낸 만큼은 위치가 따라올 때까지 기다린다(되돌아가지 않는다).
        if (want - axis.emitted) * dir < 0.0 {
            want = axis.emitted;
        }
        out[i] = want - axis.emitted;
        axis.emitted = want;
    }
    s.first = false;
    if done {
        s.active = false;
        s.x.rebase();
        s.y.rebase();
    }
    ((out[0], out[1]), s)
}

/// 즉시 멈추고 남은 거리를 버린다 (FR-INP-029).
pub fn cancel(mut s: SmoothState, now_us: u64) -> SmoothState {
    let (cx, cy) = s.current(now_us);
    for (axis, cur) in [(&mut s.x, cx), (&mut s.y, cy)] {
        if s.active {
            axis.pos = cur;
        }
        axis.requested -= axis.target - axis.pos;
        axis.target = axis.pos;
        axis.start = axis.pos;
        axis.rebase();
    }
    s.active = false;
    s.last_input_at = None;
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn gain_factor_law() {
        let p = SmoothParams { gain: 3.0, duration_us: 300_000, ..Default::default() };
        assert_eq!(gain_factor(None, &p), 1.0);
        assert_eq!(gain_factor(Some(300_000), &p), 1.0);
        assert_eq!(gain_factor(Some(1_000_000), &p), 1.0);
        assert_eq!(gain_factor(Some(FRAME_US), &p), 3.0);
        assert_eq!(gain_factor(Some(0), &p), 3.0);
        let mid = FRAME_US + (300_000 - FRAME_US) / 2;
        assert!((gain_factor(Some(mid), &p) - 2.0).abs() < 1e-3);
    }

    #[test]
    fn easing_endpoints() {
        for e in [Easing::ExpoOut, Easing::CubicOut, Easing::QuadOut, Easing::Linear] {
            assert_eq!(e.apply(0.0), 0.0);
            assert_eq!(e.apply(1.0), 1.0);
            assert!(e.apply(0.5) >= 0.5);
        }
    }

    /// FR-INP-030: 한 칸 40 px은 정확히 40 px로 끝난다.
    #[test]
    fn single_tick_emits_exact_step() {
        let mut s = add_input(SmoothState::new(SmoothParams::default()), 0.0, 1.0, 0, 0);
        let mut sum = 0.0;
        let mut t = 0;
        while s.active {
            t += FRAME_US;
            let (d, ns) = step(s, t);
            sum += d.1;
            s = ns;
        }
        assert_eq!(sum, 40.0);
        assert!(t <= 300_000 + FRAME_US);
    }

    /// FR-INP-029: 반대 방향 입력은 남은 거리를 버린다.
    #[test]
    fn opposite_input_discards_remaining() {
        let s = add_input(SmoothState::new(SmoothParams::default()), 0.0, 3.0, 0, 0);
        let (_, s) = step(s, FRAME_US);
        let s = add_input(s, 0.0, -1.0, 400_000, FRAME_US * 2);
        assert!(s.y.target < s.y.pos);
        assert!((s.y.target - s.y.pos + 40.0).abs() < 1e-9);
    }

    /// FR-INP-028: 가장 느린 설정에서도 첫 프레임에 움직인다. 합은 그대로다.
    #[test]
    fn fr_inp_028_first_frame_always_moves() {
        let p = SmoothParams { step: 10.0, duration_us: 1_000_000, easing: Easing::Linear, ..Default::default() };
        for frame in [4_166, 6_944, 8_333, 16_667] {
            let (first, mut s) = step(add_input(SmoothState::new(p), 0.0, -1.0, 0, 0), frame);
            assert_eq!(first.1, -1.0, "{frame}");
            let (mut sum, mut t) = (first.1, frame);
            while s.active {
                t += frame;
                let (d, ns) = step(s, t);
                assert!(d.1 <= 0.0);
                sum += d.1;
                s = ns;
            }
            assert_eq!(sum, -10.0);
        }
    }

    /// FR-INP-025, 026: 곡선마다 중간 위치가 다르고, 단계·지속이 거리와 끝나는 시각을 정한다.
    #[test]
    fn fr_inp_025_026_step_duration_and_easing() {
        let half = |easing| {
            let p = SmoothParams { step: 100.0, gain: 1.0, duration_us: 200_000, easing };
            let s = add_input(SmoothState::new(p), 0.0, 1.0, 0, 0);
            let (d, s) = step(s, 100_000);
            assert!(s.active);
            let (rest, s) = step(s, 200_000);
            assert!(!s.active);
            assert_eq!(d.1 + rest.1, 100.0);
            d.1
        };
        let got = [Easing::ExpoOut, Easing::CubicOut, Easing::QuadOut, Easing::Linear].map(half);
        assert_eq!(got, [96.0, 87.0, 75.0, 50.0]);
    }

    #[test]
    fn cancel_stops() {
        let s = add_input(SmoothState::new(SmoothParams::default()), 0.0, 3.0, 0, 0);
        let (_, s) = step(s, FRAME_US);
        let s = cancel(s, FRAME_US * 2);
        assert!(!s.active);
        assert_eq!(step(s, FRAME_US * 3).0, (0.0, 0.0));
        assert_eq!(s.y.remaining(), 0.0);
    }

    fn easing() -> impl Strategy<Value = Easing> {
        prop_oneof![Just(Easing::ExpoOut), Just(Easing::CubicOut), Just(Easing::QuadOut), Just(Easing::Linear)]
    }

    proptest! {
        /// §8.4 성질: 내보낸 합 = 요청한 합, 한 보간 안에서 부호 불변, duration 뒤 남은 거리 0.
        #[test]
        fn interpolation_properties(
            step_px in 10.0f64..200.0,
            gain in 1.0f64..10.0,
            duration_ms in 80u64..1000,
            ease in easing(),
            negative in any::<bool>(),
            inputs in proptest::collection::vec((1u32..5, 0u64..400_000), 1..12),
        ) {
            let p = SmoothParams { step: step_px, gain, duration_us: duration_ms * 1000, easing: ease };
            let sign = if negative { -1.0 } else { 1.0 };
            let mut s = SmoothState::new(p);
            let mut now = 0u64;
            let mut emitted = 0.0;
            let mut requested = 0.0;
            let mut last_input: Option<u64> = None;
            for (ticks, gap) in inputs {
                let at = now + gap;
                // 다음 입력까지 프레임 진행
                while now + FRAME_US <= at {
                    now += FRAME_US;
                    let (d, ns) = super::step(s, now);
                    prop_assert!(d.1 * sign >= 0.0, "부호가 바뀜: {}", d.1);
                    prop_assert_eq!(d.0, 0.0);
                    emitted += d.1;
                    s = ns;
                }
                now = at;
                let factor = gain_factor(last_input.map(|l| at - l), &p);
                requested += sign * ticks as f64 * step_px * factor;
                last_input = Some(at);
                s = add_input(s, 0.0, sign * ticks as f64, at, at);
            }
            let end = now + p.duration_us;
            while now < end {
                now = (now + FRAME_US).min(end);
                let (d, ns) = super::step(s, now);
                prop_assert!(d.1 * sign >= 0.0);
                emitted += d.1;
                s = ns;
            }
            prop_assert!(!s.active);
            prop_assert_eq!(s.y.remaining(), 0.0);
            prop_assert!(s.y.carry().abs() < 1.0);
            prop_assert!((emitted + s.y.carry() - requested).abs() < 1e-6,
                "emitted {} + carry {} != requested {}", emitted, s.y.carry(), requested);
        }
    }
}
