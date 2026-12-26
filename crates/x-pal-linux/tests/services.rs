//! logind·UPower·NetworkManager 등을 모의 서비스(python-dbusmock) 위에서 시험한다. 실제 시스템 버스는 쓰지 않는다.
#![cfg(target_os = "linux")]

mod common;

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Bus, dirs, put, until};
use x_pal::*;
use x_pal_linux::{Buses, Compositor, DisplayServer, Roots, Session, platform_with};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const MOCK: &str = "org.freedesktop.DBus.Mock";
const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";

fn pal(b: &Bus, d: &tempfile::TempDir) -> Platform {
    let a = Some(b.address.clone());
    let s = Session { server: DisplayServer::None, compositor: Compositor::Other, display: None, sway_socket: None };
    platform_with(&s, Roots::under(d.path()), Buses::with(a.clone(), a))
}

/// 모의 서비스의 메서드를 부른다.
fn on<B: serde::Serialize + zbus::zvariant::DynamicType>(
    b: &Bus,
    name: &str,
    path: &str,
    iface: &str,
    m: &str,
    body: &B,
) -> zbus::Message {
    b.connect().call_method(Some(name), path, Some(iface), m, body).unwrap_or_else(|e| panic!("{m}: {e}"))
}

fn inhibitors(b: &Bus) -> Vec<(String, String, String, String, u32, u32)> {
    on(b, LOGIND, LOGIND_PATH, "org.freedesktop.login1.Manager", "ListInhibitors", &()).body().deserialize().unwrap()
}

fn wait_event(rx: &mpsc::Receiver<SystemEvent>, want: SystemEvent) {
    until(&format!("{want:?}"), || rx.recv_timeout(Duration::from_millis(100)).ok().filter(|e| *e == want));
}

#[test]
fn fr_pwr_012_awake_holds_a_logind_inhibitor_until_released() {
    let (mut b, d) = (Bus::start(), dirs());
    b.mock("logind", LOGIND, "{}");
    let p = pal(&b, &d);
    assert!(p.power.capabilities().is_available());
    let system = AwakeKind { system: true, display: false, screensaver: false };
    let id = p.power.acquire(system, "회의").unwrap();
    let v = inhibitors(&b);
    assert_eq!(
        (v[0].0.as_str(), v[0].1.as_str(), v[0].2.as_str(), v[0].3.as_str()),
        ("sleep:idle", "X", "회의", "block")
    );
    p.power.release(id).unwrap();
    until("억제 해제", || inhibitors(&b).is_empty().then_some(()));
    assert_eq!(p.power.release(id), Err(PalError::NotFound));

    // 화면을 켜 둘 방법이 없으면 통째로 실패하고, 이미 잡은 시스템 잠금도 놓는다.
    let r = p.power.acquire(AwakeKind { display: true, ..system }, "영상");
    assert!(matches!(r, Err(PalError::Unsupported { .. })), "{r:?}");
    until("실패 뒤 정리", || inhibitors(&b).is_empty().then_some(()));
}

#[test]
fn fr_pwr_011_lid_switch_inhibitor() {
    let (mut b, d) = (Bus::start(), dirs());
    b.mock("logind", LOGIND, "{}");
    let p = pal(&b, &d);
    assert!(p.charge.lid_capabilities().is_available());
    p.charge.set_lid_awake(true).unwrap();
    p.charge.set_lid_awake(true).unwrap();
    let v = inhibitors(&b);
    assert_eq!((v.len(), v[0].0.as_str()), (1, "handle-lid-switch"));
    p.charge.set_lid_awake(false).unwrap();
    until("해제", || inhibitors(&b).is_empty().then_some(()));
}

#[test]
fn fr_ctx_sleep_lock_and_power_signals() {
    let (mut b, d) = (Bus::start(), dirs());
    b.mock("logind", LOGIND, "{}");
    b.mock("upower", UPOWER, r#"{"OnBattery": false, "LidIsClosed": false}"#);
    b.mock("power_profiles_daemon", "net.hadess.PowerProfiles", "{}");
    let uid = std::os::unix::fs::MetadataExt::uid(&d.path().metadata().unwrap());
    let path: String = on(&b, LOGIND, LOGIND_PATH, MOCK, "AddSession", &("c1", "seat0", uid, "dev", true))
        .body()
        .deserialize()
        .unwrap();
    let p = pal(&b, &d);
    let s = &p.system_state;
    assert_eq!(s.on_ac_power(), Ok(Some(true)));
    assert_eq!(s.lid_closed(), Ok(Some(false)));
    assert_eq!(s.low_power_mode(), Ok(Some(false)));
    let (tx, rx) = mpsc::channel();
    s.watch(Box::new(move |e| tx.send(e).unwrap_or(())));

    let signal = |sig: bool| {
        let args = vec![Value::from(sig)];
        on(
            &b,
            LOGIND,
            LOGIND_PATH,
            MOCK,
            "EmitSignal",
            &("org.freedesktop.login1.Manager", "PrepareForSleep", "b", args),
        );
    };
    signal(true);
    wait_event(&rx, SystemEvent::WillSleep);
    signal(false);
    wait_event(&rx, SystemEvent::DidWake);

    let props = |v: bool| HashMap::from([("OnBattery", Value::from(v)), ("LidIsClosed", Value::from(v))]);
    on(&b, UPOWER, UPOWER_PATH, MOCK, "UpdateProperties", &(UPOWER, props(true)));
    wait_event(&rx, SystemEvent::PowerSourceChanged { on_ac: false });
    assert_eq!((s.on_ac_power(), s.lid_closed()), (Ok(Some(false)), Ok(Some(true))));

    let lock = |m: &str| {
        on(&b, LOGIND, &path, MOCK, "EmitSignal", &("org.freedesktop.login1.Session", m, "", Vec::<Value<'_>>::new()));
    };
    lock("Lock");
    wait_event(&rx, SystemEvent::ScreenLocked(true));
    lock("Unlock");
    wait_event(&rx, SystemEvent::ScreenLocked(false));

    let saver = HashMap::from([("ActiveProfile", Value::from("power-saver"))]);
    on(
        &b,
        "net.hadess.PowerProfiles",
        "/net/hadess/PowerProfiles",
        MOCK,
        "UpdateProperties",
        &("net.hadess.PowerProfiles", saver),
    );
    wait_event(&rx, SystemEvent::LowPowerMode(true));
    assert_eq!(s.low_power_mode(), Ok(Some(true)));
}

#[test]
fn fr_lau_044_system_actions_go_to_logind() {
    let (mut b, d) = (Bus::start(), dirs());
    b.mock("logind", LOGIND, r#"{"CanPowerOff": "no", "CanReboot": "challenge"}"#);
    let p = pal(&b, &d);
    let a = &p.system_actions;
    assert!(a.capabilities(SystemAction::Sleep).is_available());
    assert!(a.capabilities(SystemAction::Restart).is_available());
    assert!(!a.capabilities(SystemAction::Shutdown).is_available());
    // 화면 앞의 세션이 없으면 잠글 수 없다.
    assert!(!a.capabilities(SystemAction::Lock).is_available());
    // 모의 서비스라 실제로 잠들지 않는다.
    a.perform(SystemAction::Sleep).unwrap();
    let calls: Vec<(u64, String, Vec<OwnedValue>)> =
        on(&b, LOGIND, LOGIND_PATH, MOCK, "GetCalls", &()).body().deserialize().unwrap();
    assert!(calls.iter().any(|c| c.1 == "Suspend") && calls.iter().all(|c| c.1 != "PowerOff"));
}

#[test]
fn fr_pwr_030_battery_changes_are_pushed_by_upower() {
    let (mut b, d) = (Bus::start(), dirs());
    b.mock("upower", UPOWER, "{}");
    let bat = "sys/class/power_supply/BAT0";
    for (k, v) in [
        ("type", "Battery"),
        ("status", "Discharging"),
        ("capacity", "80"),
        ("energy_now", "40000000"),
        ("energy_full", "50000000"),
    ] {
        put(&d, &format!("{bat}/{k}"), v);
    }
    let p = pal(&b, &d);
    assert_eq!(p.battery.read().unwrap().percent, Some(80.0));
    let (tx, rx) = mpsc::channel();
    p.battery.watch(Box::new(move |()| tx.send(()).unwrap_or(())));
    on(&b, UPOWER, UPOWER_PATH, MOCK, "UpdateProperties", &(UPOWER, HashMap::from([("OnBattery", Value::from(true))])));
    rx.recv_timeout(Duration::from_secs(5)).expect("배터리 변화 알림");
}

#[test]
fn fr_pwr_072_upower_threshold_is_the_fallback_without_write_access() {
    use std::os::unix::fs::PermissionsExt;
    let (mut b, d) = (Bus::start(), dirs());
    b.mock("upower", UPOWER, "{}");
    let bat = "sys/class/power_supply/BAT0";
    put(&d, &format!("{bat}/type"), "Battery");
    let end = put(&d, &format!("{bat}/charge_control_end_threshold"), "100");
    std::fs::set_permissions(&end, std::fs::Permissions::from_mode(0o444)).unwrap();
    let p = pal(&b, &d);
    // UPower도 못 하면 헬퍼가 필요하다고 말한다.
    assert!(matches!(p.charge.capabilities(), Capability::Blocked { .. }));
    let dev: String = on(&b, UPOWER, UPOWER_PATH, MOCK, "AddDischargingBattery", &("BAT0", "Mock", 80.0f64, 1200i64))
        .body()
        .deserialize()
        .unwrap();
    let iface = "org.freedesktop.UPower.Device";
    for (k, v) in [("ChargeThresholdSupported", Value::from(true)), ("ChargeEndThreshold", Value::from(80u32))] {
        on(&b, UPOWER, &dev, MOCK, "AddProperty", &(iface, k, v));
    }
    on(&b, UPOWER, &dev, MOCK, "AddMethod", &(iface, "EnableChargeThreshold", "b", "", ""));
    let Capability::Available(c) = p.charge.capabilities() else { panic!("UPower로 할 수 있어야 한다") };
    assert_eq!(c.limits, [80, 100]);
    p.charge.set_limit(80).unwrap();
    assert!(matches!(p.charge.set_limit(85), Err(PalError::Rejected { .. })));
    let calls: Vec<(u64, String, Vec<OwnedValue>)> =
        on(&b, UPOWER, &dev, MOCK, "GetCalls", &()).body().deserialize().unwrap();
    assert_eq!(calls.iter().filter(|c| c.1 == "EnableChargeThreshold").count(), 1);
    assert_eq!(std::fs::read_to_string(end).unwrap(), "100", "파일은 건드리지 않는다");
}

#[test]
fn fr_ctx_network_kind_and_ssid_from_networkmanager() {
    const NM: &str = "org.freedesktop.NetworkManager";
    const NM_PATH: &str = "/org/freedesktop/NetworkManager";
    let (mut b, d) = (Bus::start(), dirs());
    b.mock("networkmanager", NM, "{}");
    let p = pal(&b, &d);
    assert_eq!(p.network.kind(), Ok(NetworkKind::None));
    assert_eq!(p.network.ssid(), Ok(None));
    let (tx, rx) = mpsc::channel();
    p.network.watch(Box::new(move |()| tx.send(()).unwrap_or(())));
    let call = |m: &str, body: &dyn Fn(&zbus::blocking::Connection) -> zbus::Message| {
        body(&b.connect()).body().deserialize::<String>().unwrap_or_else(|e| panic!("{m}: {e}"))
    };
    let dev = call("AddWiFiDevice", &|c| {
        c.call_method(Some(NM), NM_PATH, Some(MOCK), "AddWiFiDevice", &("wifi0", "wlan0", 100i32)).unwrap()
    });
    let ap = call("AddAccessPoint", &|c| {
        let body = (&dev, "ap0", "집 WiFi", "00:11:22:33:44:55", 2u32, 2425u32, 5400u32, 82u8, 0x100u32);
        c.call_method(Some(NM), NM_PATH, Some(MOCK), "AddAccessPoint", &body).unwrap()
    });
    let conn = call("AddWiFiConnection", &|c| {
        c.call_method(Some(NM), NM_PATH, Some(MOCK), "AddWiFiConnection", &(&dev, "home", "집 WiFi", "wpa-psk"))
            .unwrap()
    });
    let active = call("AddActiveConnection", &|c| {
        c.call_method(Some(NM), NM_PATH, Some(MOCK), "AddActiveConnection", &(vec![&dev], &conn, &conn, "home", 2u32))
            .unwrap()
    });
    // 템플릿은 접속점을 채우지 않는다.
    for (k, v) in [
        ("SpecificObject", Value::from(zbus::zvariant::ObjectPath::try_from(ap.as_str()).unwrap())),
        ("Type", Value::from("802-11-wireless")),
    ] {
        let iface = "org.freedesktop.NetworkManager.Connection.Active";
        on(&b, NM, NM_PATH, MOCK, "SetProperty", &(&active, iface, k, v));
    }
    assert_eq!(p.network.kind(), Ok(NetworkKind::Wifi));
    assert_eq!(p.network.ssid().unwrap().as_deref(), Some("집 WiFi"));
    rx.recv_timeout(Duration::from_secs(5)).expect("연결 변화 알림");
}

#[test]
fn fr_ctx_bluetooth_lists_connected_devices() {
    let (mut b, d) = (Bus::start(), dirs());
    b.mock("bluez5", "org.bluez", "{}");
    let p = pal(&b, &d);
    let bz = "org.bluez.Mock";
    on(&b, "org.bluez", "/", bz, "AddAdapter", &("hci0", "test"));
    for (a, n) in [("11:22:33:44:55:66", "헤드폰"), ("11:22:33:44:55:77", "꺼진 마우스")] {
        on(&b, "org.bluez", "/", bz, "AddDevice", &("hci0", a, n));
        on(&b, "org.bluez", "/", bz, "PairDevice", &("hci0", a));
    }
    let (tx, rx) = mpsc::channel();
    p.peripherals.watch(PeripheralKind::Bluetooth, Box::new(move |()| tx.send(()).unwrap_or(())));
    on(&b, "org.bluez", "/", bz, "DisconnectDevice", &("hci0", "11:22:33:44:55:77"));
    on(&b, "org.bluez", "/", bz, "ConnectDevice", &("hci0", "11:22:33:44:55:66"));
    rx.recv_timeout(Duration::from_secs(5)).expect("블루투스 변화 알림");
    assert_eq!(p.peripherals.bluetooth().unwrap(), ["헤드폰"]);
}

#[test]
fn notifications_post_replace_and_report_clicks() {
    const N: &str = "org.freedesktop.Notifications";
    let (mut b, d) = (Bus::start(), dirs());
    let p = pal(&b, &d);
    assert!(!p.notifications.capabilities().is_available());
    b.mock("notification_daemon", N, r#"{"capabilities": "body body-markup actions"}"#);
    assert!(p.notifications.capabilities().is_available());
    let (tx, rx) = mpsc::channel();
    p.notifications.watch(Box::new(move |c| tx.send(c).unwrap_or(())));
    let n = Notification {
        id: "charge".into(),
        title: "완충".into(),
        body: "<b>80%</b>".into(),
        command: "power.panel".into(),
        args_json: "{}".into(),
    };
    p.notifications.post(&n).unwrap();
    let path = "/org/freedesktop/Notifications";
    let calls: Vec<(u64, String, Vec<OwnedValue>)> =
        on(&b, N, path, MOCK, "GetCalls", &()).body().deserialize().unwrap();
    let sent = calls.iter().find(|c| c.1 == "Notify").unwrap();
    assert_eq!(<&str>::try_from(&sent.2[4]).unwrap(), "&lt;b&gt;80%&lt;/b&gt;");
    // 남의 알림 번호는 무시하고 우리 것만 전한다.
    for id in [999u32, 1] {
        let args = vec![Value::from(id), Value::from("default")];
        on(&b, N, path, MOCK, "EmitSignal", &(N, "ActionInvoked", "us", args));
    }
    let c = rx.recv_timeout(Duration::from_secs(5)).expect("누름");
    assert_eq!((c.id.as_str(), c.command.as_str()), ("charge", "power.panel"));
    assert!(rx.try_recv().is_err());
    p.notifications.remove("charge").unwrap();
    p.notifications.remove("charge").unwrap();
}

// ───────────── Secret Service 모의 구현 ─────────────

#[derive(Default)]
struct Vault {
    items: HashMap<String, (HashMap<String, String>, Vec<u8>)>,
    next: u32,
}
type Shared = Arc<Mutex<Vault>>;
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

fn path(s: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(s.to_string()).unwrap()
}

struct Service(Shared);
struct Collection(Shared);
struct Item(Shared, String);

#[zbus::interface(name = "org.freedesktop.Secret.Service")]
impl Service {
    fn open_session(&self, algorithm: &str, _input: Value<'_>) -> (OwnedValue, OwnedObjectPath) {
        assert_eq!(algorithm, "plain");
        (Value::from("").try_to_owned().unwrap(), path("/s"))
    }
    fn search_items(&self, attributes: HashMap<String, String>) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
        let v = self.0.lock().unwrap();
        (v.items.iter().filter(|(_, i)| i.0 == attributes).map(|(p, _)| path(p)).collect(), Vec::new())
    }
    fn unlock(&self, objects: Vec<OwnedObjectPath>) -> (Vec<OwnedObjectPath>, OwnedObjectPath) {
        (objects, path("/"))
    }
    fn read_alias(&self, name: &str) -> OwnedObjectPath {
        path(if name == "default" { "/c" } else { "/" })
    }
}

#[zbus::interface(name = "org.freedesktop.Secret.Collection")]
impl Collection {
    async fn create_item(
        &self,
        properties: HashMap<String, OwnedValue>,
        secret: Secret,
        replace: bool,
        #[zbus(object_server)] server: &zbus::ObjectServer,
    ) -> (OwnedObjectPath, OwnedObjectPath) {
        assert!(replace);
        let attrs: HashMap<String, String> =
            properties["org.freedesktop.Secret.Item.Attributes"].try_clone().unwrap().try_into().unwrap();
        let (p, fresh) = {
            let mut v = self.0.lock().unwrap();
            let old = v.items.iter().find(|(_, i)| i.0 == attrs).map(|(p, _)| p.clone());
            let fresh = old.is_none();
            let p = old.unwrap_or_else(|| {
                v.next += 1;
                format!("/c/{}", v.next)
            });
            v.items.insert(p.clone(), (attrs, secret.2));
            (p, fresh)
        };
        if fresh {
            server.at(p.clone(), Item(self.0.clone(), p.clone())).await.unwrap();
        }
        (path(&p), path("/"))
    }
}

#[zbus::interface(name = "org.freedesktop.Secret.Item")]
impl Item {
    fn get_secret(&self, session: OwnedObjectPath) -> (Secret,) {
        ((session, Vec::new(), self.0.lock().unwrap().items[&self.1].1.clone(), "application/octet-stream".into()),)
    }
    fn delete(&self) -> OwnedObjectPath {
        self.0.lock().unwrap().items.remove(&self.1);
        path("/")
    }
}

#[test]
fn secrets_round_trip_through_the_secret_service() {
    let (b, d) = (Bus::start(), dirs());
    let p = pal(&b, &d);
    assert!(matches!(p.secrets.get("k"), Err(PalError::Unsupported { .. })), "키링이 없으면 이유를 말한다");
    let v = Shared::default();
    let _server = zbus::blocking::connection::Builder::address(b.address.as_str())
        .unwrap()
        .serve_at("/org/freedesktop/secrets", Service(v.clone()))
        .unwrap()
        .serve_at("/c", Collection(v.clone()))
        .unwrap()
        .name("org.freedesktop.secrets")
        .unwrap()
        .build()
        .unwrap();
    assert_eq!(p.secrets.get("k"), Ok(None));
    p.secrets.set("k", b"\0\xffone").unwrap();
    p.secrets.set("other", b"x").unwrap();
    p.secrets.set("k", b"two").unwrap();
    assert_eq!(p.secrets.get("k").unwrap().as_deref(), Some(&b"two"[..]));
    assert_eq!(v.lock().unwrap().items.len(), 2, "같은 키는 덮어쓴다");
    p.secrets.delete("k").unwrap();
    p.secrets.delete("k").unwrap();
    assert_eq!(p.secrets.get("k"), Ok(None));
    assert_eq!(p.secrets.get("other").unwrap().as_deref(), Some(&b"x"[..]));
}
