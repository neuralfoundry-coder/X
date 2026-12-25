//! 센서 이름 대응표 (FR-MON-017). 표에 없는 센서는 원시 이름 그대로 "기타"에 넣는다.

use x_i18n::LocalizedText;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SensorClass {
    Cpu,
    Gpu,
    Battery,
    Storage,
    Other,
}

impl SensorClass {
    pub const NAMED: [SensorClass; 4] =
        [SensorClass::Cpu, SensorClass::Gpu, SensorClass::Battery, SensorClass::Storage];

    pub fn id(self) -> &'static str {
        match self {
            SensorClass::Cpu => "cpu",
            SensorClass::Gpu => "gpu",
            SensorClass::Battery => "battery",
            SensorClass::Storage => "storage",
            SensorClass::Other => "other",
        }
    }
}

/// 원시 이름(소문자)에 들어 있는 글자 → 부류. 위에서부터 먼저 맞는 것.
const TABLE: &[(&str, SensorClass)] = &[
    ("gpu", SensorClass::Gpu),
    ("battery", SensorClass::Battery),
    ("nand", SensorClass::Storage),
    ("ssd", SensorClass::Storage),
    ("nvme", SensorClass::Storage),
    // Apple silicon: 칩 다이 온도. CPU와 GPU가 한 다이에 있다.
    ("pmu tdie", SensorClass::Cpu),
    ("soc mtr", SensorClass::Cpu),
    ("pacc mtr", SensorClass::Cpu),
    ("eacc mtr", SensorClass::Cpu),
    ("cpu", SensorClass::Cpu),
    ("coretemp", SensorClass::Cpu),
    ("k10temp", SensorClass::Cpu),
];

pub fn classify(raw: &str) -> SensorClass {
    let s = raw.to_lowercase();
    TABLE.iter().find(|(p, _)| s.contains(p)).map(|(_, c)| *c).unwrap_or(SensorClass::Other)
}

/// 이름 끝의 번호 (`PMU tdie9` → 9).
fn number(raw: &str) -> Option<u32> {
    let digits = raw.len() - raw.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    raw[raw.len() - digits..].parse().ok()
}

/// 사람이 읽을 이름. 표에 없으면 `None`(원시 이름을 그대로 쓴다).
pub fn label(raw: &str) -> Option<LocalizedText> {
    let c = classify(raw);
    if c == SensorClass::Other {
        return None;
    }
    Some(match number(raw) {
        Some(n) => LocalizedText::new(format!("monitor.sensor.{}_n", c.id())).arg("n", n),
        None => LocalizedText::new(format!("monitor.sensor.{}", c.id())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_mon_017_known_names_are_readable_and_unknown_stay_raw() {
        assert_eq!(classify("PMU tdie9"), SensorClass::Cpu);
        assert_eq!(classify("GPU MTR Temp Sensor1"), SensorClass::Gpu);
        assert_eq!(classify("gas gauge battery"), SensorClass::Battery);
        assert_eq!(classify("NAND CH0 temp"), SensorClass::Storage);
        assert_eq!(classify("PMU tcal"), SensorClass::Other);
        assert_eq!(label("PMU tdie9").unwrap().args, vec![("n".to_string(), "9".to_string())]);
        assert_eq!(label("gas gauge battery").unwrap().key, "monitor.sensor.battery");
        assert_eq!(label("PMU tdev4"), None);
        let c = x_i18n::Catalog::builtin();
        for k in SensorClass::NAMED {
            for l in x_i18n::Lang::ALL {
                assert!(c.has(l, &format!("monitor.sensor.{}", k.id())), "{k:?}");
                assert!(c.has(l, &format!("monitor.sensor.{}_n", k.id())), "{k:?}");
            }
        }
    }
}
