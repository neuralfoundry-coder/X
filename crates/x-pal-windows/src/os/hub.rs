//! 시스템 방송 메시지를 받는 숨은 창 하나와 그 스레드.
//!
//! 디스플레이·전원·세션·시각·장치 변경은 창 메시지로만 온다. 메시지 전용 창은 방송을 받지 못하므로
//! 보이지 않는 최상위 창을 쓴다. 첫 구독 때 띄우고 프로세스 수명 동안 산다. 폴링하지 않는다.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

use parking_lot::Mutex;
use windows::Win32::Devices::Usb::GUID_DEVINTERFACE_USB_DEVICE;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    POWERBROADCAST_SETTING, RegisterPowerSettingNotification, RegisterSuspendResumeNotification,
};
use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification};
use windows::Win32::System::SystemServices::{
    GUID_ACDC_POWER_SOURCE, GUID_BATTERY_PERCENTAGE_REMAINING, GUID_CONSOLE_DISPLAY_STATE, GUID_LIDSWITCH_STATE_CHANGE,
    GUID_POWER_SAVING_STATUS,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// 모니터 구성이나 작업 영역.
    Display,
    /// 참이면 AC 전원.
    PowerSource(bool),
    BatteryPercent,
    /// 참이면 덮개가 닫혔다.
    Lid(bool),
    /// 참이면 화면이 꺼졌다.
    DisplayOff(bool),
    Saver(bool),
    Suspend,
    Resume,
    Locked(bool),
    Clock,
    Usb,
}

type Sub = Arc<dyn Fn(Event) + Send + Sync>;

static SUBS: Mutex<Vec<Sub>> = Mutex::new(Vec::new());
/// 0 모름, 1 열림, 2 닫힘. 등록하면 OS가 지금 값을 곧바로 한 번 알린다.
static LID: AtomicU8 = AtomicU8::new(0);

fn emit(e: Event) {
    if let Event::Lid(closed) = e {
        LID.store(1 + closed as u8, Ordering::Release);
    }
    // 듣는 쪽이 다시 구독할 수 있으므로 락을 놓고 부른다.
    let subs = SUBS.lock().clone();
    for s in subs {
        s(e);
    }
}

pub fn subscribe(f: impl Fn(Event) + Send + Sync + 'static) {
    SUBS.lock().push(Arc::new(f));
    start();
}

/// 덮개가 없는 기기는 알림이 오지 않으므로 `None`이다.
pub fn lid_closed() -> Option<bool> {
    start();
    match LID.load(Ordering::Acquire) {
        0 => None,
        v => Some(v == 2),
    }
}

/// 스레드를 한 번만 띄우고 창이 만들어질 때까지 기다린다.
fn start() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let t = std::thread::Builder::new().name("x-win-hub".into()).spawn(move || run(tx));
        if t.is_err() || rx.recv() != Ok(true) {
            tracing::warn!("시스템 알림 창을 만들지 못했다");
        }
    });
}

fn run(ready: mpsc::Sender<bool>) {
    let Some(hwnd) = create_window(w!("XAgentHub"), Some(proc), None) else {
        let _ = ready.send(false);
        return;
    };
    register(hwnd);
    let _ = ready.send(true);
    pump(|_| {});
}

/// 보이지 않는 창. `parent`가 `HWND_MESSAGE`면 메시지 전용이다. 부른 스레드가 메시지를 돌려야 한다.
pub fn create_window(class: windows::core::PCWSTR, proc: WNDPROC, parent: Option<HWND>) -> Option<HWND> {
    // SAFETY: 클래스 이름은 정적 문자열이고 구조체는 호출 동안 살아 있다. 이미 등록된 클래스면 실패해도 된다.
    unsafe {
        let instance = GetModuleHandleW(None).ok()?.into();
        let wc = WNDCLASSW { lpfnWndProc: proc, hInstance: instance, lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            parent,
            None,
            Some(instance),
            None,
        )
        .ok()
    }
}

/// 스레드 메시지를 `on_thread`에 넘기고 나머지는 창으로 보낸다. `WM_QUIT`까지 돈다.
pub fn pump(mut on_thread: impl FnMut(&MSG)) {
    let mut m = MSG::default();
    // SAFETY: 이 스레드의 메시지 큐만 다룬다. m은 호출 동안 살아 있다.
    unsafe {
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            if m.hwnd.is_invalid() {
                on_thread(&m);
            } else {
                DispatchMessageW(&m);
            }
        }
    }
}

fn register(hwnd: HWND) {
    let h = HANDLE(hwnd.0);
    // SAFETY: hwnd는 이 스레드가 만든 살아 있는 창이다. 등록은 프로세스가 끝날 때 OS가 거둔다.
    unsafe {
        for g in [
            GUID_ACDC_POWER_SOURCE,
            GUID_BATTERY_PERCENTAGE_REMAINING,
            GUID_LIDSWITCH_STATE_CHANGE,
            GUID_CONSOLE_DISPLAY_STATE,
            GUID_POWER_SAVING_STATUS,
        ] {
            let _ = RegisterPowerSettingNotification(h, &g, DEVICE_NOTIFY_WINDOW_HANDLE);
        }
        // 최신 대기 모드 기기는 등록해야 잠자기 알림이 온다.
        let _ = RegisterSuspendResumeNotification(h, DEVICE_NOTIFY_WINDOW_HANDLE);
        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        let f = DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
            dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
            dbcc_classguid: GUID_DEVINTERFACE_USB_DEVICE,
            ..Default::default()
        };
        let _ = RegisterDeviceNotificationW(h, &f as *const _ as *const _, DEVICE_NOTIFY_WINDOW_HANDLE);
    }
}

/// `WM_POWERBROADCAST`의 설정 알림.
///
/// # Safety
/// `l`은 OS가 넘긴 `POWERBROADCAST_SETTING`을 가리켜야 한다.
unsafe fn power_setting(l: LPARAM) -> Option<Event> {
    // SAFETY: 호출자가 보장한다. 값은 정렬을 가정하지 않고 읽는다.
    let (guid, v) = unsafe {
        let s = (l.0 as *const POWERBROADCAST_SETTING).as_ref()?;
        if (s.DataLength as usize) < size_of::<u32>() {
            return None;
        }
        (s.PowerSetting, (s.Data.as_ptr() as *const u32).read_unaligned())
    };
    Some(match guid {
        // 0 AC, 1 배터리, 2 단기 전원(UPS)
        GUID_ACDC_POWER_SOURCE => Event::PowerSource(v == 0),
        GUID_BATTERY_PERCENTAGE_REMAINING => Event::BatteryPercent,
        // 0 닫힘, 1 열림
        GUID_LIDSWITCH_STATE_CHANGE => Event::Lid(v == 0),
        // 0 꺼짐, 1 켜짐, 2 어두워짐
        GUID_CONSOLE_DISPLAY_STATE => Event::DisplayOff(v == 0),
        GUID_POWER_SAVING_STATUS => Event::Saver(v != 0),
        _ => return None,
    })
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ev = match msg {
        WM_DISPLAYCHANGE => Some(Event::Display),
        WM_SETTINGCHANGE if w.0 as u32 == SPI_SETWORKAREA.0 => Some(Event::Display),
        WM_TIMECHANGE => Some(Event::Clock),
        WM_DEVICECHANGE if matches!(w.0 as u32, DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE) => Some(Event::Usb),
        WM_WTSSESSION_CHANGE => match w.0 as u32 {
            WTS_SESSION_LOCK => Some(Event::Locked(true)),
            WTS_SESSION_UNLOCK => Some(Event::Locked(false)),
            _ => None,
        },
        WM_POWERBROADCAST => match w.0 as u32 {
            PBT_APMSUSPEND => Some(Event::Suspend),
            PBT_APMRESUMEAUTOMATIC => Some(Event::Resume),
            // SAFETY: 이 종류의 메시지는 유효한 POWERBROADCAST_SETTING을 넘긴다.
            PBT_POWERSETTINGCHANGE => unsafe { power_setting(l) },
            _ => None,
        },
        _ => None,
    };
    if let Some(e) = ev {
        // 듣는 쪽의 패닉이 창 프로시저 경계를 넘지 않게 한다.
        let _ = std::panic::catch_unwind(|| emit(e));
    }
    // SAFETY: OS가 넘긴 인자를 그대로 돌려준다.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}
