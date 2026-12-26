//! 파일 검색(Windows Search 색인)과 열기.

use std::ffi::c_void;
use std::mem::{ManuallyDrop, offset_of};

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Search::*;
use windows::Win32::UI::Shell::{ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName};
use windows::core::{GUID, HSTRING, Interface, w};
use x_pal::{Capability, FileHit, FileSearch, PalError, PalResult};

use super::{com, from_wide, os_err, shell_open};
use crate::text::search_sql;
use crate::values::file_name;

/// 공급자의 기본 문법(Windows Search SQL).
const DBGUID_DEFAULT: GUID = GUID::from_u128(0xc8b521fb_5cf3_11ce_ade5_00aa0044773d);
const DB_S_ENDOFROWSET: i32 = 0x0004_0EC6;
const DBSTATUS_S_OK: u32 = 0;

/// 한 행을 받는 버퍼. 앞의 열은 전체 경로, 뒤의 열은 확장자나 `Directory`.
#[repr(C)]
struct Row {
    path_status: u32,
    kind_status: u32,
    path: [u16; 1024],
    kind: [u16; 64],
}

fn binding(ordinal: usize, value: usize, status: usize, max: usize) -> DBBINDING {
    DBBINDING {
        iOrdinal: ordinal,
        obValue: value,
        obLength: 0,
        obStatus: status,
        pTypeInfo: ManuallyDrop::new(None),
        pObject: std::ptr::null_mut(),
        pBindExt: std::ptr::null_mut(),
        dwPart: (DBPART_VALUE.0 | DBPART_STATUS.0) as u32,
        dwMemOwner: DBMEMOWNER_CLIENTOWNED.0 as u32,
        eParamIO: DBPARAMIO_NOTPARAM.0 as u32,
        cbMaxLen: max,
        dwFlags: 0,
        wType: DBTYPE_WSTR.0 as u16,
        bPrecision: 0,
        bScale: 0,
    }
}

fn search(sql: &str) -> windows::core::Result<Vec<FileHit>> {
    com();
    // SAFETY: 이 스레드에서 COM을 초기화했다. 바인딩의 오프셋과 길이는 Row의 배치와 같고,
    // 행 핸들 배열은 OS가 잡은 것을 행을 놓은 뒤 푼다. 접근자는 마지막에 놓는다.
    unsafe {
        let init: IDataInitialize = CoCreateInstance(&MSDAINITIALIZE, None, CLSCTX_INPROC_SERVER)?;
        let mut source = None;
        init.GetDataSource(
            None,
            CLSCTX_INPROC_SERVER.0,
            w!("provider=Search.CollatorDSO.1;EXTENDED PROPERTIES=\"Application=Windows\""),
            &IDBInitialize::IID,
            &mut source,
        )?;
        let source: IDBInitialize = source.ok_or_else(windows::core::Error::empty)?.cast()?;
        source.Initialize()?;
        let session: IDBCreateCommand =
            source.cast::<IDBCreateSession>()?.CreateSession(None, &IDBCreateCommand::IID)?.cast()?;
        let command: ICommandText = session.CreateCommand(None, &ICommandText::IID)?.cast()?;
        command.SetCommandText(&DBGUID_DEFAULT, &HSTRING::from(sql))?;
        let mut rows = None;
        command.Execute(None, &IRowset::IID, None, None, Some(&mut rows))?;
        let Some(rows) = rows else { return Ok(Vec::new()) };
        let rows: IRowset = rows.cast()?;

        let accessor: IAccessor = rows.cast()?;
        let binds = [
            binding(1, offset_of!(Row, path), offset_of!(Row, path_status), 1024 * 2),
            binding(2, offset_of!(Row, kind), offset_of!(Row, kind_status), 64 * 2),
        ];
        let mut h = HACCESSOR::default();
        accessor.CreateAccessor(
            DBACCESSOR_ROWDATA.0 as u32,
            binds.len(),
            binds.as_ptr(),
            size_of::<Row>(),
            &mut h,
            None,
        )?;
        let r = fetch(&rows, h);
        let _ = accessor.ReleaseAccessor(h, None);
        r
    }
}

/// 끝까지 읽는다. 개수는 질의가 제한한다.
///
/// # Safety
/// `h`는 `rows`에 만든, [`Row`] 배치의 접근자여야 한다.
unsafe fn fetch(rows: &IRowset, h: HACCESSOR) -> windows::core::Result<Vec<FileHit>> {
    let mut out = Vec::new();
    let mut row = Box::new(Row { path_status: 1, kind_status: 1, path: [0; 1024], kind: [0; 64] });
    loop {
        let mut n = 0usize;
        let mut handles: *mut usize = std::ptr::null_mut();
        // SAFETY: 배열 포인터가 널이면 OS가 잡아 돌려준다. 감싼 함수는 끝(DB_S_ENDOFROWSET)도 성공으로 보므로
        // 받은 개수로 끝을 안다. 행을 놓고 배열을 푼 뒤에는 쓰지 않는다.
        unsafe {
            let hr = (Interface::vtable(rows).GetNextRows)(Interface::as_raw(rows), 0, 0, 64, &mut n, &mut handles);
            hr.ok()?;
            for i in 0..n {
                let r = rows.GetData(*handles.add(i), h, &mut *row as *mut Row as *mut c_void);
                if r.is_ok() && row.path_status == DBSTATUS_S_OK {
                    let path = from_wide(&row.path);
                    out.push(FileHit {
                        name: file_name(&path).to_string(),
                        is_dir: row.kind_status == DBSTATUS_S_OK && from_wide(&row.kind) == "Directory",
                        path,
                    });
                }
            }
            if !handles.is_null() {
                let none = std::ptr::null_mut();
                let _ = rows.ReleaseRows(n, handles, std::ptr::null(), none, none);
                CoTaskMemFree(Some(handles as *const c_void));
            }
            if n == 0 || hr.0 == DB_S_ENDOFROWSET {
                return Ok(out);
            }
        }
    }
}

pub struct WinFiles;

impl FileSearch for WinFiles {
    /// 색인 서비스가 꺼져 있으면 질의가 오류를 돌려준다. 미리 켜 보지 않는다.
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn query(&self, text: &str, roots: &[String], limit: usize) -> PalResult<Vec<FileHit>> {
        match search_sql(text, roots, limit) {
            Some(q) => search(&q).map_err(os_err("Windows Search")),
            None => Ok(Vec::new()),
        }
    }

    fn open(&self, path: &str) -> PalResult<()> {
        shell_open(path)
    }

    fn reveal(&self, path: &str) -> PalResult<()> {
        com();
        let mut item = std::ptr::null_mut();
        // SAFETY: 살아 있는 문자열. 받은 항목 목록은 쓴 뒤 푼다.
        unsafe {
            SHParseDisplayName(&HSTRING::from(path), None, &mut item, 0, None).map_err(|_| PalError::NotFound)?;
            let r = SHOpenFolderAndSelectItems(item, None, 0);
            ILFree(Some(item));
            r.map_err(os_err("SHOpenFolderAndSelectItems"))
        }
    }
}
