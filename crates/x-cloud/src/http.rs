//! 작은 HTTPS 클라이언트. 요청에 기기나 사용자를 알아볼 머리말을 넣지 않는다.

use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use parking_lot::RwLock;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NetError {
    #[error("service not configured")]
    NotConfigured,
    #[error("https only")]
    BadUrl,
    #[error("offline")]
    Offline,
    #[error("status {0}")]
    Status(u16, String),
    #[error("too large")]
    TooLarge,
    #[error("unexpected response")]
    BadResponse,
    #[error("signature rejected")]
    Untrusted,
    #[error("device removed")]
    Removed,
    #[error("cancelled")]
    Cancelled,
    #[error("io: {0}")]
    Io(String),
}

impl NetError {
    /// 사용자 문구의 키.
    pub fn key(&self) -> &'static str {
        match self {
            NetError::NotConfigured => "cloud.error.not_configured",
            NetError::BadUrl => "cloud.error.bad_url",
            NetError::Offline => "cloud.error.offline",
            NetError::Status(..) => "cloud.error.server",
            NetError::TooLarge => "cloud.error.too_large",
            NetError::BadResponse => "cloud.error.bad_response",
            NetError::Untrusted => "cloud.error.untrusted",
            NetError::Removed => "sync.error.removed",
            NetError::Cancelled => "error.command.cancelled",
            NetError::Io(_) => "cloud.error.io",
        }
    }
}

const MAX_JSON: u64 = 32 * 1024 * 1024;

#[derive(Debug)]
pub struct Http {
    secure: ureq::Agent,
    loopback: ureq::Agent,
}

impl Default for Http {
    fn default() -> Self {
        let make = |https_only: bool| {
            let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build();
            ureq::Agent::config_builder()
                .https_only(https_only)
                .max_redirects(if https_only { 3 } else { 0 })
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_secs(10)))
                .timeout_recv_response(Some(Duration::from_secs(20)))
                .user_agent("X")
                .tls_config(tls)
                .build()
                .into()
        };
        Self { secure: make(true), loopback: make(false) }
    }
}

fn is_loopback(url: &str) -> bool {
    url.strip_prefix("http://127.0.0.1:").is_some_and(|r| {
        let port = r.split('/').next().unwrap_or_default();
        !port.is_empty() && port.chars().all(|c| c.is_ascii_digit())
    })
}

fn net(e: ureq::Error) -> NetError {
    match e {
        ureq::Error::RequireHttpsOnly(_) | ureq::Error::BadUri(_) => NetError::BadUrl,
        ureq::Error::BodyExceedsLimit(_) => NetError::TooLarge,
        _ => NetError::Offline,
    }
}

impl Http {
    fn agent(&self, url: &str) -> Result<&ureq::Agent, NetError> {
        if is_loopback(url) {
            Ok(&self.loopback)
        } else if url.starts_with("https://") {
            Ok(&self.secure)
        } else {
            Err(NetError::BadUrl)
        }
    }

    /// 작은 파일을 메모리로 받는다.
    pub fn get(&self, url: &str, max: u64) -> Result<Vec<u8>, NetError> {
        let mut r = self.agent(url)?.get(url).call().map_err(net)?;
        if !r.status().is_success() {
            return Err(NetError::Status(r.status().as_u16(), String::new()));
        }
        r.body_mut().with_config().limit(max).read_to_vec().map_err(net)
    }

    /// JSON으로 묻고 답한다. 실패 응답의 `error` 문자열을 오류에 담는다.
    pub fn post(&self, url: &str, bearer: Option<&str>, body: &impl Serialize) -> Result<Value, NetError> {
        let mut req = self.agent(url)?.post(url).header("content-type", "application/json");
        if let Some(b) = bearer {
            req = req.header("authorization", format!("Bearer {b}"));
        }
        let bytes = serde_json::to_vec(body).map_err(|_| NetError::BadResponse)?;
        let mut r = req.send(&bytes[..]).map_err(net)?;
        let status = r.status();
        let b = r.body_mut().with_config().limit(MAX_JSON).read_to_vec().map_err(net)?;
        let v: Value = serde_json::from_slice(&b).unwrap_or_default();
        if status.is_success() {
            return if b.is_empty() || !v.is_null() { Ok(v) } else { Err(NetError::BadResponse) };
        }
        Err(NetError::Status(status.as_u16(), v["error"].as_str().unwrap_or_default().into()))
    }

    /// 크기와 SHA-256이 맞을 때만 `to`에 파일이 생긴다. `progress`가 false를 주면 멈춘다.
    pub fn download(
        &self,
        url: &str,
        to: &Path,
        size: u64,
        sha256: &str,
        mut progress: impl FnMut(f64) -> bool,
    ) -> Result<(), NetError> {
        let mut r = self.agent(url)?.get(url).call().map_err(net)?;
        if !r.status().is_success() {
            return Err(NetError::Status(r.status().as_u16(), String::new()));
        }
        let io = |e: std::io::Error| NetError::Io(e.kind().to_string());
        let part = to.with_extension("part");
        let run = || -> Result<(), NetError> {
            if let Some(d) = to.parent() {
                std::fs::create_dir_all(d).map_err(io)?;
            }
            let mut f = std::fs::File::create(&part).map_err(io)?;
            let mut body = r.body_mut().with_config().limit(size.saturating_add(1)).reader();
            let (mut h, mut got, mut buf) = (Sha256::new(), 0u64, vec![0u8; 64 * 1024]);
            loop {
                let n = body.read(&mut buf).map_err(|_| NetError::Offline)?;
                if n == 0 {
                    break;
                }
                got += n as u64;
                if got > size {
                    return Err(NetError::TooLarge);
                }
                h.update(&buf[..n]);
                f.write_all(&buf[..n]).map_err(io)?;
                if !progress(got as f64 / size.max(1) as f64) {
                    return Err(NetError::Cancelled);
                }
            }
            let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
            if got != size || !hex.eq_ignore_ascii_case(sha256) {
                return Err(NetError::Untrusted);
            }
            f.sync_all().map_err(io)?;
            std::fs::rename(&part, to).map_err(io)
        };
        let mut run = run;
        let out = run();
        if out.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        out
    }
}

/// X 서버의 주소와 연결.
#[derive(Debug)]
pub struct Service {
    pub http: Http,
    base: RwLock<Option<String>>,
}

impl Default for Service {
    fn default() -> Self {
        Self { http: Http::default(), base: RwLock::new(option_env!("X_SERVICE_URL").map(String::from)) }
    }
}

impl Service {
    #[cfg(feature = "mock-server")]
    pub fn use_test_server(&self, url: &str) {
        *self.base.write() = Some(url.into());
    }

    pub fn configured(&self) -> bool {
        self.base.read().is_some()
    }

    pub fn url(&self, path: &str) -> Result<String, NetError> {
        self.base.read().as_ref().map(|b| format!("{b}{path}")).ok_or(NetError::NotConfigured)
    }

    pub fn post(&self, path: &str, bearer: Option<&str>, body: &impl Serialize) -> Result<Value, NetError> {
        self.http.post(&self.url(path)?, bearer, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_or_numeric_loopback() {
        let h = Http::default();
        for bad in [
            "http://example.com/a",
            "file:///etc/passwd",
            "http://127.0.0.1.evil.com:80/",
            "http://127.0.0.1:80@evil.com/",
            "ftp://x",
            "",
        ] {
            assert_eq!(h.get(bad, 10), Err(NetError::BadUrl), "{bad}");
        }
        assert_eq!(h.get("http://127.0.0.1:1/x", 10), Err(NetError::Offline));
    }

    #[test]
    fn unconfigured_service_refuses() {
        if option_env!("X_SERVICE_URL").is_none() {
            assert_eq!(Service::default().post("/x", None, &Value::Null), Err(NetError::NotConfigured));
        }
    }
}
