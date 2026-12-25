//! 사용 기록: 프리컨시와 학습된 선택 (FR-LAU-025–027, §8.3, §12).
//!
//! - 질의는 64자로 자른다. 인자 부분은 호출 쪽에서 미리 떼어 낸다.
//! - 결정적이다: 같은 기록과 같은 시각이면 같은 값을 낸다.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub const MAX_QUERY_CHARS: usize = 64;
const MAX_STAMPS: usize = 20;
const MAX_LEARNED: usize = 1000;
const MAX_ITEMS: usize = 2000;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Learned {
    pub result: String,
    pub at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    /// 결과 ID → 실행 시각(유닉스 초) 목록.
    pub frecency: BTreeMap<String, Vec<i64>>,
    /// 정규화한 질의 → 마지막으로 고른 결과.
    pub learned: BTreeMap<String, Learned>,
    /// 검색에서 숨긴 결과.
    pub hidden: BTreeSet<String>,
}

/// 학습 키: 정규화 후 64자.
pub fn learn_key(query: &str) -> String {
    x_hangul::normalize(query).chars().take(MAX_QUERY_CHARS).collect()
}

impl Usage {
    pub fn from_json(v: Option<serde_json::Value>) -> Self {
        v.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// 실행 한 건을 기록한다.
    pub fn record(&mut self, query: &str, result: &str, now: i64) {
        let stamps = self.frecency.entry(result.to_string()).or_default();
        stamps.push(now);
        if stamps.len() > MAX_STAMPS {
            let cut = stamps.len() - MAX_STAMPS;
            stamps.drain(..cut);
        }
        let key = learn_key(query);
        if !key.is_empty() {
            self.learned.insert(key, Learned { result: result.to_string(), at: now });
        }
        self.trim();
    }

    fn trim(&mut self) {
        while self.learned.len() > MAX_LEARNED {
            let oldest = self.learned.iter().min_by_key(|(k, l)| (l.at, (*k).clone())).map(|(k, _)| k.clone());
            match oldest {
                Some(k) => self.learned.remove(&k),
                None => break,
            };
        }
        while self.frecency.len() > MAX_ITEMS {
            let oldest = self
                .frecency
                .iter()
                .min_by_key(|(k, v)| (v.last().copied().unwrap_or(0), (*k).clone()))
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => self.frecency.remove(&k),
                None => break,
            };
        }
    }

    /// F = min(1, Σ 0.5^(경과일/반감기) / 10).
    pub fn frecency(&self, result: &str, now: i64, half_life_days: f64) -> f32 {
        let Some(stamps) = self.frecency.get(result) else { return 0.0 };
        let sum: f64 = stamps
            .iter()
            .map(|&t| {
                let age_days = ((now - t).max(0) as f64) / 86_400.0;
                0.5f64.powf(age_days / half_life_days)
            })
            .sum();
        (sum / 10.0).min(1.0) as f32
    }

    /// 학습 가산: 같은 질의면 맨 위(큰 값), 접두·연장 질의면 +0.2 (FR-LAU-025).
    pub fn learned_bonus(&self, query_key: &str, result: &str) -> f32 {
        if query_key.is_empty() {
            return 0.0;
        }
        if let Some(l) = self.learned.get(query_key)
            && l.result == result
        {
            return 10.0;
        }
        let related = self
            .learned
            .iter()
            .any(|(q, l)| l.result == result && (q.starts_with(query_key) || query_key.starts_with(q.as_str())));
        if related { 0.2 } else { 0.0 }
    }

    /// 결과 하나의 기록 지우기 (FR-LAU-027).
    pub fn forget(&mut self, result: &str) {
        self.frecency.remove(result);
        self.learned.retain(|_, l| l.result != result);
    }

    pub fn clear(&mut self) {
        self.frecency.clear();
        self.learned.clear();
    }

    /// 최근 상위 결과 (빈 질의의 "최근", FR-LAU-011).
    pub fn top(&self, now: i64, half_life_days: f64, n: usize) -> Vec<String> {
        let mut v: Vec<(f32, &String)> =
            self.frecency.keys().map(|k| (self.frecency(k, now, half_life_days), k)).collect();
        v.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        v.into_iter().filter(|(f, _)| *f > 0.0).take(n).map(|(_, k)| k.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frecency_decays_with_half_life_fr_lau_026() {
        let mut u = Usage::default();
        let now = 1_000_000_000;
        u.record("a", "x", now);
        assert!((u.frecency("x", now, 14.0) - 0.1).abs() < 1e-6);
        assert!((u.frecency("x", now + 14 * 86_400, 14.0) - 0.05).abs() < 1e-6);
        for _ in 0..30 {
            u.record("a", "y", now);
        }
        assert_eq!(u.frecency("y", now, 14.0), 1.0);
    }

    #[test]
    fn learning_fr_lau_025() {
        let mut u = Usage::default();
        u.record("Chr", "app:chrome", 5);
        assert_eq!(u.learned_bonus("chr", "app:chrome"), 10.0);
        assert_eq!(u.learned_bonus("ch", "app:chrome"), 0.2);
        assert_eq!(u.learned_bonus("chro", "app:chrome"), 0.2);
        assert_eq!(u.learned_bonus("x", "app:chrome"), 0.0);
        let long = "a".repeat(100);
        u.record(&long, "r", 6);
        assert!(u.learned.keys().all(|k| k.chars().count() <= 64));
    }
}
