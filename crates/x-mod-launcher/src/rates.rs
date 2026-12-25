//! 환율표 (FR-LAU-103).
//!
//! - 사용자가 켰을 때만 받는다. 요청에는 식별자나 질의한 통화가 없다. 전체 표를 한 번에 받는다 (§12).
//! - 하루 한 번 받아 캐시 디렉터리에 둔다. 24시간이 지난 표는 "오래됨"으로 표시한다.
//! - 제공처는 아직 정해지지 않았다(§14-10). 주소는 `launcher.calculator.rates_url`이고 기본값은 비어 있다.
//!
//! 받는 형식: `{"base":"EUR","date":"2026-12-24","rates":{"USD":1.1,…}}`. `date` 대신 `timestamp`(유닉스 초)도 받는다.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use serde::{Deserialize, Serialize};

/// 받은 뒤 유효한 시간.
pub const STALE_SECS: i64 = 24 * 3600;
/// 응답 크기 상한.
const MAX_BYTES: u64 = 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RateTable {
    pub base: String,
    /// 환율 기준 시각 (유닉스 초).
    pub as_of: i64,
    pub fetched_at: i64,
    /// 기준 통화 1에 대한 값.
    rates: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Wire {
    base: String,
    date: Option<String>,
    timestamp: Option<i64>,
    rates: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RateError {
    #[error("제공처가 설정되지 않았다")]
    NoProvider,
    #[error("주소가 https가 아니다")]
    InsecureUrl,
    #[error("받지 못했다")]
    Network,
    #[error("응답을 해석하지 못했다")]
    BadResponse,
}

impl RateTable {
    pub fn parse(body: &[u8], fetched_at: i64) -> Result<Self, RateError> {
        let w: Wire = serde_json::from_slice(body).map_err(|_| RateError::BadResponse)?;
        let as_of = w
            .timestamp
            .or_else(|| {
                let d = chrono::NaiveDate::parse_from_str(w.date.as_deref()?, "%Y-%m-%d").ok()?;
                Some(d.and_hms_opt(0, 0, 0)?.and_utc().timestamp())
            })
            .ok_or(RateError::BadResponse)?;
        let code = |c: &str| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase());
        if !code(&w.base) {
            return Err(RateError::BadResponse);
        }
        let mut rates: BTreeMap<String, String> = w
            .rates
            .into_iter()
            .filter(|(c, v)| code(c) && v.is_finite() && *v > 0.0)
            .filter_map(|(c, v)| Some((c, Decimal::from_f64(v).filter(|d| !d.is_zero())?.to_string())))
            .collect();
        if rates.is_empty() {
            return Err(RateError::BadResponse);
        }
        rates.insert(w.base.clone(), "1".into());
        Ok(Self { base: w.base, as_of, fetched_at, rates })
    }

    pub fn has(&self, code: &str) -> bool {
        self.rates.contains_key(code)
    }

    pub fn rate(&self, code: &str) -> Option<Decimal> {
        self.rates.get(code)?.parse().ok().filter(|d: &Decimal| !d.is_zero())
    }

    pub fn is_stale(&self, now: i64) -> bool {
        now - self.fetched_at > STALE_SECS
    }
}

/// https이거나, 시험용으로 이 컴퓨터를 가리키는 http만 받는다.
fn allowed(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://127.0.0.1:") || url.starts_with("http://[::1]:")
}

/// 환율표를 받는다. 블로킹이다.
pub fn fetch(url: &str, now: i64) -> Result<RateTable, RateError> {
    if url.trim().is_empty() {
        return Err(RateError::NoProvider);
    }
    if !allowed(url) {
        return Err(RateError::InsecureUrl);
    }
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        // 다른 주소로 넘기는 응답은 따라가지 않는다.
        .max_redirects(0)
        .user_agent("")
        .tls_config(tls)
        .build()
        .into();
    let mut res = agent.get(url).call().map_err(|_| RateError::Network)?;
    if !res.status().is_success() {
        return Err(RateError::Network);
    }
    let body = res.body_mut().with_config().limit(MAX_BYTES).read_to_vec().map_err(|_| RateError::Network)?;
    RateTable::parse(&body, now)
}

/// 캐시 파일. 없거나 깨졌으면 없는 것으로 본다.
#[derive(Clone, Debug)]
pub struct RateCache(PathBuf);

impl RateCache {
    pub fn new(cache_dir: &Path) -> Self {
        Self(cache_dir.join("rates.json"))
    }
    pub fn load(&self) -> Option<RateTable> {
        serde_json::from_slice(&std::fs::read(&self.0).ok()?).ok()
    }
    pub fn save(&self, t: &RateTable) -> std::io::Result<()> {
        if let Some(d) = self.0.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = self.0.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(t)?)?;
        std::fs::rename(&tmp, &self.0)
    }
}

/// 로컬 모의 서버. 받은 요청을 기록한다.
#[cfg(test)]
pub(crate) mod mock {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    use parking_lot::Mutex;

    pub struct MockRates {
        pub url: String,
        pub requests: Arc<Mutex<Vec<String>>>,
    }

    impl MockRates {
        pub fn start(status: &'static str, body: &'static str) -> Self {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://127.0.0.1:{}/latest", l.local_addr().unwrap().port());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let log = requests.clone();
            std::thread::spawn(move || {
                for s in l.incoming() {
                    let Ok(mut s) = s else { return };
                    let mut got = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                        match s.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => got.extend_from_slice(&buf[..n]),
                        }
                    }
                    log.lock().push(String::from_utf8_lossy(&got).into_owned());
                    let _ = write!(
                        s,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            Self { url, requests }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = r#"{"base":"EUR","date":"2026-12-24","rates":{"USD":1.1,"KRW":1650.5,"bad":3,"XXX":-1}}"#;

    #[test]
    fn fetches_whole_table_without_identifiers_fr_lau_103() {
        let m = mock::MockRates::start("200 OK", OK);
        let t = fetch(&m.url, 42).unwrap();
        assert_eq!((t.base.as_str(), t.fetched_at), ("EUR", 42));
        assert_eq!(t.rate("KRW").unwrap().to_string(), "1650.5");
        assert!(!t.has("bad") && !t.has("XXX"), "틀린 줄은 버린다");
        let reqs = m.requests.lock();
        assert_eq!(reqs.len(), 1);
        let lower = reqs[0].to_lowercase();
        assert!(lower.starts_with("get /latest http/1.1"), "질의 문자열이 없다: {lower}");
        assert!(!lower.contains("cookie") && !lower.contains("usd") && !lower.contains("krw"));
    }

    #[test]
    fn failures_are_reported_fr_lau_103() {
        assert_eq!(fetch("", 0), Err(RateError::NoProvider));
        assert_eq!(fetch("http://example.com/rates", 0), Err(RateError::InsecureUrl));
        assert_eq!(fetch("http://127.0.0.1:1/", 0), Err(RateError::Network));
        assert_eq!(fetch(&mock::MockRates::start("500 Oops", OK).url, 0), Err(RateError::Network));
        assert_eq!(fetch(&mock::MockRates::start("200 OK", "<html>").url, 0), Err(RateError::BadResponse));
        assert_eq!(fetch(&mock::MockRates::start("302 Found", "").url, 0), Err(RateError::Network));
    }

    #[test]
    fn cache_round_trip_fr_lau_103() {
        let dir = std::env::temp_dir().join(format!("x-rates-{}", std::process::id()));
        let c = RateCache::new(&dir);
        assert!(c.load().is_none());
        let t = RateTable::parse(OK.as_bytes(), 100).unwrap();
        c.save(&t).unwrap();
        assert_eq!(c.load(), Some(t.clone()));
        assert!(!t.is_stale(100 + STALE_SECS) && t.is_stale(101 + STALE_SECS));
        std::fs::write(dir.join("rates.json"), b"{").unwrap();
        assert!(c.load().is_none(), "깨진 캐시는 없는 것으로 본다");
        let _ = std::fs::remove_dir_all(dir);
    }
}
