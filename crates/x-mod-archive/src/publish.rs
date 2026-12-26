//! 스테이징에서 최종 위치로 옮기기(게시)와 정리 (FR-ARC-062, 063, 079).
//!
//! 워커가 정책을 어겼더라도(취약점) 여기서 한 번 더 본다: 스테이징을 직접 읽어 있는 것만 옮기고,
//! 밖을 가리키는 링크가 있으면 전체를 버린다.

use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};

use x_pal::FileOps;

use crate::config::Conflict;
use crate::moves::{self, Id, MoveError, Step, place_new};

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

/// 게시의 조건.
pub struct Rules<'a> {
    pub policy: Conflict,
    /// 최상위 이름마다 물어서 정한 정책.
    pub per_item: &'a HashMap<String, Conflict>,
    /// 어떤 정책에서도 바꾸지 않을 파일: 풀고 있는 원본과 그 조각들 (FR-ARC-014).
    pub keep: &'a [Id],
    pub cancel: &'a dyn Fn() -> bool,
}

pub(crate) fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn is_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

pub fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// 항목 하나를 어떻게 옮길지 정한다. 폴더끼리 겹치면 정책에 따라 안을 합친다. 심볼릭 링크는 따라가지 않는다.
fn plan(
    from: PathBuf,
    to: PathBuf,
    policy: Conflict,
    keep: &[Id],
    root: &Path,
    steps: &mut Vec<Step>,
    out: &mut Published,
) -> io::Result<()> {
    if !exists(&to) {
        steps.push(Step { from, to, over: false });
        return Ok(());
    }
    match policy {
        Conflict::Overwrite | Conflict::Skip if is_dir(&from) && is_dir(&to) => {
            for name in children(&from)? {
                plan(from.join(&name), to.join(&name), policy, keep, root, steps, out)?;
            }
        }
        Conflict::Skip => out.skipped.push(text(to.strip_prefix(root).unwrap_or(&to))),
        // 폴더를 파일로 바꾸면 그 안의 것이 모두 사라진다. 종류가 다르면 이름을 바꿔 둘 다 남긴다.
        // 원본은 대소문자나 정규화가 다르게 적혀 있어도, 하드 링크여도 같은 파일인지로 알아본다.
        _ => {
            let source = Id::of(&to).is_none_or(|i| keep.contains(&i));
            let over = policy == Conflict::Overwrite && !is_dir(&from) && !is_dir(&to) && !source;
            // 새 이름은 옮길 때 정한다. 겹치는 자리로 옮기려 하면 번호가 붙는다.
            steps.push(Step { from, to, over });
        }
    }
    Ok(())
}

pub fn children(dir: &Path) -> io::Result<Vec<std::ffi::OsString>> {
    let mut v = std::fs::read_dir(dir)?.map(|e| e.map(|e| e.file_name())).collect::<io::Result<Vec<_>>>()?;
    v.sort();
    Ok(v)
}

/// 링크 대상이 `depth`단계 아래의 링크에서 밖을 가리키지 않는가. `x_archive::policy::link_ok`와 같은 규칙이다:
/// 이름 뒤의 `..`는 그 이름이 다른 링크일 때 엉뚱한 곳으로 올라가므로 거부한다.
fn link_inside(target: &Path, depth: usize) -> bool {
    let (mut up, mut named) = (0, false);
    for c in target.components() {
        match c {
            Component::Normal(_) => named = true,
            Component::ParentDir if named => return false,
            Component::ParentDir => up += 1,
            Component::CurDir => {}
            _ => return false,
        }
    }
    up <= depth
}

/// 게시 전 검사: 링크가 스테이징 밖을 가리키지 않고, 일반 파일·폴더·링크만 있다.
pub fn inspect(staging: &Path) -> io::Result<bool> {
    let mut todo = vec![(staging.to_path_buf(), 0)];
    while let Some((dir, depth)) = todo.pop() {
        for e in std::fs::read_dir(&dir)? {
            let p = e?.path();
            let m = std::fs::symlink_metadata(&p)?;
            if m.is_dir() {
                todo.push((p, depth + 1));
            } else if m.is_symlink() {
                if !link_inside(&std::fs::read_link(&p)?, depth) {
                    return Ok(false);
                }
            } else if !m.is_file() {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// 스테이징 안의 최상위 항목들을 `dest`로 옮긴다. 도중에 실패하거나 취소하면 모두 되돌린다.
pub fn publish(ops: &dyn FileOps, staging: &Path, dest: &Path, rules: &Rules<'_>) -> Result<Published, MoveError> {
    let mut out = Published::default();
    let mut steps = Vec::new();
    for name in children(staging)? {
        let policy = name.to_str().and_then(|n| rules.per_item.get(n)).copied().unwrap_or(rules.policy);
        plan(staging.join(&name), dest.join(&name), policy, rules.keep, dest, &mut steps, &mut out)?;
    }
    let moved = moves::run(ops, staging, &steps, false, rules.cancel)?;
    let shown = |p: &Path| text(p.strip_prefix(dest).unwrap_or(p));
    for (s, m) in steps.iter().zip(moved) {
        out.overwritten += u64::from(m.replaced);
        if m.to != s.to {
            out.renamed.push((shown(&s.to), shown(&m.to)));
        }
        if !m.replaced || m.to != s.to {
            out.created.push(m.to);
        }
    }
    Ok(out)
}

/// 스테이징 폴더 자체를 풀 폴더로 쓴다. 이미 같은 이름의 폴더가 있으면 정책대로 합치거나 번호를 붙인다.
pub fn publish_folder(
    ops: &dyn FileOps,
    staging: &Path,
    folder: &Path,
    rules: &Rules<'_>,
) -> Result<(Published, PathBuf), MoveError> {
    let merge = matches!(rules.policy, Conflict::Overwrite | Conflict::Skip) && is_dir(folder);
    if merge {
        return Ok((publish(ops, staging, folder, rules)?, folder.into()));
    }
    if (rules.cancel)() {
        return Err(MoveError::Cancelled);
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
    use std::sync::atomic::{AtomicU32, Ordering};

    use x_pal_fake::{Fake, Profile};

    /// 옛 시험의 모양을 지키는 짧은 꼴.
    fn go(f: &dyn FileOps, s: &Path, d: &Path, policy: Conflict) -> Result<Published, MoveError> {
        publish(f, s, d, &Rules { policy, per_item: &HashMap::new(), keep: &[], cancel: &|| false })
    }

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
            let r = go(&f, &s, &d, policy).unwrap();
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
                    assert_eq!(r.skipped, [text(Path::new("dir").join("a").as_path()), "f.txt".into()]);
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
        let r = go(&f, &s, &d, Conflict::Overwrite).unwrap();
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
        go(&f, &s, &d, Conflict::Overwrite).unwrap();
        assert_eq!(read(outside.join("a")), "safe");
        assert!(!outside.join("b").exists());
        assert_eq!(read(d.join("dir 2/a")), "new");
    }

    /// `at`번째 이동에서 실패하는 볼륨. `dead`면 그 뒤의 이동도 모두 실패한다(강제 종료 흉내).
    struct Flaky {
        fake: Fake,
        n: AtomicU32,
        at: u32,
        dead: bool,
    }

    impl Flaky {
        fn new(at: u32, dead: bool) -> Self {
            Self { fake: Fake::new(Profile::Macos), n: 0.into(), at, dead }
        }
    }

    impl FileOps for Flaky {
        fn capabilities(&self) -> x_pal::Capability {
            FileOps::capabilities(&self.fake)
        }
        fn trash(&self, p: &[String]) -> x_pal::PalResult<()> {
            self.fake.trash(p)
        }
        fn volume(&self, d: &str) -> x_pal::PalResult<x_pal::VolumeInfo> {
            self.fake.volume(d)
        }
        fn origin_mark(&self, p: &str) -> x_pal::PalResult<Option<x_pal::OriginMark>> {
            self.fake.origin_mark(p)
        }
        fn set_origin_mark(&self, r: &str, m: &x_pal::OriginMark) -> x_pal::PalResult<()> {
            self.fake.set_origin_mark(r, m)
        }
        fn rename_new(&self, a: &str, b: &str) -> x_pal::PalResult<bool> {
            let n = self.n.fetch_add(1, Ordering::SeqCst);
            if n == self.at || (self.dead && n > self.at) {
                return Err(x_pal::PalError::Os("io".into()));
            }
            self.fake.rename_new(a, b)
        }
        fn claim_extension(&self, _: &str) -> x_pal::PalResult<()> {
            Ok(())
        }
        fn owns_extension(&self, _: &str) -> x_pal::PalResult<bool> {
            Ok(false)
        }
    }

    /// 보이는 파일과 내용. 스테이징과 보관 폴더도 들어간다.
    fn all(d: &Path) -> Vec<(String, String)> {
        let (mut v, mut todo) = (Vec::new(), vec![d.to_path_buf()]);
        while let Some(at) = todo.pop() {
            for n in children(&at).unwrap() {
                let p = at.join(n);
                if is_dir(&p) { todo.push(p) } else { v.push((text(p.strip_prefix(d).unwrap()), read(p))) }
            }
        }
        v.sort();
        v
    }

    const POLICIES: [Conflict; 3] = [Conflict::Rename, Conflict::Overwrite, Conflict::Skip];

    #[test]
    fn fr_arc_063_a_failure_at_any_point_restores_everything() {
        for policy in POLICIES {
            for at in 0.. {
                let (_t, s, d, _) = setup();
                let before = all(&d);
                let f = Flaky::new(at, false);
                let r = go(&f, &s, &d, policy);
                if f.n.load(Ordering::SeqCst) <= at {
                    assert!(at > 0 && r.is_ok());
                    break;
                }
                assert!(matches!(r, Err(MoveError::Io(_))), "{policy:?} {at}: {r:?}");
                assert_eq!(all(&d), before, "{policy:?} {at}");
                assert!(!moves::backup_of(&s).unwrap().exists());
                assert!(clean(&s));
            }
        }
    }

    #[test]
    fn fr_arc_062_cancelling_at_any_point_restores_everything() {
        for policy in POLICIES {
            for at in 0.. {
                let (_t, s, d, f) = setup();
                let before = all(&d);
                let n = AtomicU32::new(0);
                let cancel = || n.fetch_add(1, Ordering::SeqCst) >= at;
                let r = publish(&f, &s, &d, &Rules { policy, per_item: &HashMap::new(), keep: &[], cancel: &cancel });
                if r.is_ok() {
                    assert!(at > 0);
                    break;
                }
                assert!(matches!(r, Err(MoveError::Cancelled)));
                assert_eq!(all(&d), before, "{policy:?} {at}");
                assert!(!moves::backup_of(&s).unwrap().exists());
            }
        }
    }

    /// 어느 이동 뒤에 강제로 끝나도 다음 시작 때 원래대로 돌아온다.
    #[test]
    fn fr_arc_063_065_a_killed_publish_is_undone_at_the_next_start() {
        for policy in POLICIES {
            for at in 0.. {
                let (_t, s, d, f) = setup();
                let before = all(&d);
                let dead = Flaky::new(at, true);
                let r = go(&dead, &s, &d, policy);
                if r.is_ok() {
                    break;
                }
                let kept = moves::backup_of(&s).unwrap();
                moves::recover(&f, &kept).unwrap();
                clean(&s);
                assert_eq!(all(&d), before, "{policy:?} {at}");
                assert!(!kept.exists() && !s.exists());
            }
        }
    }

    /// 되돌리는 사이에 사용자가 그 이름의 파일을 만들었으면 둘 다 남긴다.
    #[test]
    fn fr_arc_063_recovery_never_loses_a_file() {
        let (_t, s, d, f) = setup();
        // `dir/a`를 비켜 둔 뒤 끝난다.
        assert!(matches!(go(&Flaky::new(1, true), &s, &d, Conflict::Overwrite), Err(MoveError::Rollback(_))));
        assert!(!d.join("dir/a").exists());
        write(&d, &[("dir/a", "mine")]);
        moves::recover(&f, &moves::backup_of(&s).unwrap()).unwrap();
        assert_eq!((read(d.join("dir/a")), read(d.join("dir/a 2"))), ("mine".into(), "old".into()));
    }

    #[test]
    fn a_finished_publish_only_drops_the_backup() {
        let (_t, s, d, f) = setup();
        let kept = moves::backup_of(&s).unwrap();
        write(&kept, &[("0", "old"), ("log", "{\"n\":1,\"to\":\"\",\"id\":{\"dev\":0,\"ino\":0},\"done\":true}\n")]);
        let before = all(&d);
        moves::recover(&f, &kept).unwrap();
        assert!(!kept.exists());
        assert_eq!(all(&d), before);
    }

    #[cfg(unix)]
    #[test]
    fn fr_arc_073_links_through_links_are_refused() {
        let (_t, s, ..) = setup();
        write(&s, &[("d/e/f", "1")]);
        std::os::unix::fs::symlink("../..", s.join("d/e/s")).unwrap();
        assert!(inspect(&s).unwrap());
        std::os::unix::fs::symlink("d/e/s/../x", s.join("m")).unwrap();
        assert!(!inspect(&s).unwrap());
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
