//! 시험용 로컬 서버. 실제 서버의 규칙(기기 3대, 개정 번호 확인)을 흉내 낸다.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{Value, json};
use x_license::{COMPAT_CONTEXT, Claims, Kind, LICENSE_CONTEXT, SigningKey, UPDATE_CONTEXT, sign_for_test};

use crate::update::Release;

pub struct State {
    pub license_key: SigningKey,
    pub update_key: SigningKey,
    pub now: i64,
    pub kind: Kind,
    pub revoked: bool,
    pub devices: Vec<Value>,
    pub releases: BTreeMap<String, Release>,
    pub files: BTreeMap<String, Vec<u8>>,
    pub sync: Value,
    /// 받은 요청 (경로, 본문). 무엇이 나갔는지 확인할 때 쓴다.
    pub log: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct MockServer {
    pub url: String,
    pub state: Arc<Mutex<State>>,
}

impl std::fmt::Debug for MockServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockServer").field("url", &self.url).finish_non_exhaustive()
    }
}

pub const GOOD_KEY: &str = "GOOD-KEY1-2345";

impl MockServer {
    pub fn start(now: i64) -> Self {
        let l = TcpListener::bind("127.0.0.1:0").expect("포트");
        let url = format!("http://{}", l.local_addr().expect("주소"));
        let state = Arc::new(Mutex::new(State {
            license_key: SigningKey::from_bytes(&[11; 32]),
            update_key: SigningKey::from_bytes(&[22; 32]),
            now,
            kind: Kind::Subscription,
            revoked: false,
            devices: vec![],
            releases: BTreeMap::new(),
            files: BTreeMap::new(),
            sync: Value::Null,
            log: vec![],
        }));
        let st = state.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let st = st.clone();
                std::thread::spawn(move || serve(c, &st));
            }
        });
        Self { url, state }
    }

    pub fn trust(&self, license: &x_license::Verifier, update: &x_license::Verifier, service: &crate::Service) {
        let s = self.state.lock();
        license.trust_test_key(s.license_key.verifying_key());
        update.trust_test_key(s.update_key.verifying_key());
        service.use_test_server(&self.url);
    }

    /// 호환 표를 서명해 올린다.
    pub fn publish_compat(&self, table: &x_pal::compat::CompatTable) {
        let mut s = self.state.lock();
        let body = serde_json::to_vec(table).unwrap_or_default();
        let signed = sign_for_test(&s.update_key, COMPAT_CONTEXT, &body);
        s.files.insert("/v1/compat".into(), signed.into_bytes());
    }

    pub fn publish(&self, channel: &str, version: &str, body: &[u8], issued_at: i64) {
        use sha2::{Digest, Sha256};
        let name = format!("/files/{version}.zip");
        let r = Release {
            version: version.into(),
            channel: channel.into(),
            min_os: String::new(),
            notes: [("ko".into(), format!("{version}의 바뀐 점")), ("en".into(), format!("What’s new in {version}"))]
                .into(),
            url: format!("{}{name}", self.url),
            sha256: Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect(),
            size: body.len() as u64,
            issued_at,
        };
        let mut s = self.state.lock();
        s.files.insert(name, body.into());
        s.releases.insert(channel.into(), r);
    }
}

fn serve(c: TcpStream, st: &Mutex<State>) {
    let Ok(clone) = c.try_clone() else { return };
    let (mut r, mut w) = (BufReader::new(clone), c);
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let path = line.split(' ').nth(1).unwrap_or("/").to_string();
        let (mut len, mut bearer) = (0usize, String::new());
        loop {
            let mut h = String::new();
            if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                break;
            }
            let (k, v) = h.trim().split_once(':').unwrap_or_default();
            match k.to_ascii_lowercase().as_str() {
                "content-length" => len = v.trim().parse().unwrap_or(0),
                "authorization" => bearer = v.trim().trim_start_matches("Bearer ").into(),
                _ => {}
            }
        }
        let mut b = vec![0; len];
        if r.read_exact(&mut b).is_err() {
            return;
        }
        let (status, body) = {
            let mut s = st.lock();
            s.log.push((path.clone(), String::from_utf8_lossy(&b).into_owned()));
            route(&mut s, &path, &bearer, &serde_json::from_slice(&b).unwrap_or_default())
        };
        let head = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\n\r\n", body.len());
        if w.write_all(head.as_bytes()).and_then(|()| w.write_all(&body)).is_err() {
            return;
        }
    }
}

fn token(s: &State, device: &str) -> Vec<u8> {
    let c = Claims {
        license_id: "L-1".into(),
        device_id: device.into(),
        kind: s.kind,
        issued_at: s.now,
        expires_at: None,
        updates_until: None,
    };
    let body = serde_json::to_vec(&c).unwrap_or_default();
    json!({ "token": sign_for_test(&s.license_key, LICENSE_CONTEXT, &body) }).to_string().into_bytes()
}

fn route(s: &mut State, path: &str, bearer: &str, b: &Value) -> (u16, Vec<u8>) {
    let err = |c: u16, e: &str| (c, json!({ "error": e }).to_string().into_bytes());
    let ok = || (200, b"{}".to_vec());
    if let Some(f) = s.files.get(path) {
        return (200, f.clone());
    }
    if let Some(ch) = path.strip_prefix("/v1/update/") {
        return match s.releases.get(ch) {
            Some(r) => {
                let body = serde_json::to_vec(r).unwrap_or_default();
                (200, sign_for_test(&s.update_key, UPDATE_CONTEXT, &body).into_bytes())
            }
            None => err(404, "none"),
        };
    }
    if path == "/v1/license/activate" {
        let d = &b["device"];
        if b["key"] != GOOD_KEY {
            return err(403, "bad_key");
        }
        if !s.devices.iter().any(|x| x["id"] == d["id"]) {
            if s.devices.len() >= 3 {
                return err(409, "device_limit");
            }
            s.devices.push(d.clone());
        }
        return (200, token(s, d["id"].as_str().unwrap_or_default()));
    }
    // 나머지는 로그인이 필요하다.
    let me = {
        let v = x_license::Verifier::license();
        v.trust_test_key(s.license_key.verifying_key());
        v.open(bearer).ok().and_then(|b| serde_json::from_slice::<Claims>(&b).ok())
    };
    let Some(me) = me.filter(|_| !s.revoked) else { return err(401, "revoked") };
    let set_device = |s: &mut State, d: &Value| {
        if let Some(a) = s.sync["devices"].as_array_mut() {
            a.retain(|x| x["id"] != d["id"]);
            a.push(d.clone());
        }
    };
    match path {
        "/v1/license/refresh" => (200, token(s, &me.device_id)),
        "/v1/license/deactivate" => {
            s.devices.retain(|d| d["id"] != b["device_id"]);
            ok()
        }
        "/v1/license/devices" => (200, json!({ "devices": s.devices }).to_string().into_bytes()),
        "/v1/sync/setup" => {
            if !s.sync.is_null() {
                return err(409, "exists");
            }
            s.sync = json!({ "rev": 1, "epoch": 0, "files": {}, "devices": [b["device"]], "recovery": b["recovery"] });
            ok()
        }
        _ if s.sync.is_null() => err(404, "no_sync"),
        "/v1/sync/get" => (200, s.sync.to_string().into_bytes()),
        "/v1/sync/recovery" => {
            s.sync["recovery"] = b["recovery"].clone();
            ok()
        }
        "/v1/sync/device" => {
            set_device(s, &b["device"]);
            ok()
        }
        // 마스터 키 교체: 기기 목록, 파일, 복구 키를 한 번에 바꾼다.
        "/v1/sync/rotate" => {
            let next = s.sync["epoch"].as_u64().unwrap_or(0) + 1;
            if b["base_rev"] != s.sync["rev"] || b["epoch"] != json!(next) {
                return err(409, "stale");
            }
            for k in ["epoch", "devices", "files", "recovery"] {
                s.sync[k] = b[k].clone();
            }
            s.sync["rev"] = json!(s.sync["rev"].as_u64().unwrap_or(0) + 1);
            (200, json!({ "rev": s.sync["rev"] }).to_string().into_bytes())
        }
        "/v1/sync/delete" => {
            s.sync = Value::Null;
            ok()
        }
        "/v1/sync/put" => {
            if b["base_rev"] != s.sync["rev"] || b["epoch"] != s.sync["epoch"] {
                return err(409, "stale");
            }
            for (k, v) in b["files"].as_object().into_iter().flatten() {
                s.sync["files"][k] = v.clone();
            }
            s.sync["rev"] = json!(s.sync["rev"].as_u64().unwrap_or(0) + 1);
            (200, json!({ "rev": s.sync["rev"] }).to_string().into_bytes())
        }
        _ => err(404, "path"),
    }
}
