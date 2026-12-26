//! 환경 신호의 원천 (specs/09 §8.2). 참조된 묶음만 OS에 구독을 건다 (FR-CTX-004).

use std::collections::BTreeSet;
use std::sync::Arc;

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use x_i18n::LocalizedText;
use x_pal::*;

use crate::clock::{Clock, minutes, weekday};
use crate::value::Value;

/// 묶음의 값이 바뀌었을 수 있음을 알린다.
pub type OnGroups = Arc<dyn Fn(&[Group]) + Send + Sync>;

/// 한 번의 통지로 함께 다시 읽는 신호의 묶음.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    Power,
    Battery,
    Displays,
    Lid,
    Front,
    Running,
    Session,
    Network,
    Usb,
    Bluetooth,
    Audio,
    Clock,
    Idle,
    Focus,
}

pub fn group_of(id: &str) -> Option<Group> {
    let mut parts = id.split('.');
    if parts.next() != Some("env") {
        return None;
    }
    Some(match parts.next()? {
        "power" => Group::Power,
        "battery" => Group::Battery,
        "display" => Group::Displays,
        "lid" => Group::Lid,
        "app" if id == "env.app.running" => Group::Running,
        "app" | "window" => Group::Front,
        "session" => Group::Session,
        "wifi" | "network" => Group::Network,
        "usb" => Group::Usb,
        "bluetooth" => Group::Bluetooth,
        "audio" => Group::Audio,
        "time" => Group::Clock,
        "idle" => Group::Idle,
        "focus" => Group::Focus,
        _ => return None,
    })
}

pub struct Sources {
    platform: Platform,
    pub clock: Arc<dyn Clock>,
    watched: Mutex<BTreeSet<Group>>,
}

type Notify = OnGroups;

/// 읽은 값, 또는 지금 쓸 수 없는 이유.
pub type Reading = Result<Option<Value>, Capability>;

fn cap_of(e: PalError) -> Capability {
    match e {
        PalError::Unsupported { reason } => Capability::Unsupported { reason },
        PalError::Blocked { reason, remedy } => Capability::Blocked { reason, remedy },
        _ => Capability::Unsupported { reason: LocalizedText::new("context.signal.read_failed") },
    }
}

impl Sources {
    pub fn new(platform: Platform, clock: Arc<dyn Clock>) -> Self {
        Self { platform, clock, watched: Mutex::default() }
    }

    pub fn watched(&self) -> BTreeSet<Group> {
        self.watched.lock().clone()
    }

    /// 묶음에 구독을 건다. 두 번째부터는 아무 일도 하지 않는다. PAL에는 구독 해제가 없으므로
    /// 더는 참조하지 않는 묶음의 통지는 엔진이 버린다.
    pub fn watch(&self, g: Group, notify: &Notify) {
        if !self.watched.lock().insert(g) {
            return;
        }
        let p = &self.platform;
        let on = |groups: &'static [Group]| -> Listener<()> {
            let n = notify.clone();
            Box::new(move |()| n(groups))
        };
        match g {
            // 전원·덮개·잠금 이벤트는 엔진이 하나의 구독으로 받아 나눈다.
            Group::Power | Group::Lid | Group::Session | Group::Idle => {}
            Group::Battery => p.battery.watch(on(&[Group::Battery])),
            Group::Displays => p.displays.watch(on(&[Group::Displays])),
            Group::Front => {
                let n = notify.clone();
                p.windows.watch(Box::new(move |_| n(&[Group::Front, Group::Focus])));
            }
            Group::Running => p.processes.watch_apps(on(&[Group::Running])),
            Group::Network => p.network.watch(on(&[Group::Network])),
            Group::Usb => p.peripherals.watch(PeripheralKind::Usb, on(&[Group::Usb])),
            Group::Bluetooth => p.peripherals.watch(PeripheralKind::Bluetooth, on(&[Group::Bluetooth])),
            Group::Audio => p.peripherals.watch(PeripheralKind::AudioOutput, on(&[Group::Audio])),
            Group::Clock => p.system_state.watch_clock(on(&[Group::Clock])),
            Group::Focus => p.system_state.watch_focus(on(&[Group::Focus])),
        }
    }

    pub fn on_next_activity(&self, f: Box<dyn FnOnce() + Send>) -> bool {
        self.platform.system_state.on_next_activity(f).is_ok()
    }

    pub fn read(&self, id: &str) -> Reading {
        let p = &self.platform;
        let sys = &p.system_state;
        let known = |v: PalResult<Option<bool>>, key: &str| match v {
            Ok(Some(b)) => Ok(Some(Value::Bool(b))),
            Ok(None) => Err(Capability::unsupported(key)),
            Err(e) => Err(cap_of(e)),
        };
        let battery = || {
            let b = p.battery.read().map_err(cap_of)?;
            if b.present { Ok(b) } else { Err(Capability::unsupported("context.signal.no_battery")) }
        };
        match id {
            "env.power.source" => match sys.on_ac_power().map_err(cap_of)? {
                Some(ac) => Ok(Some(Value::str(if ac { "ac" } else { "battery" }))),
                // 배터리가 없는 기기는 언제나 전원에 연결돼 있다.
                None => Ok(Some(Value::str("ac"))),
            },
            "env.battery.present" => Ok(Some(Value::Bool(p.battery.read().map_err(cap_of)?.present))),
            "env.battery.percent" => Ok(battery()?.percent.map(|v| Value::Int(v.round() as i64))),
            "env.battery.charging" => Ok(battery()?.charging.map(Value::Bool)),
            "env.display.count" => Ok(Some(Value::Int(p.displays.displays().map_err(cap_of)?.len() as i64))),
            "env.display.external" => {
                let n = p.displays.displays().map_err(cap_of)?.iter().filter(|d| !d.builtin).count();
                Ok(Some(Value::Int(n as i64)))
            }
            "env.display.layout" => Ok(Some(Value::Str(layout_fingerprint(&p.displays.identities().map_err(cap_of)?)))),
            "env.display.mirrored" => Ok(Some(Value::Bool(p.displays.mirrored().map_err(cap_of)?))),
            "env.lid.closed" => known(sys.lid_closed(), "context.signal.no_lid"),
            "env.app.frontmost" => Ok(p.windows.frontmost_app().map_err(cap_of)?.map(Value::Str)),
            "env.app.running" => Ok(Some(Value::set(p.processes.running_apps().map_err(cap_of)?))),
            "env.window.fullscreen" => {
                Ok(Some(Value::Bool(p.windows.focused().map_err(cap_of)?.is_some_and(|w| w.fullscreen))))
            }
            "env.idle.duration" => Ok(Some(Value::Duration(sys.idle_seconds().map_err(cap_of)? as i64))),
            "env.session.locked" => known(sys.screen_locked(), "context.signal.unknown_lock"),
            "env.wifi.ssid" => Ok(Some(Value::Str(p.network.ssid().map_err(cap_of)?.unwrap_or_default()))),
            "env.network.kind" => Ok(Some(Value::str(p.network.kind().map_err(cap_of)?.id()))),
            "env.usb.devices" => {
                let ids = p.peripherals.usb().map_err(cap_of)?;
                Ok(Some(Value::set(ids.into_iter().map(|(v, d)| format!("{v:04x}:{d:04x}")))))
            }
            "env.bluetooth.devices" => Ok(Some(Value::set(p.peripherals.bluetooth().map_err(cap_of)?))),
            "env.audio.output" => Ok(p.peripherals.audio_output().map_err(cap_of)?.map(Value::Str)),
            "env.time.clock" => Ok(Some(Value::Time(minutes(&*self.clock)))),
            "env.time.weekday" => Ok(Some(Value::str(weekday(&*self.clock)))),
            "env.focus.active" => Ok(Some(Value::Bool(sys.focus_active().map_err(cap_of)?))),
            _ => Err(Capability::unsupported("pal.common.unsupported")),
        }
    }
}

/// 주 디스플레이에서 본 방향.
fn direction(main: &DisplayIdentity, d: &DisplayIdentity) -> &'static str {
    let (m, f) = (main.frame, d.frame);
    if f.x >= m.x + m.w {
        "right"
    } else if f.x + f.w <= m.x {
        "left"
    } else if f.y + f.h <= m.y {
        "above"
    } else if f.y >= m.y + m.h {
        "below"
    } else {
        "main"
    }
}

/// 디스플레이 구성의 지문 (specs/09 §8.6). 일련번호는 해시로만 남는다.
pub fn layout_fingerprint(displays: &[DisplayIdentity]) -> String {
    let main = displays.iter().find(|d| d.primary).or(displays.first());
    let mut parts: Vec<String> = displays
        .iter()
        .map(|d| {
            let unit = match d.serial {
                Some(s) => format!("s{s}"),
                None => format!("{}x{}", d.native.0, d.native.1),
            };
            let dir = main.map_or("main", |m| if std::ptr::eq(m, d) { "main" } else { direction(m, d) });
            format!("{:x}:{:x}:{unit}:{dir}", d.vendor, d.model)
        })
        .collect();
    parts.sort();
    let hash = Sha256::digest(parts.join("|"));
    format!("d:{}", hash.iter().take(6).map(|b| format!("{b:02x}")).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(vendor: u32, model: u32, serial: Option<u32>, x: i32, primary: bool) -> DisplayIdentity {
        DisplayIdentity {
            vendor,
            model,
            serial,
            native: (2560, 1440),
            frame: Rect::new(x, 0, 2560, 1440),
            primary,
            builtin: false,
        }
    }

    #[test]
    fn fr_ctx_007_same_setup_has_same_fingerprint() {
        let a = display(1, 2, Some(77), 0, true);
        let b = display(3, 4, None, 2560, false);
        let f = layout_fingerprint(&[a.clone(), b.clone()]);
        assert!(f.len() == 14 && f.starts_with("d:") && f[2..].bytes().all(|c| c.is_ascii_hexdigit()));
        // OS가 주는 순서와 배율(점 단위 크기)이 달라도 같다.
        let mut scaled = b.clone();
        scaled.frame = Rect::new(2560, 100, 1920, 1080);
        assert_eq!(f, layout_fingerprint(&[scaled, a.clone()]));
        // 배치나 모니터가 다르면 다르다.
        assert_ne!(f, layout_fingerprint(&[a.clone(), display(3, 4, None, -2560, false)]));
        assert_ne!(f, layout_fingerprint(std::slice::from_ref(&a)));
        assert_ne!(f, layout_fingerprint(&[display(1, 2, Some(78), 0, true), b]));
    }

    #[test]
    fn fr_ctx_002_every_env_signal_has_a_source_group() {
        for s in crate::catalog::ENV_SIGNALS {
            assert!(group_of(s.id).is_some(), "{}", s.id);
        }
        assert_eq!(group_of("power.awake.active"), None);
    }
}
