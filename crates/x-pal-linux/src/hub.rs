//! Linux 입력 허브: 단축키는 X11 그랩이나 포털이, 마우스 변환은 `x-inputd`가 한다 (ADR-007).
//!
//! 판정기([`HookCore`])는 스레드 하나가 소유하고, 그 스레드가 X 연결·데몬 소켓·명령을 함께 기다린다.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use parking_lot::Mutex;
use x_ipc::inputd::{ALIVE_US, Synth, ToDaemon};
use x_pal::input::*;
use x_pal::*;

use crate::bus::Buses;
use crate::inputd::{Client, missing};
use crate::portal::Shortcuts;
use crate::util::Roots;
use crate::x11::X11;
use crate::x11::input::Engine;

/// 합성 스크롤의 한 줄 (점). 입력 모듈의 부드러운 스크롤이 쓰는 단위다.
const LINE: f64 = 40.0;

const RETRY_US: u64 = 5_000_000;

enum Cmd {
    Refresh,
    /// 포털 단축키: (슬롯, 눌림)
    Shortcut(u32, bool),
    /// 포털 단축키를 묶은 결과.
    Bound(Option<Shortcuts>),
    Stop,
}

struct Wake(OwnedFd);

impl Wake {
    fn new() -> PalResult<Self> {
        // SAFETY: 새 파일을 만들고 성공했을 때만 소유한다.
        unsafe {
            let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            if fd < 0 {
                return Err(crate::util::io_err(std::io::Error::last_os_error()));
            }
            Ok(Self(OwnedFd::from_raw_fd(fd)))
        }
    }
    fn ring(&self) {
        let one = 1u64;
        // SAFETY: 8바이트를 쓴다. 이미 차 있으면 어차피 깨어난다.
        unsafe { libc::write(self.0.as_raw_fd(), (&raw const one).cast(), 8) };
    }
    fn clear(&self) {
        let mut n = 0u64;
        // SAFETY: 8바이트 버퍼에 8바이트를 읽는다. 비차단이다.
        unsafe { libc::read(self.0.as_raw_fd(), (&raw mut n).cast(), 8) };
    }
}

struct Running {
    tx: mpsc::Sender<Cmd>,
    wake: Arc<Wake>,
    thread: Option<std::thread::JoinHandle<()>>,
    dead: Arc<AtomicBool>,
}

pub struct LinuxInput {
    x11: Option<Arc<X11>>,
    buses: Buses,
    daemon: Arc<Client>,
    running: Mutex<Option<Running>>,
    /// 버튼 한 칸을 채우지 못한 스크롤 거리.
    rest: Mutex<(f64, f64)>,
    combo: Mutex<EmergencyCombo>,
}

impl std::fmt::Debug for LinuxInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinuxInput").finish_non_exhaustive()
    }
}

struct Loop {
    core: HookCore,
    engine: Option<Engine>,
    daemon: Arc<Client>,
    rx: mpsc::Receiver<Cmd>,
    tx: mpsc::Sender<Cmd>,
    wake: Arc<Wake>,
    buses: Option<Buses>,
    /// 포털에 묶은 조합. 바뀔 때만 다시 묶는다.
    chords: Vec<(u32, Chord)>,
    portal: Option<Shortcuts>,
    binding: bool,
    /// 데몬에 마지막으로 연결해 본 시각.
    tried_at: u64,
    /// 끊긴 연결을 다시 시도할 시각. 한 번만 스스로 시도한다.
    retry_at: Option<u64>,
    lost: bool,
}

impl Loop {
    fn run(mut self) -> PalResult<()> {
        self.core.prepare();
        self.refresh()?;
        if let Some(e) = &mut self.engine {
            // 잡는 동안 온 것은 이미 연결 안에 있어 `poll`이 알려 주지 않는다.
            e.pump(&mut self.core)?;
        }
        loop {
            let shared = self.core.shared().clone();
            let oldest = shared.oldest_pending_us.load(Ordering::Acquire);
            // 비상 해제는 이 스레드 안에서 켜진다. 데몬에도 바로 알린다.
            self.daemon.sync(&shared);
            let healthy = oldest == 0 || monotonic_us().saturating_sub(oldest) <= STALL_US;
            let next = [self.daemon.beat(healthy), self.engine.as_ref().and_then(Engine::deadline), self.retry_at];
            let wait = next
                .into_iter()
                .flatten()
                .min()
                .map_or(-1, |t| (t.saturating_sub(monotonic_us()) / 1000 + 1).min(60_000) as i32);
            let mut fds = vec![self.wake.0.as_raw_fd()];
            fds.extend(self.engine.as_ref().map(Engine::fd));
            let daemon = self.daemon.fd();
            fds.extend(daemon);
            let mut p: Vec<libc::pollfd> =
                fds.iter().map(|fd| libc::pollfd { fd: *fd, events: libc::POLLIN, revents: 0 }).collect();
            // SAFETY: 살아 있는 파일들의 배열과 그 길이를 넘긴다.
            unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, wait) };
            self.wake.clear();
            while let Ok(c) = self.rx.try_recv() {
                match c {
                    Cmd::Stop => return Ok(()),
                    Cmd::Refresh => self.refresh()?,
                    Cmd::Shortcut(slot, down) => self.shortcut(slot, down),
                    Cmd::Bound(s) => {
                        self.binding = false;
                        self.portal = s;
                        self.bind();
                    }
                }
            }
            if self.retry_at.is_some_and(|t| monotonic_us() >= t) {
                self.retry_at = None;
                self.tried_at = 0;
                self.refresh()?;
            }
            if let Some(e) = &mut self.engine {
                e.pump(&mut self.core)?;
            }
            if daemon.is_some() && !self.daemon.pump(&mut self.core) {
                tracing::warn!("x-inputd 연결이 끊겼다. 마우스 변환을 멈춘다");
                // 서비스 관리자가 다시 띄운다. 끊김은 훅이 끊긴 것으로 센다 (FR-INP-063).
                self.lost = true;
                self.retry_at = Some(monotonic_us() + ALIVE_US);
            }
        }
    }

    fn refresh(&mut self) -> PalResult<()> {
        let s = self.core.shared().clone();
        let now = monotonic_us();
        let wanted = {
            let t = s.table.load();
            t.input.is_some() || !t.mouse_hotkeys.is_empty()
        };
        // 데몬이 나중에 설치되거나 다시 떴을 수 있다. 자주 시도하지 않는다.
        if wanted && !self.daemon.connected() && (self.tried_at == 0 || now > self.tried_at + RETRY_US) {
            self.tried_at = now;
            let _ = self.daemon.connect(self.core.combo());
        }
        if self.daemon.connected() {
            self.retry_at = None;
            if std::mem::take(&mut self.lost) {
                self.core.on_reinstalled(now);
            }
        }
        self.daemon.sync(&s);
        if let Some(e) = &mut self.engine {
            e.refresh(&self.core)?;
        }
        self.bind();
        Ok(())
    }

    fn shortcut(&mut self, slot: u32, down: bool) {
        let s = self.core.shared().clone();
        let t = s.table.load();
        let app = (s.context.load(Ordering::Acquire) & 0xFFFF_FFFF) as u32;
        // 포털은 키를 앱에 되돌려 줄 수 없다. 앱이 직접 받기로 한 조합이면 X만 무시한다.
        let skip = t.hotkeys_paused || t.passthrough.contains(&(app, None)) || s.bypass.load(Ordering::Acquire);
        if !(skip && down) {
            let m = if down { HookMsg::Hotkey { slot, repeat: false } } else { HookMsg::HotkeyReleased { slot } };
            self.core.deliver(m, monotonic_us());
        }
    }

    /// 단축키 목록이 바뀌었으면 포털에 다시 묶는다. 동의 창을 기다리므로 따로 돈다.
    fn bind(&mut self) {
        let Some(buses) = self.buses.clone() else { return };
        let mut want: Vec<(u32, Chord)> =
            self.core.shared().table.load().hotkeys.iter().map(|(c, s)| (*s, *c)).collect();
        want.sort_unstable();
        if self.binding || want == self.chords {
            return;
        }
        self.chords = want.clone();
        self.portal = None;
        if want.is_empty() {
            return;
        }
        self.binding = true;
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let _ = std::thread::Builder::new().name("x-portal-bind".into()).spawn(move || {
            let (tx2, wake2) = (tx.clone(), wake.clone());
            let r = Shortcuts::bind(&buses, &want, move |slot, down| {
                let _ = tx2.send(Cmd::Shortcut(slot, down));
                wake2.ring();
            });
            if let Err(e) = &r {
                tracing::warn!(error = %e, "포털 단축키를 묶지 못했다");
            }
            let _ = tx.send(Cmd::Bound(r.ok()));
            wake.ring();
        });
    }
}

impl LinuxInput {
    pub fn new(x11: Option<Arc<X11>>, buses: Buses, roots: &Roots) -> Self {
        Self {
            x11,
            buses,
            daemon: Arc::new(Client::new(roots.runtime.clone())),
            running: Mutex::new(None),
            rest: Mutex::default(),
            combo: Mutex::default(),
        }
    }

    fn send(&self, c: Cmd) {
        if let Some(r) = &*self.running.lock() {
            let _ = r.tx.send(c);
            r.wake.ring();
        }
    }

    fn portal(&self) -> bool {
        self.x11.is_none() && Shortcuts::available(&self.buses)
    }
}

/// X의 버튼 번호 (0 왼쪽, 1 오른쪽, 2 가운데, 3 뒤로 …) → X11 버튼.
fn x_button(b: u8) -> u8 {
    match b {
        0 => 1,
        1 => 3,
        2 => 2,
        n => n + 5,
    }
}

impl InputHub for LinuxInput {
    fn capabilities(&self) -> Capability {
        if self.x11.is_some() || self.daemon.installed() || self.portal() { Capability::available() } else { missing() }
    }

    fn install(&self, core: HookCore) -> PalResult<()> {
        self.uninstall();
        *self.combo.lock() = core.combo();
        let engine = self.x11.as_ref().map(Engine::new).transpose()?;
        let wake = Arc::new(Wake::new()?);
        let (tx, rx) = mpsc::channel();
        let dead = Arc::new(AtomicBool::new(false));
        let l = Loop {
            core,
            engine,
            daemon: self.daemon.clone(),
            rx,
            tx: tx.clone(),
            wake: wake.clone(),
            buses: self.portal().then(|| self.buses.clone()),
            chords: Vec::new(),
            portal: None,
            binding: false,
            tried_at: 0,
            retry_at: None,
            lost: false,
        };
        let dead2 = dead.clone();
        let thread = std::thread::Builder::new()
            .name("x-input".into())
            .spawn(move || {
                if let Err(e) = l.run() {
                    tracing::error!(error = %e, "입력 스레드가 멈췄다");
                }
                dead2.store(true, Ordering::Release);
            })
            .map_err(crate::util::io_err)?;
        *self.running.lock() = Some(Running { tx, wake, thread: Some(thread), dead });
        Ok(())
    }

    fn uninstall(&self) {
        let r = self.running.lock().take();
        if let Some(mut r) = r {
            let _ = r.tx.send(Cmd::Stop);
            r.wake.ring();
            if let Some(t) = r.thread.take() {
                let _ = t.join();
            }
        }
        // 연결을 닫으면 데몬이 바로 장치를 놓는다 (FR-INP-076).
        self.daemon.disconnect();
    }

    fn installed(&self) -> bool {
        self.running.lock().is_some()
    }

    fn alive(&self) -> bool {
        self.running.lock().as_ref().is_some_and(|r| !r.dead.load(Ordering::Acquire))
    }

    fn refresh(&self) {
        self.send(Cmd::Refresh);
    }

    fn transform_capabilities(&self) -> Capability {
        match self.daemon.connect(*self.combo.lock()) {
            Ok(()) => {
                self.send(Cmd::Refresh);
                Capability::available()
            }
            Err(PalError::Blocked { reason, remedy }) => Capability::Blocked { reason, remedy },
            Err(_) => missing(),
        }
    }

    fn synthesize_scroll(&self, dx: f64, dy: f64) -> PalResult<()> {
        self.synthesize_scroll_with(dx, dy, Mods::NONE)
    }

    fn synthesize_scroll_with(&self, dx: f64, dy: f64, _mods: Mods) -> PalResult<()> {
        let hi_res = self.daemon.connected();
        // 데몬은 1/120 줄, X11은 버튼 한 번이 한 줄이다. 남은 거리는 다음에 더한다.
        let unit = if hi_res { LINE / 120.0 } else { LINE };
        let (x, y) = {
            let mut r = self.rest.lock();
            let step = |rest: &mut f64, d: f64| {
                *rest += d;
                let n = (*rest / unit).trunc();
                *rest -= n * unit;
                n as i32
            };
            (step(&mut r.0, dx), step(&mut r.1, dy))
        };
        if (x, y) == (0, 0) {
            return Ok(());
        }
        if hi_res {
            return self.daemon.send(&ToDaemon::Synth(vec![Synth::Wheel { x: -x, y }]));
        }
        let Some(c) = &self.x11 else { return missing().require() };
        // 버튼 4 위, 5 아래, 6 왼쪽, 7 오른쪽. 위와 왼쪽이 양수다.
        for (n, plus, minus) in [(y, 4, 5), (x, 6, 7)] {
            for _ in 0..n.unsigned_abs().min(20) {
                c.fake_button(if n > 0 { plus } else { minus })?;
            }
        }
        Ok(())
    }

    fn synthesize_chord(&self, chord: Chord, down: bool) -> PalResult<()> {
        if let Some(x) = &self.x11 {
            return x.fake_chord(chord, down);
        }
        let mods = [
            (Mods::CTRL, Key::LeftCtrl),
            (Mods::ALT, Key::LeftAlt),
            (Mods::SHIFT, Key::LeftShift),
            (Mods::CMD, Key::LeftCmd),
        ];
        let mut keys: Vec<Key> = mods.iter().filter(|(m, _)| chord.mods.contains(*m)).map(|(_, k)| *k).collect();
        keys.push(chord.key);
        if !down {
            keys.reverse();
        }
        let s =
            keys.into_iter().filter_map(x_ipc::inputd::key_to_evdev).map(|code| Synth::Key { code, down }).collect();
        self.daemon.send(&ToDaemon::Synth(s))
    }

    fn synthesize_click(&self, button: u8) -> PalResult<()> {
        if self.daemon.connected() {
            return self.daemon.send(&ToDaemon::Synth(vec![Synth::Click { button }]));
        }
        match &self.x11 {
            Some(x) => x.fake_button(x_button(button)),
            None => missing().require(),
        }
    }

    fn release_synthesized(&self) {
        if let Some(x) = &self.x11 {
            x.release_all();
        }
        if self.daemon.connected() {
            let _ = self.daemon.send(&ToDaemon::ReleaseSynth);
        }
    }

    fn window_under_pointer(&self) -> Option<u64> {
        self.x11.as_ref()?.pointer().ok().map(|p| p.child.into())
    }
}

impl Drop for LinuxInput {
    fn drop(&mut self) {
        self.uninstall();
    }
}
