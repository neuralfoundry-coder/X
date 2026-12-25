//! 지표 기록과 배터리 이력 저장 인터페이스 (specs/05 §8.5, specs/06 §8.7). 구현은 `x-store`(SQLite).

use serde::Serialize;

/// 저장할 표본 하나. 시각은 UTC 유닉스 초다.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub series: String,
    pub ts: i64,
    pub value: f64,
}

/// 기록 계층 (FR-MON-050).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum Layer {
    Raw,
    Minute,
    Quarter,
}

impl Layer {
    /// 한 점이 덮는 시간(초).
    pub fn step(self) -> i64 {
        match self {
            Layer::Raw => 1,
            Layer::Minute => 60,
            Layer::Quarter => 900,
        }
    }
}

/// 한 점. 원본 계층은 `avg == max`다 (FR-MON-051).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Point {
    pub ts: i64,
    pub avg: f64,
    pub max: f64,
}

/// 계층별 보존 기간(초)과 집계 여부.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retention {
    pub raw_s: i64,
    pub minute_s: i64,
    pub quarter_s: i64,
    /// 1분·15분 계층을 쌓는가 (Pro, FR-MON-053).
    pub aggregate: bool,
}

/// 배터리 건강 기록 하루치 (FR-PWR-035).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct HealthPoint {
    /// 1970-01-01부터의 날 수(UTC).
    pub day: i64,
    pub percent: f64,
    pub cycles: Option<u32>,
}

/// 블로킹 호출이다. 비동기 문맥에서는 블로킹 풀에서 부른다.
pub trait MetricStore: Send + Sync {
    /// 표본을 쓰고, 집계하고, 만료된 행을 지운다. 전체가 한 트랜잭션이다 (FR-MON-056).
    fn write(&self, batch: &[Sample], now: i64, keep: Retention) -> Result<(), String>;
    /// `[from, to]` 구간을 시각 순서로.
    fn query(&self, series: &str, layer: Layer, from: i64, to: i64) -> Result<Vec<Point>, String>;
    fn series(&self) -> Result<Vec<String>, String>;
    /// 지표 기록을 모두 지운다. 배터리 이력은 남는다.
    fn clear(&self) -> Result<(), String>;
    /// 기록 테이블이 손상됐을 때 새로 만든다.
    fn rebuild(&self) -> Result<(), String>;

    /// 하루 한 줄. 같은 날이 이미 있으면 바꾸지 않는다. 2년이 지난 줄은 지운다.
    fn add_health(&self, p: HealthPoint) -> Result<(), String>;
    fn health(&self) -> Result<Vec<HealthPoint>, String>;
    /// 관측한 충전 속도(1%당 초). 최근 30회만 남긴다.
    fn add_charge_rate(&self, ts: i64, secs_per_percent: f64) -> Result<(), String>;
    fn charge_rates(&self) -> Result<Vec<f64>, String>;
}
