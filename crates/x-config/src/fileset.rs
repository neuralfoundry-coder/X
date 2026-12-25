//! 설정 디렉터리를 파일 묶음으로 다룬다: 계기가 붙은 백업과 복원 (FR-SET-067, 068),
//! 클라우드 드라이브의 충돌 사본 (FR-SET-078), 줄 단위 차이.

use std::collections::BTreeMap;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::history::{self, atomic_write, format_ts, list_backups, parse_ts};
use crate::issue::ConfigError;
use crate::store::{ConfigChange, ConfigStore};

/// 상대 경로(`config.toml`, `scripts/a.sh`) → 내용.
pub type FileSet = BTreeMap<String, Vec<u8>>;

/// 파일 하나의 상한. 설정 파일이 이보다 크면 묶음에 넣지 않는다.
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// 설정 디렉터리에 둘 수 있는 상대 경로인가. 밖에서 들어온 묶음을 쓰기 전에 반드시 본다.
pub fn valid_name(name: &str) -> bool {
    let p = Path::new(name);
    let parts: Vec<_> = p.components().collect();
    let plain = parts.iter().all(|c| matches!(c, Component::Normal(_)));
    let clean = !name.contains(['\\', '\0', ':']) && !name.split('/').any(|s| s.is_empty() || s.starts_with('.'));
    plain
        && clean
        && match parts.len() {
            1 => p.extension().is_some_and(|e| e == "toml"),
            2 => name.starts_with("scripts/"),
            _ => false,
        }
}

/// 설정 디렉터리의 현재 내용. 심볼릭 링크로 된 스크립트도 내용으로 담는다.
pub fn read_set(dir: &Path) -> io::Result<FileSet> {
    let mut out = FileSet::new();
    for (sub, prefix) in [(dir.to_path_buf(), ""), (dir.join("scripts"), "scripts/")] {
        let rd = match std::fs::read_dir(&sub) {
            Ok(r) => r,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for e in rd.flatten() {
            let name = format!("{prefix}{}", e.file_name().to_string_lossy());
            let Ok(md) = std::fs::metadata(e.path()) else { continue };
            if md.is_file() && md.len() <= MAX_FILE_BYTES && valid_name(&name) && conflict_of(&name).is_none() {
                out.insert(name, std::fs::read(e.path())?);
            }
        }
    }
    Ok(out)
}

/// 되돌아갈 수 있는 시점.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestorePoint {
    pub id: String,
    pub taken_at_ms: i64,
    /// 계기 (`import`, `bundle`, `sync`, `reset`, `restore`, `migration`). 평소의 변경 백업은 없다.
    pub reason: Option<String>,
    pub files: Vec<String>,
}

fn point_dir(history: &Path, id: &str) -> Option<PathBuf> {
    // id는 목록에서 온 이름만 받는다. 경로 조각이 섞이면 거절한다.
    let (ts, reason) = id.split_once('@')?;
    parse_ts(ts)?;
    reason.chars().all(|c| c.is_ascii_lowercase()).then(|| history.join(id))
}

/// 설정 디렉터리 전체를 계기와 함께 보관한다. 개수 한도로 지우지 않는다.
pub fn snapshot(config: &Path, history: &Path, reason: &str) -> io::Result<String> {
    let set = read_set(config)?;
    let mut ms = history::now_ms();
    let id = loop {
        let id = format!("{}@{reason}", format_ts(ms));
        if !history.join(&id).exists() {
            break id;
        }
        ms += 1;
    };
    // 다 쓴 뒤에 이름을 바꿔야 쓰다 만 시점이 목록에 나오지 않는다.
    let tmp = history.join(format!(".{id}"));
    std::fs::create_dir_all(&tmp)?;
    for (name, body) in &set {
        atomic_write(&tmp.join(name), body)?;
    }
    std::fs::rename(&tmp, history.join(&id))?;
    Ok(id)
}

/// 시점 목록, 최근 것부터.
pub fn restore_points(history: &Path) -> Vec<RestorePoint> {
    let mut v: Vec<RestorePoint> = list_backups(history)
        .into_iter()
        .filter_map(|b| {
            let id = b.path.file_name()?.to_string_lossy().into_owned();
            Some(RestorePoint { id, taken_at_ms: b.taken_at_ms, reason: None, files: vec![b.file] })
        })
        .collect();
    for e in std::fs::read_dir(history).into_iter().flatten().flatten() {
        let id = e.file_name().to_string_lossy().into_owned();
        if let Some(dir) = point_dir(history, &id)
            && let Some((ts, reason)) = id.split_once('@')
        {
            v.push(RestorePoint {
                taken_at_ms: parse_ts(ts).unwrap_or(0),
                reason: Some(reason.into()),
                files: read_set(&dir).map(|s| s.into_keys().collect()).unwrap_or_default(),
                id,
            });
        }
    }
    v.sort_by(|a, b| b.taken_at_ms.cmp(&a.taken_at_ms).then_with(|| b.id.cmp(&a.id)));
    v
}

/// 기간이 지난 계기 백업을 지운다.
pub fn prune_points(history: &Path, max_days: u64, now_ms: i64) -> usize {
    if max_days == 0 {
        return 0;
    }
    let cutoff = now_ms - max_days as i64 * 86_400_000;
    restore_points(history)
        .iter()
        .filter(|p| p.reason.is_some() && p.taken_at_ms < cutoff)
        .filter(|p| point_dir(history, &p.id).is_some_and(|d| std::fs::remove_dir_all(d).is_ok()))
        .count()
}

/// 한 시점의 내용과 그 시점이 디렉터리 전체인지.
pub fn load_point(history: &Path, id: &str) -> io::Result<(FileSet, bool)> {
    if let Some(d) = point_dir(history, id) {
        if !d.is_dir() {
            return Err(io::ErrorKind::NotFound.into());
        }
        return Ok((read_set(&d)?, true));
    }
    let b = list_backups(history)
        .into_iter()
        .find(|b| b.path.file_name().is_some_and(|n| n == id))
        .ok_or(io::ErrorKind::NotFound)?;
    Ok(([(b.file.clone(), std::fs::read(&b.path)?)].into(), false))
}

/// `config (충돌).toml`, `config 2.toml`, `config (conflicted copy …).toml`, `config.sync-conflict-….toml`
/// 류의 사본이면 원본 이름 (FR-SET-078).
pub fn conflict_of(name: &str) -> Option<String> {
    const KNOWN: [&str; 8] = ["config", "keymap", "commands", "local", "rules", "profiles", "snippets", "quicklinks"];
    let stem = name.strip_suffix(".toml")?;
    let base = KNOWN.into_iter().find(|k| stem.strip_prefix(k).is_some_and(|r| r.starts_with([' ', '(', '.', '-'])))?;
    let rest = stem[base.len()..].trim().to_lowercase();
    let numbered = !rest.is_empty() && rest.trim_matches(['(', ')']).chars().all(|c| c.is_ascii_digit());
    let named = rest.starts_with('(') && rest.ends_with(')');
    (numbered || named || rest.contains("conflict") || rest.contains("충돌")).then(|| format!("{base}.toml"))
}

/// 줄 단위 차이. 바뀐 줄만 `-`, `+`로 보인다. 아주 긴 파일은 통째로 바뀐 것으로 본다.
pub fn diff_lines(old: &str, new: &str) -> Vec<String> {
    let (mut a, mut b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    a.drain(..same);
    b.drain(..same);
    while !a.is_empty() && !b.is_empty() && a.last() == b.last() {
        a.pop();
        b.pop();
    }
    if a.len().saturating_mul(b.len()) > 4_000_000 {
        return a.iter().map(|l| format!("- {l}")).chain(b.iter().map(|l| format!("+ {l}"))).collect();
    }
    let w = b.len() + 1;
    let mut t = vec![0u32; (a.len() + 1) * w];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            t[i * w + j] =
                if a[i] == b[j] { t[(i + 1) * w + j + 1] + 1 } else { t[(i + 1) * w + j].max(t[i * w + j + 1]) };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            i += 1;
            j += 1;
        } else if j >= b.len() || (i < a.len() && t[(i + 1) * w + j] >= t[i * w + j + 1]) {
            out.push(format!("- {}", a[i]));
            i += 1;
        } else {
            out.push(format!("+ {}", b[j]));
            j += 1;
        }
    }
    out
}

impl ConfigStore {
    /// 지금의 설정 디렉터리 전체를 보관한다.
    pub fn snapshot(&self, reason: &str) -> Result<String, ConfigError> {
        let _g = self.lock_writes();
        Ok(snapshot(&self.dirs().config, &self.dirs().config_history(), reason)?)
    }

    pub fn restore_points(&self) -> Vec<RestorePoint> {
        restore_points(&self.dirs().config_history())
    }

    /// 복원하면 바뀔 내용 (파일, 바뀌는 줄).
    pub fn restore_diff(&self, id: &str, file: Option<&str>) -> Result<Vec<(String, Vec<String>)>, ConfigError> {
        let now = read_set(&self.dirs().config)?;
        let (then, whole) = load_point(&self.dirs().config_history(), id)?;
        let text = |s: &FileSet, n: &str| s.get(n).map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
        let mut names: Vec<&String> = then.keys().chain(now.keys().filter(|_| whole)).collect();
        names.sort();
        names.dedup();
        Ok(names
            .into_iter()
            .filter(|n| file.is_none_or(|f| f == n.as_str()) && then.get(*n) != now.get(*n))
            .map(|n| (n.clone(), diff_lines(&text(&now, n), &text(&then, n))))
            .collect())
    }

    /// 시점으로 되돌린다. 전체 시점이면 그때 없던 파일은 지워 디렉터리가 바이트 단위로 같아진다.
    /// 되돌리기 직전 상태를 먼저 보관하고 그 시점의 ID를 준다.
    pub fn restore(&self, id: &str, file: Option<&str>) -> Result<(ConfigChange, String), ConfigError> {
        let (then, whole) = load_point(&self.dirs().config_history(), id)?;
        if let Some(f) = file
            && !then.contains_key(f)
        {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        let undo = self.snapshot("restore")?;
        self.write_set(&then, whole && file.is_none(), |n| file.is_none_or(|f| f == n))?;
        Ok((self.reload(), undo))
    }

    /// 파일을 통째로 바꾸거나(`None`이면) 지운다. 먼저 `reason`으로 보관하고 그 ID를 준다.
    pub fn apply_files(
        &self,
        files: &BTreeMap<String, Option<String>>,
        reason: &str,
    ) -> Result<(ConfigChange, String), ConfigError> {
        if let Some(bad) = files.keys().find(|n| !valid_name(n)) {
            return Err(ConfigError::Edit { file: bad.into(), reason: "invalid name".into() });
        }
        let undo = self.snapshot(reason)?;
        let set: FileSet =
            files.iter().filter_map(|(n, b)| Some((n.clone(), b.as_ref()?.clone().into_bytes()))).collect();
        self.write_set(&set, false, |_| true)?;
        for n in files.iter().filter(|(_, b)| b.is_none()).map(|(n, _)| n) {
            match std::fs::remove_file(self.dirs().config.join(n)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok((self.reload(), undo))
    }

    /// 묶음을 쓴다. `exact`이면 묶음에 없는 파일을 지운다.
    pub(crate) fn write_set(&self, set: &FileSet, exact: bool, only: impl Fn(&str) -> bool) -> Result<(), ConfigError> {
        let _g = self.lock_writes();
        let dir = &self.dirs().config;
        for (n, body) in set.iter().filter(|(n, _)| only(n)) {
            if !valid_name(n) {
                return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
            }
            let p = dir.join(n);
            if std::fs::read(&p).ok().as_deref() == Some(body.as_slice()) {
                continue;
            }
            // 스크립트의 실행 권한은 내용과 함께 옮긴다. 신뢰는 옮기지 않는다.
            atomic_write(&p, body)?;
            #[cfg(unix)]
            if n.starts_with("scripts/") {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        if exact {
            for n in read_set(dir)?.keys().filter(|n| !set.contains_key(*n)) {
                std::fs::remove_file(dir.join(n))?;
            }
        }
        Ok(())
    }

    /// 충돌 사본 (사본 이름, 원본 이름).
    pub fn conflict_copies(&self) -> Vec<(String, String)> {
        let mut v: Vec<_> = std::fs::read_dir(&self.dirs().config)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                conflict_of(&n).map(|o| (n, o))
            })
            .collect();
        v.sort();
        v
    }

    /// 충돌 사본을 정리한다. `use_copy`면 사본의 내용을 쓰고, 아니면 원본을 둔다. 어느 쪽이든 진 쪽은 백업에 남는다.
    pub fn resolve_conflict(&self, copy: &str, use_copy: bool) -> Result<ConfigChange, ConfigError> {
        let original = conflict_of(copy).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let path = self.dirs().config.join(copy);
        let body = std::fs::read(&path)?;
        self.snapshot("conflict")?;
        history::backup(&self.dirs().config_history(), &original, &body, history::now_ms())?;
        if use_copy {
            self.write_set(&[(original, body)].into(), false, |_| true)?;
        }
        std::fs::remove_file(path)?;
        Ok(self.reload())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["config.toml", "scripts/a.sh", "rules.toml"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in [
            "../config.toml",
            "/etc/x.toml",
            "scripts/../a.toml",
            "a/b/c",
            "other/x.sh",
            ".x.toml",
            "a.txt",
            "",
            "c:x.toml",
            "scripts/.x",
            "scripts//x",
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn fr_set_078_conflict_names() {
        for (n, o) in [
            ("config (충돌).toml", "config.toml"),
            ("config 2.toml", "config.toml"),
            ("keymap (Mac의 충돌하는 사본 2026-12-01).toml", "keymap.toml"),
            ("rules.sync-conflict-20261201-1.toml", "rules.toml"),
        ] {
            assert_eq!(conflict_of(n).as_deref(), Some(o), "{n}");
        }
        for n in ["config.toml", "configuration.toml", "keymap-work.toml", "config.toml.bak"] {
            assert_eq!(conflict_of(n), None, "{n}");
        }
    }

    #[test]
    fn diff_shows_only_changes() {
        assert_eq!(diff_lines("a\nb\nc\nd\n", "a\nx\nc\nd\ne\n"), ["- b", "+ x", "+ e"]);
        assert!(diff_lines("a\n", "a\n").is_empty());
    }

    proptest::proptest! {
        /// 차이를 옛 내용에 적용하면 새 내용이 된다: 빠진 줄과 더한 줄의 개수가 맞다.
        #[test]
        fn diff_counts(a in proptest::collection::vec("[a-c]", 0..12), b in proptest::collection::vec("[a-c]", 0..12)) {
            let d = diff_lines(&a.join("\n"), &b.join("\n"));
            let minus = d.iter().filter(|l| l.starts_with('-')).count();
            let plus = d.iter().filter(|l| l.starts_with('+')).count();
            proptest::prop_assert_eq!(a.len() + plus, b.len() + minus);
        }
        #[test]
        fn valid_names_stay_inside(n in "[a-z./\\\\]{0,24}") {
            if valid_name(&n) {
                let p = Path::new("/base").join(&n);
                proptest::prop_assert!(p.starts_with("/base") && !n.contains(".."));
            }
        }
    }
}
