//! `FileOps`: 휴지통, 격리 속성, 볼륨 성질, 기본 앱 연결 (specs/04 §8.3).

use std::ffi::{CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use core_foundation::base::TCFType;
use core_foundation::string::{CFString, CFStringRef};
use objc2_foundation::{NSFileManager, NSString, NSURL};
use x_pal::*;

const QUARANTINE: &CStr = c"com.apple.quarantine";
/// 격리 속성의 상한. 실제 값은 100바이트 안팎이다.
const MAX_MARK: usize = 4096;
/// `kLSRolesViewer | kLSRolesEditor`
const LS_ROLES: u32 = 0x2 | 0x4;

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    static kUTTagClassFilenameExtension: CFStringRef;
    fn UTTypeCreatePreferredIdentifierForTag(
        class: CFStringRef,
        tag: CFStringRef,
        conforming: CFStringRef,
    ) -> CFStringRef;
    fn LSSetDefaultRoleHandlerForContentType(ty: CFStringRef, role: u32, bundle: CFStringRef) -> i32;
    fn LSCopyDefaultRoleHandlerForContentType(ty: CFStringRef, role: u32) -> CFStringRef;
}

pub struct MacFileOps;

/// 볼륨 맨 위에 OS가 두는 폴더. 휴지통에 든 것은 이미 지운 것이다.
const VOLUME_OWN: [&str; 6] =
    [".Trashes", ".Spotlight-V100", ".fseventsd", ".DocumentRevisions-V100", ".TemporaryItems", ".vol"];
/// 홈에서 그 자신은 지울 수 없는 폴더.
const HOME_KEPT: [&str; 18] = [
    "Applications",
    "Desktop",
    "Documents",
    "Downloads",
    "Movies",
    "Music",
    "Pictures",
    "Public",
    "Library/Application Support",
    "Library/Caches",
    "Library/Containers",
    "Library/Developer",
    "Library/Group Containers",
    "Library/LaunchAgents",
    "Library/Logs",
    "Library/Mobile Documents/com~apple~CloudDocs",
    "Library/Preferences",
    "Library/CloudStorage",
];
/// 잃으면 로그인이나 다른 앱이 망가지는 것. 안의 것도 지울 수 없다.
const HOME_LOCKED: [&str; 8] = [
    ".ssh",
    ".gnupg",
    "Library/Keychains",
    "Library/Mail",
    "Library/Messages",
    "Library/Application Support/com.apple.TCC",
    "Library/Application Support/AddressBook",
    "Library/Application Support/X",
];
/// 전체 디스크 접근이 없으면 열 때마다 OS가 묻거나 막는 폴더.
const HOME_PRIVATE: [&str; 5] =
    ["Library/Containers", "Library/Group Containers", "Library/Mail", "Library/Messages", "Library/Safari"];

fn rules(root: &str, home: Option<&Path>, full_access: bool) -> DiskRules {
    use std::os::unix::fs::MetadataExt;
    let base = root.trim_end_matches('/');
    let mut r = DiskRules { skip: VOLUME_OWN.iter().map(|n| format!("{base}/{n}")).collect(), ..Default::default() };
    // `/`는 봉인된 시스템 볼륨이고 사용자 자료는 데이터 볼륨에 있다. 둘은 한 볼륨처럼 보인다.
    let tops: &[&str] = if root == "/" { &["/", "/System/Volumes/Data"] } else { &[root] };
    r.devices = tops.iter().filter_map(|p| Some(std::fs::metadata(p).ok()?.dev())).collect();
    if root == "/" {
        let own =
            ["/System", "/Volumes", "/bin", "/cores", "/dev", "/sbin", "/usr", "/private/var/db", "/private/var/vm"];
        r.skip.extend(own.map(String::from));
        r.locked.extend(["/Library", "/private"].map(String::from));
        r.kept
            .extend(["/Applications", "/Applications/Utilities", "/Users", "/Users/Shared", "/opt"].map(String::from));
    }
    // 홈이 다른 볼륨에 있을 수도 있어 볼륨을 가리지 않고 지킨다.
    if let Some(h) = home {
        let at = |n: &&str| h.join(n).to_string_lossy().into_owned();
        r.kept.push(h.to_string_lossy().into_owned());
        r.kept.extend(HOME_KEPT.iter().map(at));
        r.locked.extend(HOME_LOCKED.iter().map(at));
        r.skip.push(at(&".Trash"));
        if !full_access {
            r.skip.extend(HOME_PRIVATE.iter().map(at));
            r.limited = h.starts_with(root);
        }
    }
    r
}

/// 전체 디스크 접근이 있는가. 묻는 창을 띄우지 않고, 막혀 있으면 조용히 실패하는 파일로 본다.
fn full_access(home: &Path) -> bool {
    std::fs::File::open(home.join("Library/Application Support/com.apple.TCC/TCC.db")).is_ok()
}

fn cpath(p: &Path) -> PalResult<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| PalError::NotFound)
}

fn last() -> PalError {
    os(std::io::Error::last_os_error())
}

fn os(e: std::io::Error) -> PalError {
    match e.kind() {
        std::io::ErrorKind::NotFound => PalError::NotFound,
        _ => PalError::Os(format!("errno {}", e.raw_os_error().unwrap_or(0))),
    }
}

fn set_mark(path: &Path, mark: &OriginMark) -> PalResult<()> {
    let c = cpath(path)?;
    let put = || {
        // SAFETY: 경로와 이름은 널로 끝나는 살아 있는 문자열이고, 길이는 버퍼의 실제 길이다.
        unsafe {
            libc::setxattr(
                c.as_ptr(),
                QUARANTINE.as_ptr(),
                mark.0.as_ptr().cast(),
                mark.0.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        }
    };
    if put() == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    if e.kind() != std::io::ErrorKind::PermissionDenied {
        return Err(os(e));
    }
    // 읽기 전용 파일에는 속성을 쓸 수 없다. 방금 우리가 만든 파일이므로 잠깐 쓰기를 켠다.
    let old = std::fs::symlink_metadata(path).map_err(os)?.permissions();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(old.mode() | 0o200)).map_err(os)?;
    let ok = put() == 0;
    let err = last();
    std::fs::set_permissions(path, old).map_err(os)?;
    if ok { Ok(()) } else { Err(err) }
}

fn content_type(ext: &str) -> PalResult<CFString> {
    let tag = CFString::new(ext);
    // SAFETY: 상수는 프레임워크가 준 유효한 문자열이고, 반환값은 Create 규칙이라 소유권을 받는다.
    unsafe {
        let t = UTTypeCreatePreferredIdentifierForTag(
            kUTTagClassFilenameExtension,
            tag.as_concrete_TypeRef(),
            std::ptr::null(),
        );
        if t.is_null() { Err(PalError::NotFound) } else { Ok(CFString::wrap_under_create_rule(t)) }
    }
}

impl FileOps for MacFileOps {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn trash(&self, paths: &[String]) -> PalResult<()> {
        let fm = NSFileManager::defaultManager();
        for p in paths {
            let url = NSURL::fileURLWithPath(&NSString::from_str(p));
            if let Err(e) = fm.trashItemAtURL_resultingItemURL_error(&url, None) {
                return Err(PalError::Os(format!("cocoa {}", e.code())));
            }
        }
        Ok(())
    }

    fn volume(&self, dir: &str) -> PalResult<VolumeInfo> {
        let c = cpath(Path::new(dir))?;
        // SAFETY: statfs는 0으로 채운 구조체에 쓰고, 성공했을 때만 읽는다. 경로는 살아 있다.
        let (st, case, max) = unsafe {
            let mut st: libc::statfs = std::mem::zeroed();
            if libc::statfs(c.as_ptr(), &mut st) != 0 {
                return Err(last());
            }
            (st, libc::pathconf(c.as_ptr(), libc::_PC_CASE_SENSITIVE), libc::pathconf(c.as_ptr(), libc::_PC_NAME_MAX))
        };
        let fs: Vec<u8> = st.f_fstypename.iter().map(|b| *b as u8).take_while(|b| *b != 0).collect();
        Ok(VolumeInfo {
            free_bytes: st.f_bavail.saturating_mul(st.f_bsize as u64),
            case_sensitive: case == 1,
            windows_names: matches!(&fs[..], b"msdos" | b"exfat" | b"ntfs" | b"smbfs" | b"cifs"),
            max_name_bytes: u32::try_from(max).ok().filter(|m| *m > 0).unwrap_or(255),
        })
    }

    fn origin_mark(&self, path: &str) -> PalResult<Option<OriginMark>> {
        let c = cpath(Path::new(path))?;
        let mut buf = vec![0u8; MAX_MARK];
        // SAFETY: 버퍼의 실제 길이를 넘기므로 그 안에만 쓴다.
        let n = unsafe { libc::getxattr(c.as_ptr(), QUARANTINE.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, 0) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            return if e.raw_os_error() == Some(libc::ENOATTR) { Ok(None) } else { Err(os(e)) };
        }
        buf.truncate(n as usize);
        Ok(Some(OriginMark(buf)))
    }

    fn set_origin_mark(&self, root: &str, mark: &OriginMark) -> PalResult<()> {
        let mut todo = vec![std::path::PathBuf::from(root)];
        while let Some(p) = todo.pop() {
            let m = std::fs::symlink_metadata(&p).map_err(os)?;
            if m.is_dir() {
                for e in std::fs::read_dir(&p).map_err(os)? {
                    todo.push(e.map_err(os)?.path());
                }
            }
            // 앱 번들은 폴더에 붙은 표식도 본다.
            if m.is_dir() || m.is_file() {
                set_mark(&p, mark)?;
            }
        }
        Ok(())
    }

    fn rename_new(&self, from: &str, to: &str) -> PalResult<bool> {
        let (a, b) = (cpath(Path::new(from))?, cpath(Path::new(to))?);
        // SAFETY: 두 경로 모두 널로 끝나는 살아 있는 문자열이다.
        if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) } == 0 {
            return Ok(true);
        }
        let e = std::io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EEXIST) => Ok(false),
            // 이 플래그를 모르는 파일 시스템(FAT, 일부 네트워크 볼륨). 확인과 이동 사이에 틈이 있다.
            Some(libc::ENOTSUP | libc::EINVAL) => {
                if std::fs::symlink_metadata(to).is_ok() {
                    return Ok(false);
                }
                std::fs::rename(from, to).map_err(os)?;
                Ok(true)
            }
            _ => Err(os(e)),
        }
    }

    fn claim_extension(&self, ext: &str) -> PalResult<()> {
        let ty = content_type(ext)?;
        let me = CFString::new(x_i18n::BUNDLE_ID);
        // SAFETY: 두 문자열 모두 호출 동안 살아 있다.
        let r = unsafe {
            LSSetDefaultRoleHandlerForContentType(ty.as_concrete_TypeRef(), LS_ROLES, me.as_concrete_TypeRef())
        };
        if r == 0 { Ok(()) } else { Err(PalError::Os(format!("ls {r}"))) }
    }

    fn owns_extension(&self, ext: &str) -> PalResult<bool> {
        let ty = content_type(ext)?;
        // SAFETY: 반환값은 Copy 규칙이라 소유권을 받는다. 없으면 널이다.
        let who = unsafe {
            let r = LSCopyDefaultRoleHandlerForContentType(ty.as_concrete_TypeRef(), LS_ROLES);
            if r.is_null() {
                return Ok(false);
            }
            CFString::wrap_under_create_rule(r).to_string()
        };
        Ok(who.eq_ignore_ascii_case(x_i18n::BUNDLE_ID))
    }

    /// APFS 복제본은 내용을 나눠 쓴다. 크기는 같아 보여도 하나를 지우면 이만큼만 생긴다.
    fn exclusive_bytes(&self, path: &str) -> Option<u64> {
        const ATTR_CMNEXT_PRIVATESIZE: u32 = 0x8;
        const FSOPT_ATTR_CMN_EXTENDED: u32 = 0x20;
        let c = cpath(Path::new(path)).ok()?;
        let mut want = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: 0,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: ATTR_CMNEXT_PRIVATESIZE,
        };
        // 길이(4바이트) 뒤에 값(8바이트)이 붙어 온다.
        let mut out = [0u8; 12];
        // SAFETY: 경로와 두 버퍼는 살아 있고 버퍼의 실제 길이를 넘긴다.
        let r = unsafe {
            libc::getattrlist(
                c.as_ptr(),
                (&raw mut want).cast(),
                out.as_mut_ptr().cast(),
                out.len(),
                FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_NOFOLLOW,
            )
        };
        let len = u32::from_ne_bytes(out[..4].try_into().ok()?);
        (r == 0 && len == 12).then(|| u64::from_ne_bytes(out[4..].try_into().unwrap_or_default()))
    }

    fn disk_rules(&self, root: &str) -> PalResult<DiskRules> {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        Ok(rules(root, home.as_deref(), home.as_deref().is_some_and(full_access)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 임시 폴더 안에서만 쓴다. 휴지통과 기본 앱 연결은 시스템 상태라 시험하지 않는다.
    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("x-file-ops-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn fr_arc_077_quarantine_is_copied_to_every_file() {
        let d = tmp("mark");
        let s = |p: &Path| p.to_str().unwrap().to_string();
        std::fs::create_dir_all(d.join("t/sub")).unwrap();
        for f in ["src", "t/a", "t/sub/b", "outside"] {
            std::fs::write(d.join(f), "x").unwrap();
        }
        std::fs::set_permissions(d.join("t/a"), std::fs::Permissions::from_mode(0o444)).unwrap();
        std::os::unix::fs::symlink(d.join("outside"), d.join("t/link")).unwrap();
        assert_eq!(MacFileOps.origin_mark(&s(&d.join("src"))).unwrap(), None);
        let mark = OriginMark(b"0083;00000000;Test;".to_vec());
        MacFileOps.set_origin_mark(&s(&d.join("t")), &mark).unwrap();
        for f in ["t", "t/a", "t/sub/b"] {
            // 시스템이 플래그를 덧붙일 수 있어 앱 이름만 본다.
            let m = MacFileOps.origin_mark(&s(&d.join(f))).unwrap().unwrap();
            assert!(m.0.windows(4).any(|w| w == b"Test"), "{f}");
        }
        assert_eq!(MacFileOps.origin_mark(&s(&d.join("outside"))).unwrap(), None);
        assert_eq!(std::fs::metadata(d.join("t/a")).unwrap().permissions().mode() & 0o777, 0o444);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn fr_arc_063_rename_never_replaces() {
        let d = tmp("rename");
        let s = |p: &str| d.join(p).to_str().unwrap().to_string();
        std::fs::write(d.join("a"), "a").unwrap();
        std::fs::write(d.join("b"), "b").unwrap();
        assert!(!MacFileOps.rename_new(&s("a"), &s("b")).unwrap());
        assert_eq!(std::fs::read(d.join("b")).unwrap(), b"b");
        assert!(MacFileOps.rename_new(&s("a"), &s("c")).unwrap());
        assert_eq!(MacFileOps.rename_new(&s("none"), &s("d")), Err(PalError::NotFound));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn fr_mon_104_system_and_home_folders_are_protected() {
        let r = rules("/", Some(Path::new("/Users/a")), false);
        for p in [
            "/System/Library/x",
            "/Library/Fonts/a.ttf",
            "/private/etc/hosts",
            "/Applications",
            "/Users/a",
            "/Users/a/Documents",
            "/Users/a/Library",
            "/Users/a/Library/Keychains/login.keychain-db",
            "/Users/a/.ssh/id_ed25519",
            "/Users/a/Library/Application Support/X/data/state.db",
            "/usr/bin/env",
        ] {
            assert!(!r.removable(p), "{p}");
        }
        for p in ["/Users/a/Downloads/big.zip", "/Users/a/Library/Caches/app", "/Applications/Some.app", "/opt/x/y"] {
            assert!(r.removable(p), "{p}");
        }
        assert!(r.limited && r.skips("/Users/a/Library/Containers") && r.devices.len() == 2);
        let r = rules("/", Some(Path::new("/Users/a")), true);
        assert!(!r.limited && !r.skips("/Users/a/Library/Containers"));
        let r = rules("/Volumes/T", Some(Path::new("/Users/a")), false);
        assert!(!r.limited && r.skips("/Volumes/T/.Trashes") && r.removable("/Volumes/T/a"));
        assert!(!r.removable("/Volumes/T/.Trashes/501/a") && !r.removable("/Users/a/.ssh/id"));
    }

    #[test]
    fn fr_mon_102_clones_report_what_only_they_use() {
        let d = tmp("clone");
        let s = |p: &str| d.join(p).to_str().unwrap().to_string();
        std::fs::write(d.join("a"), vec![7u8; 1 << 20]).unwrap();
        let own = MacFileOps.exclusive_bytes(&s("a"));
        // macOS의 복사는 APFS에서 복제본을 만든다.
        std::fs::copy(d.join("a"), d.join("b")).unwrap();
        // 다른 파일 시스템에서는 값이 없거나 나눠 쓰지 않는다.
        if own.is_some_and(|o| o >= 1 << 20) {
            assert!(MacFileOps.exclusive_bytes(&s("b")).unwrap() <= 1 << 20);
        }
        assert_eq!(MacFileOps.exclusive_bytes(&s("none")), None);
        eprintln!("{own:?} {:?}", MacFileOps.exclusive_bytes(&s("b")));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn volume_is_readable() {
        let v = MacFileOps.volume(std::env::temp_dir().to_str().unwrap()).unwrap();
        assert!(v.free_bytes > 0 && v.max_name_bytes >= 255 && !v.windows_names);
        assert!(MacFileOps.owns_extension("zip").is_ok());
    }
}
