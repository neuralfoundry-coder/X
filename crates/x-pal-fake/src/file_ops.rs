//! `FileOps`의 가짜 구현. 이동은 실제 파일로 하되 시험이 만든 임시 폴더 안에서만 쓰고,
//! 휴지통과 출처 표식은 메모리에만 있다. 진짜 휴지통은 건드리지 않는다.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use x_pal::*;

use crate::Fake;

#[derive(Debug)]
pub struct FakeFileOps {
    pub volume: VolumeInfo,
    /// 휴지통으로 옮긴 경로. 실제 파일은 지운다.
    pub trashed: Vec<String>,
    pub marks: BTreeMap<PathBuf, OriginMark>,
    pub claimed: BTreeSet<String>,
    /// 볼륨을 훑고 지울 때 지킬 것. 읽기는 시험이 만든 진짜 폴더에서 한다.
    pub rules: DiskRules,
}

impl Default for FakeFileOps {
    fn default() -> Self {
        Self {
            volume: VolumeInfo {
                free_bytes: 1 << 40,
                case_sensitive: false,
                windows_names: false,
                max_name_bytes: 255,
            },
            trashed: Vec::new(),
            marks: BTreeMap::new(),
            claimed: BTreeSet::new(),
            rules: DiskRules::default(),
        }
    }
}

/// 심볼릭 링크를 따라가지 않고 아래의 모든 파일을 모은다.
fn walk(p: &Path, out: &mut Vec<PathBuf>) {
    let Ok(m) = std::fs::symlink_metadata(p) else { return };
    if m.is_dir() {
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            walk(&e.path(), out);
        }
    } else if m.is_file() {
        out.push(p.into());
    }
}

fn os(e: std::io::Error) -> PalError {
    if e.kind() == std::io::ErrorKind::NotFound { PalError::NotFound } else { PalError::Os(e.kind().to_string()) }
}

impl FileOps for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("file_ops")
    }

    fn trash(&self, paths: &[String]) -> PalResult<()> {
        self.check("file_ops")?;
        for p in paths {
            let m = std::fs::symlink_metadata(p).map_err(os)?;
            // 시험용 임시 폴더 밖의 것은 절대 지우지 않는다.
            let temp = std::env::temp_dir().canonicalize().map_err(os)?;
            let real = Path::new(p).parent().and_then(|d| d.canonicalize().ok());
            assert!(real.is_some_and(|d| d.starts_with(&temp)), "임시 폴더 밖을 휴지통으로 옮기려 했다");
            if m.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) }.map_err(os)?;
            self.with(|w| w.file_ops.trashed.push(p.clone()));
        }
        Ok(())
    }

    fn disk_rules(&self, _: &str) -> PalResult<DiskRules> {
        self.check("file_ops")?;
        Ok(self.with(|w| w.file_ops.rules.clone()))
    }

    fn volume(&self, dir: &str) -> PalResult<VolumeInfo> {
        std::fs::metadata(dir).map_err(os)?;
        Ok(self.with(|w| w.file_ops.volume))
    }

    fn origin_mark(&self, path: &str) -> PalResult<Option<OriginMark>> {
        Ok(self.with(|w| w.file_ops.marks.get(Path::new(path)).cloned()))
    }

    fn set_origin_mark(&self, root: &str, mark: &OriginMark) -> PalResult<()> {
        self.check("origin_mark")?;
        let mut files = Vec::new();
        walk(Path::new(root), &mut files);
        self.with(|w| w.file_ops.marks.extend(files.into_iter().map(|f| (f, mark.clone()))));
        Ok(())
    }

    fn rename_new(&self, from: &str, to: &str) -> PalResult<bool> {
        self.check("rename_new")?;
        if std::fs::symlink_metadata(to).is_ok() {
            return Ok(false);
        }
        std::fs::rename(from, to).map_err(os)?;
        // 표식은 파일을 따라간다.
        self.with(|w| {
            let moved: Vec<_> = w.file_ops.marks.keys().filter(|k| k.starts_with(from)).cloned().collect();
            for k in moved {
                if let (Some(m), Ok(rest)) = (w.file_ops.marks.remove(&k), k.strip_prefix(from)) {
                    let new = if rest.as_os_str().is_empty() { PathBuf::from(to) } else { Path::new(to).join(rest) };
                    w.file_ops.marks.insert(new, m);
                }
            }
        });
        Ok(true)
    }

    fn claim_extension(&self, ext: &str) -> PalResult<()> {
        self.check("file_ops")?;
        self.with(|w| w.file_ops.claimed.insert(ext.to_string()));
        Ok(())
    }

    fn owns_extension(&self, ext: &str) -> PalResult<bool> {
        Ok(self.with(|w| w.file_ops.claimed.contains(ext)))
    }
}
