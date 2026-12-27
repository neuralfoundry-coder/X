//! 볼륨에서 파일을 찾고 지우기 위한 읽기 (specs/05 §4.10). 내용은 읽지 않고 이름·크기·시각만 본다.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::capability::{PalError, PalResult};

/// 폴더 안의 항목 하나. 심볼릭 링크와 특수 파일은 나오지 않는다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskItem {
    pub name: String,
    pub is_dir: bool,
    /// 디스크에서 실제로 차지하는 크기. 폴더는 0이다.
    pub bytes: u64,
    /// 마지막 수정 시각 (유닉스 초).
    pub modified: i64,
    /// OS가 숨긴 항목.
    pub hidden: bool,
    /// 놓인 장치. 다른 볼륨으로 넘어가지 않으려고 본다. 모르면 0.
    pub device: u64,
    /// 내용이 이 기기에 없다(클라우드에만 있다). 열면 내려받게 되므로 들어가지 않는다.
    pub remote: bool,
    /// 이름이 여럿인 파일(하드 링크)의 번호. 이름 하나를 지워도 공간은 늘지 않는다.
    pub linked: Option<u64>,
}

/// 볼륨 하나를 훑을 때 지킬 것. 경로는 모두 절대 경로다.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskRules {
    /// 들어가도 되는 장치. 비어 있으면 가리지 않는다.
    pub devices: Vec<u64>,
    /// 들어가지 않는 폴더.
    pub skip: Vec<String>,
    /// 그 자신과 아래의 모든 것을 지울 수 없다.
    pub locked: Vec<String>,
    /// 그 자신은 지울 수 없지만 안의 것은 지울 수 있다.
    pub kept: Vec<String>,
    /// 권한이 없어 일부를 건너뛴다.
    pub limited: bool,
}

/// 비교용 경로: 대소문자와 구분자, 끝의 구분자를 무시한다. 지우지 못하는 쪽으로만 틀린다.
pub fn disk_key(p: &str) -> String {
    let k = p.replace('\\', "/").to_lowercase();
    let k = k.trim_end_matches('/');
    if k.is_empty() { "/".into() } else { k.into() }
}

fn under(p: &str, top: &str) -> bool {
    p == top || top == "/" || p.strip_prefix(top).is_some_and(|r| r.starts_with('/'))
}

impl DiskRules {
    pub fn skips(&self, path: &str) -> bool {
        let p = disk_key(path);
        self.skip.iter().any(|s| disk_key(s) == p)
    }

    /// 지워도 되는가. 지킬 것을 품은 폴더도 지울 수 없다.
    pub fn removable(&self, path: &str) -> bool {
        let p = disk_key(path);
        // 볼륨의 맨 위, `..`이 든 경로, 상대 경로는 받지 않는다.
        if p == "/" || (p.len() == 2 && p.ends_with(':')) || p.split('/').any(|c| c == ".." || c == ".") {
            return false;
        }
        if !Path::new(path).is_absolute() {
            return false;
        }
        !self.locked.iter().chain(&self.skip).any(|l| under(&p, &disk_key(l)))
            && !self.locked.iter().chain(&self.skip).chain(&self.kept).any(|l| under(&disk_key(l), &p))
    }
}

fn os(e: std::io::Error) -> PalError {
    match e.kind() {
        std::io::ErrorKind::NotFound => PalError::NotFound,
        k => PalError::Os(k.to_string()),
    }
}

fn describe(name: String, m: &std::fs::Metadata) -> Option<DiskItem> {
    let (is_dir, is_file) = (m.is_dir(), m.is_file());
    if !is_dir && !is_file {
        return None;
    }
    let modified =
        m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
    #[cfg(unix)]
    let (bytes, device, linked) = {
        use std::os::unix::fs::MetadataExt;
        (m.blocks() * 512, m.dev(), (is_file && m.nlink() > 1).then(|| m.ino()))
    };
    #[cfg(not(unix))]
    let (bytes, device, linked) = (m.len(), 0, None);
    #[cfg(target_os = "macos")]
    let (hidden, remote) = {
        use std::os::macos::fs::MetadataExt;
        // UF_HIDDEN, SF_DATALESS
        (m.st_flags() & 0x8000 != 0, m.st_flags() & 0x4000_0000 != 0)
    };
    #[cfg(windows)]
    let (hidden, remote) = {
        use std::os::windows::fs::MetadataExt;
        // HIDDEN | SYSTEM, OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS
        (m.file_attributes() & 0x6 != 0, m.file_attributes() & 0x44_1000 != 0)
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let (hidden, remote) = (false, false);
    let hidden = hidden || name.starts_with('.');
    Some(DiskItem { name, is_dir, bytes: if is_dir { 0 } else { bytes }, modified, hidden, device, remote, linked })
}

/// 폴더 바로 아래의 항목. 읽지 못한 항목은 뺀다.
pub fn list_dir(dir: &str) -> PalResult<Vec<DiskItem>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).map_err(os)? {
        let Ok(e) = e else { continue };
        // `DirEntry::metadata`는 링크를 따라가지 않는다.
        let Ok(m) = e.metadata() else { continue };
        out.extend(describe(e.file_name().to_string_lossy().into_owned(), &m));
    }
    Ok(out)
}

/// 항목 하나를 다시 읽는다. 링크면 `NotFound`.
pub fn disk_item(path: &str) -> PalResult<DiskItem> {
    let p = Path::new(path);
    let m = std::fs::symlink_metadata(p).map_err(os)?;
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    describe(name, &m).ok_or(PalError::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn fr_mon_104_rules_protect_ancestors_and_descendants() {
        let r = DiskRules {
            skip: vec!["/System".into()],
            locked: vec!["/Users/a/.ssh".into()],
            kept: vec!["/Users/a/Documents".into()],
            ..Default::default()
        };
        for p in [
            "/",
            "/System",
            "/system/Library",
            "/Users",
            "/Users/a",
            "/Users/a/.ssh",
            "/users/A/.SSH/id",
            "/Users/a/Documents",
            "/Users/a/Documents/",
            "/Users/a/Downloads/../.ssh/id",
            "relative/file",
        ] {
            assert!(!r.removable(p), "{p}");
        }
        for p in ["/Users/a/Documents/x", "/Users/a/.sshx", "/Users/a/Downloads", "/Systemic"] {
            assert!(r.removable(p), "{p}");
        }
        assert!(r.skips("/system/") && !r.skips("/System/Library"));
    }

    #[cfg(windows)]
    #[test]
    fn fr_mon_104_rules_protect_windows_paths() {
        let r = DiskRules {
            locked: vec![r"C:\Program Files".into()],
            kept: vec![r"C:\Users\a".into()],
            ..Default::default()
        };
        for p in [r"C:\", r"c:\program files\App\x.dll", r"C:\Users", "C:/Users/a", r"C:\Users\a\..\b"] {
            assert!(!r.removable(p), "{p}");
        }
        assert!(r.removable(r"C:\Users\a\Downloads\x.zip") && r.removable(r"D:\x"));
    }

    #[cfg(unix)]
    #[test]
    fn fr_mon_100_listing_ignores_links_and_measures_blocks() {
        let d = std::env::temp_dir().join(format!("x-pal-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("dir")).unwrap();
        std::fs::write(d.join("a.bin"), vec![1u8; 100_000]).unwrap();
        std::fs::write(d.join(".dot"), "x").unwrap();
        // 빈 구멍만 있는 파일은 자리를 거의 차지하지 않는다.
        std::fs::File::create(d.join("hole")).unwrap().set_len(1 << 30).unwrap();
        assert!(list_dir(d.to_str().unwrap()).unwrap().iter().all(|i| i.linked.is_none()));
        std::os::unix::fs::symlink(d.join("a.bin"), d.join("link")).unwrap();
        let mut l = list_dir(d.to_str().unwrap()).unwrap();
        l.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(l.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), [".dot", "a.bin", "dir", "hole"]);
        assert!(l[0].hidden && !l[1].hidden && l[2].is_dir);
        assert!(l[1].bytes >= 100_000 && l[3].bytes < 1 << 20);
        std::fs::hard_link(d.join("a.bin"), d.join("dir/again")).unwrap();
        let both = ["a.bin", "dir/again"].map(|n| disk_item(d.join(n).to_str().unwrap()).unwrap().linked);
        assert!(both[0].is_some() && both[0] == both[1]);
        std::fs::remove_file(d.join("dir/again")).unwrap();
        assert_eq!(disk_item(d.join("link").to_str().unwrap()), Err(PalError::NotFound));
        assert_eq!(disk_item(d.join("a.bin").to_str().unwrap()).unwrap(), l[1]);
        std::fs::remove_dir_all(d).unwrap();
    }
}
