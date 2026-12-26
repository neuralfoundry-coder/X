//! 충전 정책 결정기 (specs/06 §8.4). OS를 부르지 않는 순수 로직만 둔다.

use chrono::{Datelike, Days, Local, TimeZone};
use serde::{Deserialize, Serialize};
use x_pal::BatteryState;

use crate::config::{HeatConfig, Schedule};

/// 관측한 충전 속도가 없을 때 잡는 충전 시간.
pub const DEFAULT_ETA_S: i64 = 3 * 3600;
/// 예상보다 앞서 시작하는 여유.
const LEAD_S: i64 = 15 * 60;
/// 잠들기 전에 미리 적용할 수 있는 거리.
pub const EARLY_S: i64 = 12 * 3600;

/// 유효 상한을 정한 주체 (FR-PWR-046).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Source {
    Heat,
    TopUp,
    Schedule,
    /// 꽂은 채 지정 잔량까지 쓴다 (FR-PWR-061).
    Discharge,
    Rule(String),
    #[default]
    Base,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effective {
    pub limit: u8,
    pub source: Source,
}

#[derive(Clone, Debug, Default)]
pub struct Inputs {
    pub base: u8,
    /// (규칙, 상한, 규칙 우선순위). 적용된 순서다. 우선순위가 높은 것, 같으면 나중 것이 이긴다.
    pub rules: Vec<(String, u8, i32)>,
    pub top_up: bool,
    pub schedule: bool,
    /// 방전 목표 (FR-PWR-061).
    pub discharge: Option<u8>,
    /// 열 보호 중의 가장 낮은 잔량.
    pub heat: Option<f32>,
}

/// 가장 가까운 지원 값. 거리가 같으면 낮은 쪽 (FR-PWR-041).
pub fn snap(v: u8, allowed: &[u8]) -> u8 {
    allowed.iter().copied().min_by_key(|a| (a.abs_diff(v), *a)).unwrap_or(v)
}

/// 넘지 않는 가장 큰 지원 값. 없으면 가장 작은 값.
fn floor_to(v: f32, allowed: &[u8]) -> u8 {
    let under = allowed.iter().copied().filter(|a| f32::from(*a) <= v).max();
    under.or_else(|| allowed.iter().copied().min()).unwrap_or(100)
}

/// 열 보호가 쓸 상한. 배터리를 쉬게 한다: 지금 잔량보다 높지 않으므로 충전하지 않고, 상한이 더 낮아 방전하던 중이면
/// 방전도 멈춘다. 멈출 수 있는 값이 없으면(잔량이 가장 낮은 지원 값보다 낮으면) 가장 낮은 값이다.
fn rest_at(p: f32, limit: u8, allowed: &[u8]) -> u8 {
    let h = floor_to(p, allowed);
    if f32::from(h) > p { h.min(limit) } else { h }
}

/// §8.4의 우선순위. 열 보호가 늘 이긴다.
pub fn decide(i: &Inputs, allowed: &[u8]) -> Effective {
    let (raw, source) = if i.top_up {
        (100, Source::TopUp)
    } else if i.schedule {
        (100, Source::Schedule)
    } else if let Some(v) = i.discharge {
        (v, Source::Discharge)
    } else if let Some((id, v, _)) = i.rules.iter().max_by_key(|r| r.2) {
        (*v, Source::Rule(id.clone()))
    } else {
        (i.base, Source::Base)
    };
    let limit = snap(raw, allowed);
    match i.heat.map(|p| rest_at(p, limit, allowed)) {
        Some(h) if h != limit => Effective { limit: h, source: Source::Heat },
        _ => Effective { limit, source },
    }
}

/// 열 보호의 들어감·나감 (FR-PWR-062). 온도를 모르면 상태를 바꾸지 않는다.
pub fn heat_step(on: bool, temp: Option<f32>, cfg: HeatConfig) -> bool {
    match temp {
        _ if !cfg.enabled => false,
        Some(t) if t >= cfg.pause_above => true,
        // 정확히 여유만큼 식었을 때 풀린다.
        Some(t) if t <= cfg.pause_above - cfg.resume_margin => false,
        _ => on,
    }
}

/// 예약 완충 한 번 (FR-PWR-044).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub start: i64,
    pub target: i64,
    pub end: i64,
    pub early: bool,
}

/// 100%까지 걸릴 시간. 관측값은 1%당 초다.
pub fn eta(percent: Option<f32>, rates: &[f64]) -> i64 {
    match percent {
        Some(p) if !rates.is_empty() => {
            let avg = rates.iter().sum::<f64>() / rates.len() as f64;
            (f64::from((100.0 - p).max(0.0)) * avg) as i64
        }
        _ => DEFAULT_ETA_S,
    }
}

/// 아직 끝나지 않은 예약 중 가장 먼저 시작하는 것. `skip`은 이미 끝낸 예약의 끝 시각이다.
pub fn next_window(list: &[Schedule], now: i64, eta: i64, skip: Option<i64>) -> Option<Window> {
    let today = Local.timestamp_opt(now, 0).single()?.date_naive();
    let mut best: Option<Window> = None;
    for s in list {
        for off in 0..=9u64 {
            // 어제 시작한 예약의 유지 시간이 아직 남았을 수 있다.
            let Some(day) = today.checked_sub_days(Days::new(1)).and_then(|d| d.checked_add_days(Days::new(off)))
            else {
                continue;
            };
            if !s.days.contains(&day.weekday()) {
                continue;
            }
            let Some(t) = Local.from_local_datetime(&day.and_time(s.ready_by)).earliest() else { continue };
            let target = t.timestamp();
            let w =
                Window { start: target - eta - LEAD_S, target, end: target + s.hold_s, early: s.apply_before_sleep };
            if w.end > now && skip != Some(w.end) && best.is_none_or(|b| w.start < b.start) {
                best = Some(w);
            }
        }
    }
    best
}

/// 충전 상태 (FR-PWR-048). `limit`은 OS에 적용된 상한이다.
pub fn status(b: &BatteryState, limit: Option<u8>) -> &'static str {
    match (b.charging, b.on_ac, b.percent) {
        (Some(true), _, _) => "charging",
        (_, Some(false), _) => "discharging",
        (_, Some(true), Some(p)) if p >= 99.5 => "full",
        // OS가 어댑터 대신 배터리를 써서 상한까지 내린다. 1%p쯤 위에서는 쓰지 않고 쉬기도 한다.
        (Some(false), Some(true), Some(p))
            if limit.is_some_and(|l| l < 100 && p >= f32::from(l) + 1.0)
                && b.power_watts.is_none_or(|w| w.abs() > 0.3) =>
        {
            "lowering"
        }
        // OS는 상한에서 조금 내려간 뒤에야 충전을 다시 시작한다.
        (Some(false), Some(true), Some(p)) if limit.is_some_and(|l| l < 100 && p >= f32::from(l) - 6.0) => "holding",
        _ => "unknown",
    }
}

/// 과충전인가 (FR-PWR-051). 여유와 같은 값은 과충전이 아니다.
pub fn overshoots(b: &BatteryState, limit: u8, margin: u8) -> bool {
    b.charging == Some(true) && b.percent.is_some_and(|p| p > f32::from(limit) + f32::from(margin))
}

/// 꽂혀 있는데도 충전하지 않은 채 상한보다 이만큼(%p) 넘게 내려갔다. OS는 보통 몇 %p 안에서 다시 충전한다.
/// 상한이 걸린 채 배터리가 비는 고장을 막는다 (FR-PWR-057).
pub fn starving(b: &BatteryState, limit: u8) -> bool {
    const GAP: f32 = 10.0;
    b.on_ac == Some(true) && b.charging == Some(false) && b.percent.is_some_and(|p| p <= f32::from(limit) - GAP)
}

/// 충전 속도 관측: 잔량이 1%p 이상 오를 때마다 1%당 초를 낸다.
#[derive(Clone, Debug, Default)]
pub struct RateTracker {
    /// (시각, 잔량, 눈금이 바뀐 순간에 잡은 기준인가)
    anchor: Option<(i64, f32, bool)>,
}

impl RateTracker {
    pub fn push(&mut self, ts: i64, b: &BatteryState) -> Option<f64> {
        let Some(p) = b.percent.filter(|_| b.charging == Some(true)) else {
            self.anchor = None;
            return None;
        };
        let Some((t0, p0, exact)) = self.anchor else {
            self.anchor = Some((ts, p, false));
            return None;
        };
        if p < p0 {
            self.anchor = Some((ts, p, false));
        } else if p >= p0 + 1.0 {
            self.anchor = Some((ts, p, true));
            // 눈금 중간에서 시작한 첫 구간과 잠든 시간이 낀 구간은 버린다.
            let r = (ts - t0) as f64 / f64::from(p - p0);
            return (exact && (10.0..=1800.0).contains(&r)).then_some(r);
        }
        None
    }
}

/// 유효 상한까지 남은 충전 시간(분) (FR-PWR-030). 관측 속도가 있으면 그것으로, 없으면 OS 값을 비례해 줄인다.
pub fn minutes_to(b: &BatteryState, limit: Option<u8>, rates: &[f64]) -> Option<u32> {
    let p = b.percent?;
    let limit = f32::from(limit.unwrap_or(100));
    if limit <= p {
        return None;
    }
    if limit < 100.0 && !rates.is_empty() {
        let avg = rates.iter().sum::<f64>() / rates.len() as f64;
        return Some((f64::from(limit - p) * avg / 60.0).ceil() as u32);
    }
    let full = b.time_to_full_min? as f32;
    Some((full * (limit - p) / (100.0 - p)).ceil() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveTime, Weekday};
    use proptest::prelude::*;

    const MAC: [u8; 5] = [80, 85, 90, 95, 100];

    fn battery(percent: f32, charging: bool, on_ac: bool) -> BatteryState {
        BatteryState {
            present: true,
            percent: Some(percent),
            charging: Some(charging),
            on_ac: Some(on_ac),
            ..Default::default()
        }
    }

    #[test]
    fn fr_pwr_046_priority_order() {
        let mut i = Inputs { base: 80, ..Default::default() };
        assert_eq!(decide(&i, &MAC), Effective { limit: 80, source: Source::Base });
        i.rules = vec![("a".into(), 90, 0), ("b".into(), 85, 0)];
        assert_eq!(decide(&i, &MAC).source, Source::Rule("b".into()), "우선순위가 같으면 나중 것");
        i.rules = vec![("a".into(), 90, 5), ("b".into(), 85, 1)];
        assert_eq!(decide(&i, &MAC), Effective { limit: 90, source: Source::Rule("a".into()) });
        i.schedule = true;
        assert_eq!(decide(&i, &MAC).source, Source::Schedule);
        i.top_up = true;
        assert_eq!(decide(&i, &MAC), Effective { limit: 100, source: Source::TopUp });
        i.heat = Some(87.4);
        assert_eq!(decide(&i, &MAC), Effective { limit: 85, source: Source::Heat });
    }

    #[test]
    fn fr_pwr_062_heat_has_hysteresis_and_backend_floor() {
        let c = HeatConfig { enabled: true, pause_above: 40.0, resume_margin: 3.0 };
        assert!(!heat_step(false, Some(39.9), c));
        assert!(heat_step(false, Some(40.0), c));
        assert!(heat_step(true, Some(37.5), c));
        assert!(heat_step(true, None, c), "온도를 모르면 그대로 둔다");
        assert!(!heat_step(true, Some(37.0), c));
        assert!(!heat_step(true, Some(50.0), HeatConfig { enabled: false, ..c }));
        // 80% 미만에서는 백엔드 하한까지만 낮출 수 있다.
        let i = Inputs { base: 90, heat: Some(62.0), ..Default::default() };
        assert_eq!(decide(&i, &MAC).limit, 80);
    }

    #[test]
    fn fr_pwr_044_window_starts_before_target_and_survives_hold() {
        let all = [Weekday::Mon, Weekday::Tue, Weekday::Wed, Weekday::Thu, Weekday::Fri, Weekday::Sat, Weekday::Sun];
        let s = Schedule {
            days: all.to_vec(),
            ready_by: NaiveTime::from_hms_opt(7, 0, 0).unwrap(),
            hold_s: 7200,
            apply_before_sleep: true,
        };
        let now = 1_800_000_000;
        let w = next_window(std::slice::from_ref(&s), now, 3600, None).unwrap();
        assert_eq!((w.target - w.start, w.end - w.target), (3600 + 900, 7200));
        assert_eq!(crate::session::local_hhmm(w.target), "07:00");
        // 유지 시간 안에서도 같은 예약이다.
        assert_eq!(next_window(std::slice::from_ref(&s), w.target + 60, 3600, None).unwrap().target, w.target);
        // 끝낸 예약은 건너뛴다.
        assert!(next_window(std::slice::from_ref(&s), w.target + 60, 3600, Some(w.end)).unwrap().target > w.target);
        assert!(next_window(&[], now, 3600, None).is_none());
        assert_eq!(eta(Some(40.0), &[]), DEFAULT_ETA_S);
        assert_eq!(eta(Some(40.0), &[60.0, 120.0]), 60 * 90);
    }

    #[test]
    fn fr_pwr_048_five_states() {
        assert_eq!(status(&battery(60.0, true, true), Some(80)), "charging");
        assert_eq!(status(&battery(79.0, false, true), Some(80)), "holding");
        let drain = |w| status(&BatteryState { power_watts: Some(w), ..battery(81.0, false, true) }, Some(80));
        assert_eq!((drain(15.0), drain(0.0)), ("lowering", "holding"), "실제로 쓰지 않으면 쓴다고 하지 않는다");
        assert_eq!(status(&battery(79.0, false, false), Some(80)), "discharging");
        assert_eq!(status(&battery(100.0, false, true), Some(100)), "full");
        assert_eq!(status(&battery(40.0, false, true), Some(80)), "unknown");
        assert_eq!(status(&battery(79.0, false, true), None), "unknown");
        assert_eq!(status(&BatteryState::default(), None), "unknown");
    }

    #[test]
    fn fr_pwr_051_margin_is_exclusive() {
        assert!(!overshoots(&battery(83.0, true, true), 80, 3));
        assert!(overshoots(&battery(84.0, true, true), 80, 3));
        assert!(!overshoots(&battery(90.0, false, true), 80, 3));
    }

    #[test]
    fn charge_rate_needs_a_full_step() {
        let mut t = RateTracker::default();
        assert_eq!(t.push(0, &battery(50.0, true, true)), None);
        assert_eq!(t.push(40, &battery(51.0, true, true)), None, "첫 눈금은 중간에서 시작했을 수 있다");
        assert_eq!(t.push(100, &battery(51.0, true, true)), None);
        assert_eq!(t.push(130, &battery(52.0, true, true)), Some(90.0));
        assert_eq!(t.push(9000, &battery(53.0, true, true)), None, "잠든 시간이 낀 값은 버린다");
        t.push(9100, &battery(53.0, false, true));
        assert_eq!(t.push(9190, &battery(54.0, true, true)), None);
    }

    #[test]
    fn fr_pwr_030_time_is_to_the_effective_limit() {
        let mut b = battery(60.0, true, true);
        b.time_to_full_min = Some(80);
        assert_eq!(minutes_to(&b, None, &[]), Some(80));
        assert_eq!(minutes_to(&b, Some(80), &[]), Some(40));
        assert_eq!(minutes_to(&b, Some(80), &[90.0]), Some(30));
        assert_eq!(minutes_to(&battery(85.0, true, true), Some(80), &[90.0]), None);
    }

    fn allowed() -> impl Strategy<Value = Vec<u8>> {
        prop::collection::btree_set(50u8..=100, 1..8).prop_map(|s| s.into_iter().collect())
    }

    proptest! {
        /// 어떤 입력이든 결과는 지원 값이고, 열 보호는 충전을 일으키지 않는다: 상한을 올리더라도 지금 잔량을 넘지 않는다.
        #[test]
        fn fr_pwr_041_result_is_always_supported(
            allowed in allowed(), base in 0u8..=255, rule in prop::option::of(0u8..=255),
            top_up: bool, schedule: bool, discharge in prop::option::of(0u8..=255), heat in prop::option::of(0f32..=100.0),
        ) {
            let i = Inputs {
                base, rules: rule.map(|r| ("r".to_string(), r, 0)).into_iter().collect(), top_up, schedule, discharge,
                heat,
            };
            let e = decide(&i, &allowed);
            prop_assert!(allowed.contains(&e.limit));
            let cool = decide(&Inputs { heat: None, ..i }, &allowed);
            prop_assert!(e.limit <= cool.limit || heat.is_some_and(|p| f32::from(e.limit) <= p));
        }

        #[test]
        fn snap_is_nearest(allowed in allowed(), v in 0u8..=120) {
            let s = snap(v, &allowed);
            prop_assert!(allowed.iter().all(|a| a.abs_diff(v) >= s.abs_diff(v)));
        }

        #[test]
        fn window_is_ordered(now in 1_700_000_000i64..1_900_000_000, eta in 0i64..36_000, h in 0u32..24, hold in 0i64..43_200) {
            let s = Schedule {
                days: vec![Weekday::Wed], ready_by: NaiveTime::from_hms_opt(h, 30, 0).unwrap(), hold_s: hold,
                apply_before_sleep: false,
            };
            let w = next_window(&[s], now, eta, None).unwrap();
            prop_assert!(w.start < w.target && w.target <= w.end && w.end > now && w.target - now <= 9 * 86_400);
        }
    }
}
