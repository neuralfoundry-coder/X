//! 벽시계. 시험에서는 흐름을 정해 준다.

use chrono::{Datelike, Days, Local, NaiveDateTime, NaiveTime, TimeZone, Timelike};

use crate::catalog::WEEKDAYS;

pub trait Clock: Send + Sync {
    /// 유닉스 초.
    fn unix(&self) -> i64;
    fn local(&self, unix: i64) -> NaiveDateTime;
    /// 지역 시각 → 유닉스 초. 서머타임으로 건너뛴 시각이면 `None`.
    fn at(&self, local: NaiveDateTime) -> Option<i64>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn unix(&self) -> i64 {
        x_core::unix_now()
    }
    fn local(&self, unix: i64) -> NaiveDateTime {
        Local.timestamp_opt(unix, 0).earliest().map(|d| d.naive_local()).unwrap_or_default()
    }
    fn at(&self, local: NaiveDateTime) -> Option<i64> {
        Local.from_local_datetime(&local).earliest().map(|d| d.timestamp())
    }
}

pub fn minutes(c: &dyn Clock) -> u16 {
    let t = c.local(c.unix());
    (t.hour() * 60 + t.minute()) as u16
}

pub fn weekday(c: &dyn Clock) -> &'static str {
    WEEKDAYS[c.local(c.unix()).weekday().num_days_from_monday() as usize]
}

/// 경계(자정부터의 분) 가운데 가장 먼저 오는 시각 (FR-CTX-034).
pub fn next_boundary(c: &dyn Clock, minutes: &[u16]) -> Option<i64> {
    let now = c.unix();
    let today = c.local(now).date();
    (0..3u64)
        .filter_map(|d| today.checked_add_days(Days::new(d)))
        .flat_map(|day| {
            minutes.iter().filter_map(move |m| {
                NaiveTime::from_hms_opt(u32::from(m / 60), u32::from(m % 60), 0).map(|t| day.and_time(t))
            })
        })
        .filter_map(|t| c.at(t))
        .filter(|t| *t > now)
        .min()
}
