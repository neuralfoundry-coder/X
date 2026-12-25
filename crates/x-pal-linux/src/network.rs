//! 네트워크 연결 (specs/09 §4.2). NetworkManager가 없으면 커널의 경로 표로 종류만 안다.

use x_pal::*;
use zbus::zvariant::OwnedObjectPath;

use crate::bus::{Buses, NM, SignalRule, on_signals, prop, proxy};
use crate::util::{Roots, read};

pub struct LinuxNetwork {
    roots: Roots,
    buses: Buses,
}

fn kind_of(t: &str) -> Option<NetworkKind> {
    Some(match t {
        "802-11-wireless" => NetworkKind::Wifi,
        "802-3-ethernet" => NetworkKind::Ethernet,
        // 터널은 실제 회선이 아니다. 그 아래의 연결을 본다.
        "vpn" | "wireguard" | "tun" | "ip-tunnel" | "" => return None,
        _ => NetworkKind::Other,
    })
}

impl LinuxNetwork {
    pub fn new(roots: Roots, buses: Buses) -> Self {
        Self { roots, buses }
    }

    /// 활성 연결: (종류, 접속점). 기본 경로의 연결이 처음이다.
    fn active(&self) -> PalResult<Vec<(String, OwnedObjectPath)>> {
        let m = self.buses.proxy(NM)?;
        let mut paths: Vec<OwnedObjectPath> = prop(&m, "ActiveConnections")?;
        if let Ok(primary) = prop::<OwnedObjectPath>(&m, "PrimaryConnection") {
            paths.retain(|p| *p != primary);
            if primary.as_str() != "/" {
                paths.insert(0, primary);
            }
        }
        let c = self.buses.system()?;
        Ok(paths
            .iter()
            .filter_map(|p| {
                let a = proxy(&c, NM.name, p.as_str(), "org.freedesktop.NetworkManager.Connection.Active").ok()?;
                Some((prop(&a, "Type").ok()?, prop(&a, "SpecificObject").ok()?))
            })
            .collect())
    }

    /// 기본 경로(목적지 0)의 장치.
    fn kernel_kind(&self) -> NetworkKind {
        let Some(text) = read(self.roots.proc.join("net/route")) else { return NetworkKind::None };
        let dev = text.lines().skip(1).find_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            (w.get(1) == Some(&"00000000")).then(|| w[0].to_string())
        });
        let Some(dev) = dev else { return NetworkKind::None };
        let d = self.roots.sys.join("class/net").join(dev);
        if d.join("wireless").exists() || d.join("phy80211").exists() {
            NetworkKind::Wifi
        } else if read(d.join("type")).as_deref() == Some("1") {
            NetworkKind::Ethernet
        } else {
            NetworkKind::Other
        }
    }
}

impl Network for LinuxNetwork {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn kind(&self) -> PalResult<NetworkKind> {
        match self.active() {
            Ok(a) => Ok(a.iter().find_map(|(t, _)| kind_of(t)).unwrap_or(NetworkKind::None)),
            Err(_) => Ok(self.kernel_kind()),
        }
    }

    fn ssid(&self) -> PalResult<Option<String>> {
        let active = self.active().map_err(|_| PalError::unsupported("pal.linux.no_networkmanager"))?;
        let Some((_, ap)) = active.iter().find(|(t, ap)| t == "802-11-wireless" && ap.as_str() != "/") else {
            return Ok(None);
        };
        let p = proxy(&self.buses.system()?, NM.name, ap.as_str(), "org.freedesktop.NetworkManager.AccessPoint")?;
        let raw: Vec<u8> = prop(&p, "Ssid")?;
        Ok((!raw.is_empty()).then(|| String::from_utf8_lossy(&raw).into_owned()))
    }

    fn watch(&self, listener: Listener<()>) {
        let Ok(c) = self.buses.system() else { return };
        let _ = on_signals(&c, &[SignalRule::props(NM.path)], "x-network", move |m| {
            let hit = crate::bus::changed(m).is_some_and(|(_, p)| {
                ["PrimaryConnection", "ActiveConnections", "State", "PrimaryConnectionType"]
                    .iter()
                    .any(|k| p.contains_key(*k))
            });
            if hit {
                listener(());
            }
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testfs::{put, tree};

    #[test]
    fn kernel_routes_tell_the_kind_without_networkmanager() {
        let d = tree(&[
            ("proc/net/route", "Iface\tDestination\tGateway\neth0\t0000A8C0\t0\nwlan0\t00000000\t0101A8C0\n"),
            ("sys/class/net/wlan0/type", "1"),
            ("sys/class/net/wlan0/wireless/x", ""),
        ]);
        let no = Some("unix:path=/nonexistent".to_string());
        let n = LinuxNetwork::new(Roots::under(d.path()), Buses::with(no.clone(), no));
        assert_eq!(n.kind(), Ok(NetworkKind::Wifi));
        assert!(matches!(n.ssid(), Err(PalError::Unsupported { .. })));
        put(d.path(), "proc/net/route", "Iface\tDestination\n");
        assert_eq!(n.kind(), Ok(NetworkKind::None));
    }
}
