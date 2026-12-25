//! 내장 동기화 (FR-SET-079–084, 09 §7.2). 서버는 암호문과 크기, 시각만 본다.
//!
//! - 계정 마스터 키는 첫 기기가 만들고, 기기마다 그 기기의 X25519 공개 키로 감싸 서버에 둔다.
//! - 파일 이름도 숨긴다: 서버가 보는 이름은 마스터 키로 만든 값이다.
//! - 병합은 이 기기에서 키 단위로 한다 ([`x_config::merge3`]).

use std::collections::BTreeMap;

use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::aead::{Aead, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use x_config::{FileSet, MergeConflict, merge3};
use x25519_dalek::{PublicKey, StaticSecret};

use crate::{NetError, Service};

pub type Key = [u8; 32];

/// 기기 ID. 기기나 사람을 알아볼 수 있는 값에서 만들지 않는다.
pub fn new_device_id() -> String {
    random::<16>().iter().map(|b| format!("{b:02x}")).collect()
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    OsRng.fill_bytes(&mut b);
    b
}

fn derive(secret: &[u8], salt: &[u8], info: &str) -> Key {
    let mut out = [0u8; 32];
    Hkdf::<Sha256>::new(Some(salt), secret).expand(info.as_bytes(), &mut out).expect("32바이트는 항상 낼 수 있다");
    out
}

fn seal(key: &Key, aad: &[u8], plain: &[u8]) -> Vec<u8> {
    let n: [u8; 12] = random();
    let c = Aes256Gcm::new(key.into())
        .encrypt(Nonce::from_slice(&n), Payload { msg: plain, aad })
        .expect("메모리 안의 암호화는 실패하지 않는다");
    [n.to_vec(), c].concat()
}

fn open(key: &Key, aad: &[u8], blob: &[u8]) -> Option<Vec<u8>> {
    let (n, c) = blob.split_at_checked(12)?;
    Aes256Gcm::new(key.into()).decrypt(Nonce::from_slice(n), Payload { msg: c, aad }).ok()
}

/// 마스터 키를 상대 기기의 공개 키로 감싼다.
fn wrap(master: &Key, to: &PublicKey) -> String {
    let e = StaticSecret::from(random::<32>());
    let ep = PublicKey::from(&e);
    let k = derive(e.diffie_hellman(to).as_bytes(), &[ep.as_bytes().as_slice(), to.as_bytes()].concat(), "x-sync-wrap");
    B64.encode([ep.as_bytes().to_vec(), seal(&k, b"master", master)].concat())
}

fn unwrap(blob: &str, me: &StaticSecret) -> Option<Key> {
    let b = B64.decode(blob).ok()?;
    let (ep, c) = b.split_at_checked(32)?;
    let ep = PublicKey::from(<[u8; 32]>::try_from(ep).ok()?);
    let salt = [ep.as_bytes().as_slice(), PublicKey::from(me).as_bytes()].concat();
    let shared = me.diffie_hellman(&ep);
    // 약한 공개 키로 공유 비밀을 뻔하게 만드는 것을 막는다.
    if !shared.was_contributory() {
        return None;
    }
    open(&derive(shared.as_bytes(), &salt, "x-sync-wrap"), b"master", &c.to_vec())?.try_into().ok()
}

const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// 복구 키: 160비트를 헷갈리는 글자가 없는 32글자로, 네 글자씩 끊어 적는다.
fn new_recovery_key() -> String {
    let b: [u8; 20] = random();
    let mut s = String::new();
    for i in 0..32 {
        if i > 0 && i % 4 == 0 {
            s.push('-');
        }
        let bit = i * 5;
        let w = u16::from(b[bit / 8]) << 8 | u16::from(b.get(bit / 8 + 1).copied().unwrap_or(0));
        s.push(ALPHABET[usize::from(w >> (11 - bit % 8) & 31)] as char);
    }
    s
}

fn recovery_secret(k: &str) -> Key {
    let clean: String = k.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect();
    derive(clean.as_bytes(), b"", "x-sync-recovery")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SyncDevice {
    pub id: String,
    pub name: String,
    pub public_key: String,
    /// 아직 승인되지 않았으면 없다.
    #[serde(default)]
    pub wrapped: Option<String>,
}

impl SyncDevice {
    /// 두 기기의 화면에서 맞춰 볼 여섯 자리.
    pub fn code(&self) -> String {
        let k = derive(self.public_key.as_bytes(), b"", "x-sync-code");
        format!("{:06}", u32::from_be_bytes([k[0], k[1], k[2], k[3]]) % 1_000_000)
    }
}

/// 이 기기의 비밀. OS 비밀 저장소에만 둔다.
#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    pub device_id: String,
    device_name: String,
    device_key: Key,
    master: Option<Key>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity").field("joined", &self.master.is_some()).finish_non_exhaustive()
    }
}

impl Identity {
    pub fn new(device_id: &str, name: &str) -> Self {
        Self { device_id: device_id.into(), device_name: name.into(), device_key: random(), master: None }
    }

    pub fn joined(&self) -> bool {
        self.master.is_some()
    }

    fn secret(&self) -> StaticSecret {
        StaticSecret::from(self.device_key)
    }

    pub fn device(&self) -> SyncDevice {
        SyncDevice {
            id: self.device_id.clone(),
            name: self.device_name.clone(),
            public_key: B64.encode(PublicKey::from(&self.secret()).as_bytes()),
            wrapped: self.master.map(|m| wrap(&m, &PublicKey::from(&self.secret()))),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct Remote {
    rev: u64,
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    devices: Vec<SyncDevice>,
    #[serde(default)]
    recovery: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Sealed {
    name: String,
    modified_at: i64,
    /// 지운 파일이면 없다.
    body: Option<String>,
}

/// 기기에 남기는 동기화 상태. 비밀은 없다.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SyncState {
    pub rev: u64,
    /// 마지막으로 서버와 맞춘 내용 (3방향 병합의 공통 조상).
    #[serde(default)]
    pub base: BTreeMap<String, String>,
}

/// 한 번 맞춘 결과. 호출 쪽이 `write`를 백업한 뒤 쓴다.
#[derive(Debug, Default)]
pub struct Synced {
    pub write: BTreeMap<String, Option<String>>,
    pub conflicts: Vec<MergeConflict>,
    pub pushed: usize,
    pub state: SyncState,
}

/// 로그인한 연결. `bearer`는 Pro 라이선스 토큰이다.
#[derive(Debug, Clone, Copy)]
pub struct Client<'a> {
    pub service: &'a Service,
    pub bearer: &'a str,
}

impl Client<'_> {
    fn call(&self, op: &str, body: serde_json::Value) -> Result<serde_json::Value, NetError> {
        self.service.post(&format!("/v1/sync/{op}"), Some(self.bearer), &body)
    }

    fn remote(&self) -> Result<Remote, NetError> {
        serde_json::from_value(self.call("get", json!({}))?).map_err(|_| NetError::BadResponse)
    }

    /// 첫 기기. 복구 키를 돌려준다. 화면에 한 번 보여 주고 어디에도 저장하지 않는다.
    pub fn create(&self, me: &mut Identity) -> Result<String, NetError> {
        let mut next = me.clone();
        let master = random();
        next.master = Some(master);
        let key = new_recovery_key();
        let recovery = B64.encode(seal(&recovery_secret(&key), b"recovery", &master));
        self.call("setup", json!({ "device": next.device(), "recovery": recovery }))?;
        *me = next;
        Ok(key)
    }

    /// 새 복구 키를 만든다. 전의 것은 못 쓰게 된다.
    pub fn renew_recovery(&self, me: &Identity) -> Result<String, NetError> {
        let master = me.master.ok_or(NetError::Untrusted)?;
        let key = new_recovery_key();
        let blob = B64.encode(seal(&recovery_secret(&key), b"recovery", &master));
        self.call("recovery", json!({ "recovery": blob }))?;
        Ok(key)
    }

    pub fn join_with_recovery(&self, me: &mut Identity, key: &str) -> Result<(), NetError> {
        let blob = self.remote()?.recovery.ok_or(NetError::BadResponse)?;
        let blob = B64.decode(blob).map_err(|_| NetError::BadResponse)?;
        let master = open(&recovery_secret(key), b"recovery", &blob).ok_or(NetError::Untrusted)?;
        let mut next = me.clone();
        next.master = Some(master.try_into().map_err(|_| NetError::Untrusted)?);
        self.call("device", json!({ "device": next.device() }))?;
        *me = next;
        Ok(())
    }

    /// 기존 기기의 승인을 기다리는 기기로 올린다.
    pub fn request_join(&self, me: &Identity) -> Result<String, NetError> {
        let d = me.device();
        self.call("device", json!({ "device": d }))?;
        Ok(d.code())
    }

    /// 승인됐는지 본다.
    pub fn finish_join(&self, me: &mut Identity) -> Result<bool, NetError> {
        let r = self.remote()?;
        let Some(w) = r.devices.into_iter().find(|d| d.id == me.device_id).and_then(|d| d.wrapped) else {
            return Ok(false);
        };
        me.master = Some(unwrap(&w, &me.secret()).ok_or(NetError::Untrusted)?);
        Ok(true)
    }

    pub fn devices(&self) -> Result<Vec<SyncDevice>, NetError> {
        Ok(self.remote()?.devices)
    }

    /// 사용자가 코드를 맞춰 본 기기를 승인한다. 공개 키가 화면에 보인 것과 같아야 한다.
    pub fn approve(&self, me: &Identity, d: &SyncDevice) -> Result<(), NetError> {
        let master = me.master.ok_or(NetError::Untrusted)?;
        let k = B64.decode(&d.public_key).ok().and_then(|b| <[u8; 32]>::try_from(b).ok());
        let k = PublicKey::from(k.ok_or(NetError::BadResponse)?);
        let d = SyncDevice { wrapped: Some(wrap(&master, &k)), ..d.clone() };
        self.call("device", json!({ "device": d })).map(drop)
    }

    pub fn remove_device(&self, id: &str) -> Result<(), NetError> {
        self.call("remove", json!({ "device_id": id })).map(drop)
    }

    /// 서버의 데이터를 모두 지운다. 기기의 파일은 그대로다.
    pub fn delete_all(&self) -> Result<(), NetError> {
        self.call("delete", json!({})).map(drop)
    }

    /// 서버와 맞춘다. `modified`는 파일별 마지막 수정 시각.
    pub fn sync(
        &self,
        me: &Identity,
        st: &SyncState,
        local: &FileSet,
        modified: impl Fn(&str) -> i64,
    ) -> Result<Synced, NetError> {
        let master = me.master.ok_or(NetError::Untrusted)?;
        let (names, body) = (derive(&master, b"", "x-sync-names"), derive(&master, b"", "x-sync-files"));
        let id_of = |n: &str| derive(&names, b"", n).iter().map(|b| format!("{b:02x}")).collect::<String>();
        let mine: BTreeMap<String, String> = local
            .iter()
            .filter(|(n, _)| *n != "local.toml")
            .filter_map(|(n, b)| Some((n.clone(), String::from_utf8(b.clone()).ok()?)))
            .collect();
        for _ in 0..4 {
            let r = self.remote()?;
            if r.rev < st.rev {
                // 서버가 옛 상태를 돌려주면 지운 것이 되살아난다. 받지 않는다.
                return Err(NetError::Untrusted);
            }
            let mut theirs: BTreeMap<String, Sealed> = BTreeMap::new();
            for (id, blob) in &r.files {
                let plain = B64.decode(blob).ok().and_then(|b| open(&body, id.as_bytes(), &b));
                let s: Sealed = plain.and_then(|p| serde_json::from_slice(&p).ok()).ok_or(NetError::Untrusted)?;
                if !x_config::valid_name(&s.name) || id_of(&s.name) != *id {
                    return Err(NetError::Untrusted);
                }
                theirs.insert(s.name.clone(), s);
            }
            let mut out = Synced::default();
            let mut push = BTreeMap::new();
            let names: std::collections::BTreeSet<&String> =
                mine.keys().chain(st.base.keys()).chain(theirs.keys()).collect();
            for n in names {
                let (b, m) = (st.base.get(n), mine.get(n));
                let t = match theirs.get(n) {
                    Some(s) => s.body.as_ref(),
                    // 서버에 기록이 없으면 아직 올린 적이 없는 파일이다.
                    None => None,
                };
                let known = theirs.contains_key(n);
                let result = if m == t || (known && m == b) {
                    t.cloned()
                } else if !known || t == b {
                    m.cloned()
                } else {
                    let newer = theirs.get(n).is_some_and(|s| s.modified_at > modified(n));
                    let (Some(m), Some(t)) = (m, t) else {
                        // 한쪽은 고치고 한쪽은 지웠으면 고친 쪽을 남긴다.
                        let kept = m.or(t).cloned();
                        out.settle(n, m, t, kept, modified(n), &mut push);
                        continue;
                    };
                    match merge3(n, b.map(String::as_str).unwrap_or(""), m, t, newer)
                        .ok()
                        .filter(|_| n.ends_with(".toml"))
                    {
                        Some((text, c)) => {
                            out.conflicts.extend(c);
                            Some(text)
                        }
                        // 스크립트처럼 나눌 수 없는 파일은 나중 것이 이기고 진 쪽을 기록에 남긴다.
                        None => {
                            let (k, l) = if newer { (t, m) } else { (m, t) };
                            out.conflicts.push(MergeConflict {
                                file: n.clone(),
                                addr: vec![],
                                kept: Some(k.clone().into()),
                                lost: Some(l.clone().into()),
                            });
                            Some(k.clone())
                        }
                    }
                };
                out.settle(n, m, t, result, modified(n), &mut push);
            }
            out.pushed = push.len();
            out.state.rev = r.rev;
            if !push.is_empty() {
                let files: BTreeMap<String, String> = push
                    .iter()
                    .map(|(n, s)| {
                        let id = id_of(n);
                        let b = seal(&body, id.as_bytes(), &serde_json::to_vec(s).unwrap_or_default());
                        (id, B64.encode(b))
                    })
                    .collect();
                match self.call("put", json!({ "base_rev": r.rev, "files": files })) {
                    // 그 사이 다른 기기가 올렸다. 처음부터 다시 맞춘다.
                    Err(NetError::Status(409, _)) => continue,
                    r => out.state.rev = r?["rev"].as_u64().ok_or(NetError::BadResponse)?,
                }
            }
            return Ok(out);
        }
        Err(NetError::Offline)
    }
}

impl Synced {
    fn settle(
        &mut self,
        n: &str,
        mine: Option<&String>,
        theirs: Option<&String>,
        result: Option<String>,
        at: i64,
        push: &mut BTreeMap<String, Sealed>,
    ) {
        if result.as_ref() != mine {
            self.write.insert(n.into(), result.clone());
        }
        if result.as_ref() != theirs {
            push.insert(n.into(), Sealed { name: n.into(), modified_at: at, body: result.clone() });
        }
        if let Some(r) = result {
            self.state.base.insert(n.into(), r);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping_and_recovery_keys() {
        let me = StaticSecret::from([3; 32]);
        let w = wrap(&[9; 32], &PublicKey::from(&me));
        assert_eq!(unwrap(&w, &me), Some([9; 32]));
        assert_eq!(unwrap(&w, &StaticSecret::from([4; 32])), None);
        let (a, b) = (new_recovery_key(), new_recovery_key());
        assert!(a != b && a.len() == 39 && a.split('-').all(|p| p.len() == 4), "{a}");
        assert_eq!(recovery_secret(&a), recovery_secret(&a.to_lowercase().replace('-', " ")));
        let blob = seal(&[1; 32], b"a", b"x");
        assert_eq!(open(&[1; 32], b"b", &blob), None, "이름이 다른 자리에 옮겨 붙일 수 없다");
    }
}
