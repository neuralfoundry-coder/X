//! `x-inputd` 연결 (에이전트 쪽). 표와 문맥을 보내고 판정 결과를 받는다.

use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use parking_lot::Mutex;
use x_ipc::inputd::*;
use x_pal::input::{EmergencyCombo, HookCore, HookShared, HookTable, monotonic_us};
use x_pal::{Capability, Companion, PalError, PalResult, Remedy};

struct Link {
    stream: UnixStream,
    buf: FrameBuf,
    uinput: bool,
    idle: bool,
    alive_at: u64,
    seq: u64,
    generation: u64,
    sent: Option<Arc<HookTable>>,
    bypass: bool,
    context: Option<(u32, bool)>,
}

pub struct Client {
    path: Option<PathBuf>,
    link: Mutex<Option<Link>>,
    /// 키 조합을 데몬이 누른다. 화면 서버로 누를 수 없는 Wayland에서만 그렇다.
    keys: bool,
}

pub fn missing() -> Capability {
    Capability::blocked("pal.linux.no_inputd", Remedy::InstallCompanion(Companion::InputDaemon))
}

/// 상대가 같은 사용자인가.
fn same_user(s: &UnixStream) -> bool {
    let mut c = libc::ucred { pid: 0, uid: u32::MAX, gid: 0 };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: 열린 소켓과 크기가 맞는 버퍼를 넘긴다.
    let r =
        unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut c).cast(), &mut len) };
    // SAFETY: 인자 없는 조회다.
    r == 0 && c.uid == unsafe { libc::geteuid() }
}

impl Client {
    pub fn new(runtime: Option<PathBuf>, keys: bool) -> Self {
        Self { path: runtime.map(|r| r.join(SOCKET)), link: Mutex::new(None), keys }
    }

    /// 데몬이 설치돼 있는가 (소켓 활성화라 떠 있지 않아도 소켓은 있다).
    pub fn installed(&self) -> bool {
        self.path.as_ref().is_some_and(|p| p.exists())
    }

    pub fn connected(&self) -> bool {
        self.link.lock().is_some()
    }

    pub fn fd(&self) -> Option<RawFd> {
        self.link.lock().as_ref().map(|l| l.stream.as_raw_fd())
    }

    /// 연결하고 준비를 확인한다. 이미 연결돼 있으면 그대로 둔다. 길어야 1초 기다린다.
    pub fn connect(&self, combo: EmergencyCombo) -> PalResult<()> {
        let mut link = self.link.lock();
        if link.is_none() {
            let Some(path) = self.path.as_ref().filter(|p| p.exists()) else { return missing().require() };
            let gone = |_| PalError::Os("x-inputd".into());
            let mut s = UnixStream::connect(path).map_err(gone)?;
            if !same_user(&s) {
                return Err(PalError::Os("x-inputd owner".into()));
            }
            s.set_read_timeout(Some(Duration::from_secs(1))).map_err(gone)?;
            s.set_write_timeout(Some(Duration::from_millis(200))).map_err(gone)?;
            let nonce = match read_frame(&mut s).map_err(gone)? {
                FromDaemon::Challenge { nonce } => nonce,
                FromDaemon::Refused { reason } => {
                    tracing::warn!(reason, "x-inputd가 연결을 거절했다");
                    let why = if reason == "busy" { "pal.linux.inputd_busy" } else { "pal.linux.inputd_refused" };
                    return Capability::<()>::blocked(why, Remedy::InstallCompanion(Companion::InputDaemon)).require();
                }
                _ => return Err(PalError::Os("x-inputd protocol".into())),
            };
            write_frame(&mut s, &ToDaemon::Hello { protocol: PROTOCOL, nonce, combo }).map_err(gone)?;
            let FromDaemon::Ready { protocol, uinput, .. } = read_frame(&mut s).map_err(gone)? else {
                return Err(PalError::Os("x-inputd protocol".into()));
            };
            if protocol != PROTOCOL {
                return Err(PalError::Os("x-inputd version".into()));
            }
            *link = Some(Link {
                stream: s,
                buf: FrameBuf::default(),
                uinput,
                idle: false,
                alive_at: 0,
                seq: 0,
                generation: 0,
                sent: None,
                bypass: false,
                context: None,
            });
        }
        if link.as_ref().is_some_and(|l| l.uinput) {
            Ok(())
        } else {
            Capability::<()>::blocked("pal.linux.inputd_no_uinput", Remedy::InstallCompanion(Companion::InputDaemon))
                .require()
        }
    }

    pub fn disconnect(&self) {
        *self.link.lock() = None;
    }

    pub fn send(&self, m: &ToDaemon) -> PalResult<()> {
        let mut g = self.link.lock();
        let Some(l) = g.as_mut() else { return missing().require() };
        if write_frame(&mut l.stream, m).is_err() {
            // 반쯤 쓴 덩이가 남으면 뜻을 잃는다. 끊으면 데몬이 바로 그랩을 푼다.
            *g = None;
            return Err(PalError::Os("x-inputd".into()));
        }
        Ok(())
    }

    /// 표와 문맥이 바뀌었으면 보낸다.
    pub fn sync(&self, s: &HookShared) {
        let (table, context) = (s.table.load_full(), s.context.load(Ordering::Acquire));
        let bypass = s.bypass.load(Ordering::Acquire);
        let suspended = bypass || s.suspended.load(Ordering::Acquire);
        let mut out = Vec::new();
        if let Some(l) = self.link.lock().as_mut() {
            if std::mem::replace(&mut l.bypass, bypass) && !bypass {
                out.push(ToDaemon::Resume);
            }
            // 표가 그대로면 비교할 것도 없다.
            if l.sent.as_ref().is_none_or(|t| !Arc::ptr_eq(t, &table)) {
                l.sent = Some(table.clone());
                let mut w = WireTable::from_table(&table, 0, self.keys);
                l.generation += 1;
                w.generation = l.generation;
                out.push(ToDaemon::Table(w));
            }
            let c = ((context & 0xFFFF_FFFF) as u32, suspended);
            if l.context != Some(c) {
                l.context = Some(c);
                out.push(ToDaemon::Context { app_slot: c.0, suspended: c.1 });
            }
        }
        for m in out {
            let _ = self.send(&m);
        }
    }

    /// 생존 신호를 보낼 때가 됐으면 보내고, 다음에 깨어날 시각을 돌려준다. 데몬이 유휴면 없다 (FR-INP-077).
    pub fn beat(&self, healthy: bool) -> Option<u64> {
        let now = monotonic_us();
        let (seq, due) = {
            let mut g = self.link.lock();
            let l = g.as_mut().filter(|l| !l.idle)?;
            let due = l.alive_at == 0 || now >= l.alive_at + ALIVE_US;
            if due {
                l.alive_at = now;
                l.seq += 1;
            }
            (l.seq, due)
        };
        // 소비자가 멈췄으면 신호도 멈춘다. 데몬이 3초 뒤 장치를 놓는다.
        if due && healthy {
            self.send(&ToDaemon::Alive { seq }).ok()?;
        }
        Some(now + ALIVE_US)
    }

    /// 온 것을 모두 처리한다. 끊겼으면 거짓.
    pub fn pump(&self, core: &mut HookCore) -> bool {
        let mut g = self.link.lock();
        let Some(l) = g.as_mut() else { return false };
        let mut chunk = [0u8; 16 << 10];
        let _ = l.stream.set_nonblocking(true);
        let mut open = true;
        loop {
            match l.stream.read(&mut chunk) {
                Ok(0) => open = false,
                Ok(n) => {
                    l.buf.push(&chunk[..n]);
                    continue;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(_) => open = false,
            }
            break;
        }
        let _ = l.stream.set_nonblocking(false);
        loop {
            match l.buf.take::<FromDaemon>() {
                Ok(Some(FromDaemon::Msg(m))) => {
                    core.deliver(m, monotonic_us());
                }
                Ok(Some(FromDaemon::Idle)) => l.idle = true,
                Ok(Some(FromDaemon::Active)) => {
                    l.idle = false;
                    l.alive_at = 0;
                }
                Ok(Some(FromDaemon::Rejected { reason, .. })) => tracing::error!(reason, "x-inputd가 표를 거절했다"),
                Ok(Some(FromDaemon::Stats { events, max_us, over_budget })) => {
                    let s = core.shared();
                    s.events.fetch_add(events, Ordering::Relaxed);
                    s.over_budget.fetch_add(over_budget, Ordering::Relaxed);
                    s.max_callback_ns.fetch_max(max_us * 1000, Ordering::Relaxed);
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => {
                    open = false;
                    break;
                }
            }
        }
        if !open {
            *g = None;
        }
        open
    }
}
