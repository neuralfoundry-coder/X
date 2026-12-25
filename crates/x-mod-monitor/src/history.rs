//! 지표 기록 (specs/05 §4.5, §8.5): 메모리 링 버퍼, 60초 묶음 쓰기, 그래프 자료, 내보내기.
//!
//! 이미 읽은 값만 받아 적는다. 기록 때문에 샘플링이 늘지 않고 따로 타이머도 없다 (FR-MON-054).

use std::collections::{BTreeMap, VecDeque};

use serde::Serialize;
use x_core::metrics::{Layer, Point, Retention, Sample};
use x_viewmodel::sheet::ChartSeriesVm;

/// 계열당 원본 점 수.
const RING: usize = 3600;
pub const FLUSH_S: i64 = 60;
const HOUR: i64 = 3600;
const DAY: i64 = 86_400;

/// 그래프 범위 (FR-MON-043).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum Range {
    #[default]
    Min5,
    Hour1,
    Day1,
    Day30,
}

impl Range {
    pub const ALL: [Range; 4] = [Range::Min5, Range::Hour1, Range::Day1, Range::Day30];

    pub fn id(self) -> &'static str {
        match self {
            Range::Min5 => "5m",
            Range::Hour1 => "1h",
            Range::Day1 => "24h",
            Range::Day30 => "30d",
        }
    }
    pub fn parse(s: &str) -> Option<Range> {
        Range::ALL.into_iter().find(|r| r.id() == s)
    }
    pub fn seconds(self) -> i64 {
        match self {
            Range::Min5 => 300,
            Range::Hour1 => HOUR,
            Range::Day1 => DAY,
            Range::Day30 => 30 * DAY,
        }
    }
    /// 1시간을 넘으면 Pro다.
    pub fn pro(self) -> bool {
        self.seconds() > HOUR
    }
    pub fn layer(self) -> Layer {
        match self {
            Range::Min5 | Range::Hour1 => Layer::Raw,
            Range::Day1 => Layer::Minute,
            Range::Day30 => Layer::Quarter,
        }
    }
    /// 이보다 벌어지면 표본이 없던 구간으로 보고 선을 끊는다. 원본은 가장 느린 주기(배터리 5배수)를 넘긴 값이다.
    fn gap(self) -> i64 {
        match self.layer() {
            Layer::Raw => 90,
            l => l.step() * 5 / 2,
        }
    }
}

/// 보존 규칙 (FR-MON-050, 052, 057).
pub fn retention(limit_s: i64, pro: bool) -> Retention {
    Retention { raw_s: limit_s.min(HOUR), minute_s: limit_s.min(DAY), quarter_s: limit_s.min(30 * DAY), aggregate: pro }
}

#[derive(Debug, Default)]
pub struct History {
    rings: BTreeMap<String, VecDeque<(i64, f32)>>,
    pending: Vec<Sample>,
    last_flush: Option<i64>,
    /// 쓰기에 실패해 디스크 기록을 멈췄다.
    pub failed: bool,
}

impl History {
    /// `persist`가 거짓이면(기록 끔) 메모리에만 남겨 그래프를 그린다.
    pub fn record(&mut self, ts: i64, values: Vec<(String, f64)>, persist: bool) {
        for (name, v) in values.into_iter().filter(|(_, v)| v.is_finite()) {
            let r = self.rings.entry(name.clone()).or_default();
            if r.back().is_some_and(|(t, _)| *t >= ts) {
                continue;
            }
            while r.len() >= RING || r.front().is_some_and(|(t, _)| *t < ts - HOUR) {
                r.pop_front();
            }
            r.push_back((ts, v as f32));
            if persist && !self.failed {
                self.pending.push(Sample { series: name, ts, value: v });
            }
        }
        self.last_flush.get_or_insert(ts);
    }

    /// 60초가 지났거나 `force`면 쓸 묶음을 꺼낸다 (FR-MON-056).
    pub fn take(&mut self, now: i64, force: bool) -> Option<Vec<Sample>> {
        let due = self.last_flush.is_some_and(|t| now - t >= FLUSH_S);
        if self.pending.is_empty() || !(due || force) {
            return None;
        }
        self.last_flush = Some(now);
        Some(std::mem::take(&mut self.pending))
    }

    pub fn clear(&mut self) {
        self.rings.clear();
        self.pending.clear();
        self.failed = false;
    }

    /// 메모리에 있는 점.
    pub fn points(&self, series: &str, from: i64) -> Vec<Point> {
        self.rings
            .get(series)
            .into_iter()
            .flatten()
            .filter(|(t, _)| *t >= from)
            .map(|(t, v)| Point { ts: *t, avg: f64::from(*v), max: f64::from(*v) })
            .collect()
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.rings.keys().map(String::as_str)
    }
}

/// 저장된 점과 메모리의 점을 잇는다. 겹치는 구간은 메모리를 쓴다.
pub fn merge(stored: Vec<Point>, memory: Vec<Point>) -> Vec<Point> {
    let cut = memory.first().map(|p| p.ts).unwrap_or(i64::MAX);
    stored.into_iter().filter(|p| p.ts < cut).chain(memory).collect()
}

/// 그래프에 그릴 최대 칸 수.
const BUCKETS: i64 = 240;

/// 칸마다 평균과 최댓값으로 줄인다. 봉우리가 사라지지 않는다 (FR-MON-051).
pub fn downsample(points: &[Point], from: i64, to: i64) -> Vec<Point> {
    let width = ((to - from) / BUCKETS).max(1);
    let mut out: Vec<(i64, f64, f64, u32, i64)> = Vec::new();
    for p in points.iter().filter(|p| p.ts >= from && p.ts <= to) {
        let b = (p.ts - from) / width;
        match out.last_mut() {
            Some(l) if l.0 == b => {
                l.1 += p.avg;
                l.2 = l.2.max(p.max);
                l.3 += 1;
                l.4 = p.ts;
            }
            _ => out.push((b, p.avg, p.max, 1, p.ts)),
        }
    }
    out.into_iter().map(|(_, sum, max, n, ts)| Point { ts, avg: sum / f64::from(n), max }).collect()
}

/// 0–1로 정규화한 선분들. 표본이 없던 구간에서 끊는다.
pub fn segments(points: &[Point], range: Range, to: i64, top: f64, max: bool) -> Vec<Vec<(f32, f32)>> {
    let span = range.seconds();
    let from = to - span;
    let mut out: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut last: Option<i64> = None;
    for p in points {
        let x = ((p.ts - from) as f64 / span as f64).clamp(0.0, 1.0) as f32;
        let v = if max { p.max } else { p.avg };
        let y = if top > 0.0 { (v / top).clamp(0.0, 1.0) as f32 } else { 0.0 };
        match out.last_mut() {
            Some(s) if last.is_some_and(|t| p.ts - t <= range.gap().max(span / BUCKETS * 3)) => s.push((x, y)),
            _ => out.push(vec![(x, y)]),
        }
        last = Some(p.ts);
    }
    out
}

/// 계열들을 그래프 선으로. `fixed`가 없으면 가장 큰 값에 맞춘다. (선들, 위쪽 눈금 값)
pub fn lines(data: &[(String, Vec<Point>)], range: Range, to: i64, fixed: Option<f64>) -> (Vec<ChartSeriesVm>, f64) {
    let from = to - range.seconds();
    let data: Vec<(&String, Vec<Point>)> = data.iter().map(|(l, p)| (l, downsample(p, from, to))).collect();
    let peak = data.iter().flat_map(|(_, p)| p).map(|p| p.max).fold(0.0, f64::max);
    let top = fixed.unwrap_or(peak * 1.1);
    let mut out = Vec::new();
    for (i, (label, p)) in data.iter().enumerate() {
        let color = (i % 4 + 1) as u8;
        out.push(ChartSeriesVm {
            label: (*label).clone(),
            color,
            faint: false,
            segments: segments(p, range, to, top, false),
        });
        if p.iter().any(|p| p.max > p.avg) {
            let segments = segments(p, range, to, top, true);
            out.push(ChartSeriesVm { label: String::new(), color, faint: true, segments });
        }
    }
    (out, top)
}

/// 내보내기 (FR-MON-055). 호스트 이름 등 기기 정보는 넣지 않는다.
pub fn export(data: &[(String, Vec<Point>)], csv: bool) -> String {
    if csv {
        let mut s = String::from("time,series,average,maximum\n");
        for (name, points) in data {
            let name = if name.contains([',', '"', '\n']) {
                format!("\"{}\"", name.replace('"', "\"\""))
            } else {
                name.clone()
            };
            for p in points {
                s.push_str(&format!("{},{name},{},{}\n", iso(p.ts), p.avg, p.max));
            }
        }
        return s;
    }
    let series: Vec<_> = data
        .iter()
        .map(|(n, p)| {
            let points: Vec<_> = p.iter().map(|p| serde_json::json!([iso(p.ts), p.avg, p.max])).collect();
            serde_json::json!({ "name": n, "points": points })
        })
        .collect();
    serde_json::json!({ "columns": ["time", "average", "maximum"], "series": series }).to_string()
}

/// 유닉스 초 → `2026-12-26T01:02:03Z`.
pub fn iso(ts: i64) -> String {
    let (days, s) = (ts.div_euclid(DAY), ts.rem_euclid(DAY));
    // 날 수 → 연월일 (그레고리력, 400년 주기 계산).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn p(ts: i64, v: f64) -> Point {
        Point { ts, avg: v, max: v }
    }

    #[test]
    fn fr_mon_056_batches_once_a_minute() {
        let mut h = History::default();
        for t in 0..60 {
            h.record(t, vec![("cpu.total".into(), 1.0)], true);
            assert!(h.take(t, false).is_none());
        }
        assert_eq!(h.take(60, false).unwrap().len(), 60);
        h.record(61, vec![("cpu.total".into(), 1.0)], true);
        assert!(h.take(62, false).is_none());
        assert_eq!(h.take(62, true).unwrap().len(), 1, "종료할 때는 바로 내린다");
    }

    #[test]
    fn ring_is_one_hour_and_history_off_keeps_memory_only() {
        let mut h = History::default();
        for t in 0..5000 {
            h.record(t, vec![("a".into(), t as f64), ("nan".into(), f64::NAN)], false);
        }
        assert_eq!(h.points("a", 0).len(), 3600);
        assert!(h.points("nan", 0).is_empty());
        assert!(h.take(9999, true).is_none());
    }

    #[test]
    fn retention_follows_tier_and_setting() {
        assert_eq!(
            retention(30 * DAY, false),
            Retention { raw_s: 3600, minute_s: DAY, quarter_s: 30 * DAY, aggregate: false }
        );
        assert_eq!(retention(7200, true), Retention { raw_s: 3600, minute_s: 7200, quarter_s: 7200, aggregate: true });
    }

    /// 1초짜리 봉우리가 30일 그래프에 남고, 잠든 구간은 끊긴다.
    #[test]
    fn fr_mon_051_peaks_survive_and_gaps_break_the_line() {
        let to = 30 * DAY;
        let mut pts: Vec<Point> = (0..2880).map(|i| p(i * 900, 10.0)).collect();
        pts[1000].max = 100.0;
        pts.drain(2000..2200);
        let (l, top) = lines(&[("cpu".into(), pts)], Range::Day30, to, Some(100.0));
        assert_eq!((l.len(), top), (2, 100.0));
        assert_eq!(l[0].segments.len(), 2);
        assert!(l[1].faint && l[1].segments.iter().flatten().any(|(_, y)| *y == 1.0));
    }

    #[test]
    fn merge_prefers_memory() {
        let m = merge(vec![p(1, 1.0), p(5, 1.0)], vec![p(5, 2.0), p(6, 2.0)]);
        assert_eq!(m.iter().map(|p| (p.ts, p.avg)).collect::<Vec<_>>(), vec![(1, 1.0), (5, 2.0), (6, 2.0)]);
    }

    #[test]
    fn fr_mon_055_export_formats() {
        let d = vec![("disk.used.A,B".to_string(), vec![p(1_798_246_923, 1.5)])];
        assert_eq!(export(&d, true), "time,series,average,maximum\n2026-12-26T01:02:03Z,\"disk.used.A,B\",1.5,1.5\n");
        let j: serde_json::Value = serde_json::from_str(&export(&d, false)).unwrap();
        assert_eq!(j["series"][0]["points"][0][0], "2026-12-26T01:02:03Z");
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(951_782_400), "2000-02-29T00:00:00Z");
    }

    proptest! {
        #[test]
        fn chart_stays_in_bounds(vals in prop::collection::vec((0i64..4000, 0.0f64..1e12), 0..500)) {
            let mut pts: Vec<Point> = vals.into_iter().map(|(t, v)| p(t, v)).collect();
            pts.sort_by_key(|p| p.ts);
            let (l, _) = lines(&[("a".into(), pts)], Range::Hour1, 4000, None);
            for s in l.iter().flat_map(|l| &l.segments) {
                prop_assert!(!s.is_empty());
                prop_assert!(s.iter().all(|(x, y)| (0.0..=1.0).contains(x) && (0.0..=1.0).contains(y)));
                prop_assert!(s.windows(2).all(|w| w[0].0 <= w[1].0));
            }
        }
    }
}
