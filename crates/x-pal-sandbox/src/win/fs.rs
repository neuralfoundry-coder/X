//! 폴더 핸들 아래만 다루는 파일 접근. 경로 전체를 쓰지 않으므로 격리된 뒤에도 되고, 이름으로 밖에 나갈 수 없다.

use std::fs::File;
use std::io;
use std::mem::offset_of;
use std::os::windows::io::{AsHandle, BorrowedHandle, OwnedHandle};

use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows::Wdk::Storage::FileSystem::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};
use windows::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
use windows::core::PWSTR;

use super::{io_err, own, raw};
use crate::parse;

const SHARE: FILE_SHARE_MODE = FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    /// 정션 등 그 밖의 재분석 지점.
    Other,
}

#[derive(Clone, Copy, Debug)]
pub struct Stat {
    pub kind: Kind,
    pub size: u64,
    /// 유닉스 초.
    pub mtime: i64,
    pub readonly: bool,
    /// [`id`]와 같다.
    pub id: (u64, u128),
}

fn status(s: NTSTATUS) -> io::Result<()> {
    if s.is_ok() {
        return Ok(());
    }
    // SAFETY: 숫자를 바꾸기만 한다.
    Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(s) } as i32))
}

/// `rel`이 비어 있으면 핸들이 가리키는 것 자신을 다시 연다.
fn open(
    at: BorrowedHandle<'_>,
    rel: &str,
    access: FILE_ACCESS_RIGHTS,
    disposition: NTCREATEFILE_CREATE_DISPOSITION,
    options: NTCREATEFILE_CREATE_OPTIONS,
) -> io::Result<OwnedHandle> {
    let mut name = if rel.is_empty() { Vec::new() } else { parse::nt_name(rel).ok_or(io::ErrorKind::InvalidInput)? };
    let len = (name.len() * 2) as u16;
    let us = UNICODE_STRING { Length: len, MaximumLength: len, Buffer: PWSTR(name.as_mut_ptr()) };
    let oa = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: raw(&at),
        ObjectName: &us,
        Attributes: OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let (mut h, mut sb) = (HANDLE::default(), IO_STATUS_BLOCK::default());
    // SAFETY: 이름과 속성은 호출 동안 살아 있다. 동기 모드로 열므로 돌아온 뒤에는 아무것도 참조하지 않는다.
    unsafe {
        status(NtCreateFile(
            &mut h,
            access | SYNCHRONIZE,
            &oa,
            &mut sb,
            None,
            FILE_ATTRIBUTE_NORMAL,
            SHARE,
            disposition,
            options | FILE_SYNCHRONOUS_IO_NONALERT,
            None,
            0,
        ))?;
        Ok(own(h))
    }
}

fn tag(h: &OwnedHandle) -> io::Result<FILE_ATTRIBUTE_TAG_INFO> {
    let mut i = FILE_ATTRIBUTE_TAG_INFO::default();
    let n = size_of_val(&i) as u32;
    // SAFETY: 구조체의 실제 크기를 넘긴다.
    unsafe { GetFileInformationByHandleEx(raw(h), FileAttributeTagInfo, (&raw mut i).cast(), n) }.map_err(io_err)?;
    Ok(i)
}

/// 링크나 정션이면 거절한다.
fn plain(h: OwnedHandle) -> io::Result<OwnedHandle> {
    if tag(&h)?.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(h)
}

/// 하위 폴더를 연다. 없으면 만든다. 링크는 따라가지 않고 거절한다.
pub fn make_dir(at: BorrowedHandle<'_>, name: &str) -> io::Result<OwnedHandle> {
    let access = FILE_GENERIC_READ | FILE_TRAVERSE | FILE_WRITE_ATTRIBUTES | FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY;
    plain(open(at, name, access, FILE_OPEN_IF, FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT)?)
}

/// 새 폴더. 이미 있으면 실패한다.
pub fn create_dir(at: BorrowedHandle<'_>, name: &str) -> io::Result<OwnedHandle> {
    let access = FILE_GENERIC_READ | FILE_TRAVERSE | FILE_WRITE_ATTRIBUTES | FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY;
    open(at, name, access, FILE_CREATE, FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT)
}

/// 새 파일. 이미 있으면 실패한다.
pub fn create_new(at: BorrowedHandle<'_>, name: &str) -> io::Result<File> {
    let access = FILE_GENERIC_READ | FILE_GENERIC_WRITE;
    Ok(open(at, name, access, FILE_CREATE, FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT)?.into())
}

/// 읽으려고 연다. `follow`가 거짓이면 링크를 거절한다.
pub fn open_read(at: BorrowedHandle<'_>, rel: &str, follow: bool) -> io::Result<File> {
    if follow {
        return Ok(open(at, rel, FILE_GENERIC_READ, FILE_OPEN, FILE_NON_DIRECTORY_FILE)?.into());
    }
    let o = FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT;
    Ok(plain(open(at, rel, FILE_GENERIC_READ, FILE_OPEN, o)?)?.into())
}

pub fn remove_file(at: BorrowedHandle<'_>, name: &str) -> io::Result<()> {
    let o = FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_DELETE_ON_CLOSE;
    // 핸들을 닫을 때 지워진다.
    open(at, name, DELETE, FILE_OPEN, o).map(drop)
}

/// 이름 바꾸기와 하드 링크는 같은 배치의 구조체를 쓴다. 대상이 이미 있으면 실패한다.
fn name_into(h: &OwnedHandle, dir: BorrowedHandle<'_>, name: &str, class: FILE_INFORMATION_CLASS) -> io::Result<()> {
    const { assert!(offset_of!(FILE_LINK_INFORMATION, FileName) == offset_of!(FILE_RENAME_INFORMATION, FileName)) };
    let name = parse::nt_name(name).ok_or(io::ErrorKind::InvalidInput)?;
    let at = offset_of!(FILE_LINK_INFORMATION, FileName);
    let bytes = (at + name.len() * 2).max(size_of::<FILE_LINK_INFORMATION>());
    // u64의 배열이라 구조체의 정렬을 만족한다. 0은 "바꾸지 않음"이다.
    let mut buf = vec![0u64; bytes.div_ceil(8)];
    let p = buf.as_mut_ptr().cast::<FILE_LINK_INFORMATION>();
    let mut sb = IO_STATUS_BLOCK::default();
    // SAFETY: 버퍼는 머리와 이름을 모두 담을 만큼 크고 정렬돼 있다. 동기 핸들이라 호출이 끝나면 더 참조하지 않는다.
    unsafe {
        (*p).RootDirectory = raw(&dir);
        (*p).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(name.as_ptr(), buf.as_mut_ptr().cast::<u8>().add(at).cast::<u16>(), name.len());
        status(NtSetInformationFile(raw(h), &mut sb, buf.as_ptr().cast(), bytes as u32, class))
    }
}

pub fn rename(at: BorrowedHandle<'_>, from: &str, to: &str) -> io::Result<()> {
    let h = open(at, from, DELETE, FILE_OPEN, FILE_OPEN_REPARSE_POINT)?;
    name_into(&h, at, to, FileRenameInformation)
}

pub fn hard_link(from: BorrowedHandle<'_>, name: &str, to: BorrowedHandle<'_>, new: &str) -> io::Result<()> {
    let o = FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT;
    let h = plain(open(from, name, FILE_WRITE_ATTRIBUTES | FILE_READ_ATTRIBUTES, FILE_OPEN, o)?)?;
    name_into(&h, to, new, FileLinkInformation)
}

fn info(h: BorrowedHandle<'_>) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: 크기가 정해진 출력 구조체.
    unsafe { GetFileInformationByHandle(raw(&h), &mut i) }.map_err(io_err)?;
    Ok(i)
}

fn join(hi: u32, lo: u32) -> u64 {
    u64::from(hi) << 32 | u64::from(lo)
}

/// 파일의 정체: 볼륨 일련번호와 파일 ID. 이름을 바꿔도 같다(FAT 계열은 달라질 수 있다).
pub fn id(h: BorrowedHandle<'_>) -> io::Result<(u64, u128)> {
    let mut i = FILE_ID_INFO::default();
    let n = size_of_val(&i) as u32;
    // SAFETY: 구조체의 실제 크기를 넘긴다.
    if unsafe { GetFileInformationByHandleEx(raw(&h), FileIdInfo, (&raw mut i).cast(), n) }.is_ok() {
        return Ok((i.VolumeSerialNumber, u128::from_le_bytes(i.FileId.Identifier)));
    }
    // 128비트 ID가 없는 파일 시스템.
    let i = info(h)?;
    Ok((i.dwVolumeSerialNumber.into(), join(i.nFileIndexHigh, i.nFileIndexLow).into()))
}

pub fn stat(at: BorrowedHandle<'_>, rel: &str, follow: bool) -> io::Result<Stat> {
    let o = if follow { NTCREATEFILE_CREATE_OPTIONS(0) } else { FILE_OPEN_REPARSE_POINT };
    let h = open(at, rel, FILE_READ_ATTRIBUTES, FILE_OPEN, o)?;
    let t = tag(&h)?;
    let i = info(h.as_handle())?;
    let has = |a: FILE_FLAGS_AND_ATTRIBUTES| i.dwFileAttributes & a.0 != 0;
    Ok(Stat {
        kind: match (has(FILE_ATTRIBUTE_REPARSE_POINT), t.ReparseTag) {
            (true, parse::TAG_SYMLINK) => Kind::Symlink,
            (true, _) => Kind::Other,
            _ if has(FILE_ATTRIBUTE_DIRECTORY) => Kind::Dir,
            _ => Kind::File,
        },
        size: join(i.nFileSizeHigh, i.nFileSizeLow),
        mtime: (join(i.ftLastWriteTime.dwHighDateTime, i.ftLastWriteTime.dwLowDateTime) / 10_000_000) as i64
            - 11_644_473_600,
        readonly: has(FILE_ATTRIBUTE_READONLY),
        id: id(h.as_handle())?,
    })
}

/// 심볼릭 링크의 대상. 구분자는 `/`다.
pub fn read_link(at: BorrowedHandle<'_>, rel: &str) -> io::Result<String> {
    let h = open(at, rel, FILE_READ_ATTRIBUTES, FILE_OPEN, FILE_OPEN_REPARSE_POINT)?;
    // 재분석 데이터의 상한은 16 KB다.
    let mut buf = vec![0u8; 16 << 10];
    let mut n = 0;
    // SAFETY: 버퍼의 실제 길이를 넘긴다. 동기 핸들이다.
    unsafe {
        let (p, len) = (buf.as_mut_ptr().cast(), buf.len() as u32);
        DeviceIoControl(raw(&h), FSCTL_GET_REPARSE_POINT, None, 0, Some(p), len, Some(&mut n), None).map_err(io_err)?;
    }
    parse::symlink(&buf[..n as usize]).ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// 폴더 안의 이름들. 정렬하지 않는다.
pub fn list(at: BorrowedHandle<'_>, rel: &str) -> io::Result<Vec<String>> {
    let h = open(at, rel, FILE_LIST_DIRECTORY, FILE_OPEN, FILE_DIRECTORY_FILE | FILE_OPEN_FOR_BACKUP_INTENT)?;
    let mut out = Vec::new();
    // 항목은 8바이트로 정렬된다. 한 항목은 이름을 더해도 1 KB를 넘지 않는다.
    let mut buf = vec![0u64; 8 << 10];
    loop {
        buf.fill(0);
        // SAFETY: 버퍼의 실제 바이트 수를 넘긴다. 동기 핸들이다.
        let r = unsafe {
            let n = size_of_val(&buf[..]) as u32;
            GetFileInformationByHandleEx(raw(&h), FileFullDirectoryInfo, buf.as_mut_ptr().cast(), n)
        };
        match r {
            Err(e) if e.code() == ERROR_NO_MORE_FILES.to_hresult() => return Ok(out),
            r => r.map_err(io_err)?,
        }
        // SAFETY: 초기화된 u64 배열을 같은 길이의 바이트로 읽는다.
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size_of_val(&buf[..])) };
        parse::dir_names(bytes, &mut out).ok_or(io::ErrorKind::InvalidData)?;
    }
}
