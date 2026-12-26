//! `[power]` 설정 (specs/06 §6).

use chrono::{NaiveTime, Weekday};
use serde::Deserialize;
use x_core::args::parse_duration;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Raw {
    awake: RawAwake,
    battery: RawBattery,
    charge: RawCharge,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawBattery {
    menubar_item: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawAwake {
    default_duration: Option<String>,
    presets: Option<Vec<String>>,
    allow_display_sleep: Option<bool>,
    prevent_screensaver: Option<bool>,
    end_below_battery: Option<i64>,
    end_on_battery: Option<bool>,
    end_on_lid_close: Option<bool>,
    closed_lid_allowed: Option<bool>,
    closed_lid_on_battery: Option<bool>,
    show_remaining: Option<bool>,
    keep_active: Option<bool>,
    keep_active_interval: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawCharge {
    enabled: Option<bool>,
    limit: Option<i64>,
    allow_below_80: Option<bool>,
    top_up_timeout: Option<String>,
    overshoot_margin: Option<i64>,
    warn_conflicts: Option<bool>,
    heat: RawHeat,
    schedule: Vec<toml::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawHeat {
    enabled: Option<bool>,
    pause_above: Option<f64>,
    resume_margin: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct RawSchedule {
    days: Vec<String>,
    ready_by: String,
    hold: Option<String>,
    apply_before_sleep: Option<bool>,
}

/// 잠자기 방지 설정 (`[power.awake]`).
#[derive(Clone, Debug, PartialEq)]
pub struct AwakeConfig {
    /// 토글이 시작하는 세션의 기간(초). 0 = 무기한.
    pub default_duration_s: i64,
    /// 빠른 선택 목록(초) (FR-PWR-015).
    pub presets_s: Vec<i64>,
    pub allow_display_sleep: bool,
    pub prevent_screensaver: bool,
    /// 배터리 하한 (%). 0 = 끔 (FR-PWR-006).
    pub end_below_battery: u8,
    pub end_on_battery: bool,
    pub end_on_lid_close: bool,
    pub closed_lid_allowed: bool,
    pub closed_lid_on_battery: bool,
    pub show_remaining: bool,
    /// 세션 동안 포인터를 1픽셀 움직였다 되돌린다 (FR-PWR-019).
    pub keep_active: bool,
    pub keep_active_s: u64,
}

impl Default for AwakeConfig {
    fn default() -> Self {
        Self {
            default_duration_s: 0,
            presets_s: vec![15 * 60, 30 * 60, 3600, 2 * 3600, 5 * 3600],
            allow_display_sleep: false,
            prevent_screensaver: true,
            end_below_battery: 20,
            end_on_battery: false,
            end_on_lid_close: true,
            closed_lid_allowed: false,
            closed_lid_on_battery: false,
            show_remaining: false,
            keep_active: false,
            keep_active_s: 60,
        }
    }
}

/// 충전 설정 (`[power.charge]`).
#[derive(Clone, Debug, PartialEq)]
pub struct ChargeConfig {
    /// 꺼져 있으면 읽기만 하고 쓰지 않는다 (FR-PWR-040).
    pub enabled: bool,
    pub limit: u8,
    pub allow_below_80: bool,
    pub top_up_timeout_s: i64,
    /// 과충전으로 볼 여유(%p) (FR-PWR-051).
    pub overshoot_margin: u8,
    pub warn_conflicts: bool,
    pub heat: HeatConfig,
    pub schedule: Vec<Schedule>,
}

/// 열 보호 (FR-PWR-062).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeatConfig {
    pub enabled: bool,
    pub pause_above: f32,
    pub resume_margin: f32,
}

/// 예약 완충 한 줄 (FR-PWR-044).
#[derive(Clone, Debug, PartialEq)]
pub struct Schedule {
    pub days: Vec<Weekday>,
    pub ready_by: NaiveTime,
    pub hold_s: i64,
    pub apply_before_sleep: bool,
}

impl Schedule {
    fn parse(v: toml::Value) -> Option<Self> {
        let r: RawSchedule = v.try_into().ok()?;
        let days = r.days.iter().map(|d| d.parse().ok()).collect::<Option<Vec<Weekday>>>()?;
        Some(Self {
            days: (!days.is_empty()).then_some(days)?,
            ready_by: NaiveTime::parse_from_str(&r.ready_by, "%H:%M").ok()?,
            hold_s: match r.hold.as_deref() {
                Some(h) => parse_duration(h)?.clamp(0, 12 * 3600),
                None => 2 * 3600,
            },
            apply_before_sleep: r.apply_before_sleep.unwrap_or(true),
        })
    }
}

impl Default for ChargeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            limit: 80,
            allow_below_80: false,
            top_up_timeout_s: 12 * 3600,
            overshoot_margin: 3,
            warn_conflicts: true,
            heat: HeatConfig { enabled: true, pause_above: 40.0, resume_margin: 3.0 },
            schedule: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PowerConfig {
    /// 메뉴바에 배터리를 늘 보인다 (FR-PWR-082).
    pub menubar_item: bool,
    pub awake: AwakeConfig,
    pub charge: ChargeConfig,
}

impl PowerConfig {
    pub fn from_toml(v: &toml::Value) -> Self {
        let raw: Raw = v.clone().try_into().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "power 설정을 읽지 못해 기본값을 쓴다");
            Raw::default()
        });
        let d = AwakeConfig::default();
        let a = raw.awake;
        let awake = AwakeConfig {
            default_duration_s: a
                .default_duration
                .as_deref()
                .and_then(parse_duration)
                .map(|s| s.max(0))
                .unwrap_or(d.default_duration_s),
            presets_s: a
                .presets
                .map(|p| p.iter().filter_map(|s| parse_duration(s)).filter(|s| *s > 0).collect())
                .unwrap_or(d.presets_s),
            allow_display_sleep: a.allow_display_sleep.unwrap_or(d.allow_display_sleep),
            prevent_screensaver: a.prevent_screensaver.unwrap_or(d.prevent_screensaver),
            end_below_battery: a.end_below_battery.map(|v| v.clamp(0, 100) as u8).unwrap_or(d.end_below_battery),
            end_on_battery: a.end_on_battery.unwrap_or(d.end_on_battery),
            end_on_lid_close: a.end_on_lid_close.unwrap_or(d.end_on_lid_close),
            closed_lid_allowed: a.closed_lid_allowed.unwrap_or(d.closed_lid_allowed),
            closed_lid_on_battery: a.closed_lid_on_battery.unwrap_or(d.closed_lid_on_battery),
            show_remaining: a.show_remaining.unwrap_or(d.show_remaining),
            keep_active: a.keep_active.unwrap_or(d.keep_active),
            keep_active_s: a
                .keep_active_interval
                .as_deref()
                .and_then(parse_duration)
                .map(|s| s.clamp(30, 600) as u64)
                .unwrap_or(d.keep_active_s),
        };
        let dc = ChargeConfig::default();
        let c = raw.charge;
        let allow_below_80 = c.allow_below_80.unwrap_or(false);
        let floor = if allow_below_80 { 50 } else { 80 };
        let charge = ChargeConfig {
            enabled: c.enabled.unwrap_or(dc.enabled),
            limit: c.limit.map(|v| v.clamp(floor, 100) as u8).unwrap_or(dc.limit),
            allow_below_80,
            top_up_timeout_s: c
                .top_up_timeout
                .as_deref()
                .and_then(parse_duration)
                .map(|s| s.clamp(600, 48 * 3600))
                .unwrap_or(dc.top_up_timeout_s),
            overshoot_margin: c.overshoot_margin.map(|v| v.clamp(2, 10) as u8).unwrap_or(dc.overshoot_margin),
            warn_conflicts: c.warn_conflicts.unwrap_or(dc.warn_conflicts),
            heat: HeatConfig {
                enabled: c.heat.enabled.unwrap_or(dc.heat.enabled),
                pause_above: c.heat.pause_above.map(|v| v.clamp(35.0, 45.0) as f32).unwrap_or(dc.heat.pause_above),
                resume_margin: c.heat.resume_margin.map(|v| v.clamp(1.0, 10.0) as f32).unwrap_or(dc.heat.resume_margin),
            },
            // 한 줄이 잘못돼도 나머지는 쓴다.
            schedule: c
                .schedule
                .into_iter()
                .filter_map(|v| {
                    let s = Schedule::parse(v);
                    if s.is_none() {
                        tracing::warn!("예약 완충 한 줄을 읽지 못해 건너뛴다");
                    }
                    s
                })
                .collect(),
        };
        Self { menubar_item: raw.battery.menubar_item.unwrap_or(false), awake, charge }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spec_defaults_and_overrides() {
        assert_eq!(PowerConfig::from_toml(&toml::Value::Table(Default::default())), PowerConfig::default());
        let v: toml::Value = toml::from_str(
            r#"
            [awake]
            default_duration = "2h"
            presets = ["10m", "bogus", "1h"]
            end_below_battery = 30
            end_on_battery = true
            [charge]
            limit = 85
            "#,
        )
        .unwrap();
        let c = PowerConfig::from_toml(&v);
        assert_eq!(c.awake.default_duration_s, 7200);
        assert_eq!(c.awake.presets_s, vec![600, 3600]);
        assert_eq!(c.awake.end_below_battery, 30);
        assert!(c.awake.end_on_battery);
        assert_eq!(c.charge.limit, 85);
    }
    #[test]
    fn fr_pwr_044_schedule_rows_are_parsed_one_by_one() {
        let v: toml::Value = toml::from_str(
            r#"
            [awake]
            keep_active_interval = "1s"
            [charge]
            limit = 60
            overshoot_margin = 99
            [[charge.schedule]]
            days = ["mon", "fri"]
            ready_by = "07:00"
            [[charge.schedule]]
            days = ["someday"]
            ready_by = "07:00"
            [[charge.schedule]]
            days = ["sun"]
            ready_by = "25:00"
            "#,
        )
        .unwrap();
        let c = PowerConfig::from_toml(&v);
        assert_eq!(c.charge.schedule.len(), 1);
        let s = &c.charge.schedule[0];
        assert_eq!((s.days.len(), s.hold_s, s.apply_before_sleep), (2, 7200, true));
        assert_eq!(c.charge.limit, 80, "동의 없이 80% 미만을 받지 않는다");
        assert_eq!(c.charge.overshoot_margin, 10);
        assert_eq!(c.awake.keep_active_s, 30);
    }
}
