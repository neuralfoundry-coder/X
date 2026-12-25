//! 라이선스 토큰: 서버가 Ed25519로 서명하고 앱이 내장 공개 키로 오프라인 검증한다 (ADR-009, 14 §3).
//!
//! 공개 키는 빌드할 때 `X_LICENSE_PUBKEY`(base64, 키를 바꿀 때를 위해 쉼표로 여러 개)로만 들어온다. 없으면 어떤 토큰도 통과하지 못한다.
//! 실행 중에 키를 바꾸거나 검증을 건너뛰는 길은 제품 빌드에 없다.
#![forbid(unsafe_code)]

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, VerifyingKey};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

const DAY: i64 = 86_400;
/// 구독 토큰을 다시 받는 주기와, 받지 못해도 봐주는 기간 (14 §3).
pub const REFRESH_DAYS: i64 = 7;
pub const GRACE_DAYS: i64 = 30;
/// 토큰 길이 상한.
const MAX_TOKEN: usize = 8 * 1024;

/// 서명 두 종류를 섞어 쓰지 못하게 앞에 붙이는 문맥.
pub const LICENSE_CONTEXT: &[u8] = b"x-license-v1\0";
pub const UPDATE_CONTEXT: &[u8] = b"x-update-v1\0";
pub const COMPAT_CONTEXT: &[u8] = b"x-compat-v1\0";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Subscription,
    Perpetual,
    Trial,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claims {
    pub license_id: String,
    /// 이 토큰을 쓸 수 있는 기기.
    pub device_id: String,
    pub kind: Kind,
    pub issued_at: i64,
    /// 구독·체험이 끝나는 시각.
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// 영구 라이선스: 이 시각까지 나온 버전에서 쓸 수 있다.
    #[serde(default)]
    pub updates_until: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reject {
    /// 공개 키 없이 만든 빌드다.
    NoKey,
    Malformed,
    BadSignature,
    OtherDevice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    None,
    Active,
    /// 갱신이 밀렸지만 아직 쓸 수 있다.
    Grace,
    Expired,
    /// 이 버전은 영구 라이선스의 업데이트 기간 뒤에 나왔다.
    VersionTooNew,
}

impl State {
    pub fn is_pro(self) -> bool {
        matches!(self, State::Active | State::Grace)
    }
}

impl Claims {
    /// `built_at`은 이 앱을 만든 시각.
    pub fn state(&self, now: i64, built_at: i64) -> State {
        match self.kind {
            Kind::Perpetual if self.updates_until.is_some_and(|u| built_at > u) => State::VersionTooNew,
            Kind::Perpetual => State::Active,
            Kind::Trial => {
                if self.expires_at.is_some_and(|e| now < e) {
                    State::Active
                } else {
                    State::Expired
                }
            }
            Kind::Subscription => {
                let due = self.issued_at + REFRESH_DAYS * DAY;
                if self.expires_at.is_some_and(|e| now >= e) || now >= due + GRACE_DAYS * DAY {
                    State::Expired
                } else if now >= due {
                    State::Grace
                } else {
                    State::Active
                }
            }
        }
    }

    pub fn needs_refresh(&self, now: i64) -> bool {
        self.kind == Kind::Subscription && now >= self.issued_at + REFRESH_DAYS * DAY
    }
}

fn decode_key(s: &str) -> Option<VerifyingKey> {
    let b: [u8; 32] = STANDARD.decode(s.trim()).ok()?.try_into().ok()?;
    VerifyingKey::from_bytes(&b).ok()
}

/// 문맥이 붙은 서명을 확인한다.
pub struct Verifier {
    keys: RwLock<Vec<VerifyingKey>>,
    context: &'static [u8],
}

impl std::fmt::Debug for Verifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Verifier").field("configured", &self.configured()).finish()
    }
}

impl Verifier {
    pub fn license() -> Self {
        Self::embedded(option_env!("X_LICENSE_PUBKEY"), LICENSE_CONTEXT)
    }

    /// 업데이트 매니페스트는 라이선스와 다른 키로 서명한다.
    pub fn update() -> Self {
        Self::embedded(option_env!("X_UPDATE_PUBKEY"), UPDATE_CONTEXT)
    }

    /// 호환 표. 업데이트와 같은 키지만 문맥이 달라 서로 바꿔 쓸 수 없다.
    pub fn compat() -> Self {
        Self::embedded(option_env!("X_UPDATE_PUBKEY"), COMPAT_CONTEXT)
    }

    fn embedded(key: Option<&str>, context: &'static [u8]) -> Self {
        let keys = key.unwrap_or_default().split(',').filter_map(decode_key).collect();
        Self { keys: RwLock::new(keys), context }
    }

    /// 시험용 키를 넣는다.
    #[cfg(any(test, feature = "test-key"))]
    pub fn trust_test_key(&self, key: VerifyingKey) {
        *self.keys.write() = vec![key];
    }

    pub fn configured(&self) -> bool {
        !self.keys.read().is_empty()
    }

    /// `base64url(본문).base64url(서명)`을 풀어 본문을 준다.
    pub fn open(&self, token: &str) -> Result<Vec<u8>, Reject> {
        if !self.configured() {
            return Err(Reject::NoKey);
        }
        let token = token.trim();
        if token.len() > MAX_TOKEN * 16 {
            return Err(Reject::Malformed);
        }
        let (body, sig) = token.split_once('.').ok_or(Reject::Malformed)?;
        let dec = |s: &str| URL_SAFE_NO_PAD.decode(s).map_err(|_| Reject::Malformed);
        let (body, sig) = (dec(body)?, dec(sig)?);
        let sig = Signature::from_slice(&sig).map_err(|_| Reject::Malformed)?;
        let mut msg = self.context.to_vec();
        msg.extend_from_slice(&body);
        let ok = self.keys.read().iter().any(|k| k.verify_strict(&msg, &sig).is_ok());
        if ok { Ok(body) } else { Err(Reject::BadSignature) }
    }

    pub fn claims(&self, token: &str, device_id: &str) -> Result<Claims, Reject> {
        if token.len() > MAX_TOKEN {
            return Err(Reject::Malformed);
        }
        let c: Claims = serde_json::from_slice(&self.open(token)?).map_err(|_| Reject::Malformed)?;
        if c.device_id != device_id {
            return Err(Reject::OtherDevice);
        }
        Ok(c)
    }
}

/// 시계를 뒤로 돌려 만료를 피하지 못하게, 본 적 있는 가장 늦은 시각을 쓴다. 하루 안의 차이는 봐준다.
pub fn effective_now(now: i64, last_seen: i64) -> i64 {
    if now + DAY < last_seen { last_seen } else { now }
}

/// 토큰처럼 생겼는가 (수동 활성화 파일의 내용을 키 자리에 붙여넣은 경우).
pub fn looks_like_token(s: &str) -> bool {
    let s = s.trim();
    s.len() > 80 && s.matches('.').count() == 1 && !s.contains(char::is_whitespace)
}

/// 시험용 서명.
#[cfg(any(test, feature = "test-key"))]
pub fn sign_for_test(key: &ed25519_dalek::SigningKey, context: &[u8], body: &[u8]) -> String {
    use ed25519_dalek::Signer;
    let mut msg = context.to_vec();
    msg.extend_from_slice(body);
    format!("{}.{}", URL_SAFE_NO_PAD.encode(body), URL_SAFE_NO_PAD.encode(key.sign(&msg).to_bytes()))
}

#[cfg(any(test, feature = "test-key"))]
pub use ed25519_dalek::SigningKey;

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(kind: Kind) -> Claims {
        Claims {
            license_id: "L1".into(),
            device_id: "D1".into(),
            kind,
            issued_at: 1000 * DAY,
            expires_at: None,
            updates_until: None,
        }
    }
    fn token(k: &SigningKey, c: &Claims) -> String {
        sign_for_test(k, LICENSE_CONTEXT, &serde_json::to_vec(c).unwrap())
    }

    #[test]
    fn fr_set_094_offline_verification() {
        let (k, other) = (SigningKey::from_bytes(&[7; 32]), SigningKey::from_bytes(&[8; 32]));
        let v = Verifier { keys: RwLock::default(), context: LICENSE_CONTEXT };
        let t = token(&k, &claims(Kind::Perpetual));
        assert_eq!(v.claims(&t, "D1"), Err(Reject::NoKey), "키 없는 빌드는 아무것도 받지 않는다");
        v.trust_test_key(k.verifying_key());
        assert_eq!(v.claims(&t, "D1").unwrap().license_id, "L1");
        assert_eq!(v.claims(&t, "D2"), Err(Reject::OtherDevice));
        assert_eq!(v.claims(&token(&other, &claims(Kind::Perpetual)), "D1"), Err(Reject::BadSignature));
        let body = serde_json::to_vec(&claims(Kind::Perpetual)).unwrap();
        let cross = sign_for_test(&k, UPDATE_CONTEXT, &body);
        assert_eq!(v.claims(&cross, "D1"), Err(Reject::BadSignature), "업데이트 서명은 라이선스로 쓸 수 없다");
        assert!(looks_like_token(&t) && !looks_like_token("ABCD-EFGH-1234"));
    }

    /// 제품 빌드의 기본값: 시험 빌드에는 키가 없으므로 모두 거부한다.
    #[test]
    fn product_verifier_without_key_rejects() {
        if option_env!("X_LICENSE_PUBKEY").is_none() {
            let t = token(&SigningKey::from_bytes(&[0; 32]), &claims(Kind::Perpetual));
            assert_eq!(Verifier::license().claims(&t, "D1"), Err(Reject::NoKey));
        }
    }

    #[test]
    fn fr_set_094_refresh_grace_and_expiry() {
        let s = claims(Kind::Subscription);
        let day = |d: i64| s.state((1000 + d) * DAY, 0);
        assert_eq!(
            [day(0), day(6), day(7), day(36), day(37)],
            [State::Active, State::Active, State::Grace, State::Grace, State::Expired]
        );
        assert!(s.needs_refresh(1007 * DAY) && !s.needs_refresh(1006 * DAY));
        let ended = Claims { expires_at: Some(1003 * DAY), ..s.clone() };
        assert_eq!(ended.state(1003 * DAY, 0), State::Expired);
        let p = Claims { updates_until: Some(1365 * DAY), ..claims(Kind::Perpetual) };
        assert_eq!(p.state(9999 * DAY, 1365 * DAY), State::Active, "기간 안에 나온 버전은 계속 쓴다");
        assert_eq!(p.state(1001 * DAY, 1366 * DAY), State::VersionTooNew);
        assert_eq!(claims(Kind::Trial).state(1000 * DAY, 0), State::Expired, "끝나는 날이 없는 체험은 없다");
        assert_eq!(effective_now(10 * DAY, 100 * DAY), 100 * DAY);
        assert_eq!(effective_now(100 * DAY - 60, 100 * DAY), 100 * DAY - 60);
    }

    proptest::proptest! {
        /// 토큰을 한 글자라도 바꾸면 통과하지 못한다.
        #[test]
        fn tampering_fails(i in 0usize..300, c in "[A-Za-z0-9_-]") {
            let k = SigningKey::from_bytes(&[7; 32]);
            let v = Verifier::license();
            v.trust_test_key(k.verifying_key());
            let t = token(&k, &claims(Kind::Subscription));
            let i = i % t.len();
            let mut m = t.clone();
            m.replace_range(i..i + 1, &c);
            if m != t {
                proptest::prop_assert!(v.claims(&m, "D1").is_err());
            }
        }
        #[test]
        fn garbage(s in "\\PC{0,200}") {
            let v = Verifier::license();
            v.trust_test_key(SigningKey::from_bytes(&[7; 32]).verifying_key());
            proptest::prop_assert!(v.claims(&s, "D1").is_err());
        }
    }
}
