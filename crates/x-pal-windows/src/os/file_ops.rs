//! `FileOps`: 휴지통, 출처 표식(Mark of the Web), 볼륨 성질, 덮어쓰지 않는 이동, 기본 앱 (specs/04 §8.3).

use std::io;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{E_ABORT, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, S_OK};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, IBindCtx};
use windows::Win32::UI::Shell::*;
use windows::core::{HRESULT, HSTRING, PCWSTR, PWSTR, Ref, implement};
use x_pal::*;

use super::{com, from_wide, os_err, shell_open};
use crate::values::{verbatim, zone_stream};

/// 표식의 상한. 실제 값은 수백 바이트다.
const MAX_MARK: u64 = 64 << 10;

pub struct WinFileOps;

/// 지울 수 없는 것. 시스템 폴더 이름은 볼륨마다 같고 Windows 폴더의 자리는 환경이 알려 준다.
fn rules(root: &str, env: impl Fn(&str) -> Option<String>) -> DiskRules {
    let base = root.trim_end_matches(['\\', '/']);
    let mut r = DiskRules {
        skip: ["$Recycle.Bin", "System Volume Information", "Recovery", "$WinREAgent", "Config.Msi"]
            .map(|n| format!("{base}\\{n}"))
            .to_vec(),
        locked: ["pagefile.sys", "hiberfil.sys", "swapfile.sys", "bootmgr", "Boot", "EFI"]
            .map(|n| format!("{base}\\{n}"))
            .to_vec(),
        ..Default::default()
    };
    r.skip.extend(env("SystemRoot"));
    // 앱은 제거 프로그램으로 지워야 한다.
    r.locked.extend(["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData"].iter().filter_map(|k| env(k)));
    if let Some(h) = env("USERPROFILE") {
        let at = |n: &str| format!("{h}\\{n}");
        let kept = ["Desktop", "Documents", "Downloads", "Music", "Pictures", "Videos", "OneDrive", "Saved Games"];
        r.kept.extend(kept.map(at));
        r.kept.extend(["AppData\\Local\\Temp", "AppData\\LocalLow", "AppData\\Local\\Packages"].map(at));
        r.locked.extend([".ssh", ".gnupg", "AppData\\Roaming\\Microsoft", "AppData\\Local\\Microsoft"].map(at));
        r.locked.extend(["AppData\\Local\\X", "AppData\\Roaming\\X", "NTUSER.DAT"].map(at));
        r.kept.push(h);
    }
    r
}

fn os(e: io::Error) -> PalError {
    match e.kind() {
        io::ErrorKind::NotFound => PalError::NotFound,
        _ => PalError::Os(format!("os {}", e.raw_os_error().unwrap_or(0))),
    }
}

/// 긴 경로도 받는 형태.
fn full(p: &str) -> HSTRING {
    HSTRING::from(verbatim(p))
}

/// 휴지통에 넣을 수 없어 바로 지우려 하면 그만둔다 (휴지통이 없는 드라이브, 너무 큰 파일).
#[implement(IFileOperationProgressSink)]
struct OnlyRecycle;

impl IFileOperationProgressSink_Impl for OnlyRecycle_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> windows::core::Result<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0 { Ok(()) } else { Err(E_ABORT.into()) }
    }
    fn PostDeleteItem(&self, _: u32, _: Ref<IShellItem>, _: HRESULT, _: Ref<IShellItem>) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

fn recycle(paths: &[String]) -> windows::core::Result<bool> {
    com();
    // SAFETY: 이 스레드에서 COM을 초기화했다. 문자열과 COM 객체는 호출 동안 살아 있다.
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        let quiet = FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT;
        op.SetOperationFlags(quiet | FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE)?;
        let sink: IFileOperationProgressSink = OnlyRecycle.into();
        op.Advise(&sink)?;
        for p in paths {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(p.as_str()), None::<&IBindCtx>)?;
            op.DeleteItem(&item, None)?;
        }
        op.PerformOperations()?;
        Ok(!op.GetAnyOperationsAborted()?.as_bool())
    }
}

fn set_mark(path: &Path, mark: &OriginMark) -> PalResult<()> {
    let stream = zone_stream(&path.to_string_lossy());
    let Err(e) = std::fs::write(&stream, &mark.0) else { return Ok(()) };
    if e.kind() != io::ErrorKind::PermissionDenied {
        return Err(os(e));
    }
    // 읽기 전용 파일에는 스트림을 쓸 수 없다. 방금 우리가 만든 파일이므로 잠깐 푼다.
    let old = std::fs::symlink_metadata(path).map_err(os)?.permissions();
    let mut open = old.clone();
    #[allow(clippy::permissions_set_readonly_false)]
    open.set_readonly(false);
    std::fs::set_permissions(path, open).map_err(os)?;
    let r = std::fs::write(&stream, &mark.0).map_err(os);
    std::fs::set_permissions(path, old).map_err(os)?;
    r
}

impl FileOps for WinFileOps {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn trash(&self, paths: &[String]) -> PalResult<()> {
        if paths.is_empty() {
            return Ok(());
        }
        match recycle(paths) {
            Ok(true) => Ok(()),
            Ok(false) => Err(PalError::unsupported("pal.win.no_recycle")),
            Err(e) if e.code() == E_ABORT => Err(PalError::unsupported("pal.win.no_recycle")),
            Err(e) => Err(os_err("IFileOperation")(e)),
        }
    }

    fn list_dir(&self, dir: &str) -> PalResult<Vec<DiskItem>> {
        list_dir(&verbatim(dir))
    }

    fn disk_item(&self, path: &str) -> PalResult<DiskItem> {
        disk_item(&verbatim(path))
    }

    fn disk_rules(&self, root: &str) -> PalResult<DiskRules> {
        Ok(rules(root, |k| std::env::var(k).ok()))
    }

    fn volume(&self, dir: &str) -> PalResult<VolumeInfo> {
        let mut root = vec![0u16; 1024];
        let (mut free, mut max, mut flags) = (0u64, 0u32, 0u32);
        // SAFETY: 살아 있는 문자열과 크기가 정해진 출력 변수.
        unsafe {
            let path = full(dir);
            GetDiskFreeSpaceExW(&path, Some(&mut free), None, None).map_err(os_err("GetDiskFreeSpaceEx"))?;
            GetVolumePathNameW(&path, &mut root).map_err(os_err("GetVolumePathName"))?;
            let root = PCWSTR(root.as_ptr());
            GetVolumeInformationW(root, None, None, Some(&mut max), Some(&mut flags), None)
                .map_err(os_err("GetVolumeInformation"))?;
        }
        Ok(VolumeInfo {
            free_bytes: free,
            // NTFS는 대소문자를 보존할 뿐 구분하지 않는다. 폴더별로 구분을 켠 경우는 구분하지 않는 쪽으로 다룬다.
            case_sensitive: false,
            windows_names: true,
            // 상한은 UTF-16 단위다. 바이트로 읽으면 더 짧게 잡을 뿐 넘지 않는다.
            max_name_bytes: if max == 0 { 255 } else { max },
        })
    }

    fn origin_mark(&self, path: &str) -> PalResult<Option<OriginMark>> {
        use io::Read;
        // 스트림이 없는 것과 파일이 없는 것을 가린다.
        std::fs::metadata(path).map_err(os)?;
        let f = match std::fs::File::open(zone_stream(path)) {
            Ok(f) => f,
            // 스트림이 없거나(2), 스트림을 모르는 파일 시스템(87, 123).
            Err(e) if matches!(e.raw_os_error(), Some(2 | 87 | 123)) => return Ok(None),
            Err(e) => return Err(os(e)),
        };
        let mut b = Vec::new();
        f.take(MAX_MARK).read_to_end(&mut b).map_err(os)?;
        Ok(Some(OriginMark(b)))
    }

    fn set_origin_mark(&self, root: &str, mark: &OriginMark) -> PalResult<()> {
        let mut todo = vec![PathBuf::from(verbatim(root))];
        while let Some(p) = todo.pop() {
            let m = std::fs::symlink_metadata(&p).map_err(os)?;
            if m.is_dir() {
                for e in std::fs::read_dir(&p).map_err(os)? {
                    todo.push(e.map_err(os)?.path());
                }
            } else if m.is_file() {
                set_mark(&p, mark)?;
            }
        }
        Ok(())
    }

    fn rename_new(&self, from: &str, to: &str) -> PalResult<bool> {
        // SAFETY: 살아 있는 문자열. 바꾸기 표시를 주지 않으므로 대상이 있으면 실패한다.
        match unsafe { MoveFileExW(&full(from), &full(to), MOVE_FILE_FLAGS(0)) } {
            Ok(()) => Ok(true),
            Err(e) if [ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS].iter().any(|c| e.code() == c.to_hresult()) => Ok(false),
            // 폴더가 이미 있으면 "접근 거부"로 답하는 때가 있다.
            Err(_) if std::fs::symlink_metadata(verbatim(to)).is_ok() => Ok(false),
            Err(e) => Err(os_err("MoveFileEx")(e)),
        }
    }

    /// 기본 앱은 사용자만 바꿀 수 있다. 설정의 X 화면을 열고 이유를 돌려준다.
    fn claim_extension(&self, _: &str) -> PalResult<()> {
        shell_open("ms-settings:defaultapps?registeredAppMachine=X")?;
        Err(PalError::unsupported("pal.win.default_app"))
    }

    fn owns_extension(&self, ext: &str) -> PalResult<bool> {
        let (mut buf, mut n) = (vec![0u16; 1024], 1024u32);
        // SAFETY: 버퍼의 길이를 넘긴다.
        let r = unsafe {
            AssocQueryStringW(
                ASSOCF_NOTRUNCATE,
                ASSOCSTR_EXECUTABLE,
                &HSTRING::from(format!(".{ext}")),
                None,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut n,
            )
        };
        if r != S_OK {
            return Ok(false);
        }
        let me = std::env::current_exe().map_err(os)?;
        Ok(from_wide(&buf).eq_ignore_ascii_case(&me.to_string_lossy()))
    }
}
