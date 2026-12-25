use std::borrow::Cow;
use std::ffi::OsStr;
use std::fs::{File, FileTimes};
use std::io;
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsHandle;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use x_pal_sandbox::win::fs;

use super::{FileId, Handle, Kind, Stat};

/// 상대 경로는 UTF-8로 다룬다. 짝이 맞지 않는 UTF-16 이름은 여기서 이름이 달라져 "읽을 수 없음"으로 적힌다.
fn text(rel: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(rel).map_err(|_| io::ErrorKind::InvalidInput.into())
}

/// 하위 폴더를 연다. 없으면 만든다. 링크나 정션이면 실패한다.
pub fn make_dir(at: &Handle, name: &str) -> io::Result<Handle> {
    fs::make_dir(at.as_handle(), name)
}

/// 새 폴더. 이미 있으면 실패한다.
pub fn create_dir(at: &Handle, name: &str) -> io::Result<Handle> {
    fs::create_dir(at.as_handle(), name)
}

/// [`make_dir`]가 실패한 까닭이 그 이름에 폴더가 아닌 것(파일, 링크, 정션)이 있어서인가.
pub fn not_a_dir(e: &io::Error) -> bool {
    match e.raw_os_error() {
        // ERROR_ALREADY_EXISTS, ERROR_DIRECTORY
        Some(n) => matches!(n, 183 | 267),
        // 재분석 지점은 `fs::make_dir`가 번호 없이 거절한다.
        None => e.kind() == io::ErrorKind::PermissionDenied,
    }
}

/// 이 이름만의 문제인가. 다른 항목은 계속 풀 수 있다.
pub fn bad_name(e: &io::Error) -> bool {
    match e.raw_os_error() {
        // ERROR_INVALID_NAME, ERROR_BAD_PATHNAME, ERROR_FILENAME_EXCED_RANGE
        Some(n) => matches!(n, 123 | 161 | 206),
        // NT 이름으로 바꿀 수 없는 것.
        None => e.kind() == io::ErrorKind::InvalidInput,
    }
}

/// 새 파일. 이미 있으면 실패한다. 권한은 상위 폴더에서 물려받는다.
pub fn create_new(at: &Handle, name: &str, _mode: u32) -> io::Result<File> {
    fs::create_new(at.as_handle(), name)
}

pub fn remove_file(at: &Handle, name: &str) -> io::Result<()> {
    fs::remove_file(at.as_handle(), name)
}

pub fn rename(at: &Handle, from: &str, to: &str) -> io::Result<()> {
    fs::rename(at.as_handle(), from, to)
}

pub fn hard_link(from: &Handle, name: &str, to: &Handle, new: &str) -> io::Result<()> {
    fs::hard_link(from.as_handle(), name, to.as_handle(), new)
}

/// 심볼릭 링크를 만들려면 특권이나 개발자 모드가 필요하고, 격리된 워커에는 둘 다 없다.
pub fn symlink(_target: &str, _at: &Handle, _name: &str) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// 유닉스 권한에 해당하는 것이 없다.
pub fn set_mode<T>(_f: &T, _mode: u32) -> io::Result<()> {
    Ok(())
}

pub fn set_time(f: &impl AsHandle, t: i64) -> io::Result<()> {
    let d = Duration::from_secs(t.unsigned_abs());
    let t = if t < 0 { UNIX_EPOCH.checked_sub(d) } else { UNIX_EPOCH.checked_add(d) };
    let t = t.ok_or(io::ErrorKind::InvalidInput)?;
    File::from(f.as_handle().try_clone_to_owned()?).set_times(FileTimes::new().set_accessed(t).set_modified(t))
}

/// `rel`이 비어 있으면 핸들 자신이다. 아래의 `rel`은 모두 같다.
pub fn stat(root: &Handle, rel: &[u8], follow: bool) -> io::Result<Stat> {
    let s = fs::stat(root.as_handle(), text(rel)?, follow)?;
    let write = if s.readonly { 0 } else { 0o200 };
    let (kind, mode) = match s.kind {
        fs::Kind::File => (Kind::File, 0o100444 | write),
        fs::Kind::Dir => (Kind::Dir, 0o040755),
        fs::Kind::Symlink => (Kind::Symlink, 0o120777),
        fs::Kind::Other => (Kind::Special, 0),
    };
    Ok(Stat { kind, size: s.size, mode, mtime: s.mtime, id: FileId { dev: s.id.0, ino: s.id.1 } })
}

pub fn read_link(root: &Handle, rel: &[u8]) -> io::Result<Vec<u8>> {
    Ok(fs::read_link(root.as_handle(), text(rel)?)?.into_bytes())
}

/// 폴더 안의 이름들.
pub fn list(root: &Handle, rel: &[u8]) -> io::Result<Vec<Vec<u8>>> {
    Ok(fs::list(root.as_handle(), text(rel)?)?.into_iter().map(String::into_bytes).collect())
}

pub fn open_read(root: &Handle, rel: &[u8], follow: bool) -> io::Result<File> {
    fs::open_read(root.as_handle(), text(rel)?, follow)
}

pub fn read_at(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    f.seek_read(buf, at)
}

pub fn write_at(f: &File, buf: &[u8], at: u64) -> io::Result<usize> {
    f.seek_write(buf, at)
}

pub fn os_str(b: &[u8]) -> Cow<'_, OsStr> {
    Cow::Owned(String::from_utf8_lossy(b).into_owned().into())
}

/// 격리와 허용은 워커를 띄운 에이전트가 정한다. 경로를 알 필요가 없다.
pub fn path_of(_: &Handle) -> Option<PathBuf> {
    None
}
