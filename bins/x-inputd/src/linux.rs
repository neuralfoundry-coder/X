//! evdev·uinput·소켓. 안전한 래퍼만 쓴다.
//!
//! 읽는 파일은 `/dev/input`과 `/dev/uinput`, 그리고 에이전트의 소켓뿐이다. 설정 파일도 네트워크도 쓰지 않는다.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind, IoSliceMut, Read};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, BusType, Device, EventType, InputEvent, InputId, KeyCode, RelativeAxisCode};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::inotify::{AddWatchFlags, InitFlags, Inotify};
use nix::sys::socket::{ControlMessageOwned, MsgFlags, UnixCredentials, getsockopt, recvmsg, setsockopt, sockopt};
use nix::unistd::{getegid, getgid, getuid, setegid};
use x_ipc::inputd::{FrameBuf, FromDaemon, SOCKET, ToDaemon, VIRTUAL_NAME, device_id, evdev_to_key, write_frame};
use x_pal::DeviceClass;
use x_pal::input::{MAX_BUTTONS, monotonic_us};

use crate::{BTN_LEFT, DeviceInfo, EV_SYN, Engine, Ev, Os, ev};

/// 이벤트 루프가 한 묶음을 이 시간(초) 안에 끝내지 못하면 커널이 프로세스를 끝낸다 (FR-INP-079).
/// 신호의 기본 동작이라 루프가 어떤 상태로 멈췄든 듣는다. 끝나면 커널이 그랩을 푼다.
pub struct Guard;

const STALL_SECONDS: u32 = 1;

impl Guard {
    pub fn arm() -> Self {
        nix::unistd::alarm::set(STALL_SECONDS);
        Self
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        nix::unistd::alarm::cancel();
    }
}

struct Hardware {
    devs: BTreeMap<u32, (PathBuf, Device)>,
    virt: Option<VirtualDevice>,
}

impl Os for Hardware {
    fn grab(&mut self, id: u32, on: bool) -> io::Result<()> {
        let Some((_, d)) = self.devs.get_mut(&id) else { return Err(ErrorKind::NotFound.into()) };
        if on { d.grab() } else { d.ungrab() }
    }

    fn emit(&mut self, events: &[Ev]) {
        if let Some(v) = &mut self.virt {
            let e: Vec<InputEvent> = events.iter().map(|e| InputEvent::new(e.kind, e.code, e.value)).collect();
            // 끝의 SYN_REPORT는 라이브러리가 붙인다.
            let _ = v.emit(&e);
        }
    }
}

fn virtual_device() -> io::Result<VirtualDevice> {
    let mut keys = AttributeSet::<KeyCode>::new();
    (0..MAX_BUTTONS as u16).for_each(|b| keys.insert(KeyCode::new(BTN_LEFT + b)));
    (1..=255u16).filter(|c| evdev_to_key(*c).is_some()).for_each(|c| keys.insert(KeyCode::new(c)));
    let axes: AttributeSet<RelativeAxisCode> = [
        RelativeAxisCode::REL_X,
        RelativeAxisCode::REL_Y,
        RelativeAxisCode::REL_WHEEL,
        RelativeAxisCode::REL_HWHEEL,
        RelativeAxisCode::REL_WHEEL_HI_RES,
        RelativeAxisCode::REL_HWHEEL_HI_RES,
    ]
    .into_iter()
    .collect();
    VirtualDevice::builder()?
        .name(VIRTUAL_NAME)
        .input_id(InputId::new(BusType::BUS_VIRTUAL, 0, 0, 1))
        .with_keys(&keys)?
        .with_relative_axes(&axes)?
        .build()
}

/// 관심 있는 장치면 종류를 정한다.
fn classify(d: &Device) -> Option<DeviceInfo> {
    let name = d.name().unwrap_or("");
    if name == VIRTUAL_NAME {
        return None;
    }
    let keys = d.supported_keys();
    let has = |k: KeyCode| keys.is_some_and(|s| s.contains(k));
    let rel = d.supported_relative_axes().is_some_and(|r| r.contains(RelativeAxisCode::REL_X));
    let class = if rel && has(KeyCode::BTN_LEFT) {
        if name.to_lowercase().contains("trackball") { DeviceClass::Trackball } else { DeviceClass::Mouse }
    } else if has(KeyCode::KEY_A) {
        DeviceClass::Keyboard
    } else if has(KeyCode::BTN_TOOL_FINGER) {
        DeviceClass::Trackpad
    } else {
        return None;
    };
    let id = d.input_id();
    Some(DeviceInfo {
        class,
        id: device_id(id.vendor(), id.product(), d.physical_path().unwrap_or("")),
        synthetic: id.bus_type() == BusType::BUS_VIRTUAL,
    })
}

/// 소켓 활성화로 받은 소켓, 없으면 `$XDG_RUNTIME_DIR` 아래에 연다.
fn listener() -> io::Result<UnixListener> {
    if let Some(l) = listenfd::ListenFd::from_env().take_unix_listener(0)? {
        return Ok(l);
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or(ErrorKind::NotFound)?;
    bind(&Path::new(&dir).join(SOCKET))
}

pub fn bind(path: &Path) -> io::Result<UnixListener> {
    if UnixStream::connect(path).is_ok() {
        return Err(ErrorKind::AddrInUse.into());
    }
    let _ = std::fs::remove_file(path);
    let l = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(l)
}

/// 연결해도 되는 프로그램 (specs/07 §12). 소켓은 같은 사용자의 모든 프로세스가 열 수 있으므로,
/// 커널이 알려 주는 상대의 실행 파일이 설치된 에이전트일 때만 받는다.
#[derive(Clone, Debug)]
pub struct Trust {
    agent: PathBuf,
    /// 사용자가 바꿔 놓을 수 없는 파일이어야 한다.
    system: bool,
}

/// setgid로 받은 그룹을 잠깐 내려놓는다. 커널은 그룹이 다른 프로세스의 `/proc/<pid>/exe`를 보여 주지 않는다.
struct PlainGroup(nix::unistd::Gid);

impl PlainGroup {
    fn enter() -> Self {
        let mine = getegid();
        let _ = setegid(getgid());
        Self(mine)
    }
}

impl Drop for PlainGroup {
    fn drop(&mut self) {
        let _ = setegid(self.0);
    }
}

impl Trust {
    /// 이 데몬과 같은 폴더에 설치된 `x-agent`. 환경 변수로는 바꿀 수 없다.
    pub fn installed() -> io::Result<Self> {
        Ok(Self { agent: std::env::current_exe()?.with_file_name("x-agent"), system: true })
    }

    /// 시험용: 이 실행 파일만 받는다.
    pub fn only(agent: PathBuf) -> Self {
        Self { agent, system: false }
    }

    /// 상대를 확인하고 프로세스 번호를 돌려준다.
    pub fn check(&self, s: &UnixStream) -> Result<i32, &'static str> {
        let cred = getsockopt(s, sockopt::PeerCredentials).map_err(|_| "unknown peer")?;
        if cred.uid() != getuid().as_raw() {
            return Err("another user");
        }
        let want = std::fs::metadata(&self.agent).map_err(|_| "agent is not installed")?;
        let dir = self.agent.parent().and_then(|d| std::fs::metadata(d).ok());
        let safe = |m: &std::fs::Metadata| m.uid() == 0 && m.mode() & 0o022 == 0;
        if self.system && !(safe(&want) && dir.is_some_and(|d| safe(&d))) {
            return Err("agent file is not protected");
        }
        let exe = {
            let _g = PlainGroup::enter();
            // 링크의 글이 아니라 커널이 가리키는 파일 자체를 견준다.
            std::fs::metadata(format!("/proc/{}/exe", cred.pid())).map_err(|_| "peer program is hidden")?
        };
        if (exe.dev(), exe.ino()) != (want.dev(), want.ino()) {
            return Err("not the installed agent");
        }
        // 읽는 동안 상대가 끝나고 번호가 다시 쓰였으면 다른 프로세스를 본 것이다. 6.5보다 낮은 커널에는
        // 이 확인이 없지만, 그때도 메시지마다 보낸 쪽의 번호를 본다.
        if let Ok(fd) = getsockopt(s, sockopt::PeerPidfd) {
            let mut p = [PollFd::new(fd.as_fd(), PollFlags::POLLIN)];
            if poll(&mut p, PollTimeout::ZERO) != Ok(0) {
                return Err("peer has exited");
            }
        }
        Ok(cred.pid())
    }
}

fn nonce() -> io::Result<u64> {
    let mut b = [0u8; 8];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

struct Peer {
    stream: UnixStream,
    buf: FrameBuf,
    pid: i32,
    nonce: u64,
}

impl Peer {
    /// 한 조각을 읽는다. 확인한 프로세스가 직접 쓴 것만 받는다. 소켓을 물려받은 다른 프로세스가
    /// 쓴 것은 커널이 붙인 번호가 다르다.
    fn read(&mut self) -> io::Result<usize> {
        let mut chunk = [0u8; 16 << 10];
        let mut iov = [IoSliceMut::new(&mut chunk)];
        let mut space = nix::cmsg_space!(UnixCredentials);
        let r = recvmsg::<()>(
            self.stream.as_raw_fd(),
            &mut iov,
            Some(&mut space),
            MsgFlags::MSG_DONTWAIT | MsgFlags::MSG_CMSG_CLOEXEC,
        )?;
        let n = r.bytes;
        let sender = r.cmsgs()?.find_map(|c| match c {
            ControlMessageOwned::ScmCredentials(c) => Some(c.pid()),
            _ => None,
        });
        if n > 0 && sender != Some(self.pid) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        self.buf.push(&chunk[..n]);
        Ok(n)
    }
}

pub struct Server {
    listener: UnixListener,
    trust: Trust,
    client: Option<Peer>,
    hw: Hardware,
    engine: Engine,
    watch: Option<Inotify>,
    next: u32,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server").finish_non_exhaustive()
    }
}

impl Server {
    pub fn new(listener: UnixListener, trust: Trust) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        let virt = virtual_device().ok();
        let watch = Inotify::init(InitFlags::IN_NONBLOCK | InitFlags::IN_CLOEXEC).ok().filter(|i| {
            // 권한은 노드가 생긴 뒤에 붙는다. 속성 변화도 본다.
            let f = AddWatchFlags::IN_CREATE | AddWatchFlags::IN_ATTRIB | AddWatchFlags::IN_DELETE;
            i.add_watch("/dev/input", f).is_ok()
        });
        let engine = Engine::new(virt.is_some());
        let mut s = Self {
            listener,
            trust,
            client: None,
            hw: Hardware { devs: BTreeMap::new(), virt },
            engine,
            watch,
            next: 1,
        };
        s.scan();
        Ok(s)
    }

    fn scan(&mut self) {
        let known: Vec<PathBuf> = self.hw.devs.values().map(|d| d.0.clone()).collect();
        for (path, d) in evdev::enumerate() {
            if known.contains(&path) {
                continue;
            }
            let Some(info) = classify(&d) else { continue };
            if d.set_nonblocking(true).is_err() {
                continue;
            }
            let id = self.next;
            self.next += 1;
            self.hw.devs.insert(id, (path, d));
            self.engine.add(id, &info, &mut self.hw);
        }
    }

    fn drop_client(&mut self) {
        if self.client.take().is_some() {
            self.engine.disconnected(&mut self.hw);
        }
    }

    /// 한 번 기다리고 온 것을 처리한다.
    pub fn step(&mut self, max_wait: Option<Duration>) -> io::Result<()> {
        // 에이전트가 없으면 장치를 읽지 않는다. 열어 두기만 하고 깨어나지 않는다.
        let active = self.client.is_some();
        let ids: Vec<u32> = if active { self.hw.devs.keys().copied().collect() } else { Vec::new() };
        let ready: Vec<bool> = {
            let mut fds = vec![PollFd::new(self.listener.as_fd(), PollFlags::POLLIN)];
            let none = PollFlags::empty();
            let client = self.client.as_ref().map_or(self.listener.as_fd(), |c| c.stream.as_fd());
            fds.push(PollFd::new(client, if active { PollFlags::POLLIN } else { none }));
            let watch = self.watch.as_ref().map_or(self.listener.as_fd(), |w| w.as_fd());
            fds.push(PollFd::new(watch, if self.watch.is_some() { PollFlags::POLLIN } else { none }));
            fds.extend(ids.iter().map(|i| PollFd::new(self.hw.devs[i].1.as_fd(), PollFlags::POLLIN)));
            let deadline =
                self.engine.deadline().map(|t| Duration::from_micros(t.saturating_sub(monotonic_us()) + 999));
            let wait = [deadline, max_wait].into_iter().flatten().min();
            let wait = wait.map_or(PollTimeout::NONE, |d| PollTimeout::try_from(d).unwrap_or(PollTimeout::MAX));
            match poll(&mut fds, wait) {
                Ok(_) | Err(nix::errno::Errno::EINTR) => {}
                Err(e) => return Err(e.into()),
            }
            fds.iter().map(|f| f.any().unwrap_or(false)).collect()
        };
        let _guard = Guard::arm();
        for (id, _) in ids.iter().zip(&ready[3..]).filter(|x| *x.1) {
            self.read_device(*id);
        }
        if ready[2] {
            if let Some(w) = &self.watch {
                while w.read_events().is_ok_and(|e| !e.is_empty()) {}
            }
            self.scan();
        }
        if active && ready[1] {
            self.read_client();
        }
        if ready[0] {
            self.accept();
        }
        self.engine.tick(monotonic_us(), &mut self.hw);
        self.flush();
        Ok(())
    }

    fn accept(&mut self) {
        let Ok((mut s, _)) = self.listener.accept() else { return };
        // 보내기가 막히면 상대가 멈춘 것이다. 기다리지 않고 끊는다.
        if s.set_nonblocking(true).is_err() {
            return;
        }
        // 이미 연결한 에이전트가 있으면 누구도 밀어낼 수 없다. 에이전트가 끝나면 소켓이 닫혀
        // 위의 `read_client`가 먼저 자리를 비운다.
        let ok = if self.client.is_some() { Err("busy") } else { self.trust.check(&s) };
        let ready = ok.and_then(|pid| {
            setsockopt(&s, sockopt::PassCred, &true).map_err(|_| "credentials")?;
            Ok((pid, nonce().map_err(|_| "random")?))
        });
        match ready {
            Ok((pid, nonce)) => {
                if write_frame(&mut s, &FromDaemon::Challenge { nonce }).is_err() {
                    return;
                }
                // 연결이 없는 동안 쌓인 이벤트는 낡았다. 버린다.
                for (_, d) in self.hw.devs.values_mut() {
                    while d.fetch_events().is_ok_and(|e| e.count() > 0) {}
                }
                self.client = Some(Peer { stream: s, buf: FrameBuf::default(), pid, nonce });
            }
            Err(reason) => {
                eprintln!("x-inputd: 연결을 거절했다: {reason}");
                let _ = write_frame(&mut s, &FromDaemon::Refused { reason: reason.into() });
            }
        }
    }

    fn read_client(&mut self) {
        let mut open = true;
        while let Some(c) = &mut self.client {
            match c.read() {
                Ok(0) => open = false,
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(_) => open = false,
            }
            break;
        }
        while open && let Some(c) = &mut self.client {
            match c.buf.take() {
                // 확인한 뒤에 준 값을 모르면, 확인받기 전에 써 둔 메시지다.
                Ok(Some(ToDaemon::Hello { nonce, .. })) if nonce != c.nonce => open = false,
                Ok(Some(m)) => open = self.engine.message(m, monotonic_us(), &mut self.hw).is_ok(),
                Ok(None) => break,
                Err(_) => open = false,
            }
        }
        if !open {
            // 끊는 이유(판 번호)를 상대가 볼 수 있게 먼저 보낸다.
            self.flush();
            self.drop_client();
        }
    }

    fn read_device(&mut self, id: u32) {
        let Some((_, d)) = self.hw.devs.get_mut(&id) else { return };
        let events: std::io::Result<Vec<InputEvent>> = d.fetch_events().map(Iterator::collect);
        let events = match events {
            Ok(e) => e,
            Err(e) if e.kind() == ErrorKind::WouldBlock => return,
            Err(_) => {
                self.engine.remove(id, &mut self.hw);
                self.hw.devs.remove(&id);
                return;
            }
        };
        let mut frame = Vec::with_capacity(8);
        for e in events {
            if e.event_type() == EventType::SYNCHRONIZATION {
                debug_assert_eq!(e.event_type().0, EV_SYN);
                let t0 = Instant::now();
                self.engine.frame(id, &frame, monotonic_us(), &mut self.hw);
                self.engine.record(t0.elapsed().as_nanos() as u64);
                frame.clear();
            } else {
                frame.push(ev(e.event_type().0, e.code(), e.value()));
            }
        }
    }

    fn flush(&mut self) {
        let out = self.engine.take_out();
        let Some(c) = &mut self.client else { return };
        if out.iter().any(|m| write_frame(&mut c.stream, m).is_err()) {
            self.drop_client();
        }
    }
}

pub fn main() -> io::Result<()> {
    let mut s = Server::new(listener()?, Trust::installed()?)?;
    loop {
        s.step(None)?;
    }
}
