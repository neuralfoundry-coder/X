//! 자동 백업 (09 §4.2, FR-SET-067)과 원자적 쓰기.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 백업 보존 정책. `0`은 제한 없음 (09 §2.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryPolicy {
    pub max_count: usize,
    pub max_days: u64,
}

impl Default for HistoryPolicy {
    fn default() -> Self {
        Self { max_count: 30, max_days: 90 }
    }
}

/// 백업 하나.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupEntry {
    pub path: PathBuf,
    /// 원래 파일 이름 (`config.toml`).
    pub file: String,
    /// 유닉스 밀리초.
    pub taken_at_ms: i64,
}

/// 심볼릭 링크를 끝까지 따라간 자리. 설정을 dotfiles 저장소에 두고 링크로 쓰는 경우다.
fn link_target(path: &Path) -> PathBuf {
    let mut at = path.to_path_buf();
    // 고리를 이룬 링크에서 멈춘다.
    for _ in 0..16 {
        let Ok(to) = std::fs::read_link(&at) else { break };
        at = at.parent().unwrap_or(Path::new("")).join(to);
    }
    at
}

/// 새 파일로만 쓴다. 같은 이름이 있으면 번호를 붙이고, 실제로 쓴 자리를 준다.
pub fn write_new(path: &Path, content: &[u8]) -> io::Result<PathBuf> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let (stem, ext) = (path.file_stem().unwrap_or_default().to_string_lossy(), path.extension());
    for n in 1..1000 {
        let mut at = path.to_path_buf();
        if n > 1 {
            at.set_file_name(format!(
                "{stem} {n}{}",
                ext.map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default()
            ));
        }
        // 확인과 쓰기 사이에 끼어들 수 없게 "없을 때만 만들기"로 연다. 링크도 따라가지 않는다.
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&at) {
            Ok(mut f) => {
                let r = f.write_all(content).and_then(|()| f.sync_all());
                return r.map(|()| at.clone()).inspect_err(|_| {
                    let _ = std::fs::remove_file(&at);
                });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// 임시 파일에 쓰고 이름을 바꾼다. 링크면 가리키는 파일을 바꾸고 링크는 그대로 둔다.
pub fn atomic_write(path: &Path, content: &[u8]) -> io::Result<()> {
    let path = &link_target(path);
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// `20261119T123456.789Z`
pub(crate) fn format_ts(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let milli = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}{m:02}{d:02}T{:02}{:02}{:02}.{milli:03}Z", sod / 3600, (sod / 60) % 60, sod % 60)
}

pub(crate) fn parse_ts(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 20 || b[8] != b'T' || b[15] != b'.' || b[19] != b'Z' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let days = days_from_civil(n(0..4)?, n(4..6)?, n(6..8)?);
    let secs = days * 86_400 + n(9..11)? * 3600 + n(11..13)? * 60 + n(13..15)?;
    Some(secs * 1000 + n(16..19)?)
}

// Howard Hinnant의 날짜 알고리즘.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `<dir>/<timestamp>-<file>`에 이전 내용을 보관한다.
pub fn backup(dir: &Path, file_name: &str, content: &[u8], at_ms: i64) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let mut ms = at_ms;
    loop {
        let p = dir.join(format!("{}-{file_name}", format_ts(ms)));
        if !p.exists() {
            atomic_write(&p, content)?;
            return Ok(p);
        }
        ms += 1;
    }
}

/// 보관된 백업 목록 (오래된 것부터).
pub fn list_backups(dir: &Path) -> Vec<BackupEntry> {
    let mut v: Vec<BackupEntry> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let (ts, file) = name.split_at_checked(20)?;
            let file = file.strip_prefix('-')?;
            Some(BackupEntry { taken_at_ms: parse_ts(ts)?, file: file.to_string(), path: e.path() })
        })
        .collect();
    v.sort_by(|a, b| a.taken_at_ms.cmp(&b.taken_at_ms).then_with(|| a.path.cmp(&b.path)));
    v
}

/// 개수와 기간을 넘는 백업을 지운다. 지운 개수를 돌려준다.
pub fn prune(dir: &Path, policy: HistoryPolicy, now_ms: i64) -> usize {
    let all = list_backups(dir);
    let mut removed = 0;
    let cutoff = (policy.max_days > 0).then(|| now_ms - policy.max_days as i64 * 86_400_000);
    let excess = if policy.max_count > 0 { all.len().saturating_sub(policy.max_count) } else { 0 };
    for (i, e) in all.iter().enumerate() {
        let too_old = cutoff.is_some_and(|c| e.taken_at_ms < c);
        if (i < excess || too_old) && std::fs::remove_file(&e.path).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_round_trip() {
        let ms = 1_795_000_000_123;
        let s = format_ts(ms);
        assert_eq!(s.len(), 20);
        assert_eq!(parse_ts(&s), Some(ms));
        assert_eq!(format_ts(0), "19700101T000000.000Z");
    }
}
