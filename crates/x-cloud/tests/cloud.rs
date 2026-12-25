//! 로컬 모의 서버로 하는 클라이언트 시험.

use std::collections::BTreeMap;

use x_cloud::mock::{GOOD_KEY, MockServer};
use x_cloud::sync::{Client, Identity, SyncState};
use x_cloud::{NetError, Service, license, update};
use x_config::FileSet;
use x_license::Verifier;

const DAY: i64 = 86_400;

fn rig() -> (MockServer, Service, Verifier, Verifier) {
    let m = MockServer::start(1000 * DAY);
    let (s, l, u) = (Service::default(), Verifier::license(), Verifier::update());
    m.trust(&l, &u, &s);
    (m, s, l, u)
}

#[test]
fn fr_set_093_094_activation_devices_and_refresh() {
    let (m, s, v, _) = rig();
    let t = license::activate(&s, GOOD_KEY, "d1", "책상").unwrap();
    assert_eq!(v.claims(&t, "d1").unwrap().issued_at, 1000 * DAY);
    assert_eq!(license::activate(&s, "BAD", "d1", ""), Err(NetError::Status(403, "bad_key".into())));
    license::activate(&s, GOOD_KEY, "d2", "").unwrap();
    license::activate(&s, GOOD_KEY, "d3", "").unwrap();
    assert_eq!(license::activate(&s, GOOD_KEY, "d4", ""), Err(NetError::Status(409, "device_limit".into())));
    license::deactivate(&s, &t, "d2").unwrap();
    assert_eq!(license::devices(&s, &t).unwrap().len(), 2);
    license::activate(&s, GOOD_KEY, "d4", "").unwrap();
    m.state.lock().now += 8 * DAY;
    let t2 = license::refresh(&s, &t).unwrap();
    assert_eq!(v.claims(&t2, "d1").unwrap().issued_at, 1008 * DAY);
}

#[test]
fn fr_set_090_update_is_signed_and_never_goes_back() {
    let (m, s, _, v) = rig();
    let d = tempfile::tempdir().unwrap();
    m.publish("stable", "1.1.0", b"new app", 50);
    let (r, at) = update::check(&s, &v, "stable", "1.0.0", 0).unwrap();
    let r = r.unwrap();
    let mut seen = 0.0;
    let p = update::fetch(&s, &r, d.path(), |f| {
        seen = f;
        true
    })
    .unwrap();
    assert_eq!((std::fs::read(p).unwrap(), seen), (b"new app".to_vec(), 1.0));
    assert_eq!(update::check(&s, &v, "stable", "1.1.0", at).unwrap().0, None);
    assert_eq!(update::check(&s, &v, "stable", "1.2.0", at).unwrap().0, None, "낮은 버전은 새 버전이 아니다");
    assert_eq!(update::check(&s, &v, "stable", "1.0.0", 51).unwrap_err(), NetError::Untrusted, "옛 매니페스트 재전송");
    // 다른 채널의 것을 돌려주거나 다른 키로 서명하면 거절한다.
    let stable = m.state.lock().releases["stable"].clone();
    m.state.lock().releases.insert("beta".into(), stable);
    assert_eq!(update::check(&s, &v, "beta", "1.0.0", 0).unwrap_err(), NetError::Untrusted);
    assert_eq!(update::check(&s, &Verifier::license(), "stable", "1.0.0", 0).unwrap_err(), NetError::Untrusted);
    // 내용이 바뀐 파일과 취소는 흔적을 남기지 않는다.
    m.publish("stable", "1.3.0", b"good", 60);
    let r = update::check(&s, &v, "stable", "1.0.0", 0).unwrap().0.unwrap();
    assert_eq!(update::fetch(&s, &r, d.path(), |_| false).unwrap_err(), NetError::Cancelled);
    m.state.lock().files.insert("/files/1.3.0.zip".into(), b"evil".to_vec());
    assert_eq!(update::fetch(&s, &r, d.path(), |_| true).unwrap_err(), NetError::Untrusted);
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
}

struct Dev {
    id: Identity,
    st: SyncState,
    files: FileSet,
    at: i64,
}

impl Dev {
    fn new(id: &str, files: &[(&str, &str)]) -> Self {
        let files = files.iter().map(|(n, b)| (n.to_string(), b.as_bytes().to_vec())).collect();
        Self { id: Identity::new(id, id), st: SyncState::default(), files, at: 0 }
    }
    fn set(&mut self, n: &str, b: &str, at: i64) {
        self.files.insert(n.into(), b.into());
        self.at = at;
    }
    fn text(&self, n: &str) -> String {
        self.files.get(n).map(|b| String::from_utf8(b.clone()).unwrap()).unwrap_or_default()
    }
    fn sync(&mut self, c: Client) -> usize {
        let r = c.sync(&self.id, &self.st, &self.files, |_| self.at).unwrap();
        for (n, b) in r.write {
            match b {
                Some(b) => self.files.insert(n, b.into_bytes()),
                None => self.files.remove(&n),
            };
        }
        self.st = r.state;
        r.conflicts.len()
    }
}

#[test]
fn fr_set_079_082_two_devices_end_to_end() {
    let (m, s, _, _) = rig();
    let t = license::activate(&s, GOOD_KEY, "a", "A").unwrap();
    let c = Client { service: &s, bearer: &t };
    let mut a =
        Dev::new("a", &[("config.toml", "[window]\ngap = 1\nouter = 1\n"), ("local.toml", "x = \"비밀기기\"\n")]);
    let key = c.create(&mut a.id).unwrap();
    assert_eq!(a.sync(c), 0);

    // 복구 키로 참여한다. 틀린 키는 안 된다.
    let mut b = Dev::new("b", &[]);
    assert_eq!(c.join_with_recovery(&mut b.id, "AAAA-BBBB"), Err(NetError::Untrusted));
    assert!(!b.id.joined());
    c.join_with_recovery(&mut b.id, &key.to_lowercase()).unwrap();
    b.sync(c);
    assert_eq!(b.text("config.toml"), a.text("config.toml"));
    assert!(!b.files.contains_key("local.toml"));

    // 다른 키는 합치고, 같은 키는 나중 것이 이긴다.
    a.set("config.toml", "[window]\ngap = 2\nouter = 1\n", 10);
    b.set("config.toml", "[window]\ngap = 1\nouter = 9\n", 20);
    a.sync(c);
    assert_eq!(b.sync(c), 0);
    a.sync(c);
    assert_eq!(a.text("config.toml"), "[window]\ngap = 2\nouter = 9\n");
    a.set("config.toml", "[window]\ngap = 5\nouter = 9\n", 30);
    b.set("config.toml", "[window]\ngap = 6\nouter = 9\n", 40);
    a.sync(c);
    assert_eq!(b.sync(c), 1);
    a.sync(c);
    assert!(a.text("config.toml").contains("gap = 6") && a.files.get("config.toml") == b.files.get("config.toml"));

    // 지우기도 전해지고, 되살아나지 않는다.
    a.set("rules.toml", "[[rule]]\nid = \"r\"\n", 50);
    a.sync(c);
    b.sync(c);
    assert!(b.files.contains_key("rules.toml"));
    b.files.remove("rules.toml");
    b.sync(c);
    a.sync(c);
    b.sync(c);
    assert!(!a.files.contains_key("rules.toml") && !b.files.contains_key("rules.toml"));

    // 서버로 간 것에는 파일 이름, 내용, 키가 없다.
    let sent: String = m.state.lock().log.iter().map(|(_, b)| b.clone()).collect();
    for word in ["config.toml", "window", "비밀기기", &key, "gap"] {
        assert!(!sent.contains(word), "{word}");
    }
}

#[test]
fn fr_set_079_approve_by_code_and_reject_rollback() {
    let (m, s, _, _) = rig();
    let t = license::activate(&s, GOOD_KEY, "a", "A").unwrap();
    let c = Client { service: &s, bearer: &t };
    let mut a = Dev::new("a", &[("keymap.toml", "[bindings]\na = \"1\"\n")]);
    c.create(&mut a.id).unwrap();
    let old = m.state.lock().sync.clone();
    a.sync(c);

    let mut b = Dev::new("b", &[]);
    let code = c.request_join(&b.id).unwrap();
    assert!(!c.finish_join(&mut b.id).unwrap());
    let pending: Vec<_> = c.devices().unwrap().into_iter().filter(|d| d.wrapped.is_none()).collect();
    assert_eq!((pending.len(), pending[0].code()), (1, code));
    c.approve(&a.id, &pending[0]).unwrap();
    assert!(c.finish_join(&mut b.id).unwrap());
    b.sync(c);
    assert_eq!(b.text("keymap.toml"), a.text("keymap.toml"));

    // 옛 상태를 돌려주는 서버, 자리를 바꿔 넣는 서버는 믿지 않는다.
    let now = std::mem::replace(&mut m.state.lock().sync, old);
    assert_eq!(c.sync(&a.id, &a.st, &a.files, |_| 0).unwrap_err(), NetError::Untrusted);
    m.state.lock().sync = now;
    let blob: BTreeMap<String, String> = serde_json::from_value(m.state.lock().sync["files"].clone()).unwrap();
    m.state.lock().sync["files"]["00"] = blob.values().next().unwrap().clone().into();
    assert_eq!(c.sync(&a.id, &a.st, &a.files, |_| 0).unwrap_err(), NetError::Untrusted);
    c.delete_all().unwrap();
    assert_eq!(c.devices().unwrap_err(), NetError::Status(404, "no_sync".into()));
}
