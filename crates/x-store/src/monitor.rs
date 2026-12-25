//! 지표 기록 세 계층과 배터리 이력 (specs/05 §8.5, specs/06 §8.7).

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use x_core::metrics::{HealthPoint, Layer, MetricStore, Point, Retention, Sample};

use crate::StateDb;

const SCHEMA: &str = include_str!("../migrations/003_monitor.sql");
const HEALTH_DAYS: i64 = 730;
const RATES: i64 = 30;

fn e(err: rusqlite::Error) -> String {
    err.to_string()
}

fn mark(tx: &Transaction, layer: &str) -> rusqlite::Result<i64> {
    Ok(tx.query_row("SELECT ts FROM monitor_mark WHERE layer = ?1", [layer], |r| r.get(0)).optional()?.unwrap_or(0))
}

/// `src`에서 `step`초 묶음을 만든다. 아직 끝나지 않은 묶음과 미래 시각의 행은 넣지 않는다.
fn aggregate(tx: &Transaction, src: (&str, &str, &str), dst: &str, step: i64, now: i64) -> rusqlite::Result<()> {
    let end = now.div_euclid(step) * step;
    // 시계가 뒤로 갔으면 표식도 따라 물린다.
    let from = mark(tx, dst)?.min(end);
    let (table, avg, max) = src;
    tx.execute(
        &format!(
            "INSERT OR REPLACE INTO {dst} (series, ts, avg, max)
             SELECT series, ts / {step} * {step}, avg({avg}), max({max}) FROM {table}
             WHERE ts >= ?1 AND ts < ?2 GROUP BY series, ts / {step}"
        ),
        params![from, end],
    )?;
    tx.execute("INSERT OR REPLACE INTO monitor_mark (layer, ts) VALUES (?1, ?2)", params![dst, end])?;
    Ok(())
}

fn write(conn: &mut Connection, batch: &[Sample], now: i64, keep: Retention) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    {
        let mut add = tx.prepare_cached("INSERT OR IGNORE INTO monitor_series (name) VALUES (?1)")?;
        let mut id = tx.prepare_cached("SELECT id FROM monitor_series WHERE name = ?1")?;
        let mut put =
            tx.prepare_cached("INSERT OR REPLACE INTO monitor_raw (series, ts, value) VALUES (?1, ?2, ?3)")?;
        let mut ids = std::collections::HashMap::<&str, i64>::new();
        for s in batch.iter().filter(|s| s.value.is_finite()) {
            let sid = match ids.get(s.series.as_str()) {
                Some(i) => *i,
                None => {
                    add.execute([&s.series])?;
                    let i = id.query_row([&s.series], |r| r.get(0))?;
                    ids.insert(&s.series, i);
                    i
                }
            };
            put.execute(params![sid, s.ts, s.value])?;
        }
    }
    if keep.aggregate {
        aggregate(&tx, ("monitor_raw", "value", "value"), "monitor_1m", 60, now)?;
        aggregate(&tx, ("monitor_1m", "avg", "max"), "monitor_15m", 900, now)?;
    }
    for (t, s) in [("monitor_raw", keep.raw_s), ("monitor_1m", keep.minute_s), ("monitor_15m", keep.quarter_s)] {
        tx.execute(&format!("DELETE FROM {t} WHERE ts < ?1"), [now - s])?;
    }
    tx.commit()
}

impl StateDb {
    /// 남아 있는 지표 행 수 (저장 공간 화면).
    pub fn metric_rows(&self) -> u64 {
        let sql = "SELECT (SELECT count(*) FROM monitor_raw) + (SELECT count(*) FROM monitor_1m)
                   + (SELECT count(*) FROM monitor_15m)";
        self.conn.lock().query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap_or(0).max(0) as u64
    }
}

impl MetricStore for StateDb {
    fn write(&self, batch: &[Sample], now: i64, keep: Retention) -> Result<(), String> {
        write(&mut self.conn.lock(), batch, now, keep).map_err(e)
    }

    fn query(&self, series: &str, layer: Layer, from: i64, to: i64) -> Result<Vec<Point>, String> {
        let (table, avg, max) = match layer {
            Layer::Raw => ("monitor_raw", "value", "value"),
            Layer::Minute => ("monitor_1m", "avg", "max"),
            Layer::Quarter => ("monitor_15m", "avg", "max"),
        };
        let conn = self.conn.lock();
        let mut q = conn
            .prepare_cached(&format!(
                "SELECT ts, {avg}, {max} FROM {table}
                 WHERE series = (SELECT id FROM monitor_series WHERE name = ?1) AND ts BETWEEN ?2 AND ?3 ORDER BY ts"
            ))
            .map_err(e)?;
        q.query_map(params![series, from, to], |r| Ok(Point { ts: r.get(0)?, avg: r.get(1)?, max: r.get(2)? }))
            .and_then(Iterator::collect)
            .map_err(e)
    }

    fn series(&self) -> Result<Vec<String>, String> {
        let conn = self.conn.lock();
        let mut q = conn.prepare_cached("SELECT name FROM monitor_series ORDER BY name").map_err(e)?;
        q.query_map([], |r| r.get(0)).and_then(Iterator::collect).map_err(e)
    }

    fn clear(&self) -> Result<(), String> {
        self.conn
            .lock()
            .execute_batch(
                "BEGIN; DELETE FROM monitor_raw; DELETE FROM monitor_1m; DELETE FROM monitor_15m;
                 DELETE FROM monitor_mark; DELETE FROM monitor_series; COMMIT;",
            )
            .map_err(e)
    }

    fn rebuild(&self) -> Result<(), String> {
        let c = self.conn.lock();
        c.execute_batch(
            "DROP TABLE IF EXISTS monitor_raw; DROP TABLE IF EXISTS monitor_1m; DROP TABLE IF EXISTS monitor_15m;
             DROP TABLE IF EXISTS monitor_mark; DROP TABLE IF EXISTS monitor_series;",
        )
        .and_then(|()| c.execute_batch(SCHEMA))
        .map_err(e)
    }

    fn add_health(&self, p: HealthPoint) -> Result<(), String> {
        let c = self.conn.lock();
        c.execute(
            "INSERT OR IGNORE INTO power_battery (kind, key, value, extra) VALUES ('health', ?1, ?2, ?3)",
            params![p.day, p.percent, p.cycles],
        )
        .and_then(|_| c.execute("DELETE FROM power_battery WHERE kind = 'health' AND key < ?1", [p.day - HEALTH_DAYS]))
        .map(|_| ())
        .map_err(e)
    }

    fn health(&self) -> Result<Vec<HealthPoint>, String> {
        let c = self.conn.lock();
        let mut q = c
            .prepare_cached("SELECT key, value, extra FROM power_battery WHERE kind = 'health' ORDER BY key")
            .map_err(e)?;
        q.query_map([], |r| Ok(HealthPoint { day: r.get(0)?, percent: r.get(1)?, cycles: r.get(2)? }))
            .and_then(Iterator::collect)
            .map_err(e)
    }

    fn add_charge_rate(&self, ts: i64, secs_per_percent: f64) -> Result<(), String> {
        let c = self.conn.lock();
        c.execute(
            "INSERT OR REPLACE INTO power_battery (kind, key, value) VALUES ('rate', ?1, ?2)",
            params![ts, secs_per_percent],
        )
        .and_then(|_| {
            c.execute(
                "DELETE FROM power_battery WHERE kind = 'rate' AND key NOT IN
                 (SELECT key FROM power_battery WHERE kind = 'rate' ORDER BY key DESC LIMIT ?1)",
                [RATES],
            )
        })
        .map(|_| ())
        .map_err(e)
    }

    fn charge_rates(&self) -> Result<Vec<f64>, String> {
        let c = self.conn.lock();
        let mut q = c.prepare_cached("SELECT value FROM power_battery WHERE kind = 'rate' ORDER BY key").map_err(e)?;
        q.query_map([], |r| r.get(0)).and_then(Iterator::collect).map_err(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEEP: Retention = Retention { raw_s: 3600, minute_s: 86_400, quarter_s: 30 * 86_400, aggregate: true };

    fn s(series: &str, ts: i64, value: f64) -> Sample {
        Sample { series: series.into(), ts, value }
    }

    fn count(db: &StateDb, t: &str) -> i64 {
        db.conn.lock().query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0)).unwrap()
    }

    /// 30일치(10초 간격)를 묶음으로 넣는다. 계층별 행 수가 보존 규칙과 맞고, 1초짜리 봉우리가 남는다.
    #[test]
    fn fr_mon_050_051_layers_keep_their_windows_and_peaks() {
        let db = StateDb::open_in_memory().unwrap();
        let start = 1_800_000_000 / 900 * 900;
        let end = start + 30 * 86_400;
        let peak = end - 20 * 86_400 + 7;
        let mut now = start;
        while now < end {
            let mut b: Vec<_> = (0..90).map(|i| s("cpu.total", now + i * 10, 10.0)).collect();
            if (now..now + 900).contains(&peak) {
                b.push(s("cpu.total", peak, 100.0));
            }
            now += 900;
            db.write(&b, now, KEEP).unwrap();
        }
        assert_eq!(count(&db, "monitor_raw"), 360);
        assert_eq!(count(&db, "monitor_1m"), 1440);
        assert_eq!(count(&db, "monitor_15m"), 2880);
        let q = db.query("cpu.total", Layer::Quarter, start, end).unwrap();
        let top = q.iter().find(|p| p.max == 100.0).expect("봉우리가 최댓값에 남는다");
        assert!(top.avg < 12.0);
        assert_eq!(q.iter().filter(|p| p.max > 10.0).count(), 1);
        assert!(q.windows(2).all(|w| w[1].ts - w[0].ts == 900));
    }

    /// Free는 원본만 쌓는다.
    #[test]
    fn fr_mon_052_free_keeps_raw_only() {
        let db = StateDb::open_in_memory().unwrap();
        let free = Retention { aggregate: false, ..KEEP };
        for m in 0..120 {
            db.write(&[s("cpu.total", m * 60, 1.0)], m * 60 + 59, free).unwrap();
        }
        assert_eq!((count(&db, "monitor_1m"), count(&db, "monitor_15m")), (0, 0));
        assert_eq!(count(&db, "monitor_raw"), 60);
    }

    #[test]
    fn gaps_future_rows_and_non_finite_values() {
        let db = StateDb::open_in_memory().unwrap();
        let t = 90_000;
        db.write(&[s("a", t, 1.0), s("a", t + 10_000, 99.0), s("a", t + 1, f64::NAN)], t + 60, KEEP).unwrap();
        let q = db.query("a", Layer::Minute, 0, t + 20_000).unwrap();
        assert_eq!(q, vec![Point { ts: t, avg: 1.0, max: 1.0 }], "미래 시각과 값 없음은 집계하지 않는다");
        assert!(db.query("없는 계열", Layer::Raw, 0, t).unwrap().is_empty());
    }

    #[test]
    fn fr_mon_057_clear_and_rebuild() {
        let db = StateDb::open_in_memory().unwrap();
        db.write(&[s("a", 1_000, 1.0)], 1_100, KEEP).unwrap();
        db.add_health(HealthPoint { day: 1, percent: 90.0, cycles: Some(3) }).unwrap();
        assert_eq!(db.series().unwrap(), vec!["a"]);
        db.clear().unwrap();
        assert!(db.series().unwrap().is_empty());
        assert_eq!(count(&db, "monitor_raw") + count(&db, "monitor_1m"), 0);
        assert_eq!(db.health().unwrap().len(), 1, "배터리 이력은 남는다");
        db.conn.lock().execute_batch("DROP TABLE monitor_raw").unwrap();
        assert!(db.write(&[s("a", 1_000, 1.0)], 1_100, KEEP).is_err());
        db.rebuild().unwrap();
        db.write(&[s("a", 1_000, 1.0)], 1_100, KEEP).unwrap();
    }

    #[test]
    fn fr_pwr_035_health_is_daily_and_kept_two_years() {
        let db = StateDb::open_in_memory().unwrap();
        for day in 0..800 {
            db.add_health(HealthPoint { day, percent: 100.0 - day as f64 / 100.0, cycles: None }).unwrap();
            db.add_health(HealthPoint { day, percent: 1.0, cycles: None }).unwrap();
        }
        let h = db.health().unwrap();
        assert_eq!(h.len(), 731);
        assert!(h.iter().all(|p| p.percent > 90.0), "그날 첫 값을 지킨다");
        for i in 0..40 {
            db.add_charge_rate(i, i as f64).unwrap();
        }
        let r = db.charge_rates().unwrap();
        assert_eq!((r.len(), r[0]), (30, 10.0));
    }

    /// 계열 60개, 30일의 크기가 예산(30 MB) 안이다. 15분·1분 계층은 꽉 채우고 원본은 1시간을 채운다.
    #[test]
    fn size_budget_for_sixty_series() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let db = StateDb::open(&path).unwrap();
        {
            let mut c = db.conn.lock();
            let tx = c.transaction().unwrap();
            for sid in 0..60i64 {
                for (t, n, step) in [("monitor_1m", 1440i64, 60i64), ("monitor_15m", 2880, 900)] {
                    let mut q = tx.prepare_cached(&format!("INSERT INTO {t} VALUES (?1, ?2, ?3, ?4)")).unwrap();
                    for i in 0..n {
                        q.execute(params![sid, 1_800_000_000 + i * step, 12.345 + i as f64, 99.1]).unwrap();
                    }
                }
                let mut q = tx.prepare_cached("INSERT INTO monitor_raw VALUES (?1, ?2, ?3)").unwrap();
                for i in 0..3600i64 {
                    q.execute(params![sid, 1_800_000_000 + i, 12.345 + i as f64]).unwrap();
                }
            }
            tx.commit().unwrap();
            c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        }
        let len = std::fs::metadata(&path).unwrap().len();
        assert!(len < 30 * 1024 * 1024, "{len}");
    }
}
