//! 내장 동기화 (FR-SET-079–084, 09 §7.2). 서버는 암호문과 크기, 시각만 본다.
//!
//! - 계정 마스터 키는 첫 기기가 만들고, 기기마다 그 기기의 X25519 공개 키로 감싸 서버에 둔다.
//!   감싼 쪽의 기기 키도 함께 써서, 서버가 만든 키를 받아들이지 않는다.
//! - 새 기기는 두 화면의 여섯 자리를 맞춰 승인한다. 블루투스의 숫자 비교처럼 새 기기가 난수를 먼저
//!   약속(commit)하고 나중에 밝히므로, 서버는 같은 코드가 나오는 키를 찾아 끼워 넣을 수 없다.
//! - 기기를 빼면 마스터 키를 새로 만들고 남은 기기에만 감싸며, 서버의 파일을 모두 다시 암호화한다.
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

/// 마스터 키를 감쌀 키. 일회용 키와 보낸 기기의 키를 함께 써서 보낸 쪽도 확인된다.
fn wrap_key(shared: [&[u8]; 2], ep: &PublicKey, from: &PublicKey, to: &PublicKey, epoch: u64) -> Key {
    let salt = [ep.as_bytes().as_slice(), from.as_bytes(), to.as_bytes()].concat();
    derive(&shared.concat(), &salt, &format!("x-sync-wrap:{epoch}"))
}

/// 마스터 키를 상대 기기의 공개 키로 감싼다. `epoch`는 몇 번째 마스터 키인가.
fn wrap(master: &Key, from: &StaticSecret, to: &PublicKey, epoch: u64) -> Option<String> {
    let e = StaticSecret::from(random::<32>());
    let ep = PublicKey::from(&e);
    let (one, two) = (e.diffie_hellman(to), from.diffie_hellman(to));
    if !one.was_contributory() || !two.was_contributory() {
        return None;
    }
    let k = wrap_key([one.as_bytes(), two.as_bytes()], &ep, &PublicKey::from(from), to, epoch);
    Some(B64.encode([ep.as_bytes().to_vec(), seal(&k, b"master", master)].concat()))
}

fn unwrap(blob: &str, me: &StaticSecret, from: &PublicKey, epoch: u64) -> Option<Key> {
    let b = B64.decode(blob).ok()?;
    let (ep, c) = b.split_at_checked(32)?;
    let ep = PublicKey::from(<[u8; 32]>::try_from(ep).ok()?);
    let (one, two) = (me.diffie_hellman(&ep), me.diffie_hellman(from));
    // 약한 공개 키로 공유 비밀을 뻔하게 만드는 것을 막는다.
    if !one.was_contributory() || !two.was_contributory() {
        return None;
    }
    let k = wrap_key([one.as_bytes(), two.as_bytes()], &ep, from, &PublicKey::from(me), epoch);
    open(&k, b"master", c)?.try_into().ok()
}

fn key_of(b64: &str) -> Option<PublicKey> {
    B64.decode(b64).ok().and_then(|b| <[u8; 32]>::try_from(b).ok()).map(PublicKey::from)
}

/// 새 기기가 먼저 내놓는 약속. 난수를 밝히기 전에는 공개 키와 난수를 바꿀 수 없게 묶는다.
fn commitment(id: &str, key: &PublicKey, nonce: &Key) -> String {
    B64.encode(derive(nonce, key.as_bytes(), &format!("x-sync-commit:{id}")))
}

/// 두 화면에서 맞춰 볼 여섯 자리. 양쪽의 공개 키와 난수가 모두 들어간다.
fn code(joiner: (&str, &PublicKey, &Key), host: (&str, &PublicKey, &Key)) -> String {
    let secret = [joiner.2.as_slice(), host.2].concat();
    let salt = [joiner.1.as_bytes().as_slice(), host.1.as_bytes()].concat();
    let k = derive(&secret, &salt, &format!("x-sync-code:{}:{}:{}", joiner.0.len(), joiner.0, host.0));
    format!("{:06}", u32::from_be_bytes([k[0], k[1], k[2], k[3]]) % 1_000_000)
}

/// 마스터 키를 가진 기기가 이 기기의 공개 키를 확인했다는 표시. 서버가 키를 바꿔 끼우면 맞지 않는다.
fn proof(master: &Key, id: &str, key: &str) -> String {
    B64.encode(derive(master, key.as_bytes(), &format!("x-sync-device:{id}")))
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

/// 서버에 두는 기기 하나.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncDevice {
    pub id: String,
    pub name: String,
    pub public_key: String,
    /// 승인을 기다리는 기기의 약속과, 나중에 밝히는 난수.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    /// 승인하려는 기기가 내놓은 공개 키와 난수.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<Offer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
    /// 감싼 마스터 키와 그것을 감싼 기기.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    id: String,
    public_key: String,
    nonce: String,
}

/// 화면에 보일 기기. `approved`는 마스터 키로 확인한 기기다.
#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub approved: bool,
}

/// 승인을 받는 쪽의 상태. 한 번 받은 상대의 값은 바꾸지 않는다.
#[derive(Clone, Serialize, Deserialize)]
struct Joining {
    nonce: Key,
    offer: Option<Offer>,
    /// 화면에 코드를 보였다. 그 전에는 연결하지 않는다.
    shown: bool,
}

/// 승인하는 쪽이 붙잡아 둔 새 기기의 값.
#[derive(Clone, Serialize, Deserialize)]
struct Pairing {
    public_key: String,
    commit: String,
    nonce: Key,
    /// 상대가 난수를 밝혀 화면에 코드를 보였다.
    shown: bool,
}

/// 이 기기의 비밀. OS 비밀 저장소에만 둔다.
#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    pub device_id: String,
    device_name: String,
    device_key: Key,
    master: Option<Key>,
    /// 마스터 키를 바꾼 횟수.
    #[serde(default)]
    epoch: u64,
    /// 확인한 다른 기기의 공개 키. 새 마스터 키는 이 기기들이 보낸 것만 받는다.
    #[serde(default)]
    peers: BTreeMap<String, String>,
    #[serde(default)]
    joining: Option<Joining>,
    #[serde(default)]
    pairing: BTreeMap<String, Pairing>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity").field("joined", &self.master.is_some()).finish_non_exhaustive()
    }
}

impl Identity {
    pub fn new(device_id: &str, name: &str) -> Self {
        Self {
            device_id: device_id.into(),
            device_name: name.into(),
            device_key: random(),
            master: None,
            epoch: 0,
            peers: BTreeMap::new(),
            joining: None,
            pairing: BTreeMap::new(),
        }
    }

    pub fn joined(&self) -> bool {
        self.master.is_some()
    }

    /// 다른 기기의 승인을 기다리는 중.
    pub fn joining(&self) -> bool {
        self.joining.is_some()
    }

    fn secret(&self) -> StaticSecret {
        StaticSecret::from(self.device_key)
    }

    fn public(&self) -> PublicKey {
        PublicKey::from(&self.secret())
    }

    /// 서버에 올릴 이 기기.
    fn device(&self) -> SyncDevice {
        let public_key = B64.encode(self.public().as_bytes());
        SyncDevice {
            id: self.device_id.clone(),
            name: self.device_name.clone(),
            proof: self.master.map(|m| proof(&m, &self.device_id, &public_key)),
            wrapped: self.master.and_then(|m| wrap(&m, &self.secret(), &self.public(), self.epoch)),
            by: self.master.map(|_| self.device_id.clone()),
            public_key,
            ..Default::default()
        }
    }

    fn verified(&self, d: &SyncDevice) -> bool {
        self.master.is_some_and(|m| d.proof.as_deref() == Some(&proof(&m, &d.id, &d.public_key)))
    }

    /// 확인된 기기들의 공개 키를 기억한다.
    fn learn(&mut self, devices: &[SyncDevice]) {
        for d in devices.iter().filter(|d| d.id != self.device_id) {
            if self.verified(d) {
                self.peers.insert(d.id.clone(), d.public_key.clone());
            }
        }
    }

    /// 감싼 마스터 키를 연다. 이미 아는 기기나 자신이 보낸 것만 받는다.
    fn open_master(&self, d: &SyncDevice, epoch: u64) -> Option<Key> {
        let by = d.by.as_ref()?;
        let from = if *by == self.device_id { self.public() } else { key_of(self.peers.get(by)?)? };
        unwrap(d.wrapped.as_ref()?, &self.secret(), &from, epoch)
    }
}

#[derive(Debug, Default, Deserialize)]
struct Remote {
    rev: u64,
    #[serde(default)]
    epoch: u64,
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    devices: Vec<SyncDevice>,
    #[serde(default)]
    recovery: Option<String>,
}

/// 마스터 키에서 나온, 파일 이름과 내용을 다루는 키.
struct Vault {
    names: Key,
    body: Key,
}

impl Vault {
    fn new(master: &Key) -> Self {
        Self { names: derive(master, b"", "x-sync-names"), body: derive(master, b"", "x-sync-files") }
    }

    fn id(&self, name: &str) -> String {
        derive(&self.names, b"", name).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn seal<'a>(&self, files: impl IntoIterator<Item = (&'a String, &'a Sealed)>) -> BTreeMap<String, String> {
        let one = |(n, s): (&String, &Sealed)| {
            let id = self.id(n);
            let b = seal(&self.body, id.as_bytes(), &serde_json::to_vec(s).unwrap_or_default());
            (id, B64.encode(b))
        };
        files.into_iter().map(one).collect()
    }

    fn open(&self, files: &BTreeMap<String, String>) -> Result<BTreeMap<String, Sealed>, NetError> {
        let mut out = BTreeMap::new();
        for (id, blob) in files {
            let plain = B64.decode(blob).ok().and_then(|b| open(&self.body, id.as_bytes(), &b));
            let s: Sealed = plain.and_then(|p| serde_json::from_slice(&p).ok()).ok_or(NetError::Untrusted)?;
            if !x_config::valid_name(&s.name) || self.id(&s.name) != *id {
                return Err(NetError::Untrusted);
            }
            out.insert(s.name.clone(), s);
        }
        Ok(out)
    }
}

fn recovery_blob(key: &str, master: &Key) -> String {
    B64.encode(seal(&recovery_secret(key), b"recovery", master))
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

    fn put_device(&self, d: &SyncDevice) -> Result<(), NetError> {
        self.call("device", json!({ "device": d })).map(drop)
    }

    /// 첫 기기. 복구 키를 돌려준다. 화면에 한 번 보여 주고 어디에도 저장하지 않는다.
    pub fn create(&self, me: &mut Identity) -> Result<String, NetError> {
        let mut next = Identity::new(&me.device_id, &me.device_name);
        let master = random();
        next.master = Some(master);
        let key = new_recovery_key();
        self.call("setup", json!({ "device": next.device(), "recovery": recovery_blob(&key, &master) }))?;
        *me = next;
        Ok(key)
    }

    /// 새 복구 키를 만든다. 전의 것은 못 쓰게 된다.
    pub fn renew_recovery(&self, me: &mut Identity) -> Result<String, NetError> {
        // 옛 마스터 키를 담은 복구 키를 내주지 않는다.
        self.catch_up(me)?;
        let key = new_recovery_key();
        let blob = recovery_blob(&key, &me.master.ok_or(NetError::Untrusted)?);
        self.call("recovery", json!({ "recovery": blob }))?;
        Ok(key)
    }

    pub fn join_with_recovery(&self, me: &mut Identity, key: &str) -> Result<(), NetError> {
        let r = self.remote()?;
        let blob = B64.decode(r.recovery.ok_or(NetError::BadResponse)?).map_err(|_| NetError::BadResponse)?;
        let master = open(&recovery_secret(key), b"recovery", &blob).ok_or(NetError::Untrusted)?;
        let mut next = me.clone();
        next.master = Some(master.try_into().map_err(|_| NetError::Untrusted)?);
        (next.epoch, next.joining) = (r.epoch, None);
        next.learn(&r.devices);
        self.put_device(&next.device())?;
        *me = next;
        Ok(())
    }

    /// 기존 기기의 승인을 기다리는 기기로 올린다. 난수는 아직 밝히지 않고 약속만 보낸다.
    pub fn request_join(&self, me: &mut Identity) -> Result<(), NetError> {
        let mut next = me.clone();
        let nonce = random();
        next.master = None;
        next.joining = Some(Joining { nonce, offer: None, shown: false });
        let commit = Some(commitment(&next.device_id, &next.public(), &nonce));
        self.put_device(&SyncDevice { commit, ..next.device() })?;
        *me = next;
        Ok(())
    }

    /// 승인하려는 기기의 값을 받아 둔다. 아직이면 거짓. 참이면 호출 쪽이 `me`를 저장한 뒤 [`Self::join_code`]를
    /// 부른다. 저장하기 전에 난수를 밝히면, 응답을 끊은 서버가 코드가 같은 다른 값을 다시 내밀 수 있다.
    pub fn pin_offer(&self, me: &mut Identity) -> Result<bool, NetError> {
        let j = me.joining.as_mut().ok_or(NetError::BadResponse)?;
        if j.offer.is_none() {
            let d = self.remote()?.devices.into_iter().find(|d| d.id == me.device_id).ok_or(NetError::Removed)?;
            j.offer = d.offer;
        }
        Ok(j.offer.is_some())
    }

    /// 난수를 밝히고, 상대 기기에도 보여야 할 코드를 준다.
    pub fn join_code(&self, me: &mut Identity) -> Result<String, NetError> {
        let mut j = me.joining.clone().ok_or(NetError::BadResponse)?;
        let o = j.offer.clone().ok_or(NetError::BadResponse)?;
        let host = key_of(&o.public_key).ok_or(NetError::Untrusted)?;
        let theirs: Key = B64.decode(&o.nonce).ok().and_then(|b| b.try_into().ok()).ok_or(NetError::Untrusted)?;
        let d = self.remote()?.devices.into_iter().find(|d| d.id == me.device_id).ok_or(NetError::Removed)?;
        if d.nonce.is_none() && d.wrapped.is_none() {
            let commit = Some(commitment(&me.device_id, &me.public(), &j.nonce));
            let nonce = Some(B64.encode(j.nonce));
            self.put_device(&SyncDevice { commit, nonce, offer: Some(o.clone()), ..me.device() })?;
        }
        let text = code((&me.device_id, &me.public(), &j.nonce), (&o.id, &host, &theirs));
        j.shown = true;
        me.joining = Some(j);
        Ok(text)
    }

    /// 사용자가 이 기기에서도 코드가 같다고 한 뒤에 부른다. 코드에 들어간 그 기기가 감싼 키만 받는다.
    /// 아직 승인되지 않았으면 거짓.
    pub fn finish_join(&self, me: &mut Identity) -> Result<bool, NetError> {
        let o = me.joining.as_ref().filter(|j| j.shown).and_then(|j| j.offer.clone()).ok_or(NetError::Untrusted)?;
        let host = key_of(&o.public_key).ok_or(NetError::Untrusted)?;
        let r = self.remote()?;
        let d = r.devices.iter().find(|d| d.id == me.device_id).ok_or(NetError::Removed)?;
        let Some(w) = &d.wrapped else { return Ok(false) };
        me.master = Some(unwrap(w, &me.secret(), &host, r.epoch).ok_or(NetError::Untrusted)?);
        (me.epoch, me.joining) = (r.epoch, None);
        me.peers.insert(o.id, o.public_key);
        me.learn(&r.devices);
        Ok(true)
    }

    /// 화면에 보일 기기 목록.
    pub fn devices(&self, me: &mut Identity) -> Result<Vec<Peer>, NetError> {
        let r = self.remote()?;
        me.learn(&r.devices);
        let peer = |d: SyncDevice| Peer { approved: me.verified(&d), id: d.id, name: d.name };
        Ok(r.devices.into_iter().map(peer).collect())
    }

    /// 승인을 청한 기기와 코드를 맞춘다. 상대가 아직 난수를 밝히지 않았으면 없다.
    pub fn check_request(&self, me: &mut Identity, id: &str) -> Result<Option<String>, NetError> {
        if !me.joined() {
            return Err(NetError::Untrusted);
        }
        let d = self.remote()?.devices.into_iter().find(|d| d.id == id).ok_or(NetError::BadResponse)?;
        let commit = d.commit.clone().ok_or(NetError::BadResponse)?;
        let public = key_of(&d.public_key).ok_or(NetError::BadResponse)?;
        let same = me.pairing.get(id).filter(|p| p.public_key == d.public_key && p.commit == commit).cloned();
        let Some(mut p) = same else {
            // 처음 보거나 새로 청한 것이다. 이때의 키와 약속을 붙잡고 내 난수를 보낸다.
            let nonce = random();
            let p = Pairing { public_key: d.public_key.clone(), commit, nonce, shown: false };
            let public_key = B64.encode(me.public().as_bytes());
            let offer = Offer { id: me.device_id.clone(), public_key, nonce: B64.encode(nonce) };
            self.put_device(&SyncDevice { offer: Some(offer), nonce: None, ..d })?;
            me.pairing.insert(id.into(), p);
            return Ok(None);
        };
        let Some(n) = &d.nonce else { return Ok(None) };
        let theirs: Option<Key> = B64.decode(n).ok().and_then(|b| b.try_into().ok());
        let Some(theirs) = theirs.filter(|n| commitment(id, &public, n) == p.commit) else {
            me.pairing.remove(id);
            return Err(NetError::Untrusted);
        };
        p.shown = true;
        let text = code((id, &public, &theirs), (&me.device_id, &me.public(), &p.nonce));
        me.pairing.insert(id.into(), p);
        Ok(Some(text))
    }

    /// 사용자가 코드를 맞춰 본 기기를 승인한다. 그때의 공개 키로만 감싸고, 서버의 것이 달라졌으면 거절한다.
    pub fn approve(&self, me: &mut Identity, id: &str) -> Result<(), NetError> {
        let master = me.master.ok_or(NetError::Untrusted)?;
        let p = me.pairing.get(id).filter(|p| p.shown).cloned().ok_or(NetError::Untrusted)?;
        let r = self.remote()?;
        let d = r.devices.into_iter().find(|d| d.id == id).ok_or(NetError::BadResponse)?;
        if d.public_key != p.public_key || d.commit.as_ref() != Some(&p.commit) || r.epoch != me.epoch {
            me.pairing.remove(id);
            return Err(NetError::Untrusted);
        }
        let to = key_of(&p.public_key).ok_or(NetError::Untrusted)?;
        let d = SyncDevice {
            proof: Some(proof(&master, id, &p.public_key)),
            wrapped: Some(wrap(&master, &me.secret(), &to, me.epoch).ok_or(NetError::Untrusted)?),
            by: Some(me.device_id.clone()),
            ..d
        };
        self.put_device(&d)?;
        me.pairing.remove(id);
        me.peers.insert(id.into(), p.public_key);
        Ok(())
    }

    /// 다른 기기가 마스터 키를 바꿨으면 새 것을 받는다. 바뀌었으면 참. 호출 쪽이 `me`를 저장한다.
    pub fn catch_up(&self, me: &mut Identity) -> Result<bool, NetError> {
        let r = self.remote()?;
        let d = r.devices.iter().find(|d| d.id == me.device_id).ok_or(NetError::Removed)?;
        if r.epoch < me.epoch {
            return Err(NetError::Untrusted);
        }
        let newer = r.epoch > me.epoch;
        if newer {
            me.master = Some(me.open_master(d, r.epoch).ok_or(NetError::Untrusted)?);
            me.epoch = r.epoch;
            me.pairing.clear();
        }
        me.learn(&r.devices);
        Ok(newer)
    }

    /// 기기를 빼고 마스터 키를 바꾼다. 빠진 기기가 가진 키로는 앞으로의 내용을 읽을 수 없다.
    /// 복구 키도 새로 만들어 돌려준다. `seen`은 마지막으로 맞춘 개정 번호.
    pub fn remove_device(&self, me: &mut Identity, id: &str, seen: u64) -> Result<String, NetError> {
        if id == me.device_id {
            return Err(NetError::BadResponse);
        }
        self.catch_up(me)?;
        let old = me.master.ok_or(NetError::Untrusted)?;
        for _ in 0..4 {
            let r = self.remote()?;
            if r.rev < seen || r.epoch != me.epoch {
                return Err(NetError::Untrusted);
            }
            let mut next = me.clone();
            let master = random();
            next.master = Some(master);
            next.epoch = r.epoch + 1;
            next.peers.remove(id);
            next.pairing.clear();
            let mut devices = Vec::new();
            for d in r.devices.iter().filter(|d| d.id != id) {
                // 옛 마스터 키로 확인되지 않는 기기에는 새 키를 주지 않는다. 승인을 기다리는 것은 그대로 둔다.
                devices.push(match key_of(&d.public_key).filter(|_| me.verified(d)) {
                    Some(to) => SyncDevice {
                        id: d.id.clone(),
                        name: d.name.clone(),
                        public_key: d.public_key.clone(),
                        proof: Some(proof(&master, &d.id, &d.public_key)),
                        wrapped: Some(wrap(&master, &me.secret(), &to, next.epoch).ok_or(NetError::Untrusted)?),
                        by: Some(me.device_id.clone()),
                        ..Default::default()
                    },
                    None => SyncDevice { proof: None, wrapped: None, by: None, ..d.clone() },
                });
            }
            let files = Vault::new(&master).seal(&Vault::new(&old).open(&r.files)?);
            let key = new_recovery_key();
            let body = json!({
                "base_rev": r.rev, "epoch": next.epoch, "devices": devices, "files": files,
                "recovery": recovery_blob(&key, &master),
            });
            match self.call("rotate", body) {
                // 그 사이 다른 기기가 올렸다. 새 내용으로 다시 암호화한다.
                Err(NetError::Status(409, _)) => continue,
                Err(e) => return Err(e),
                Ok(_) => {
                    *me = next;
                    return Ok(key);
                }
            }
        }
        Err(NetError::Offline)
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
        let vault = Vault::new(&master);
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
            if r.epoch != me.epoch {
                // 그 사이 마스터 키가 바뀌었다. 다음 번에 새 키를 받고 맞춘다.
                return Err(NetError::Offline);
            }
            let theirs = vault.open(&r.files)?;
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
                let files = vault.seal(&push);
                match self.call("put", json!({ "base_rev": r.rev, "epoch": me.epoch, "files": files })) {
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
        let (me, from) = (StaticSecret::from([3; 32]), StaticSecret::from([5; 32]));
        let w = wrap(&[9; 32], &from, &PublicKey::from(&me), 2).unwrap();
        let sender = PublicKey::from(&from);
        assert_eq!(unwrap(&w, &me, &sender, 2), Some([9; 32]));
        assert_eq!(unwrap(&w, &StaticSecret::from([4; 32]), &sender, 2), None);
        assert_eq!(unwrap(&w, &me, &PublicKey::from(&StaticSecret::from([6; 32])), 2), None, "보낸 기기도 확인한다");
        assert_eq!(unwrap(&w, &me, &sender, 1), None, "옛 키를 새 키로 속일 수 없다");
        assert!(wrap(&[9; 32], &from, &PublicKey::from([0; 32]), 0).is_none(), "약한 공개 키");
        let (a, b) = (new_recovery_key(), new_recovery_key());
        assert!(a != b && a.len() == 39 && a.split('-').all(|p| p.len() == 4), "{a}");
        assert_eq!(recovery_secret(&a), recovery_secret(&a.to_lowercase().replace('-', " ")));
        let blob = seal(&[1; 32], b"a", b"x");
        assert_eq!(open(&[1; 32], b"b", &blob), None, "이름이 다른 자리에 옮겨 붙일 수 없다");
    }
}
