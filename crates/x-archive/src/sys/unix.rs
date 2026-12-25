use std::borrow::Cow;
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, Timespec, Timestamps, fchmod, fstat, futimens, linkat, mkdirat, openat,
    readlinkat, renameat, statat, symlinkat, unlinkat,
};
use rustix::io::Errno;

use super::{FileId, Handle, Kind, Stat};

const DIR: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::CLOEXEC);

/// 하위 폴더를 연다. 없으면 만든다. 링크면 실패한다.
pub fn make_dir(at: &Handle, name: &str) -> io::Result<Handle> {
    match mkdirat(at, name, Mode::from_raw_mode(0o755)) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(e) => return Err(e.into()),
    }
    Ok(openat(at, name, DIR | OFlags::NOFOLLOW, Mode::empty())?)
}

/// 새 폴더. 이미 있으면 실패한다.
pub fn create_dir(at: &Handle, name: &str) -> io::Result<Handle> {
    mkdirat(at, name, Mode::from_raw_mode(0o755))?;
    Ok(openat(at, name, DIR | OFlags::NOFOLLOW, Mode::empty())?)
}

/// [`make_dir`]가 실패한 까닭이 그 이름에 폴더가 아닌 것(파일, 링크)이 있어서인가.
pub fn not_a_dir(e: &io::Error) -> bool {
    matches!(Errno::from_io_error(e), Some(Errno::NOTDIR | Errno::LOOP))
}

/// 이 이름만의 문제인가. 다른 항목은 계속 풀 수 있다.
pub fn bad_name(e: &io::Error) -> bool {
    matches!(Errno::from_io_error(e), Some(Errno::ILSEQ | Errno::NAMETOOLONG | Errno::INVAL))
}

/// 새 파일. 이미 있으면 실패한다.
pub fn create_new(at: &Handle, name: &str, mode: u32) -> io::Result<File> {
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(openat(at, name, flags, Mode::from_raw_mode(mode as _))?.into())
}

pub fn remove_file(at: &Handle, name: &str) -> io::Result<()> {
    Ok(unlinkat(at, name, AtFlags::empty())?)
}

pub fn rename(at: &Handle, from: &str, to: &str) -> io::Result<()> {
    Ok(renameat(at, from, at, to)?)
}

pub fn hard_link(from: &Handle, name: &str, to: &Handle, new: &str) -> io::Result<()> {
    Ok(linkat(from, name, to, new, AtFlags::empty())?)
}

pub fn symlink(target: &str, at: &Handle, name: &str) -> io::Result<()> {
    Ok(symlinkat(target, at, name)?)
}

pub fn set_mode(f: &impl AsFd, mode: u32) -> io::Result<()> {
    Ok(fchmod(f, Mode::from_raw_mode(mode as _))?)
}

pub fn set_time(f: &impl AsFd, t: i64) -> io::Result<()> {
    let ts = Timespec { tv_sec: t, tv_nsec: 0 };
    Ok(futimens(f, &Timestamps { last_access: ts, last_modification: ts })?)
}

/// `rel`이 비어 있으면 핸들 자신이다. 아래의 `rel`은 모두 같다.
pub fn stat(root: &Handle, rel: &[u8], follow: bool) -> io::Result<Stat> {
    let flags = if follow { AtFlags::empty() } else { AtFlags::SYMLINK_NOFOLLOW };
    let st = if rel.is_empty() { fstat(root) } else { statat(root, rel, flags) }?;
    Ok(Stat {
        kind: match FileType::from_raw_mode(st.st_mode) {
            FileType::RegularFile => Kind::File,
            FileType::Directory => Kind::Dir,
            FileType::Symlink => Kind::Symlink,
            _ => Kind::Special,
        },
        size: st.st_size.max(0) as u64,
        mode: st.st_mode as u32,
        mtime: st.st_mtime,
        id: FileId { dev: st.st_dev as u64, ino: st.st_ino.into() },
    })
}

pub fn read_link(root: &Handle, rel: &[u8]) -> io::Result<Vec<u8>> {
    Ok(readlinkat(root, rel, Vec::new())?.into_bytes())
}

/// 폴더 안의 이름들.
pub fn list(root: &Handle, rel: &[u8]) -> io::Result<Vec<Vec<u8>>> {
    let path: &[u8] = if rel.is_empty() { b"." } else { rel };
    let mut v = Vec::new();
    for e in Dir::new(openat(root, path, DIR, Mode::empty())?)? {
        let n = e?.file_name().to_bytes().to_vec();
        if n != b"." && n != b".." {
            v.push(n);
        }
    }
    Ok(v)
}

pub fn open_read(root: &Handle, rel: &[u8], follow: bool) -> io::Result<File> {
    let mut flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    if !follow {
        flags |= OFlags::NOFOLLOW;
    }
    Ok(openat(root, rel, flags, Mode::empty())?.into())
}

pub fn read_at(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    f.read_at(buf, at)
}

pub fn write_at(f: &File, buf: &[u8], at: u64) -> io::Result<usize> {
    f.write_at(buf, at)
}

pub fn os_str(b: &[u8]) -> Cow<'_, OsStr> {
    Cow::Borrowed(OsStr::from_bytes(b))
}

/// 핸들이 가리키는 경로. 샌드박스 허용 목록을 만드는 데만 쓴다.
pub fn path_of(fd: &Handle) -> Option<PathBuf> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::unix::ffi::OsStringExt;
        let p = rustix::fs::getpath(fd).ok()?;
        Some(std::ffi::OsString::from_vec(p.into_bytes()).into())
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        use std::os::fd::AsRawFd;
        std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd())).ok()
    }
}
