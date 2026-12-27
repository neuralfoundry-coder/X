//! `FileOps`: 휴지통(freedesktop Trash 1.0), 덮어쓰지 않는 이동, 볼륨 성질, 기본 앱 연결 (specs/04 §8.3).

use std::ffi::CString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use x_pal::*;

use crate::files::file_uri;
use crate::util::{Roots, file_name, write_atomic};

/// 설치되는 데스크톱 항목의 이름 (`apps/linux/dist`).
pub const DESKTOP_ID: &str = "dev.x.agent.desktop";

pub struct LinuxFileOps {
    roots: Roots,
}

/// 홈에서 그 자신은 지울 수 없는 폴더와, 안까지 지킬 폴더.
const HOME_KEPT: [&str; 11] = [
    "Desktop",
    "Documents",
    "Downloads",
    "Music",
    "Pictures",
    "Public",
    "Templates",
    "Videos",
    ".cache",
    ".config",
    ".local/share",
];
const HOME_LOCKED: [&str; 5] = [".ssh", ".gnupg", ".local/share/keyrings", ".local/share/x", ".config/x"];

fn rules(root: &str, home: Option<&Path>, data_home: &Path) -> DiskRules {
    let base = root.trim_end_matches('/');
    let text = |p: PathBuf| p.to_string_lossy().into_owned();
    let mut r = DiskRules::default();
    r.devices.extend(std::fs::metadata(root).map(|m| m.dev()));
    r.skip = vec![format!("{base}/lost+found"), format!("{base}/.Trash"), format!("{base}/.Trash-{}", uid())];
    r.skip.push(text(data_home.join("Trash")));
    if root == "/" {
        let own =
            ["/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/proc", "/run", "/sbin", "/snap", "/sys"];
        r.skip.extend(own.iter().chain(&["/usr", "/var/lib"]).map(|s| s.to_string()));
        r.locked.push("/var".into());
        r.kept.extend(["/home", "/root", "/opt", "/srv", "/mnt", "/media", "/tmp"].map(String::from));
    }
    if let Some(h) = home {
        r.kept.push(text(h.into()));
        r.kept.extend(HOME_KEPT.iter().map(|n| text(h.join(n))));
        r.locked.extend(HOME_LOCKED.iter().map(|n| text(h.join(n))));
    }
    r
}

fn cpath(p: &Path) -> PalResult<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| PalError::NotFound)
}

fn os(e: std::io::Error) -> PalError {
    match e.kind() {
        std::io::ErrorKind::NotFound => PalError::NotFound,
        _ => PalError::Os(format!("errno {}", e.raw_os_error().unwrap_or(0))),
    }
}

fn uid() -> u32 {
    // SAFETY: 인자 없는 조회.
    unsafe { libc::getuid() }
}

/// 폴더가 놓인 마운트의 맨 위.
fn mount_top(dir: &Path, dev: u64) -> PathBuf {
    let mut top = dir.to_path_buf();
    while let Some(up) = top.parent() {
        if !std::fs::symlink_metadata(up).is_ok_and(|m| m.dev() == dev) {
            break;
        }
        top = up.to_path_buf();
    }
    top
}

fn private_dir(p: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p)
}

/// 다른 볼륨의 휴지통. 관리자가 만든 `.Trash`는 링크가 아니고 고정 비트가 있을 때만 믿는다.
fn volume_trash(top: &Path) -> PathBuf {
    let shared = top.join(".Trash");
    let ok = std::fs::symlink_metadata(&shared).is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o1000 != 0);
    if ok && private_dir(&shared.join(uid().to_string())).is_ok() {
        return shared.join(uid().to_string());
    }
    top.join(format!(".Trash-{}", uid()))
}

/// `이름`, `이름.2`, `이름.3` … 정보 파일을 먼저 만들어 이름을 차지한다.
fn trash_one(home: &Path, p: &Path) -> PalResult<()> {
    let m = std::fs::symlink_metadata(p).map_err(os)?;
    let (Some(name), Some(parent)) = (p.file_name(), p.parent()) else { return Err(PalError::NotFound) };
    // 링크를 지나 온 경로여도 파일이 실제로 있는 폴더를 적는다. 파일 자체가 링크면 링크를 옮긴다.
    let real = std::fs::canonicalize(if parent.as_os_str().is_empty() { Path::new(".") } else { parent })
        .map_err(os)?
        .join(name);
    let dir = real.parent().unwrap_or(Path::new("/"));
    private_dir(home).map_err(os)?;
    let same = std::fs::metadata(home).is_ok_and(|h| h.dev() == m.dev());
    let (trash, shown) = if same {
        (home.to_path_buf(), real.clone())
    } else {
        let top = mount_top(dir, m.dev());
        let t = volume_trash(&top);
        // 볼륨의 휴지통에는 볼륨 안의 상대 경로를 적는다.
        (t, real.strip_prefix(&top).unwrap_or(&real).to_path_buf())
    };
    let (files, info) = (trash.join("files"), trash.join("info"));
    private_dir(&files).and_then(|()| private_dir(&info)).map_err(os)?;
    let path = file_uri(&shown.to_string_lossy()).trim_start_matches("file://").to_string();
    let text = format!("[Trash Info]\nPath={path}\nDeletionDate={}\n", local_time()?);
    let base = file_name(&real);
    for n in 1..10_000 {
        let name = if n == 1 { base.clone() } else { format!("{base}.{n}") };
        let card = info.join(format!("{name}.trashinfo"));
        match std::fs::File::create_new(&card) {
            Ok(mut f) => {
                let r = f.write_all(text.as_bytes()).map_err(os).and_then(|()| rename_new(&real, &files.join(&name)));
                match r {
                    Ok(true) => return Ok(()),
                    r => {
                        let _ = std::fs::remove_file(&card);
                        // 정보 없이 남아 있던 같은 이름의 파일이 있다. 다음 번호로.
                        r?;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(os(e)),
        }
    }
    Err(PalError::Os("trash names".into()))
}

/// `YYYY-MM-DDThh:mm:ss`, 이 컴퓨터의 시간대.
fn local_time() -> PalResult<String> {
    // SAFETY: 0으로 채운 구조체에 쓰고 성공했을 때만 읽는다.
    let t = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut t: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut t).is_null() {
            return Err(PalError::Os("localtime".into()));
        }
        t
    };
    Ok(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        t.tm_year + 1900,
        t.tm_mon + 1,
        t.tm_mday,
        t.tm_hour,
        t.tm_min,
        t.tm_sec
    ))
}

fn rename_new(from: &Path, to: &Path) -> PalResult<bool> {
    let (a, b) = (cpath(from)?, cpath(to)?);
    let at = libc::AT_FDCWD;
    // SAFETY: 두 경로 모두 널로 끝나는 살아 있는 문자열이다.
    if unsafe { libc::renameat2(at, a.as_ptr(), at, b.as_ptr(), libc::RENAME_NOREPLACE) } == 0 {
        return Ok(true);
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::EEXIST) => Ok(false),
        // 이 플래그를 모르는 파일 시스템. 확인과 이동 사이에 틈이 있다.
        Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP) => {
            std::fs::symlink_metadata(from).map_err(os)?;
            if std::fs::symlink_metadata(to).is_ok() {
                return Ok(false);
            }
            std::fs::rename(from, to).map_err(os)?;
            Ok(true)
        }
        _ => Err(os(e)),
    }
}

/// `[Default Applications]`의 값 하나를 바꾼다. 다른 줄은 그대로 둔다. `None`이면 우리 것일 때만 지운다.
fn set_default(text: &str, mime: &str, app: Option<&str>) -> String {
    const HEAD: &str = "[Default Applications]";
    let (mut out, mut inside, mut done) = (Vec::new(), false, false);
    let line = app.map(|a| format!("{mime}={a}"));
    for l in text.lines() {
        if l.trim_start().starts_with('[') {
            inside = l.trim() == HEAD;
            out.push(l.to_string());
            if inside && !done {
                out.extend(line.clone());
                done = true;
            }
            continue;
        }
        let old = inside.then(|| l.split_once('=')).flatten().filter(|(k, _)| k.trim() == mime);
        match (old, app) {
            (Some(_), Some(_)) => {}
            (Some((_, v)), None) if v.trim().trim_end_matches(';') == DESKTOP_ID => {}
            _ => out.push(l.to_string()),
        }
    }
    if !done && let Some(l) = line {
        if out.last().is_some_and(|l| !l.is_empty()) {
            out.push(String::new());
        }
        out.extend([HEAD.to_string(), l]);
    }
    out.join("\n") + "\n"
}

/// `mimeapps.list`에 적힌 기본 앱.
fn default_of(text: &str, mime: &str) -> Option<String> {
    let body = text.lines().skip_while(|l| l.trim() != "[Default Applications]").skip(1);
    body.take_while(|l| !l.trim_start().starts_with('['))
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == mime)
        .and_then(|(_, v)| v.split(';').map(str::trim).find(|v| !v.is_empty()).map(String::from))
}

/// X가 맡고 있던 연결을 모두 거둔다 (FR-SET-112).
pub fn release_defaults(roots: &Roots) -> PalResult<()> {
    let p = roots.config_home.join("mimeapps.list");
    let Ok(text) = std::fs::read_to_string(&p) else { return Ok(()) };
    let mimes: Vec<String> = text.lines().filter_map(|l| l.split_once('=')).map(|(k, _)| k.trim().into()).collect();
    let new = mimes.iter().fold(text.clone(), |t, m| set_default(&t, m, None));
    if new.trim_end() == text.trim_end() { Ok(()) } else { write_atomic(&p, &new) }
}

impl LinuxFileOps {
    pub fn new(roots: Roots) -> Self {
        Self { roots }
    }

    /// 확장자의 MIME 형식 (shared-mime-info의 `globs2`: `50:application/zip:*.zip`).
    fn mime(&self, ext: &str) -> PalResult<String> {
        let want = format!("*.{}", ext.trim_start_matches('.').to_lowercase());
        let dirs = std::iter::once(&self.roots.data_home).chain(&self.roots.data_dirs);
        for d in dirs {
            let Ok(t) = std::fs::read_to_string(d.join("mime/globs2")) else { continue };
            // 무게가 큰 것이 먼저 적혀 있다.
            let hit = t.lines().filter(|l| !l.starts_with('#')).find_map(|l| {
                let mut f = l.splitn(4, ':');
                let (_, mime, glob) = (f.next()?, f.next()?, f.next()?);
                (glob == want).then(|| mime.to_string())
            });
            if let Some(m) = hit {
                return Ok(m);
            }
        }
        Err(PalError::NotFound)
    }
}

pub fn volume(dir: &Path) -> PalResult<VolumeInfo> {
    let c = cpath(dir)?;
    // SAFETY: 0으로 채운 구조체에 쓰고 성공했을 때만 읽는다. 경로는 살아 있다.
    let (v, f) = unsafe {
        let (mut v, mut f): (libc::statvfs, libc::statfs) = (std::mem::zeroed(), std::mem::zeroed());
        if libc::statvfs(c.as_ptr(), &mut v) != 0 || libc::statfs(c.as_ptr(), &mut f) != 0 {
            return Err(os(std::io::Error::last_os_error()));
        }
        (v, f)
    };
    // msdos, exfat, ntfs(ntfs3), smb2, cifs. FUSE로 붙은 NTFS는 이름을 알 수 없어 마운트 표를 봐야 한다.
    let windows =
        matches!(f.f_type as u32, 0x4d44 | 0x2011_BAB0 | 0x5346_544E | 0x7366_746E | 0xFE53_4D42 | 0xFF53_4D42);
    Ok(VolumeInfo {
        free_bytes: v.f_bavail.saturating_mul(v.f_frsize),
        // 폴더마다 대소문자를 가리지 않게 할 수 있지만(casefold) 드물다.
        case_sensitive: !windows,
        windows_names: windows,
        max_name_bytes: u32::try_from(v.f_namemax).ok().filter(|m| *m > 0).unwrap_or(255),
    })
}

impl FileOps for LinuxFileOps {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn trash(&self, paths: &[String]) -> PalResult<()> {
        let home = self.roots.data_home.join("Trash");
        paths.iter().try_for_each(|p| trash_one(&home, Path::new(p)))
    }

    fn disk_rules(&self, root: &str) -> PalResult<DiskRules> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Ok(rules(root, home.as_deref(), &self.roots.data_home))
    }

    fn volume(&self, dir: &str) -> PalResult<VolumeInfo> {
        volume(Path::new(dir))
    }

    /// Linux에는 출처를 적는 공통 장치가 없다 (FR-ARC-077 Linux X).
    fn origin_mark(&self, _: &str) -> PalResult<Option<OriginMark>> {
        Ok(None)
    }

    fn set_origin_mark(&self, _: &str, _: &OriginMark) -> PalResult<()> {
        Err(PalError::unsupported("pal.linux.no_origin_mark"))
    }

    fn rename_new(&self, from: &str, to: &str) -> PalResult<bool> {
        rename_new(Path::new(from), Path::new(to))
    }

    fn claim_extension(&self, ext: &str) -> PalResult<()> {
        let mime = self.mime(ext)?;
        let mut dirs = std::iter::once(&self.roots.data_home).chain(&self.roots.data_dirs);
        if !dirs.any(|d| d.join("applications").join(DESKTOP_ID).is_file()) {
            // 없는 항목을 적으면 파일 관리자가 조용히 무시한다.
            return Err(PalError::unsupported("pal.linux.not_installed"));
        }
        let p = self.roots.config_home.join("mimeapps.list");
        let text = std::fs::read_to_string(&p).unwrap_or_default();
        write_atomic(&p, &set_default(&text, &mime, Some(DESKTOP_ID)))
    }

    fn owns_extension(&self, ext: &str) -> PalResult<bool> {
        let mime = self.mime(ext)?;
        let text = std::fs::read_to_string(self.roots.config_home.join("mimeapps.list")).unwrap_or_default();
        Ok(default_of(&text, &mime).as_deref() == Some(DESKTOP_ID))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::entries;
    use crate::util::testfs::{put, tree};

    fn text(p: PathBuf) -> String {
        std::fs::read_to_string(p).unwrap()
    }

    #[test]
    fn fr_mon_104_system_and_home_folders_are_protected() {
        let r = rules("/", Some(Path::new("/home/a")), Path::new("/home/a/.local/share"));
        for p in
            ["/etc/hosts", "/usr/bin/env", "/var/log/x", "/home", "/home/a", "/home/a/Documents", "/home/a/.ssh/id"]
        {
            assert!(!r.removable(p), "{p}");
        }
        assert!(!r.removable("/home/a/.local/share/Trash/files/x") && !r.removable("/home/a/.local/share/keyrings/k"));
        assert!(r.removable("/home/a/Downloads/x") && r.removable("/home/a/.cache/x") && r.skips("/proc"));
    }

    #[test]
    fn fr_arc_064_trash_follows_the_freedesktop_layout() {
        let d =
            tree(&[("home/보고서 1.txt", "a"), ("other/보고서 1.txt", "b"), ("home/dir/x", "c"), ("target", "keep")]);
        std::os::unix::fs::symlink(d.path().join("target"), d.path().join("home/link")).unwrap();
        let o = LinuxFileOps::new(Roots::under(d.path()));
        let at = |p: &str| d.path().join(p).to_str().unwrap().to_string();
        o.trash(&[at("home/보고서 1.txt"), at("other/보고서 1.txt"), at("home/dir"), at("home/link")]).unwrap();
        let t = d.path().join("data/Trash");
        assert_eq!(text(t.join("files/보고서 1.txt")), "a");
        assert_eq!(text(t.join("files/보고서 1.txt.2")), "b", "같은 이름은 번호를 붙인다");
        assert_eq!(text(t.join("files/dir/x")), "c");
        assert_eq!(text(d.path().join("target")), "keep", "링크만 옮긴다");
        assert!(t.join("files/link").is_symlink());
        let info = text(t.join("info/보고서 1.txt.2.trashinfo"));
        let mut l = info.lines();
        assert_eq!(l.next(), Some("[Trash Info]"));
        let path = l.next().unwrap().strip_prefix("Path=").unwrap();
        assert!(path.contains("%20") && path.is_ascii());
        let real = std::fs::canonicalize(d.path().join("other")).unwrap().join("보고서 1.txt");
        assert_eq!(crate::files::uri_path(&format!("file://{path}")).unwrap(), real.to_str().unwrap());
        assert_eq!(l.next().unwrap().strip_prefix("DeletionDate=").unwrap().len(), 19);
        assert_eq!(std::fs::metadata(&t).unwrap().permissions().mode() & 0o777, 0o700);
        // 없는 파일은 실패하고 정보 파일을 남기지 않는다.
        assert_eq!(o.trash(&[at("none")]), Err(PalError::NotFound));
        assert_eq!(entries(t.join("info")).len(), 4);
    }

    #[test]
    fn fr_arc_064_other_volumes_use_their_own_trash() {
        // /dev/shm은 언제나 다른 파일 시스템이다.
        let shm = Path::new("/dev/shm").join(format!("x-trash-{}", std::process::id()));
        std::fs::create_dir_all(&shm).unwrap();
        std::fs::write(shm.join("a"), "a").unwrap();
        let d = tempfile::tempdir().unwrap();
        let o = LinuxFileOps::new(Roots::under(d.path()));
        o.trash(&[shm.join("a").to_str().unwrap().into()]).unwrap();
        let t = Path::new("/dev/shm").join(format!(".Trash-{}", uid()));
        assert_eq!(text(t.join("files/a")), "a");
        let rel = shm.strip_prefix("/dev/shm").unwrap().join("a");
        assert!(text(t.join("info/a.trashinfo")).contains(&format!("Path={}\n", rel.display())), "볼륨 안의 상대 경로");
        std::fs::remove_dir_all(t).unwrap();
        std::fs::remove_dir_all(shm).unwrap();
    }

    #[test]
    fn fr_arc_063_rename_never_replaces() {
        let d = tree(&[("a", "a"), ("b", "b")]);
        let o = LinuxFileOps::new(Roots::under(d.path()));
        let at = |p: &str| d.path().join(p).to_str().unwrap().to_string();
        assert_eq!(o.rename_new(&at("a"), &at("b")), Ok(false));
        assert_eq!(text(d.path().join("b")), "b");
        assert_eq!(o.rename_new(&at("a"), &at("c")), Ok(true));
        assert_eq!(o.rename_new(&at("none"), &at("d")), Err(PalError::NotFound));
        let v = o.volume(d.path().to_str().unwrap()).unwrap();
        assert!(v.free_bytes > 0 && v.max_name_bytes >= 255 && v.case_sensitive && !v.windows_names);
        assert_eq!(o.origin_mark(&at("b")), Ok(None));
    }

    #[test]
    fn fr_arc_081_default_app_is_written_per_format() {
        let d = tree(&[
            ("share/mime/globs2", "# x\n50:application/zip:*.zip\n50:application/x-7z-compressed:*.7z\n"),
            (
                "config/mimeapps.list",
                "[Added Associations]\ntext/plain=a.desktop;\n\n[Default Applications]\napplication/zip=ark.desktop\ntext/plain=a.desktop\n",
            ),
        ]);
        let o = LinuxFileOps::new(Roots::under(d.path()));
        assert_eq!(o.claim_extension("zip"), Err(PalError::unsupported("pal.linux.not_installed")));
        put(d.path(), "share/applications/dev.x.agent.desktop", "");
        assert_eq!(o.owns_extension("zip"), Ok(false));
        o.claim_extension("zip").unwrap();
        o.claim_extension("7z").unwrap();
        assert_eq!((o.owns_extension("zip"), o.owns_extension("7z")), (Ok(true), Ok(true)));
        assert_eq!(o.claim_extension("nope"), Err(PalError::NotFound));
        let t = text(d.path().join("config/mimeapps.list"));
        assert!(t.contains("[Added Associations]\ntext/plain=a.desktop;") && !t.contains("ark"));
        // 거둘 때 남의 연결은 남는다.
        release_defaults(&o.roots).unwrap();
        let t = text(d.path().join("config/mimeapps.list"));
        assert!(!t.contains(DESKTOP_ID) && t.contains("text/plain=a.desktop\n"));
    }
}
