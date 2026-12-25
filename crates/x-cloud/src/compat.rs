//! 호환 표 받기 (08 §6, FR-WIN-080, FR-SET-056). 정적 파일 하나를 받아 서명을 확인한다. 보내는 것은 없다.

use x_license::Verifier;
use x_pal::compat::CompatTable;

use crate::{NetError, Service};

const MAX: u64 = 256 * 1024;

/// 서명을 확인하고 연다. 받아 둔 사본도 쓸 때마다 이 함수를 거친다.
pub fn open(verifier: &Verifier, raw: &str) -> Result<CompatTable, NetError> {
    let body = verifier.open(raw).map_err(|_| NetError::Untrusted)?;
    serde_json::from_slice(&body).map_err(|_| NetError::BadResponse)
}

/// 새 표와 서명된 원문. `last_issued`보다 오래된 표는 되돌리기 공격으로 보고 거부한다.
pub fn fetch(s: &Service, verifier: &Verifier, last_issued: i64) -> Result<(CompatTable, String), NetError> {
    let raw = s.http.get(&s.url("/v1/compat")?, MAX)?;
    let raw = String::from_utf8(raw).map_err(|_| NetError::BadResponse)?;
    let t = open(verifier, &raw)?;
    if t.issued_at < last_issued {
        return Err(NetError::Untrusted);
    }
    Ok((t, raw))
}
