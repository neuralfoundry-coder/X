//! 스테이징에서 최종 위치로 옮기기(게시)와 정리 (FR-ARC-062, 063, 079).
//!
//! 워커가 정책을 어겼더라도(취약점) 여기서 한 번 더 본다: 스테이징을 직접 읽어 있는 것만 옮기고,
//! 밖을 가리키는 링크가 있으면 전체를 버린다.

use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};

use x_ipc::archive::numbered_name;
use x_pal::FileOps;

use crate::config::Conflict;

pub const PREFIX: &str = ".x-partial-";

/// 게시 결과.
#[derive(Debug, Default)]
pub struct Published {
    /// 이 실행이 새로 만든 것들. 되돌리기가 휴지통으로 옮긴다.
    pub created: Vec<PathBuf>,
    /// (원래 이름, 바꾼 이름)
    pub renamed: Vec<(String, String)>,
    pub skipped: Vec<String>,
    /// 기존 파일을 바꿨다. 되돌릴 수 없다.
    pub overwritten: u64,
}

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn is_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

pub fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

fn pal(e: x_pal::PalError) -> io::Error {
    io::Error::other(e.to_string())
}

/// 겹치지 않는 이름으로 옮긴다. 옮긴 자리를 돌려준다.
fn place_new(ops: &dyn FileOps, from: &Path, to: &Path) -> io::Result<PathBuf> {
    if ops.rename_new(&text(from), &text(to)).map_err(pal)? {
        return Ok(to.into());
    }
    let name = to.file_name().unwrap_or_default().to_string_lossy().into_owned();
    for n in 2..100_000 {
        let next = to.with_file_name(numbered_name(&name, n));
        if ops.rename_new(&text(from), &text(&next)).map_err(pal)? {
            return Ok(next);
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// 항목 하나를 옮긴다. 폴더끼리 겹치면 정책에 따라 안을 합친다. 심볼릭 링크는 따라가지 않는다.
fn place(
    ops: &dyn FileOps,
    from: &Path,
    to: &Path,
    policy: Conflict,
    root: &Path,
    out: &mut Published,
) -> io::Result<()> {
    if ops.rename_new(&text(from), &text(to)).map_err(pal)? {
        out.created.push(to.into());
        return Ok(());
    }
    let shown = || text(to.strip_prefix(root).unwrap_or(to));
    match policy {
        Conflict::Overwrite | Conflict::Skip if is_dir(from) && is_dir(to) => {
            for name in children(from)? {
                place(ops, &from.join(&name), &to.join(&name), policy, root, out)?;
            }
            Ok(())
        }
        Conflict::Skip => {
            out.skipped.push(shown());
            Ok(())
        }
        // 폴더를 파일로 바꾸면 그 안의 것이 모두 사라진다. 종류가 다르면 이름을 바꿔 둘 다 남긴다.
        Conflict::Overwrite if !is_dir(from) && !is_dir(to) => {
            std::fs::rename(from, to)?;
            out.overwritten += 1;
            Ok(())
        }
        _ => {
            let at = place_new(ops, from, to)?;
            out.renamed.push((shown(), text(at.strip_prefix(root).unwrap_or(&at))));
            out.created.push(at);
            Ok(())
        }
    }
}

pub fn children(dir: &Path) -> io::Result<Vec<std::ffi::OsString>> {
    let mut v = std::fs::read_dir(dir)?.map(|e| e.map(|e| e.file_name())).collect::<io::Result<Vec<_>>>()?;
    v.sort();
    Ok(v)
}

/// 게시 전 검사: 링크가 스테이징 밖을 가리키지 않고, 일반 파일·폴더·링크만 있다.
pub fn inspect(staging: &Path) -> io::Result<bool> {
    let mut todo = vec![(staging.to_path_buf(), 0i64)];
    while let Some((dir, depth)) = todo.pop() {
        for e in std::fs::read_dir(&dir)? {
            let p = e?.path();
            let m = std::fs::symlink_metadata(&p)?;
            if m.is_dir() {
                todo.push((p, depth + 1));
            } else if m.is_symlink() {
                let mut at = depth;
                for c in std::fs::read_link(&p)?.components() {
                    match c {
                        Component::Normal(_) => at += 1,
                        Component::ParentDir => at -= 1,
                        Component::CurDir => {}
                        _ => return Ok(false),
                    }
                    if at < 0 {
                        return Ok(false);
                    }
                }
            } else if !m.is_file() {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// 스테이징 안의 최상위 항목들을 `dest`로 옮긴다. 도중에 실패하면 새로 만든 것을 되가져와 함께 지우게 한다.
pub fn publish(
    ops: &dyn FileOps,
    staging: &Path,
    dest: &Path,
    policy: Conflict,
    per_item: &HashMap<String, Conflict>,
) -> io::Result<Published> {
    let mut out = Published::default();
    let run = |out: &mut Published| -> io::Result<()> {
        for name in children(staging)? {
            let policy = name.to_str().and_then(|n| per_item.get(n)).copied().unwrap_or(policy);
            place(ops, &staging.join(&name), &dest.join(&name), policy, dest, out)?;
        }
        Ok(())
    };
    if let Err(e) = run(&mut out) {
        for (i, p) in out.created.iter().enumerate() {
            let _ = std::fs::rename(p, staging.join(format!(".back-{i}")));
        }
        return Err(e);
    }
    Ok(out)
}

/// 스테이징 폴더 자체를 풀 폴더로 쓴다. 이미 같은 이름의 폴더가 있으면 정책대로 합치거나 번호를 붙인다.
pub fn publish_folder(
    ops: &dyn FileOps,
    staging: &Path,
    folder: &Path,
    policy: Conflict,
) -> io::Result<(Published, PathBuf)> {
    let merge = matches!(policy, Conflict::Overwrite | Conflict::Skip) && is_dir(folder);
    if merge {
        return Ok((publish(ops, staging, folder, policy, &HashMap::new())?, folder.into()));
    }
    let at = place_new(ops, staging, folder)?;
    let mut out = Published { created: vec![at.clone()], ..Published::default() };
    if at != folder {
        let name = |p: &Path| text(Path::new(p.file_name().unwrap_or_default()));
        out.renamed.push((name(folder), name(&at)));
    }
    Ok((out, at))
}

/// 스테이징을 지운다. 우리가 만든 이름이 아니면 건드리지 않는다.
pub fn clean(staging: &Path) -> bool {
    let ours = staging.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(PREFIX));
    if !ours || !is_dir(staging) {
        return false;
    }
    if std::fs::remove_dir_all(staging).is_err() {
        // 쓰기 권한이 없는 폴더가 섞여 있으면 풀어 주고 다시 지운다.
        unlock(staging);
        let _ = std::fs::remove_dir_all(staging);
    }
    !exists(staging)
}

fn unlock(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if is_dir(&e.path()) {
            unlock(&e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use x_pal_fake::{Fake, Profile};

    fn write(root: &Path, files: &[(&str, &str)]) {
        for (n, b) in files {
            let p = root.join(n);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b).unwrap();
        }
    }

    fn read(p: PathBuf) -> String {
        std::fs::read_to_string(p).unwrap()
    }

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, Fake) {
        let t = tempfile::tempdir().unwrap();
        let (s, d) = (t.path().join(".x-partial-1"), t.path().join("dest"));
        std::fs::create_dir_all(&s).unwrap();
        write(&s, &[("dir/a", "new"), ("dir/b", "new"), ("f.txt", "new")]);
        write(&d, &[("dir/a", "old"), ("f.txt", "old"), ("mine", "old")]);
        (t, s, d, Fake::new(Profile::Macos))
    }

    #[test]
    fn fr_arc_015_policies_when_names_collide() {
        for policy in [Conflict::Rename, Conflict::Overwrite, Conflict::Skip] {
            let (_t, s, d, f) = setup();
            let r = publish(&f, &s, &d, policy, &HashMap::new()).unwrap();
            assert_eq!(read(d.join("mine")), "old");
            match policy {
                Conflict::Rename => {
                    assert_eq!((read(d.join("dir/a")), read(d.join("dir 2/a"))), ("old".into(), "new".into()));
                    assert_eq!(read(d.join("f 2.txt")), "new");
                    assert_eq!(r.renamed, [("dir".into(), "dir 2".into()), ("f.txt".into(), "f 2.txt".into())]);
                    assert_eq!((r.created.len(), r.overwritten), (2, 0));
                }
                Conflict::Overwrite => {
                    assert_eq!((read(d.join("dir/a")), read(d.join("dir/b"))), ("new".into(), "new".into()));
                    assert_eq!((r.created, r.overwritten), (vec![d.join("dir/b")], 2));
                }
                _ => {
                    assert_eq!((read(d.join("dir/a")), read(d.join("dir/b"))), ("old".into(), "new".into()));
                    assert_eq!(r.skipped, ["dir/a", "f.txt"]);
                    assert_eq!(r.overwritten, 0);
                }
            }
        }
    }

    #[test]
    fn overwrite_never_replaces_a_folder_with_a_file() {
        let (_t, s, d, f) = setup();
        std::fs::remove_file(d.join("f.txt")).unwrap();
        write(&d, &[("f.txt/keep", "old")]);
        let r = publish(&f, &s, &d, Conflict::Overwrite, &HashMap::new()).unwrap();
        assert_eq!((read(d.join("f.txt/keep")), read(d.join("f 2.txt"))), ("old".into(), "new".into()));
        assert_eq!(r.renamed.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn merging_does_not_follow_symlinks_out() {
        let (t, s, d, f) = setup();
        let outside = t.path().join("outside");
        write(&outside, &[("a", "safe")]);
        std::fs::remove_dir_all(d.join("dir")).unwrap();
        std::os::unix::fs::symlink(&outside, d.join("dir")).unwrap();
        publish(&f, &s, &d, Conflict::Overwrite, &HashMap::new()).unwrap();
        assert_eq!(read(outside.join("a")), "safe");
        assert!(!outside.join("b").exists());
        assert_eq!(read(d.join("dir 2/a")), "new");
    }

    /// 두 번째 이동부터 실패하는 볼륨.
    struct Flaky(Fake, std::sync::atomic::AtomicU32);

    impl FileOps for Flaky {
        fn capabilities(&self) -> x_pal::Capability {
            FileOps::capabilities(&self.0)
        }
        fn trash(&self, p: &[String]) -> x_pal::PalResult<()> {
            self.0.trash(p)
        }
        fn volume(&self, d: &str) -> x_pal::PalResult<x_pal::VolumeInfo> {
            self.0.volume(d)
        }
        fn origin_mark(&self, p: &str) -> x_pal::PalResult<Option<x_pal::OriginMark>> {
            self.0.origin_mark(p)
        }
        fn set_origin_mark(&self, r: &str, m: &x_pal::OriginMark) -> x_pal::PalResult<()> {
            self.0.set_origin_mark(r, m)
        }
        fn rename_new(&self, a: &str, b: &str) -> x_pal::PalResult<bool> {
            if self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
                return Err(x_pal::PalError::Os("full".into()));
            }
            self.0.rename_new(a, b)
        }
        fn claim_extension(&self, _: &str) -> x_pal::PalResult<()> {
            Ok(())
        }
        fn owns_extension(&self, _: &str) -> x_pal::PalResult<bool> {
            Ok(false)
        }
    }

    #[test]
    fn fr_arc_063_a_failed_publish_leaves_nothing() {
        let (_t, s, d, f) = setup();
        std::fs::remove_dir_all(d.join("dir")).unwrap();
        assert!(publish(&Flaky(f, 0.into()), &s, &d, Conflict::Rename, &HashMap::new()).is_err());
        assert_eq!(children(&d).unwrap(), ["f.txt", "mine"]);
        assert_eq!(read(d.join("f.txt")), "old");
        assert!(clean(&s));
    }

    #[cfg(unix)]
    #[test]
    fn fr_arc_073_escaping_links_fail_the_inspection() {
        let (_t, s, ..) = setup();
        assert!(inspect(&s).unwrap());
        std::os::unix::fs::symlink("../f.txt", s.join("dir/ok")).unwrap();
        assert!(inspect(&s).unwrap());
        std::os::unix::fs::symlink("../../x", s.join("dir/bad")).unwrap();
        assert!(!inspect(&s).unwrap());
        std::fs::remove_file(s.join("dir/bad")).unwrap();
        std::os::unix::fs::symlink("/etc", s.join("abs")).unwrap();
        assert!(!inspect(&s).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn clean_only_touches_our_folders() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), &[("mine/a", "1"), (".x-partial-9/ro/a", "1")]);
        assert!(!clean(&t.path().join("mine")));
        assert!(t.path().join("mine/a").exists());
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(t.path().join(".x-partial-9/ro"), std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(clean(&t.path().join(".x-partial-9")));
    }
}
