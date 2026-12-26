//! macOS: XPC 통신과 OS 충전 상한 (ADR-012 개정).
//!
//! 양쪽 모두 상대의 코드 서명(팀과 식별자)을 확인한다. 검증은 libxpc가 메시지를 넘기기 전에 한다.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

use block2::RcBlock;
use core_foundation::base::TCFType;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_foundation_sys::base::CFTypeRef;
use core_foundation_sys::string::CFStringRef;

use crate::{Engine, Os, PROTOCOL, Record, Refusal, Reply, Request, SERVICE};

/// 서명한 팀. 빌드할 때 xtask가 서명 인증서에서 읽어 넣는다. 없으면 아무 상대도 믿지 않는다.
const TEAM: Option<&str> = option_env!("X_TEAM_ID");
const AGENT: &str = "dev.x.agent";
const DIR: &str = "/Library/Application Support/dev.x.helper";
const FILE: &str = "/Library/Application Support/dev.x.helper/charge";
const LOG: &str = "/Library/Logs/dev.x.helper.log";
const LOG_MAX: u64 = 64 * 1024;
const DOMAIN: &str = "com.apple.smartcharging.topoffprotection";
const CHANGED: &CStr = c"com.apple.smartcharging.defaultschanged";
/// 확인한 주 버전. 그 밖에서는 쓰지 않는다 (FR-PWR-056).
const OS_MAJOR: u32 = 27;
/// 요청이 없으면 이만큼 뒤에 끝난다.
const IDLE_S: i64 = 30;

type Xpc = *mut c_void;

#[link(name = "System")]
unsafe extern "C" {
    fn xpc_connection_create_mach_service(name: *const c_char, queue: *mut c_void, flags: u64) -> Xpc;
    fn xpc_connection_set_event_handler(c: Xpc, h: *const c_void);
    fn xpc_connection_set_peer_code_signing_requirement(c: Xpc, req: *const c_char) -> c_int;
    fn xpc_connection_resume(c: Xpc);
    fn xpc_connection_cancel(c: Xpc);
    fn xpc_connection_send_message(c: Xpc, m: Xpc);
    fn xpc_connection_send_message_with_reply(c: Xpc, m: Xpc, queue: *mut c_void, h: *const c_void);
    fn xpc_get_type(o: Xpc) -> *const c_void;
    fn xpc_dictionary_create(keys: *const *const c_char, values: *const Xpc, n: usize) -> Xpc;
    fn xpc_dictionary_create_reply(m: Xpc) -> Xpc;
    fn xpc_dictionary_get_string(d: Xpc, k: *const c_char) -> *const c_char;
    fn xpc_dictionary_get_int64(d: Xpc, k: *const c_char) -> i64;
    fn xpc_dictionary_set_string(d: Xpc, k: *const c_char, v: *const c_char);
    fn xpc_dictionary_set_int64(d: Xpc, k: *const c_char, v: i64);
    fn xpc_release(o: Xpc);
    fn dispatch_main() -> !;
    fn notify_post(name: *const c_char) -> u32;
    static _xpc_type_connection: c_void;
    static _xpc_type_dictionary: c_void;
}

const LISTENER: u64 = 1;
const PRIVILEGED: u64 = 2;

/// 상대의 서명 조건. 팀을 모르는 빌드에서는 만들 수 없다.
fn requirement(id: &str) -> Option<CString> {
    let team = TEAM.filter(|t| t.len() == 10 && t.bytes().all(|b| b.is_ascii_alphanumeric()))?;
    let r = format!(
        "anchor apple generic and identifier \"{id}\" and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
         and certificate leaf[subject.OU] = \"{team}\""
    );
    CString::new(r).ok()
}

fn is(o: Xpc, ty: &c_void) -> bool {
    // SAFETY: 살아 있는 XPC 객체의 형식을 묻는다.
    !o.is_null() && std::ptr::eq(unsafe { xpc_get_type(o) }, ty)
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

// ───────────────────────────── 요청하는 쪽 (X) ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallError {
    /// 헬퍼가 없거나, 승인되지 않았거나, 서명이 다르다.
    Unreachable,
    Timeout,
    Refused(&'static str),
}

/// 헬퍼에 한 번 묻는다. 막히는 호출이므로 작업 스레드에서 부른다.
pub fn call(r: Request, timeout: Duration) -> Result<Reply, CallError> {
    let Some(rule) = requirement(SERVICE) else { return Err(CallError::Unreachable) };
    let (tx, rx) = mpsc::sync_channel(1);
    let name = CString::new(SERVICE).expect("상수");
    // SAFETY: 연결은 이 함수 안에서 만들고 취소한 뒤 해제한다. 블록은 libxpc가 복사해 간다. 응답 블록은 정확히 한 번 불린다.
    unsafe {
        let c = xpc_connection_create_mach_service(name.as_ptr(), std::ptr::null_mut(), PRIVILEGED);
        if c.is_null() {
            return Err(CallError::Unreachable);
        }
        let quiet = RcBlock::new(|_: Xpc| {});
        xpc_connection_set_event_handler(c, block_ptr(&quiet));
        if xpc_connection_set_peer_code_signing_requirement(c, rule.as_ptr()) != 0 {
            // 취소하지 않은 연결은 해제하기 전에 시작돼 있어야 한다.
            xpc_connection_resume(c);
            xpc_connection_cancel(c);
            xpc_release(c);
            return Err(CallError::Unreachable);
        }
        xpc_connection_resume(c);
        let m = xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0);
        let call = CString::new(r.name()).expect("상수");
        xpc_dictionary_set_string(m, c"call".as_ptr(), call.as_ptr());
        xpc_dictionary_set_int64(m, c"version".as_ptr(), PROTOCOL);
        xpc_dictionary_set_int64(m, c"percent".as_ptr(), r.value());
        let done = RcBlock::new(move |o: Xpc| {
            let _ = tx.try_send(read_reply(o));
        });
        xpc_connection_send_message_with_reply(c, m, std::ptr::null_mut(), block_ptr(&done));
        let out = rx.recv_timeout(timeout).unwrap_or(Err(CallError::Timeout));
        xpc_connection_cancel(c);
        xpc_release(m);
        xpc_release(c);
        out
    }
}

fn block_ptr(b: &RcBlock<dyn Fn(Xpc)>) -> *const c_void {
    let p: *const block2::Block<dyn Fn(Xpc)> = &**b;
    p.cast()
}

fn read_reply(o: Xpc) -> Result<Reply, CallError> {
    // SAFETY: 형식을 확인한 사전에서만 읽는다. 문자열은 사전이 살아 있는 동안만 본다.
    unsafe {
        if !is(o, &_xpc_type_dictionary) {
            return Err(CallError::Unreachable);
        }
        let e = xpc_dictionary_get_string(o, c"error".as_ptr());
        if !e.is_null() {
            let e = CStr::from_ptr(e).to_string_lossy();
            let all = [
                Refusal::Range,
                Refusal::Rate,
                Refusal::Unsupported,
                Refusal::NoRecord,
                Refusal::Ignored,
                Refusal::Unknown,
            ];
            return Err(CallError::Refused(all.into_iter().map(Refusal::code).find(|c| *c == e).unwrap_or("unknown")));
        }
        let int = |k: &CStr| Some(xpc_dictionary_get_int64(o, k.as_ptr())).filter(|v| *v > 0);
        Ok(Reply { limit: int(c"limit").and_then(|v| u8::try_from(v).ok()), expires: int(c"expires") })
    }
}

// ───────────────────────────── 헬퍼 ─────────────────────────────

static LAST: AtomicI64 = AtomicI64::new(0);

fn engine() -> &'static Mutex<Engine<Mac>> {
    static E: OnceLock<Mutex<Engine<Mac>>> = OnceLock::new();
    E.get_or_init(|| Mutex::new(Engine::new(Mac)))
}

/// 무엇을 왜 바꿨는지 사용자가 볼 수 있게 남긴다 (11 §4.1 규칙 5). 값과 결과만 적는다. 개인정보는 다루지 않는다.
fn log(text: &str) {
    let write = || -> std::io::Result<()> {
        if std::fs::metadata(LOG).is_ok_and(|m| m.len() > LOG_MAX) {
            std::fs::rename(LOG, format!("{LOG}.old"))?;
        }
        // 다른 곳을 가리키는 링크를 따라가지 않는다.
        let mut o = std::fs::OpenOptions::new();
        let mut f = o.append(true).create(true).mode(0o644).custom_flags(libc::O_NOFOLLOW).open(LOG)?;
        writeln!(f, "{} {text}", now())
    };
    let _ = write();
}

/// 헬퍼의 본체. 돌아오지 않는다.
pub fn serve() -> ! {
    // SAFETY: 인자 없는 호출.
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("x-helper는 launchd가 root로 띄운다");
        std::process::exit(1);
    }
    LAST.store(now(), Ordering::Relaxed);
    if let Ok(mut e) = engine().lock()
        && let Some(r) = e.check(now())
    {
        log(&format!("임대 만료, 되돌림 → {r:?}"));
    }
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(Duration::from_secs(5));
            // 일하는 중에는 잠금을 얻지 못하므로 끝내지 않는다.
            if now().abs_diff(LAST.load(Ordering::Relaxed)) as i64 > IDLE_S
                && let Ok(_g) = engine().try_lock()
            {
                std::process::exit(0);
            }
        }
    });
    let name = CString::new(SERVICE).expect("상수");
    // SAFETY: launchd가 넘긴 이름으로 듣는다. 블록은 libxpc가 복사하며 프로세스가 끝날 때까지 산다.
    unsafe {
        let l = xpc_connection_create_mach_service(name.as_ptr(), std::ptr::null_mut(), LISTENER);
        let accept = RcBlock::new(|peer: Xpc| {
            if !is(peer, &_xpc_type_connection) {
                return;
            }
            // 검증을 걸지 못하면 받지 않는다. 걸린 뒤에는 서명이 다른 상대의 메시지가 오지 않는다 (NFR-SEC-001).
            let refused = requirement(AGENT)
                .is_none_or(|r| xpc_connection_set_peer_code_signing_requirement(peer, r.as_ptr()) != 0);
            // 처리기는 연결보다 오래 살지 않는다. 연결은 libxpc가 처리기와 함께 붙든다.
            let conn = peer as usize;
            let on = RcBlock::new(move |m: Xpc| {
                if is(m, &_xpc_type_dictionary) {
                    answer(conn as Xpc, m);
                }
            });
            xpc_connection_set_event_handler(peer, block_ptr(&on));
            xpc_connection_resume(peer);
            if refused {
                xpc_connection_cancel(peer);
            }
        });
        xpc_connection_set_event_handler(l, block_ptr(&accept));
        xpc_connection_resume(l);
        dispatch_main()
    }
}

fn answer(conn: Xpc, m: Xpc) {
    LAST.store(now(), Ordering::Relaxed);
    // SAFETY: 형식을 확인한 사전이다. 응답은 이 함수가 만들고 해제한다.
    unsafe {
        let reply = xpc_dictionary_create_reply(m);
        if reply.is_null() {
            return;
        }
        let name = xpc_dictionary_get_string(m, c"call".as_ptr());
        let name = if name.is_null() { String::new() } else { CStr::from_ptr(name).to_string_lossy().into_owned() };
        let version = xpc_dictionary_get_int64(m, c"version".as_ptr());
        let request = Request::parse(&name, xpc_dictionary_get_int64(m, c"percent".as_ptr()));
        let r = match request.filter(|_| version == PROTOCOL) {
            Some(r) => match engine().lock() {
                Ok(mut e) => e.handle(r, now()),
                Err(_) => Err(Refusal::Unknown),
            },
            None => Err(Refusal::Unknown),
        };
        match (request, &r) {
            (Some(Request::SetLimit(_) | Request::RestoreDefault | Request::Energy(..)), _) | (None, _) => {
                log(&format!("{request:?} → {r:?}"))
            }
            _ => {}
        }
        match r {
            Ok(r) => {
                xpc_dictionary_set_int64(reply, c"limit".as_ptr(), r.limit.map_or(0, i64::from));
                xpc_dictionary_set_int64(reply, c"expires".as_ptr(), r.expires.unwrap_or(0));
            }
            Err(e) => {
                let code = CString::new(e.code()).expect("상수");
                xpc_dictionary_set_string(reply, c"error".as_ptr(), code.as_ptr());
            }
        }
        xpc_connection_send_message(conn, reply);
        xpc_release(reply);
    }
    LAST.store(now(), Ordering::Relaxed);
}

#[derive(Debug)]
struct Mac;

/// 정해진 시스템 명령의 출력. 셸을 거치지 않고 환경도 물려주지 않는다.
fn output(program: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(program).args(args).env_clear().stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// `pmset -g battlimit`에서 살아 있는 정책 중 가장 낮은 상한. 정책이 없으면 100이다.
pub fn parse_battlimit(text: &str) -> Option<u8> {
    if !text.contains("attery level limits") {
        return None;
    }
    let field = |block: &str, key: &str| -> Option<u32> {
        let v = block.split(key).nth(1)?.trim_start_matches([' ', '=', '"']);
        v.chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()
    };
    let limits = text
        .split('{')
        .skip(1)
        .filter(|b| field(b, "Terminated") != Some(1))
        .filter_map(|b| field(b, "chargeSocLimitSoc"))
        .filter_map(|v| u8::try_from(v).ok())
        .filter(|v| (1..=100).contains(v));
    Some(limits.min().unwrap_or(100))
}

/// `pmset -g custom`에서 그 전원의 에너지 모드. 0 자동, 1 저전력, 2 고성능.
pub fn parse_energy(text: &str, battery: bool) -> Option<u8> {
    let head = if battery { "Battery Power:" } else { "AC Power:" };
    let lines = text.lines().skip_while(|l| l.trim() != head).skip(1);
    let own = lines.take_while(|l| !l.trim_end().ends_with(':'));
    let v = own.filter_map(|l| l.trim().strip_prefix("powermode")).next()?;
    v.trim().parse().ok().filter(|m| *m <= 2)
}

type SetValue = unsafe extern "C" fn(CFStringRef, CFTypeRef, CFStringRef, CFStringRef, CFStringRef);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFPreferencesSetValue(k: CFStringRef, v: CFTypeRef, app: CFStringRef, user: CFStringRef, host: CFStringRef);
    fn CFPreferencesSynchronize(app: CFStringRef, user: CFStringRef, host: CFStringRef) -> u8;
    static kCFPreferencesCurrentUser: CFStringRef;
    static kCFPreferencesAnyHost: CFStringRef;
}

impl Mac {
    fn write_once(p: u8) -> bool {
        let set: SetValue = CFPreferencesSetValue;
        let app = CFString::new(DOMAIN);
        // SAFETY: 모든 CF 객체는 호출이 끝날 때까지 산다. 도메인과 키는 상수다.
        unsafe {
            // 100은 상한을 끄는 것이다.
            for (k, v) in [("mclLimitValue", i32::from(p)), ("MCLFeatureState", i32::from(p < 100))] {
                set(
                    CFString::new(k).as_concrete_TypeRef(),
                    CFNumber::from(v).as_CFTypeRef(),
                    app.as_concrete_TypeRef(),
                    kCFPreferencesCurrentUser,
                    kCFPreferencesAnyHost,
                );
            }
            CFPreferencesSynchronize(app.as_concrete_TypeRef(), kCFPreferencesCurrentUser, kCFPreferencesAnyHost) != 0
                && notify_post(CHANGED.as_ptr()) == 0
        }
    }
}

impl Os for Mac {
    fn supported(&mut self) -> bool {
        cfg!(target_arch = "aarch64")
            && output("/usr/bin/sw_vers", &["-productVersion"])
                .and_then(|v| v.split('.').next()?.trim().parse::<u32>().ok())
                == Some(OS_MAJOR)
    }

    fn read(&mut self) -> Option<u8> {
        parse_battlimit(&output("/usr/bin/pmset", &["-g", "battlimit"])?)
    }

    fn write(&mut self, p: u8) -> Option<u8> {
        if !Self::write_once(p) {
            return None;
        }
        // PowerUIAgent가 알림을 받아 전원 관리에 적용할 때까지 기다린다.
        let mut seen = None;
        for _ in 0..16 {
            std::thread::sleep(Duration::from_millis(250));
            seen = self.read();
            if seen == Some(p) {
                break;
            }
        }
        seen
    }

    fn energy(&mut self, battery: bool, mode: u8) -> bool {
        let source = if battery { "-b" } else { "-c" };
        output("/usr/bin/pmset", &[source, "powermode", ["0", "1", "2"][usize::from(mode.min(2))]]).is_some()
            && output("/usr/bin/pmset", &["-g", "custom"]).and_then(|t| parse_energy(&t, battery)) == Some(mode)
    }

    fn load(&mut self) -> Option<Record> {
        Record::decode(&std::fs::read_to_string(FILE).ok()?)
    }

    fn save(&mut self, r: Option<Record>) -> bool {
        let Some(r) = r else { return std::fs::remove_file(FILE).is_ok() };
        let write = || -> std::io::Result<()> {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(DIR)?;
            let tmp = format!("{FILE}.new");
            let _ = std::fs::remove_file(&tmp);
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
            f.write_all(r.encode().as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp, FILE)
        };
        write().is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_pwr_050_reads_what_powerd_enforces() {
        let two = "Battery level limits:\n(\n {\n Terminated = 0;\n chargeSocLimitSoc = 80;\n },\n {\n Terminated = 0;\n chargeSocLimitSoc = 60;\n }\n)";
        assert_eq!(parse_battlimit(two), Some(60));
        assert_eq!(
            parse_battlimit("Battery level limits:\n(\n {\n Terminated = 1;\n chargeSocLimitSoc = 60;\n }\n)"),
            Some(100)
        );
        assert_eq!(parse_battlimit("Battery level limits:\n(\n)"), Some(100));
        assert_eq!(parse_battlimit("Usage: pmset"), None);
        // 읽기만 한다. 쓰기는 어떤 시험에서도 실제 OS에 하지 않는다.
        if let Some(v) = Mac.read() {
            assert!((1..=100).contains(&v));
        }
    }

    #[test]
    fn fr_pwr_080_reads_the_mode_of_each_source() {
        let t = "Battery Power:\n Sleep On Power Button 1\n powermode            1\n standby              1\nAC Power:\n powermode            2\n";
        assert_eq!((parse_energy(t, true), parse_energy(t, false)), (Some(1), Some(2)));
        assert_eq!(parse_energy("AC Power:\n standby 1\n", false), None);
        assert_eq!(parse_energy("Battery Power:\n standby 1\nAC Power:\n powermode 2\n", true), None);
    }

    #[test]
    fn a_missing_or_foreign_helper_is_unreachable() {
        // 시험 프로그램은 서명이 다르므로 헬퍼가 깔려 있어도 답을 받지 못한다 (NFR-SEC-001).
        assert!(matches!(
            call(Request::Query, Duration::from_secs(5)),
            Err(CallError::Unreachable | CallError::Timeout)
        ));
    }
}
