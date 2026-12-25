//! 입력 허브: 전용 스레드의 `WH_KEYBOARD_LL`·`WH_MOUSE_LL` 훅 (07 §6.1, specs/07 §8.5–8.7).
//!
//! 저수준 훅은 이벤트를 고칠 수 없다. 바꿔 통과시키는 판정은 원래 이벤트를 막고 표식을 붙여 다시 주입한다.
//! 콜백 안에서 `SendInput`을 부르면 같은 스레드의 훅이 겹쳐 불리므로, 콜백은 자기 스레드 큐에 메시지만 넣고
//! 주입은 메시지 순환이 한다. 콜백에는 할당·락·I/O가 없다.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, DESKTOP_READOBJECTS, OpenInputDesktop};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use x_pal::drag::{PointerEvent, PointerPhase};
use x_pal::input::{
    Chord, Decision, EventMeta, EventOrigin, HookCore, HookShared, InputHub, Key, Mods, RawEvent, monotonic_us,
};
use x_pal::{Capability, PalError, PalResult, Point};

use super::{displays, hub, os_err, rawinput, windows as win};
use crate::hook_logic::*;
use crate::keymap::{self, VK_DUMMY};

/// X가 합성한 이벤트에 붙이는 표식 (`dwExtraInfo`, FR-INP-067). "XAGT".
pub const SYNTH_MARKER: usize = 0x5841_4754;
/// 터치·펜이 만든 마우스 이벤트의 표식.
const TOUCH_MASK: usize = 0xFFFF_FF00;
const TOUCH_SIGNATURE: usize = 0xFF51_5700;

/// 훅 스레드에 보내는 일.
const MSG_DUMMY: u32 = WM_APP + 1;
const MSG_WHEEL: u32 = WM_APP + 2;
const MSG_BUTTON: u32 = WM_APP + 3;
const MSG_REINSTALL: u32 = WM_APP + 4;
/// `MSG_WHEEL`의 LPARAM: 값이 점 단위다. 아래 8비트는 뺄 수식키.
const WHEEL_POINTS: isize = 1 << 8;

/// 훅이 마지막으로 이벤트를 본 시각 (`GetTickCount`).
#[derive(Default)]
struct Seen {
    keyboard: AtomicU32,
    mouse: AtomicU32,
}

struct HookState {
    core: HookCore,
    shared: Arc<HookShared>,
    seen: Arc<Seen>,
    repeats: Repeats,
    altgr: AltGr,
    /// 물리적으로 눌린 버튼 비트.
    held: u32,
    thread: u32,
}

thread_local! {
    static STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

fn key_down(vk: u16) -> bool {
    // SAFETY: 인자 하나의 조회. 기다리지 않는다.
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

/// 자기 스레드의 큐에 넣는다. 기다리지 않는다.
fn post(thread: u32, msg: u32, w: usize, l: isize) -> bool {
    // SAFETY: 값만 넘긴다. 큐가 가득 차면 실패한다.
    unsafe { PostThreadMessageW(thread, msg, WPARAM(w), LPARAM(l)) }.is_ok()
}

fn pass(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: OS가 넘긴 인자를 그대로 넘긴다.
    unsafe { CallNextHookEx(None, code, w, l) }
}

/// 상태를 빌려 판정한다. 겹쳐 불렸으면(있어서는 안 된다) 통과시킨다. 패닉은 경계를 넘지 않는다.
fn judge(f: impl FnOnce(&mut HookState) -> Decision) -> Decision {
    let run = std::panic::AssertUnwindSafe(|| {
        STATE.with(|s| match s.try_borrow_mut() {
            Ok(mut s) => s.as_mut().map_or(Decision::Pass, |s| {
                let start = Instant::now();
                let d = f(s);
                s.shared.record_callback(start.elapsed().as_nanos() as u64);
                d
            }),
            Err(_) => Decision::Pass,
        })
    });
    std::panic::catch_unwind(run).unwrap_or(Decision::Pass)
}

unsafe extern "system" fn on_key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 {
        return pass(code, w, l);
    }
    // SAFETY: HC_ACTION이면 l은 콜백 동안 유효한 KBDLLHOOKSTRUCT다.
    let e = unsafe { *(l.0 as *const KBDLLHOOKSTRUCT) };
    if judge(|s| key_event(s, &e)) == Decision::Block { LRESULT(1) } else { pass(code, w, l) }
}

fn key_event(s: &mut HookState, e: &KBDLLHOOKSTRUCT) -> Decision {
    // SAFETY: 인자 없는 조회.
    s.seen.keyboard.store(unsafe { GetTickCount() }, Ordering::Relaxed);
    if e.dwExtraInfo == SYNTH_MARKER {
        return Decision::Pass;
    }
    let down = !e.flags.contains(LLKHF_UP);
    if s.altgr.observe(e.vkCode, e.scanCode, down) {
        return Decision::Pass;
    }
    let repeat = if down {
        s.repeats.press(e.vkCode, e.time)
    } else {
        s.repeats.release(e.vkCode);
        false
    };
    let Some(key) = keymap::key_from_event(e.vkCode, e.scanCode, e.flags.contains(LLKHF_EXTENDED)) else {
        return Decision::Pass;
    };
    let mut m = mods(key_down);
    if key.is_modifier() {
        let other = keymap::MOD_VKS
            .iter()
            .any(|(_, a, b)| (*a as u32 == e.vkCode && key_down(*b)) || (*b as u32 == e.vkCode && key_down(*a)));
        m = apply_modifier(m, e.vkCode, down, other);
    }
    let m = s.altgr.strip(m);
    let ev = match (key.is_modifier(), down) {
        (true, _) => RawEvent::Modifier { key, down, mods: m },
        (false, true) => RawEvent::KeyDown { key, mods: m, repeat },
        (false, false) => RawEvent::KeyUp { key, mods: m },
    };
    let injected = e.flags.contains(LLKHF_INJECTED);
    let origin = if injected { EventOrigin::Foreign } else { EventOrigin::Hardware };
    let d = s.core.on_event_with(&ev, &EventMeta { origin, mods: m, ..Default::default() }, monotonic_us());
    // 키를 막으면 앱과 셸에는 Win이나 Alt만 눌렀다 뗀 것으로 보여 메뉴가 열린다.
    if d == Decision::Block && down && !repeat && opens_menu(m) {
        post(s.thread, MSG_DUMMY, 0, 0);
    }
    d
}

unsafe extern "system" fn on_mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 {
        return pass(code, w, l);
    }
    // SAFETY: HC_ACTION이면 l은 콜백 동안 유효한 MSLLHOOKSTRUCT다.
    let e = unsafe { *(l.0 as *const MSLLHOOKSTRUCT) };
    if judge(|s| mouse_event(s, w.0 as u32, &e)) == Decision::Block { LRESULT(1) } else { pass(code, w, l) }
}

/// 버튼 메시지 → (번호, 눌림). 번호는 0 왼쪽, 1 오른쪽, 2 가운데, 3 뒤로, 4 앞으로.
fn button_of(msg: u32, data: u32) -> Option<(u8, bool)> {
    let x = if (data >> 16) as u16 == XBUTTON2 { 4 } else { 3 };
    Some(match msg {
        WM_LBUTTONDOWN => (0, true),
        WM_LBUTTONUP => (0, false),
        WM_RBUTTONDOWN => (1, true),
        WM_RBUTTONUP => (1, false),
        WM_MBUTTONDOWN => (2, true),
        WM_MBUTTONUP => (2, false),
        WM_XBUTTONDOWN => (x, true),
        WM_XBUTTONUP => (x, false),
        _ => return None,
    })
}

fn mouse_event(s: &mut HookState, msg: u32, e: &MSLLHOOKSTRUCT) -> Decision {
    // SAFETY: 인자 없는 조회.
    s.seen.mouse.store(unsafe { GetTickCount() }, Ordering::Relaxed);
    if e.dwExtraInfo == SYNTH_MARKER {
        return Decision::Pass;
    }
    let now = monotonic_us();
    let button = button_of(msg, e.mouseData);
    if let Some((b, down)) = button {
        s.held = if down { s.held | 1 << b } else { s.held & !(1 << b) };
    }
    // 이동은 초당 수백 번 온다. 끌기나 디스플레이 조건이 없으면 좌표도 바꾸지 않는다.
    let moving = msg == WM_MOUSEMOVE;
    if moving && s.held == 0 && !s.shared.track_display.load(Ordering::Relaxed) {
        return Decision::Pass;
    }
    let injected = e.flags & LLMHF_INJECTED != 0;
    let touch = e.dwExtraInfo & TOUCH_MASK == TOUCH_SIGNATURE;
    let origin = if injected || touch { EventOrigin::Foreign } else { EventOrigin::Hardware };
    let at = displays::map().point_to_logical(Point { x: e.pt.x, y: e.pt.y });
    let m = s.altgr.strip(mods(key_down));
    let (device, class) = rawinput::last_device().get();
    let meta = EventMeta { origin, mods: m, device, x: at.x as f32, y: at.y as f32 };

    let phase = match button {
        Some((b @ 0..=1, down)) => Some((if down { PointerPhase::Down } else { PointerPhase::Up }, b)),
        None if moving && s.held & 0b11 != 0 => Some((PointerPhase::Drag, (s.held & 1 == 0) as u8)),
        _ => None,
    };
    if let Some((phase, button)) = phase
        && s.core.on_pointer(&PointerEvent { phase, button, at, mods: m }, false, now) == Decision::Block
    {
        return Decision::Block;
    }

    let ev = match (button, msg) {
        (Some((button, down)), _) => RawEvent::MouseButton { button, down },
        (_, WM_MOUSEWHEEL | WM_MOUSEHWHEEL) => {
            scroll_event((e.mouseData >> 16) as u16 as i16 as i32, msg == WM_MOUSEHWHEEL, class)
        }
        _ if moving && s.held >> 2 != 0 => {
            RawEvent::ExtraButtonDrag { button: (s.held & !0b11).trailing_zeros() as u8 }
        }
        _ if moving => RawEvent::MouseMove,
        _ => return Decision::Pass,
    };
    let d = s.core.on_event_with(&ev, &meta, now);
    replace(s.thread, &ev, d)
}

/// 고친 이벤트를 다시 넣는다. 큐에 넣지 못하면 원래 이벤트를 통과시킨다.
fn replace(thread: u32, ev: &RawEvent, d: Decision) -> Decision {
    let wheel = |dx: f32, dy: f32, clear: Mods| {
        let points = if matches!(ev, RawEvent::Scroll { continuous: true, .. }) { WHEEL_POINTS } else { 0 };
        post(thread, MSG_WHEEL, (dx.to_bits() as usize) << 32 | dy.to_bits() as usize, points | clear.0 as isize)
    };
    let queued = match (d, ev) {
        (Decision::ReplaceScroll { dx, dy }, _) => wheel(dx, dy, Mods::NONE),
        (Decision::RewriteScroll { dx, dy, clear }, _) => wheel(dx, dy, clear),
        (Decision::ReplaceButton { button }, RawEvent::MouseButton { down, .. }) => {
            post(thread, MSG_BUTTON, button as usize, *down as isize)
        }
        // 끄는 동안의 이동 이벤트에는 버튼 번호가 없다. 그대로 두면 된다.
        (Decision::ReplaceButton { .. }, _) => return Decision::Pass,
        _ => return d,
    };
    if queued { Decision::Block } else { Decision::Pass }
}

// ───────────────────────────── 합성 ─────────────────────────────

fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: SYNTH_MARKER },
        },
    }
}

/// 가상 키 하나. 수식키를 떼고 다시 누를 때 쓴다.
fn vk_input(vk: u16, down: bool) -> INPUT {
    // SAFETY: 값 인자뿐인 조회.
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC_EX) };
    let mut f = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    if scan & 0xFF00 == 0xE000 {
        f |= KEYEVENTF_EXTENDEDKEY;
    }
    key_input(vk, scan as u8 as u16, f)
}

/// 물리 키 하나. 지금 자판 배열에서 그 자리의 가상 키를 함께 넣는다.
fn physical_input(key: Key, down: bool) -> Option<INPUT> {
    let (scan, ext, fallback) = keymap::codes(key)?;
    let full = if ext { keymap::EXT | scan } else { scan };
    // SAFETY: 값 인자뿐인 조회.
    let vk = match unsafe { MapVirtualKeyW(full as u32, MAPVK_VSC_TO_VK_EX) } {
        0 => fallback,
        v => v as u16,
    };
    let mut f = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    if ext {
        f |= KEYEVENTF_EXTENDEDKEY;
    }
    Some(key_input(vk, scan, f))
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS, data: i32, dx: i32, dy: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: SYNTH_MARKER },
        },
    }
}

fn button_input(button: u8, down: bool) -> Option<INPUT> {
    let (d, u, data) = match button {
        0 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        1 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        2 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        3 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON1),
        4 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON2),
        // Windows에는 버튼이 다섯 개뿐이다.
        _ => return None,
    };
    Some(mouse_input(if down { d } else { u }, data as i32, 0, 0))
}

fn send(inputs: &[INPUT]) -> PalResult<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    // SAFETY: 살아 있는 배열과 원소 크기.
    let n = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if n as usize == inputs.len() { Ok(()) } else { Err(os_err("SendInput")(windows::core::Error::from_thread())) }
}

/// 아무 뜻이 없는 키를 뗀다. 메뉴가 열리는 것을 막고 "마지막 입력"을 만든다.
pub fn send_dummy_key() {
    let _ = send(&[key_input(VK_DUMMY, 0, KEYEVENTF_KEYUP)]);
}

fn wheel_inputs(x: i32, y: i32) -> Vec<INPUT> {
    let mut v = Vec::with_capacity(2);
    if y != 0 {
        v.push(mouse_input(MOUSEEVENTF_WHEEL, y, 0, 0));
    }
    if x != 0 {
        v.push(mouse_input(MOUSEEVENTF_HWHEEL, x, 0, 0));
    }
    v
}

/// 눌린 수식키를 잠시 떼고 `body`를 보낸 뒤 다시 누른다. 한 번의 호출이라 사이에 다른 입력이 끼지 않는다.
fn lifted(clear: Mods, body: Vec<INPUT>) -> Vec<INPUT> {
    let keys = keys_to_lift(clear, key_down);
    if body.is_empty() || keys.is_empty() {
        return body;
    }
    let mut v = Vec::with_capacity(body.len() + keys.len() * 2 + 1);
    if opens_menu(clear) {
        v.push(key_input(VK_DUMMY, 0, KEYEVENTF_KEYUP));
    }
    v.extend(keys.iter().map(|k| vk_input(*k, false)));
    v.extend(body);
    v.extend(keys.iter().map(|k| vk_input(*k, true)));
    v
}

/// 누르고 있는 단축키의 수식키를 떼고 `body`를 보낸다.
fn send_clean(body: impl IntoIterator<Item = INPUT>) -> PalResult<()> {
    if !win::foreground_controllable() {
        return Err(win::elevated_error());
    }
    let all = Mods::CMD | Mods::CTRL | Mods::ALT | Mods::SHIFT;
    let mut v: Vec<INPUT> = Vec::new();
    if opens_menu(mods(key_down)) {
        v.push(key_input(VK_DUMMY, 0, KEYEVENTF_KEYUP));
    }
    // 다시 누르지 않는다. 사용자가 이미 뗐으면 눌린 채로 남기 때문이다.
    v.extend(keys_to_lift(all, key_down).into_iter().map(|k| vk_input(k, false)));
    v.extend(body);
    send(&v)
}

/// Ctrl과 글자 하나. 앱은 자판 배열과 관계없이 가상 키로 알아듣는다.
pub fn ctrl(letter: u8) -> PalResult<()> {
    let (c, k) = (0xA2, letter as u16);
    send_clean([vk_input(c, true), vk_input(k, true), vk_input(k, false), vk_input(c, false)])
}

pub fn tap(key: Key, count: usize) -> PalResult<()> {
    let one = || Some([physical_input(key, true)?, physical_input(key, false)?]);
    if one().is_none() {
        return Err(PalError::NotFound);
    }
    send_clean((0..count).filter_map(|_| one()).flatten())
}

/// 글자를 자판과 무관하게 넣는다. 줄바꿈은 Enter로 보낸다.
pub fn type_text(text: &str) -> PalResult<()> {
    let up = KEYEVENTF_UNICODE | KEYEVENTF_KEYUP;
    let text = text.replace("\r\n", "\n");
    send_clean(text.encode_utf16().flat_map(|u| match u {
        0x0A => [vk_input(0x0D, true), vk_input(0x0D, false)],
        _ => [key_input(0, u, KEYEVENTF_UNICODE), key_input(0, u, up)],
    }))
}

/// 포인터를 1픽셀 움직였다가 되돌린다.
pub fn nudge() -> PalResult<()> {
    send(&[mouse_input(MOUSEEVENTF_MOVE, 0, 1, 0), mouse_input(MOUSEEVENTF_MOVE, 0, -1, 0)])
}

// ───────────────────────────── 훅 스레드 ─────────────────────────────

/// 걸린 훅 둘. 버리면 뗀다.
struct Hooks(HHOOK, HHOOK);

impl Hooks {
    fn set() -> Result<Hooks, String> {
        // SAFETY: 정적 콜백과 우리 모듈의 핸들. 훅은 이 스레드의 메시지 순환에서만 불린다.
        unsafe {
            let m = GetModuleHandleW(None).map_err(|e| e.code().to_string())?;
            let k =
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), Some(m.into()), 0).map_err(|e| e.code().to_string())?;
            match SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), Some(m.into()), 0) {
                Ok(h) => Ok(Hooks(k, h)),
                Err(e) => {
                    let _ = UnhookWindowsHookEx(k);
                    Err(e.code().to_string())
                }
            }
        }
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        // SAFETY: 우리가 건 훅이다. OS가 이미 뗐으면 실패할 뿐이다.
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
            let _ = UnhookWindowsHookEx(self.1);
        }
    }
}

fn hook_thread(core: HookCore, seen: Arc<Seen>, alive: Arc<AtomicBool>, ready: mpsc::Sender<Result<u32, String>>) {
    // SAFETY: 인자 없는 조회와 이 스레드의 우선순위. 콜백이 늦으면 모든 입력이 늦어진다.
    let thread = unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        GetCurrentThreadId()
    };
    core.prepare();
    drop(displays::map());
    let shared = core.shared().clone();
    STATE.set(Some(HookState {
        core,
        shared,
        seen,
        repeats: Repeats::default(),
        altgr: AltGr::default(),
        held: 0,
        thread,
    }));
    let mut hooks = match Hooks::set() {
        Ok(h) => Some(h),
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let mut m = MSG::default();
    // SAFETY: 이 스레드의 큐를 만든다. 만들기 전에 보낸 메시지는 사라진다.
    let _ = unsafe { PeekMessageW(&mut m, None, WM_USER, WM_USER, PM_NOREMOVE) };
    alive.store(true, Ordering::Release);
    let _ = ready.send(Ok(thread));
    let mut carry = WheelCarry::default();
    hub::pump(|m| match m.message {
        MSG_DUMMY => send_dummy_key(),
        MSG_WHEEL => {
            let (dx, dy) = (f32::from_bits((m.wParam.0 >> 32) as u32), f32::from_bits(m.wParam.0 as u32));
            let (x, y) = if m.lParam.0 & WHEEL_POINTS != 0 {
                carry.pixels(dx as f64, dy as f64)
            } else {
                carry.notches(dx as f64, dy as f64)
            };
            let _ = send(&lifted(Mods(m.lParam.0 as u8), wheel_inputs(x, y)));
        }
        MSG_BUTTON => {
            let _ = send(button_input(m.wParam.0 as u8, m.lParam.0 != 0).as_slice());
        }
        MSG_REINSTALL => {
            drop(hooks.take());
            hooks = Hooks::set().inspect_err(|e| tracing::warn!(error = %e, "훅을 다시 걸지 못함")).ok();
            alive.store(hooks.is_some(), Ordering::Release);
            STATE.with(|s| {
                if let Some(s) = s.borrow_mut().as_mut() {
                    s.core.on_reinstalled(monotonic_us());
                }
            });
        }
        _ => {}
    });
    alive.store(false, Ordering::Release);
    drop(hooks);
    STATE.set(None);
}

/// 잠금 화면이나 관리자 권한 창에서는 훅에 입력이 오지 않는 것이 정상이다.
fn reachable() -> bool {
    // SAFETY: 읽기 권한으로 열고 바로 닫는다. 보안 데스크톱이면 열리지 않는다.
    let desktop = unsafe {
        OpenInputDesktop(Default::default(), false, DESKTOP_READOBJECTS).map(|d| {
            let _ = CloseDesktop(d);
        })
    };
    desktop.is_ok() && win::foreground_controllable()
}

fn last_input() -> u32 {
    let mut i = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: 크기를 적은 출력 구조체.
    let _ = unsafe { GetLastInputInfo(&mut i) };
    i.dwTime
}

/// 표식 붙인 이벤트를 넣어 두 훅이 모두 보는지 확인한다. 상태를 바꾸지 않는 이벤트만 쓴다.
fn probe(seen: &Seen) -> bool {
    let before = (seen.keyboard.load(Ordering::Relaxed), seen.mouse.load(Ordering::Relaxed));
    // 시각의 해상도(최대 16 ms)보다 뒤에 넣어야 값이 달라진다.
    std::thread::sleep(Duration::from_millis(20));
    if send(&[key_input(VK_DUMMY, 0, KEYEVENTF_KEYUP), mouse_input(MOUSEEVENTF_MOVE, 0, 0, 0)]).is_err() {
        // 넣지 못했으면 훅이 죽었는지 알 수 없다.
        return true;
    }
    std::thread::sleep(Duration::from_millis(200));
    seen.keyboard.load(Ordering::Relaxed) != before.0 && seen.mouse.load(Ordering::Relaxed) != before.1
}

/// OS는 느린 훅을 알리지 않고 뗀다. 입력이 있는데 훅이 못 보면 확인하고 다시 건다 (FR-INP-062).
/// `stop`이 끊기면 끝난다.
fn watchdog(thread: u32, seen: Arc<Seen>, stop: mpsc::Receiver<()>) {
    let (mut wait, mut prev) = (Duration::from_secs(2), last_input());
    while stop.recv_timeout(wait) == Err(mpsc::RecvTimeoutError::Timeout) {
        let os = last_input();
        let (k, m) = (seen.keyboard.load(Ordering::Relaxed), seen.mouse.load(Ordering::Relaxed));
        // 둘 중 더 최근에 본 시각.
        let latest = if (k.wrapping_sub(m) as i32) > 0 { k } else { m };
        if health(os, latest, reachable()) == Health::Suspect && !probe(&seen) && reachable() {
            tracing::warn!("입력 훅이 사라져 다시 건다");
            post(thread, MSG_REINSTALL, 0, 0);
        }
        wait = next_interval(wait, os != prev);
        prev = last_input();
    }
}

struct Running {
    thread: u32,
    alive: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    /// 버리면 감시 스레드가 끝난다.
    _stop: mpsc::Sender<()>,
    _devices: Option<rawinput::Usage>,
}

impl Drop for Running {
    fn drop(&mut self) {
        post(self.thread, WM_QUIT, 0, 0);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[derive(Default)]
pub struct WinInput {
    running: Mutex<Option<Running>>,
    carry: Mutex<WheelCarry>,
    shared: Mutex<Option<Arc<HookShared>>>,
    pressed: Mutex<Vec<Chord>>,
}

impl InputHub for WinInput {
    /// 권한이 필요 없다. 관리자 권한 창에 간 입력만 보이지 않는다.
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn install(&self, core: HookCore) -> PalResult<()> {
        let mut guard = self.running.lock();
        drop(guard.take());
        let shared = core.shared().clone();
        // 마우스와 터치패드를 가르거나 장치 조건이 있을 때만 Raw Input을 받는다.
        let devices = (shared.table.load().input.is_some() || shared.track_device.load(Ordering::Acquire))
            .then(rawinput::use_devices);
        *self.shared.lock() = Some(shared);
        // SAFETY: 인자 없는 조회. 처음부터 뒤처진 것으로 보이지 않게 지금으로 맞춘다.
        let now = unsafe { GetTickCount() };
        let seen = Arc::new(Seen { keyboard: AtomicU32::new(now), mouse: AtomicU32::new(now) });
        let alive = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (s, a) = (seen.clone(), alive.clone());
        let join = std::thread::Builder::new()
            .name("x-input-hook".into())
            .spawn(move || hook_thread(core, s, a, tx))
            .map_err(|e| PalError::Os(e.kind().to_string()))?;
        let thread = match rx.recv() {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => return Err(PalError::Os(format!("SetWindowsHookEx {e}"))),
            Err(_) => return Err(PalError::Os("hook thread".into())),
        };
        let (stop, stopped) = mpsc::channel();
        let w = std::thread::Builder::new().name("x-hook-watch".into()).spawn(move || watchdog(thread, seen, stopped));
        if let Err(e) = w {
            tracing::warn!(error = %e, "훅 감시 스레드를 띄우지 못함");
        }
        *guard = Some(Running { thread, alive, join: Some(join), _stop: stop, _devices: devices });
        Ok(())
    }

    fn uninstall(&self) {
        drop(self.running.lock().take());
        self.release_synthesized();
    }

    fn installed(&self) -> bool {
        self.running.lock().is_some()
    }

    fn alive(&self) -> bool {
        self.running.lock().as_ref().is_some_and(|r| r.alive.load(Ordering::Acquire))
    }

    fn synthesize_scroll(&self, dx_px: f64, dy_px: f64) -> PalResult<()> {
        self.synthesize_scroll_with(dx_px, dy_px, Mods::NONE)
    }

    fn synthesize_scroll_with(&self, dx_px: f64, dy_px: f64, mods: Mods) -> PalResult<()> {
        let (x, y) = self.carry.lock().pixels(dx_px, dy_px);
        let all = Mods::CMD | Mods::CTRL | Mods::ALT | Mods::SHIFT;
        send(&lifted(Mods(all.0 & !mods.0), wheel_inputs(x, y)))
    }

    fn synthesize_chord(&self, chord: Chord, down: bool) -> PalResult<()> {
        let steps = keymap::chord_steps(chord.mods, chord.key, down)
            .ok_or_else(|| PalError::unsupported("pal.common.unsupported"))?;
        {
            let mut p = self.pressed.lock();
            p.retain(|c| *c != chord);
            if down {
                p.push(chord);
            }
        }
        send(&steps.into_iter().filter_map(|(k, d)| physical_input(k, d)).collect::<Vec<_>>())
    }

    fn synthesize_click(&self, button: u8) -> PalResult<()> {
        match (button_input(button, true), button_input(button, false)) {
            (Some(d), Some(u)) => send(&[d, u]),
            _ => Err(PalError::unsupported("pal.common.unsupported")),
        }
    }

    fn release_synthesized(&self) {
        *self.carry.lock() = WheelCarry::default();
        let chords = std::mem::take(&mut *self.pressed.lock());
        for c in chords {
            let _ = self.synthesize_chord(c, false);
        }
        // 비트를 먼저 지워 훅이 나중에 온 뗌을 한 번 더 내지 않게 한다.
        let held = self.shared.lock().as_ref().map_or(0, |s| s.held_buttons.swap(0, Ordering::AcqRel));
        for b in (0..32u8).filter(|b| held & (1 << b) != 0) {
            let _ = send(button_input(b, false).as_slice());
        }
    }

    fn frame_interval_us(&self) -> Option<u64> {
        displays::refresh_at(cursor()?).map(|hz| (1_000_000.0 / hz as f64) as u64)
    }

    fn window_under_pointer(&self) -> Option<u64> {
        win::root_at(cursor()?)
    }
}

fn cursor() -> Option<POINT> {
    let mut p = POINT::default();
    // SAFETY: 출력 구조체 하나.
    unsafe { GetCursorPos(&mut p) }.ok()?;
    Some(p)
}
