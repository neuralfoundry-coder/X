//! 격리된 워커 띄우기.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{BorrowedHandle, OwnedHandle};
use std::path::Path;
use std::time::Duration;

use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::Isolation::*;
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::SystemInformation::{GetSystemWindowsDirectoryW, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::*;
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, w};

use super::{io_err, own, random, raw, wide, win32};

/// AppContainer 프로필의 이름. 처음 쓸 때 이 사용자에게 등록되고, 구성 요소를 지울 때 함께 지운다.
const PROFILE: PCWSTR = w!("X.Worker");

/// 얼마나 막는가.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// AppContainer: 넘겨받은 핸들과 스테이징만 쓸 수 있다.
    Sealed,
    /// 쓰기만 막은 토큰: 사용자의 파일을 읽을 수 있다. 압축할 때만 쓴다.
    ReadsFiles,
}

// `winbase.h`의 매크로라 메타데이터에 없다. 값은 "항상 켬".
const MITIGATIONS: u64 = 1 << 12 // 힙이 망가지면 끝낸다
    | 1 << 16 // 아래쪽 ASLR
    | 1 << 20 // 고엔트로피 ASLR
    | 1 << 24 // 잘못된 핸들을 쓰면 끝낸다
    | 1 << 32 // AppInit DLL, 전역 훅 등 확장 지점 끄기
    | 1 << 36 // 실행 코드를 새로 만들지 못한다
    | 1 << 52; // 원격 폴더의 DLL을 올리지 않는다
const CHILD_PROCESS_RESTRICTED: u32 = 1;

/// SID의 사본. SID는 4바이트로 정렬돼야 한다.
#[derive(Clone)]
struct Sid(Vec<u32>);

impl Sid {
    /// # Safety
    /// `p`는 유효한 SID를 가리켜야 한다.
    unsafe fn copy(p: PSID) -> io::Result<Self> {
        // SAFETY: 호출자가 보장한다. 버퍼는 SID의 길이 이상이다.
        unsafe {
            let n = GetLengthSid(p);
            let mut v = vec![0u32; n.div_ceil(4) as usize];
            CopySid(n, PSID(v.as_mut_ptr().cast()), p).map_err(io_err)?;
            Ok(Self(v))
        }
    }

    fn psid(&self) -> PSID {
        PSID(self.0.as_ptr() as *mut c_void)
    }

    fn known(kind: WELL_KNOWN_SID_TYPE) -> io::Result<Self> {
        let mut v = vec![0u32; SECURITY_MAX_SID_SIZE.div_ceil(4) as usize];
        let mut n = SECURITY_MAX_SID_SIZE;
        // SAFETY: 버퍼는 SID의 최대 크기다.
        unsafe { CreateWellKnownSid(kind, None, Some(PSID(v.as_mut_ptr().cast())), &mut n) }.map_err(io_err)?;
        Ok(Self(v))
    }

    /// 아무 계정에도 없는, 이번 한 번만 쓰는 SID.
    fn fresh() -> io::Result<Self> {
        let r = random()?;
        let text = HSTRING::from(format!("S-1-5-21-{}-{}-{}-{}", r[0], r[1], r[2], r[3]));
        let mut p = PSID::default();
        // SAFETY: 받은 SID는 복사한 뒤 LocalFree로 놓는다.
        unsafe {
            ConvertStringSidToSidW(&text, &mut p).map_err(io_err)?;
            let s = Self::copy(p);
            let _ = LocalFree(Some(HLOCAL(p.0)));
            s
        }
    }

    /// AppContainer의 SID. 프로필이 없으면 만든다.
    fn container() -> io::Result<Self> {
        // SAFETY: 정적 문자열. 받은 SID는 복사한 뒤 FreeSid로 놓는다.
        unsafe {
            let p = match CreateAppContainerProfile(PROFILE, PROFILE, PROFILE, None) {
                Err(e) if e.code() == ERROR_ALREADY_EXISTS.to_hresult() => {
                    DeriveAppContainerSidFromAppContainerName(PROFILE)
                }
                r => r,
            }
            .map_err(io_err)?;
            let s = Self::copy(p);
            FreeSid(p);
            s
        }
    }
}

/// 등록해 둔 AppContainer 프로필을 지운다. 없으면 아무 일도 하지 않는다.
pub fn forget_profile() -> io::Result<()> {
    // SAFETY: 정적 문자열.
    unsafe { DeleteAppContainerProfile(PROFILE) }.map_err(io_err)
}

fn job() -> io::Result<OwnedHandle> {
    // SAFETY: 이름 없는 Job을 만들고, 크기가 정해진 구조체로 설정한다.
    unsafe {
        let j = own(CreateJobObjectW(None, None).map_err(io_err)?);
        let mut mem = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        GlobalMemoryStatusEx(&mut mem).map_err(io_err)?;
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                    | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                    | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
                    | JOB_OBJECT_LIMIT_PROCESS_MEMORY,
                ActiveProcessLimit: 1,
                ..Default::default()
            },
            // 물리 메모리를 넘겨 온 시스템이 스와프로 느려지는 일을 막는다.
            ProcessMemoryLimit: usize::try_from(mem.ullTotalPhys).unwrap_or(usize::MAX),
            ..Default::default()
        };
        let set =
            |class, p: *const c_void, n: usize| SetInformationJobObject(raw(&j), class, p, n as u32).map_err(io_err);
        set(JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits))?;
        let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                | JOB_OBJECT_UILIMIT_EXITWINDOWS
                | JOB_OBJECT_UILIMIT_GLOBALATOMS
                | JOB_OBJECT_UILIMIT_HANDLES
                | JOB_OBJECT_UILIMIT_READCLIPBOARD
                | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
        };
        set(JobObjectBasicUIRestrictions, (&raw const ui).cast(), size_of_val(&ui))?;
        Ok(j)
    }
}

/// 특권을 버리고 쓰기를 `sid`에 허용된 곳으로 좁힌 우리 토큰.
fn read_only_token(sid: &Sid) -> io::Result<OwnedHandle> {
    let more = [Sid::known(WinWorldSid)?, Sid::known(WinWriteRestrictedCodeSid)?];
    let list: Vec<SID_AND_ATTRIBUTES> =
        [sid, &more[0], &more[1]].map(|s| SID_AND_ATTRIBUTES { Sid: s.psid(), Attributes: 0 }).into();
    // SAFETY: SID들은 호출 동안 살아 있다. 받은 핸들은 바로 소유로 바꾼다.
    unsafe {
        let mut t = HANDLE::default();
        let access = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT;
        OpenProcessToken(GetCurrentProcess(), access, &mut t).map_err(io_err)?;
        let t = own(t);
        let mut r = HANDLE::default();
        let flags = DISABLE_MAX_PRIVILEGE | WRITE_RESTRICTED;
        CreateRestrictedToken(raw(&t), flags, None, None, Some(&list), &mut r).map_err(io_err)?;
        Ok(own(r))
    }
}

/// `CreateProcess`에 넘기는 속성 목록. 값들은 이 목록보다 오래 살아야 한다.
struct Attributes(Vec<u64>);

impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut n = 0;
        // SAFETY: 첫 호출은 크기만 묻는다(실패가 정상). 둘째는 그 크기의 정렬된 버퍼를 넘긴다.
        unsafe {
            let _ = InitializeProcThreadAttributeList(None, count, None, &mut n);
            let mut v = vec![0u64; n.div_ceil(8)];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(v.as_mut_ptr().cast());
            InitializeProcThreadAttributeList(Some(list), count, None, &mut n).map_err(io_err)?;
            Ok(Self(v))
        }
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        LPPROC_THREAD_ATTRIBUTE_LIST(self.0.as_mut_ptr().cast())
    }

    /// # Safety
    /// `v`는 이 목록을 다 쓸 때까지 살아 있고 `id`가 요구하는 타입이어야 한다.
    unsafe fn set<T>(&mut self, id: u32, v: &T) -> io::Result<()> {
        let list = self.list();
        // SAFETY: 호출자가 보장한다.
        unsafe {
            UpdateProcThreadAttribute(list, 0, id as usize, Some((&raw const *v).cast()), size_of::<T>(), None, None)
        }
        .map_err(io_err)
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: 초기화에 성공한 목록만 여기까지 온다.
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}

/// 격리된 프로세스. 버리면 강제로 끝나고, 스테이징에 준 권한을 거둔다.
pub struct Child {
    process: OwnedHandle,
    job: OwnedHandle,
    id: u32,
    sid: Sid,
    granted: Option<HSTRING>,
}

impl std::fmt::Debug for Child {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Child({})", self.id)
    }
}

/// `exe`를 격리해서 띄운다. 표준 입력으로 `stdin`만 물려준다. 환경 변수는 `SystemRoot`뿐이고,
/// `arg`는 하는 일을 고르는 고정된 낱말이다.
///
/// 격리의 어느 하나라도 걸 수 없으면 띄우지 않는다.
pub fn spawn(
    exe: &Path,
    stdin: &OwnedHandle,
    background: bool,
    level: Level,
    arg: Option<&'static str>,
) -> io::Result<Child> {
    let job = job()?;
    let (sid, token) = match level {
        Level::Sealed => (Sid::container()?, None),
        Level::ReadsFiles => {
            let s = Sid::fresh()?;
            let t = read_only_token(&s)?;
            (s, Some(t))
        }
    };
    let caps = SECURITY_CAPABILITIES { AppContainerSid: sid.psid(), ..Default::default() };
    let mut dir = [0u16; 260];
    // SAFETY: 아래의 모든 포인터는 이 함수의 지역 변수를 가리키고 `CreateProcess`가 돌아올 때까지 살아 있다.
    // 받은 핸들은 바로 소유로 바꾼다.
    unsafe {
        let n = GetSystemWindowsDirectoryW(Some(&mut dir)) as usize;
        if n == 0 || n >= dir.len() {
            return Err(io::Error::last_os_error());
        }
        let mut env = Vec::new();
        if token.is_none() {
            // AppContainer로 띄울 때 Windows가 이 값을 컨테이너의 폴더로 바꿔 넣는다. 항목이 없으면
            // ERROR_ENVVAR_NOT_FOUND(203)로 실패한다. 사용자의 실제 경로는 넘기지 않는다.
            env.extend("LOCALAPPDATA=".encode_utf16().chain(dir[..n].iter().copied()).chain([0]));
        }
        env.extend("SystemRoot=".encode_utf16().chain(dir[..n].iter().copied()).chain([0, 0]));
        // 물려줄 수 있는 사본은 띄우는 동안에만 있다. 목록을 주므로 다른 핸들은 넘어가지 않는다.
        let mut h = HANDLE::default();
        let me = GetCurrentProcess();
        DuplicateHandle(me, raw(stdin), me, &mut h, 0, true, DUPLICATE_SAME_ACCESS).map_err(io_err)?;
        let inherit = own(h);

        let mut attrs = Attributes::new(5)?;
        attrs.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &h)?;
        let j = raw(&job);
        attrs.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &j)?;
        attrs.set(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, &MITIGATIONS)?;
        attrs.set(PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, &CHILD_PROCESS_RESTRICTED)?;
        if token.is_none() {
            attrs.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &caps)?;
        }
        let si = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: h,
                ..Default::default()
            },
            lpAttributeList: attrs.list(),
        };
        let priority = if background { BELOW_NORMAL_PRIORITY_CLASS } else { NORMAL_PRIORITY_CLASS };
        // 콘솔을 만들지 않는다. 콘솔 호스트도 프로세스라 Job의 제한에 걸린다.
        let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | DETACHED_PROCESS | priority;
        let app = wide(exe.as_os_str());
        let mut line = exe.file_name().unwrap_or_default().to_os_string();
        if let Some(a) = arg {
            line.push(" ");
            line.push(a);
        }
        let mut line = wide(&line);
        let (app, line, env) = (PCWSTR(app.as_ptr()), Some(PWSTR(line.as_mut_ptr())), Some(env.as_ptr().cast()));
        let (cwd, si) = (PCWSTR(dir.as_ptr()), &si.StartupInfo);
        let mut pi = PROCESS_INFORMATION::default();
        match &token {
            // 우리 토큰을 줄인 것이라 다른 사용자로 띄우는 특권이 필요 없다.
            Some(t) => CreateProcessAsUserW(Some(raw(t)), app, line, None, None, true, flags, env, cwd, si, &mut pi),
            None => CreateProcessW(app, line, None, None, true, flags, env, cwd, si, &mut pi),
        }
        .map_err(io_err)?;
        drop((own(pi.hThread), inherit));
        Ok(Child { process: own(pi.hProcess), job, id: pi.dwProcessId, sid, granted: None })
    }
}

impl Child {
    pub fn id(&self) -> u32 {
        self.id
    }

    /// 핸들을 넣어 줄 프로세스.
    pub fn process(&self) -> io::Result<OwnedHandle> {
        self.process.try_clone()
    }

    /// 이 폴더와 그 아래를 읽고 쓸 수 있게 한다. 우리가 만든 스테이징 폴더에만 쓴다.
    pub fn grant(&mut self, dir: BorrowedHandle<'_>) -> io::Result<()> {
        let mut buf = vec![0u16; 32 << 10];
        // SAFETY: 버퍼의 길이는 슬라이스가 정한다.
        let n = unsafe { GetFinalPathNameByHandleW(raw(&dir), &mut buf, FILE_NAME_NORMALIZED) } as usize;
        if n == 0 || n >= buf.len() {
            return Err(io::Error::last_os_error());
        }
        let path = HSTRING::from_wide(&buf[..n]);
        // 중간에 실패해도 거두게 먼저 적는다.
        self.granted = Some(path.clone());
        access(&path, &self.sid, GRANT_ACCESS)
    }

    /// 강제로 끝내고, 끝난 뒤에 권한을 거둔다. 여러 번 불러도 된다.
    pub fn kill(&mut self) {
        // SAFETY: 살아 있는 핸들. 끝난 프로세스에도 해가 없다.
        unsafe {
            let _ = TerminateJobObject(raw(&self.job), 1);
            WaitForSingleObject(raw(&self.process), 5000);
        }
        self.revoke();
    }

    /// 끝났으면 성공했는지를, 아직이면 `None`을 돌려준다.
    pub fn wait(&self, t: Duration) -> Option<bool> {
        let ms = u32::try_from(t.as_millis()).unwrap_or(INFINITE - 1);
        let mut code = 1;
        // SAFETY: 살아 있는 프로세스 핸들.
        unsafe {
            if WaitForSingleObject(raw(&self.process), ms) != WAIT_OBJECT_0 {
                return None;
            }
            Some(GetExitCodeProcess(raw(&self.process), &mut code).is_ok() && code == 0)
        }
    }

    /// 결과를 옮기기 전에 스테이징과 그 안의 파일을 원래 권한으로 되돌린다.
    fn revoke(&mut self) {
        if let Some(p) = self.granted.take() {
            // 스테이징이 이미 지워졌으면 할 일이 없다.
            let _ = access(&p, &self.sid, REVOKE_ACCESS);
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.kill();
    }
}

/// 폴더의 접근 목록에서 `sid`의 항목을 더하거나 뺀다. 상속으로 아래에도 퍼진다.
fn access(path: &HSTRING, sid: &Sid, mode: ACCESS_MODE) -> io::Result<()> {
    let rights = FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE | FILE_DELETE_CHILD;
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: rights.0,
        grfAccessMode: mode,
        grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        Trustee: TRUSTEE_W {
            TrusteeForm: TRUSTEE_IS_SID,
            // 형식이 SID면 이 칸은 문자열이 아니라 SID를 가리킨다.
            ptstrName: PWSTR(sid.psid().0.cast()),
            ..Default::default()
        },
    };
    let (mut old, mut new) = (std::ptr::null_mut::<ACL>(), std::ptr::null_mut::<ACL>());
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let what = DACL_SECURITY_INFORMATION;
    // SAFETY: `old`는 `sd`가 살아 있는 동안만 쓴다. 받은 두 덩어리는 LocalFree로 놓는다.
    unsafe {
        win32(GetNamedSecurityInfoW(path, SE_FILE_OBJECT, what, None, None, Some(&mut old), None, &mut sd))?;
        let r = win32(SetEntriesInAclW(Some(&[entry]), Some(old), &mut new))
            .and_then(|()| win32(SetNamedSecurityInfoW(path, SE_FILE_OBJECT, what, None, None, Some(new), None)));
        let _ = LocalFree(Some(HLOCAL(new.cast())));
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        r
    }
}

/// 이 프로세스가 격리돼 있는가. `walks`면 쓰기만 막은 격리도 받아들인다.
pub fn check(walks: bool) -> Result<&'static str, String> {
    let fail = |e: windows::core::Error| format!("0x{:08X}", e.code().0);
    // SAFETY: 현재 프로세스의 가짜 핸들과 크기가 정해진 출력 변수만 쓴다.
    unsafe {
        let me = GetCurrentProcess();
        let mut in_job = BOOL(0);
        IsProcessInJob(me, None, &mut in_job).map_err(fail)?;
        if !in_job.as_bool() {
            return Err("job".into());
        }
        let mut t = HANDLE::default();
        OpenProcessToken(me, TOKEN_QUERY, &mut t).map_err(fail)?;
        let t = own(t);
        let (mut boxed, mut n) = (0u32, 0);
        GetTokenInformation(raw(&t), TokenIsAppContainer, Some((&raw mut boxed).cast()), 4, &mut n).map_err(fail)?;
        match boxed != 0 {
            true => Ok("AppContainer"),
            false if walks && IsTokenRestricted(raw(&t)).is_ok() => Ok("write-restricted token"),
            false => Err("token".into()),
        }
    }
}
