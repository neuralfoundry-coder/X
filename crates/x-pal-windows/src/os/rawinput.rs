//! Raw Input: 마지막으로 쓴 장치, 장치 연결 변화, 다음 사용자 입력.
//!
//! Raw Input 등록은 프로세스에 하나뿐이라 여기 한 곳에 모은다. 마우스 이동마다 메시지가 오므로
//! 필요한 쪽이 있을 때만 등록한다. 키 내용은 읽지 않는다.

use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

use parking_lot::Mutex;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;
use x_pal::DeviceClass;
use x_pal::input::device_key;

use super::hub;
use crate::hook_logic::LastDevice;

/// 훅이 읽는 "마지막으로 쓴 장치".
pub fn last_device() -> &'static LastDevice {
    static LAST: OnceLock<LastDevice> = OnceLock::new();
    LAST.get_or_init(LastDevice::default)
}

type Once = Box<dyn FnOnce() + Send>;

static ACTIVITY: Mutex<Vec<Once>> = Mutex::new(Vec::new());
static CHANGED: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(Vec::new());
/// 입력을 계속 받아야 하는 쪽의 수 (장치 판별 중인 훅).
static USERS: AtomicU32 = AtomicU32::new(0);
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// 핸들 → (장치 번호, 종류). 장치 구성이 바뀌면 비운다.
static CACHE: Mutex<Option<HashMap<isize, (u64, DeviceClass)>>> = Mutex::new(None);

const WM_SYNC: u32 = WM_APP + 1;

fn start() -> Option<HWND> {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let t = std::thread::Builder::new().name("x-raw-input".into()).spawn(move || {
            let w = hub::create_window(w!("XAgentRawInput"), Some(proc), Some(HWND_MESSAGE));
            WINDOW.store(w.map_or(0, |w| w.0 as isize), Ordering::Release);
            let _ = tx.send(());
            if w.is_some() {
                hub::pump(|_| {});
            }
        });
        if t.is_ok() {
            let _ = rx.recv();
        }
    });
    let w = WINDOW.load(Ordering::Acquire);
    (w != 0).then_some(HWND(w as *mut _))
}

fn sync() -> bool {
    let Some(w) = start() else { return false };
    // SAFETY: 우리 스레드의 창에 알림을 보낸다.
    unsafe { PostMessageW(Some(w), WM_SYNC, WPARAM(0), LPARAM(0)) }.is_ok()
}

/// 장치 판별을 쓰기 시작한다. 돌려준 값을 버리면 멈춘다.
pub struct Usage(());

pub fn use_devices() -> Usage {
    USERS.fetch_add(1, Ordering::AcqRel);
    sync();
    Usage(())
}

impl Drop for Usage {
    fn drop(&mut self) {
        USERS.fetch_sub(1, Ordering::AcqRel);
        last_device().set(0, DeviceClass::Unknown);
        sync();
    }
}

pub fn on_change(f: impl Fn() + Send + Sync + 'static) {
    CHANGED.lock().push(Arc::new(f));
    sync();
}

pub fn on_next_activity(f: Once) -> bool {
    ACTIVITY.lock().push(f);
    sync()
}

/// 지금 필요한 만큼만 등록한다. 창을 만든 스레드에서만 부른다.
fn apply(hwnd: HWND) {
    let input = USERS.load(Ordering::Acquire) > 0 || !ACTIVITY.lock().is_empty();
    let change = !CHANGED.lock().is_empty();
    // (사용 페이지, 사용): 마우스, 키보드, 정밀 터치패드.
    let devices = [(1, 2), (1, 6), (0x0D, 5)].map(|(page, usage)| {
        let mut flags = RAWINPUTDEVICE_FLAGS(0);
        if input {
            flags |= RIDEV_INPUTSINK;
        }
        // 이것만 있으면 연결 변화만 온다. 메시지 전용 창은 활성 창이 될 수 없어 입력이 오지 않는다.
        if change {
            flags |= RIDEV_DEVNOTIFY;
        }
        let target = if input || change { hwnd } else { HWND::default() };
        if !input && !change {
            flags = RIDEV_REMOVE;
        }
        RAWINPUTDEVICE { usUsagePage: page, usUsage: usage, dwFlags: flags, hwndTarget: target }
    });
    // SAFETY: 살아 있는 배열과 그 원소 크기.
    if let Err(e) = unsafe { RegisterRawInputDevices(&devices, size_of::<RAWINPUTDEVICE>() as u32) } {
        // 등록하지 않은 상태에서 해제하면 실패한다. 받아야 하는데 실패한 경우만 알린다.
        if input {
            tracing::warn!(code = e.code().0, "Raw Input을 등록하지 못함");
        }
    }
}

fn on_input(hwnd: HWND, l: LPARAM) {
    let mut h = RAWINPUTHEADER::default();
    let mut size = size_of::<RAWINPUTHEADER>() as u32;
    // SAFETY: l은 WM_INPUT이 넘긴 핸들이고 머리만 읽는다.
    let n = unsafe {
        GetRawInputData(HRAWINPUT(l.0 as *mut _), RID_HEADER, Some(&mut h as *mut _ as *mut _), &mut size, size)
    };
    if n == u32::MAX {
        return;
    }
    if h.dwType != RIM_TYPEKEYBOARD.0 && USERS.load(Ordering::Acquire) > 0 {
        let dev = h.hDevice.0 as isize;
        // 핸들이 없으면 합성된 입력이다. 마지막 장치를 바꾸지 않는다.
        if dev != 0 {
            let (key, class) = *CACHE.lock().get_or_insert_default().entry(dev).or_insert_with(|| {
                super::devices::describe(HANDLE(dev as *mut _))
                    .map_or((0, DeviceClass::Unknown), |d| (device_key(&d.id), d.class))
            });
            if key != 0 {
                last_device().set(key, class);
            }
        }
    }
    let waiting = std::mem::take(&mut *ACTIVITY.lock());
    if !waiting.is_empty() {
        apply(hwnd);
        for f in waiting {
            f();
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let _ = std::panic::catch_unwind(|| match msg {
        WM_SYNC => apply(hwnd),
        WM_INPUT => on_input(hwnd, l),
        WM_INPUT_DEVICE_CHANGE => {
            *CACHE.lock() = None;
            let subs = CHANGED.lock().clone();
            for s in subs {
                s();
            }
        }
        _ => {}
    });
    // SAFETY: OS가 넘긴 인자를 그대로 돌려준다. WM_INPUT은 이 호출이 버퍼를 정리한다.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}
