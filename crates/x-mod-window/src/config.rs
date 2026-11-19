//! `[window]` 설정 (specs/02 §6).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Deserialize;

use crate::geom::{Gaps, parse_fraction};

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawConfig {
    gap: Option<i64>,
    gap_outer: Option<i64>,
    ignore: Vec<String>,
    snap: RawSnap,
    quirk: BTreeMap<String, RawQuirk>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawSnap {
    cycle: Option<Vec<String>>,
    almost_maximize: Option<toml::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawQuirk {
    flags: Vec<String>,
}

/// 보정 표 한 줄 (§8.5). `size-twice`는 실행기가 항상 하는 한 번 재시도와 같다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quirk {
    pub no_resize: bool,
    pub settle_ms: u64,
}

/// 해석한 설정.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowConfig {
    pub gaps: Gaps,
    /// 설정 파일의 제외 목록.
    pub ignore: BTreeSet<String>,
    /// 순환 크기 (분자, 분모). 비어 있으면 순환하지 않는다.
    pub cycle: Vec<(u8, u8)>,
    /// 거의 최대화 비율 (0.5–0.99).
    pub almost_maximize: f32,
    pub quirks: HashMap<String, Quirk>,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            gaps: Gaps::default(),
            ignore: BTreeSet::new(),
            cycle: vec![(1, 2), (2, 3), (1, 3)],
            almost_maximize: 0.9,
            quirks: HashMap::new(),
        }
    }
}

fn parse_ratio(v: &toml::Value) -> Option<f32> {
    let pct = match v {
        toml::Value::String(s) => s.trim().trim_end_matches('%').trim().parse::<f64>().ok()?,
        toml::Value::Integer(i) => *i as f64,
        toml::Value::Float(f) if *f <= 1.0 => *f * 100.0,
        toml::Value::Float(f) => *f,
        _ => return None,
    };
    Some((pct.clamp(50.0, 99.0) / 100.0) as f32)
}

impl WindowConfig {
    /// 잘못된 값은 기본값이나 허용 범위로 맞춘다. 설정 검증은 설정 계층이 먼저 한다.
    pub fn from_toml(v: &toml::Value) -> Self {
        let raw: RawConfig = v.clone().try_into().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "window 설정을 읽지 못해 기본값을 쓴다");
            RawConfig::default()
        });
        let d = Self::default();
        let inner = raw.gap.unwrap_or(0).clamp(0, 64) as i32;
        let outer = raw
            .gap_outer
            .map(|g| g.clamp(0, 64) as i32)
            .unwrap_or(inner);
        let cycle = match raw.snap.cycle {
            None => d.cycle,
            Some(list) => list
                .iter()
                .filter_map(|s| parse_fraction(s))
                .take(5)
                .collect(),
        };
        let almost_maximize = raw
            .snap
            .almost_maximize
            .as_ref()
            .and_then(parse_ratio)
            .unwrap_or(d.almost_maximize);
        let quirks = raw
            .quirk
            .into_iter()
            .map(|(app, q)| {
                let mut out = Quirk::default();
                for f in &q.flags {
                    if f == "no-resize" {
                        out.no_resize = true;
                    } else if let Some(ms) = f.strip_prefix("settle-ms=") {
                        out.settle_ms = ms.parse::<u64>().unwrap_or(0).min(2000);
                    }
                }
                (app, out)
            })
            .collect();
        Self {
            gaps: Gaps { inner, outer },
            ignore: raw.ignore.into_iter().collect(),
            cycle,
            almost_maximize,
            quirks,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_parsing() {
        let c = WindowConfig::from_toml(&toml::Value::Table(Default::default()));
        assert_eq!(c, WindowConfig::default());
        let v: toml::Value = toml::from_str(
            r#"
            gap = 8
            ignore = ["com.example.game"]
            [snap]
            cycle = ["1/2", "3/4", "9/10"]
            almost_maximize = "80%"
            [quirk."com.example.term"]
            flags = ["size-twice", "no-resize", "settle-ms=50"]
            "#,
        )
        .unwrap();
        let c = WindowConfig::from_toml(&v);
        assert_eq!(c.gaps, Gaps { inner: 8, outer: 8 });
        assert_eq!(c.cycle, vec![(1, 2), (3, 4)]);
        assert!((c.almost_maximize - 0.8).abs() < 1e-6);
        assert!(c.ignore.contains("com.example.game"));
        assert_eq!(
            c.quirks["com.example.term"],
            Quirk {
                no_resize: true,
                settle_ms: 50
            }
        );
    }
}
