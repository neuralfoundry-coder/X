//! 충전 상한 (SP-03, FR-PWR-070). 먼저 시스템 설정과 같은 통로(`powerui.rs`)를 쓴다. 호환 표가 허용하지 않거나
//! OS가 내놓지 않으면 문서로 공개된 유일한 경로인 단축어의 "배터리 충전 한도 설정" 동작을 쓴다
//! (macOS 26.4+, https://support.apple.com/125148).
//!
//! 단축어 경로에서는 사용자가 만들어 둔 단축어 `X Charge 80` … `X Charge 100`을 문서화된 `shortcuts` 명령으로 실행한다.
//! 만들어 둔 값만 지원한다고 보고한다. 하나도 없으면 `Blocked`와 만드는 방법을 돌려준다.
//!
//! 지금 값은 `pmset -g battlimit`로 읽는다. 문서화되지 않은 출력이라 ADR-011의 조건을 따른다: 읽기 전용이고,
//! 호환 표 밖의 OS에서는 읽지 않으며, 읽지 못하면 값 없음이다. SMC는 쓰지 않는다 (ADR-012).
//!
//! 공식 목록에 없는 값(80% 미만, 1% 단위)은 사용자가 허용한 특권 헬퍼가 같은 OS 설정에 쓴다. 헬퍼는 임대로 움직이므로
//! [`MacCharge::read`]가 불리는 동안 소식을 보낸다. X가 사라지면 헬퍼가 원래 값으로 되돌린다.

use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;
use x_pal::{
    Capability, ChargeCaps, ChargeControl, ChargeState, Companion, EnergyMode, HelperState, PalError, PalResult, Remedy,
};
use x_pal_helper::mac::{CallError, call, parse_battlimit, parse_energy};
use x_pal_helper::{MAX, MIN, Request};

use crate::thermal::os_version;

const PREFIX: &str = "X Charge ";
/// OS가 받는 값 (https://support.apple.com/102338).
const OFFICIAL: [u8; 5] = [80, 85, 90, 95, 100];
const MIN_OS: (u32, u32) = (26, 4);
const LIST_TTL: Duration = Duration::from_secs(30);
const TIMEOUT: Duration = Duration::from_secs(20);
/// 헬퍼가 두 번 쓰고 되돌리기까지 걸리는 시간보다 길다.
const HELPER_TIMEOUT: Duration = Duration::from_secs(30);
/// 임대(24시간)보다 훨씬 자주 보낸다.
const BEAT: Duration = Duration::from_secs(3600);

#[derive(Default)]
pub struct MacCharge {
    list: Mutex<Option<(Instant, Vec<u8>)>>,
    /// 헬퍼에 마지막으로 소식을 보낸 시각. 잠든 시간도 센다.
    beat: Mutex<Option<SystemTime>>,
}

/// 정해진 명령을 시간 제한을 두고 실행한다. 표준 출력을 돌려준다.
fn run(program: &str, args: &[&str]) -> PalResult<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| PalError::Os(e.kind().to_string()))?;
    let mut out = child.stdout.take().expect("파이프로 열었다");
    let reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = std::io::Read::read_to_end(&mut out, &mut s);
        String::from_utf8_lossy(&s).into_owned()
    });
    let end = Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait().map_err(|e| PalError::Os(e.kind().to_string()))? {
            Some(s) => break s,
            None if Instant::now() >= end => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PalError::Timeout);
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let text = reader.join().unwrap_or_default();
    if status.success() { Ok(text) } else { Err(PalError::Os(format!("exit {}", status.code().unwrap_or(-1)))) }
}

/// 단축어 목록에서 우리 이름만 고른다. 나머지 이름은 버린다(개인 정보).
fn parse_list(text: &str) -> Vec<u8> {
    OFFICIAL.into_iter().filter(|v| text.lines().any(|l| l.trim() == format!("{PREFIX}{v}"))).collect()
}

/// `pmset -g battlimit` 출력에서 상한을 읽는다. 상한이 걸려 있지 않으면 100이다.
fn parse_limit(text: &str) -> Option<u8> {
    let v = text.split("chargeSocLimitSoc").nth(1)?;
    let digits: String = v.trim_start_matches([' ', '=', '"', ':']).chars().take_while(char::is_ascii_digit).collect();
    match digits.parse::<u8>().ok()? {
        0 => Some(100),
        n @ 50..=100 => Some(n),
        _ => None,
    }
}

fn supported() -> Result<(), Capability<ChargeCaps>> {
    if crate::power::registry_property("AppleSmartBattery", "BatteryInstalled").is_none() {
        return Err(Capability::unsupported("pal.charge.no_battery"));
    }
    if !cfg!(target_arch = "aarch64") {
        return Err(Capability::unsupported("pal.charge.intel"));
    }
    if os_version() < MIN_OS {
        return Err(Capability::blocked("pal.charge.os_too_old", Remedy::UpgradeOs { min: "26.4".into() }));
    }
    Ok(())
}

/// 시스템 설정과 같은 통로로 고를 수 있는 값. 쓸 수 없으면 빈 목록이다.
fn native() -> Vec<u8> {
    if crate::compat::allowed(crate::compat::POWERUI) { crate::powerui::limits() } else { Vec::new() }
}

fn asked(r: Result<x_pal_helper::Reply, CallError>) -> PalResult<x_pal_helper::Reply> {
    r.map_err(|e| match e {
        CallError::Unreachable => PalError::Blocked {
            reason: "pal.charge.helper_unreachable".into(),
            remedy: Remedy::InstallCompanion(Companion::PrivilegedHelper),
        },
        CallError::Timeout => PalError::Timeout,
        CallError::Refused(code) => PalError::Os(format!("x-helper {code}")),
    })
}

impl MacCharge {
    fn limits(&self) -> Vec<u8> {
        let mut c = self.list.lock();
        if let Some((at, v)) = &*c
            && at.elapsed() < LIST_TTL
        {
            return v.clone();
        }
        let v = run("/usr/bin/shortcuts", &["list"]).map(|t| parse_list(&t)).unwrap_or_default();
        *c = Some((Instant::now(), v.clone()));
        v
    }
}

impl ChargeControl for MacCharge {
    fn capabilities(&self) -> Capability<ChargeCaps> {
        if let Err(c) = supported() {
            return c;
        }
        let own = native();
        let limits = if own.is_empty() { self.limits() } else { own };
        if limits.is_empty() {
            return Capability::blocked(
                "pal.charge.shortcuts_missing",
                Remedy::Manual("pal.charge.shortcuts_howto".into()),
            );
        }
        let extended = if !native().is_empty() && self.helper() == HelperState::Ready {
            (MIN..=MAX).filter(|v| !limits.contains(v)).collect()
        } else {
            Vec::new()
        };
        Capability::Available(ChargeCaps { limits, extended })
    }

    fn read(&self) -> PalResult<ChargeState> {
        if let Err(c) = supported() {
            c.require()?;
        }
        if !native().is_empty() {
            let limit = crate::powerui::limit()?;
            // 헬퍼가 정한 값이 걸려 있는 동안 임대를 이어 간다 (FR-PWR-052).
            if !OFFICIAL.contains(&limit) && self.helper() == HelperState::Ready {
                let mut at = self.beat.lock();
                if at.is_none_or(|t| t.elapsed().map_or(true, |e| e >= BEAT))
                    && call(Request::Heartbeat, HELPER_TIMEOUT).is_ok()
                {
                    *at = Some(SystemTime::now());
                }
            }
            return Ok(ChargeState { limit: Some(limit) });
        }
        if !crate::compat::allowed(crate::compat::BATTLIMIT) {
            return Err(PalError::unsupported("pal.sensors.unverified_os"));
        }
        Ok(ChargeState { limit: parse_limit(&run("/usr/bin/pmset", &["-g", "battlimit"])?) })
    }

    fn set_limit(&self, percent: u8) -> PalResult<()> {
        self.capabilities().require()?;
        let own = native();
        if own.contains(&percent) {
            crate::powerui::set(percent)?;
            if self.helper() == HelperState::Ready {
                // 공식 값으로 돌아왔다. OS가 적용한 것을 본 뒤에 헬퍼의 임대를 끝낸다. 헬퍼는 공식 값을 덮어쓰지 않는다.
                for _ in 0..20 {
                    if run("/usr/bin/pmset", &["-g", "battlimit"]).ok().as_deref().and_then(parse_battlimit)
                        == Some(percent)
                    {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                asked(call(Request::RestoreDefault, HELPER_TIMEOUT))?;
            }
            return Ok(());
        }
        if !own.is_empty() {
            let r = asked(call(Request::SetLimit(percent.into()), HELPER_TIMEOUT));
            *self.beat.lock() = r.is_ok().then(SystemTime::now);
            return r.map(|_| ());
        }
        if !self.limits().contains(&percent) {
            return Err(PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.charge.value_not_supported") });
        }
        run("/usr/bin/shortcuts", &["run", &format!("{PREFIX}{percent}")]).map(|_| ())
    }

    fn lid_capabilities(&self) -> Capability {
        Capability::blocked("pal.charge.lid_helper", Remedy::InstallCompanion(Companion::PrivilegedHelper))
    }

    fn set_lid_awake(&self, _: bool) -> PalResult<()> {
        self.lid_capabilities().require()
    }

    fn helper(&self) -> HelperState {
        if supported().is_ok() { crate::app_bundle::helper_state() } else { HelperState::None }
    }

    fn install_helper(&self) -> PalResult<HelperState> {
        supported().map_err(|c| c.require().err().unwrap_or(PalError::NotFound))?;
        crate::app_bundle::install_helper()
    }

    fn energy_modes(&self) -> Vec<EnergyMode> {
        if supported().is_err() {
            return Vec::new();
        }
        static CAPS: OnceLock<Vec<EnergyMode>> = OnceLock::new();
        let read = || {
            let t = run("/usr/bin/pmset", &["-g", "cap"]).unwrap_or_default();
            let has = |k: &str| t.lines().any(|l| l.trim() == k);
            let mut v = vec![EnergyMode::Automatic];
            v.extend(has("lowpowermode").then_some(EnergyMode::Low));
            v.extend(has("highpowermode").then_some(EnergyMode::High));
            if v.len() > 1 { v } else { Vec::new() }
        };
        CAPS.get_or_init(read).clone()
    }

    fn energy_mode(&self, on_battery: bool) -> PalResult<Option<EnergyMode>> {
        let t = run("/usr/bin/pmset", &["-g", "custom"])?;
        Ok(parse_energy(&t, on_battery).map(|m| EnergyMode::ALL[usize::from(m)]))
    }

    fn set_energy_mode(&self, on_battery: bool, mode: EnergyMode) -> PalResult<()> {
        asked(call(Request::Energy(on_battery, mode as i64), HELPER_TIMEOUT)).map(|_| ())
    }

    fn menu_icon_url(&self) -> Option<String> {
        Some("x-apple.systempreferences:com.apple.ControlCenter-Settings.extension".into())
    }

    fn settings_url(&self) -> Option<String> {
        Some("x-apple.systempreferences:com.apple.Battery-Settings.extension".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_pwr_070_only_our_exact_names_count() {
        let t = "아침 루틴\nX Charge 80\nX Charge 100\nX Charge 80 복사본\nX Charge 77\n";
        assert_eq!(parse_list(t), vec![80, 100]);
        assert!(parse_list("").is_empty());
    }

    #[test]
    fn parses_the_limit_or_nothing() {
        assert_eq!(
            parse_limit("{\n  chargeSocLimitReason = manualChargeLimit;\n  chargeSocLimitSoc = 80;\n}"),
            Some(80)
        );
        assert_eq!(parse_limit("chargeSocLimitSoc = 0"), Some(100));
        assert_eq!(parse_limit("chargeSocLimitSoc = 12"), None);
        assert_eq!(parse_limit("Usage: pmset"), None);
    }

    /// 읽기만 한다. 충전 설정을 바꾸는 `set_limit`은 어떤 테스트에서도 실제 백엔드로 부르지 않는다.
    #[test]
    fn live_read_is_in_range_or_an_error() {
        if let Ok(ChargeState { limit: Some(l) }) = MacCharge::default().read() {
            assert!((50..=100).contains(&l));
        }
        assert!(!ChargeControl::lid_capabilities(&MacCharge::default()).is_available());
    }
}
