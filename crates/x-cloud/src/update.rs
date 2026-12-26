//! 업데이트 확인과 내려받기 (FR-SET-090, 091, 11 §8). 매니페스트는 전용 키로 서명돼 있고,
//! 지금보다 낮은 버전과 이미 본 것보다 오래된 매니페스트는 받지 않는다.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use x_license::Verifier;

use crate::{NetError, Service};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub channel: String,
    #[serde(default)]
    pub min_os: String,
    /// 언어 → 바뀐 점.
    #[serde(default)]
    pub notes: BTreeMap<String, String>,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub issued_at: i64,
}

/// `1.2.3` 또는 `1.2.3-beta.4`. 같은 번호면 베타가 낮다.
pub fn compare(a: &str, b: &str) -> Ordering {
    let key = |s: &str| {
        let (n, pre) = s.split_once('-').map_or((s, None), |(n, p)| (n, Some(p)));
        let mut v: Vec<u64> = n.split('.').map(|x| x.parse().unwrap_or(0)).collect();
        v.resize(4, 0);
        let pre = pre.map_or(u64::MAX, |p| p.rsplit('.').next().and_then(|x| x.parse().ok()).unwrap_or(0));
        (v, pre)
    };
    key(a).cmp(&key(b))
}

/// 새 버전이 있으면 준다. `last_issued`는 전에 본 매니페스트 중 가장 늦은 발행 시각.
pub fn check(
    s: &Service,
    verifier: &Verifier,
    channel: &str,
    current: &str,
    last_issued: i64,
) -> Result<(Option<Release>, i64), NetError> {
    let raw = s.http.get(&s.url(&format!("/v1/update/{channel}"))?, 256 * 1024)?;
    let raw = String::from_utf8(raw).map_err(|_| NetError::BadResponse)?;
    let body = verifier.open(&raw).map_err(|_| NetError::Untrusted)?;
    let r: Release = serde_json::from_slice(&body).map_err(|_| NetError::BadResponse)?;
    if r.channel != channel || r.issued_at < last_issued {
        return Err(NetError::Untrusted);
    }
    let at = r.issued_at;
    Ok(((compare(&r.version, current) == Ordering::Greater).then_some(r), at))
}

/// 받아 둘 자리. 버전 문자열은 서명된 값이지만 경로로 쓰기 전에 거른다.
pub fn package_path(dir: &Path, version: &str) -> Option<PathBuf> {
    let ok = !version.is_empty() && version.chars().all(|c| c.is_ascii_alphanumeric() || ".-".contains(c));
    (ok && !version.starts_with('.') && !version.contains("..")).then(|| dir.join(format!("X-{version}.zip")))
}

pub fn fetch(s: &Service, r: &Release, dir: &Path, progress: impl FnMut(f64) -> bool) -> Result<PathBuf, NetError> {
    let to = package_path(dir, &r.version).ok_or(NetError::BadResponse)?;
    // 이미 받아 둔 것도 크기만 보고 믿지 않는다. 설치 직전에 OS 서명을 다시 확인한다.
    if intact(r, &to) {
        return Ok(to);
    }
    s.http.download(&r.url, &to, r.size, &r.sha256, progress)?;
    Ok(to)
}

/// 받아 둔 파일이 서명된 매니페스트가 적은 것 그대로인가. 받은 때와 설치하는 때가 다를 때 다시 부른다.
pub fn intact(r: &Release, package: &Path) -> bool {
    std::fs::metadata(package).is_ok_and(|m| m.len() == r.size) && sha256(package).as_deref() == Some(&r.sha256)
}

fn sha256(p: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    std::io::copy(&mut std::fs::File::open(p).ok()?, &mut h).ok()?;
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        for (a, b) in [
            ("1.0.0", "1.0.1"),
            ("1.9.0", "1.10.0"),
            ("1.2.0-beta.2", "1.2.0"),
            ("1.2.0-beta.2", "1.2.0-beta.10"),
            ("0.9", "1.0.0"),
        ] {
            assert_eq!((compare(a, b), compare(b, a)), (Ordering::Less, Ordering::Greater), "{a} {b}");
        }
        assert_eq!(compare("1.0", "1.0.0"), Ordering::Equal);
        assert!(package_path(Path::new("/d"), "../../x").is_none() && package_path(Path::new("/d"), "1.0.0").is_some());
    }
}
