//! GPU·온도·팬·전력 센서의 가짜 상태.

use x_pal::*;

#[derive(Clone, Debug, Default)]
pub struct FakeSensors {
    pub gpu: Option<Vec<GpuSample>>,
    pub thermal: Option<Vec<SensorReading>>,
}

impl FakeSensors {
    /// 기본 그룹(CPU 등)은 `None`: 공통 능력 값을 따른다.
    pub(crate) fn capability(&self, group: SensorGroup) -> Option<Capability> {
        let has = |k| self.thermal.as_ref().is_some_and(|t| t.iter().any(|r| r.kind == k));
        let ok = match group {
            SensorGroup::Gpu => self.gpu.is_some(),
            SensorGroup::Temperature => has(SensorKind::Temperature),
            SensorGroup::Fan => has(SensorKind::Fan),
            SensorGroup::Power => has(SensorKind::Power),
            _ => return None,
        };
        Some(if ok { Capability::available() } else { Capability::unsupported("pal.sensors.unsupported") })
    }
}
