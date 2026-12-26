//! Windows.Graphics.Capture: 대상 고르기, 정지 화면, 프레임 받기 (FR-CAP-001–004, 090–094).

use std::collections::HashSet;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use parking_lot::Mutex;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::Shell::IInitializeWithWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Interface, factory, w};
use x_pal::*;

use super::super::{com, displays, hub, os_err, windows as win};
use crate::compose::Frame;

/// 첫 프레임을 기다리는 한도.
const WAIT: Duration = Duration::from_secs(5);
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

pub fn shown(h: HWND) -> bool {
    // SAFETY: 읽기 전용 조회.
    win::cloaked(h) == 0 && !unsafe { IsIconic(h) }.as_bool()
}

// ───────────────────────────── X의 창 빼기 ─────────────────────────────

/// 캡처 중인 쪽마다 남길 창의 목록. X의 창 자신에게만 쓰는 표시라 다른 앱에는 영향이 없다.
#[derive(Default)]
struct Exclusion {
    next: u64,
    users: Vec<(u64, Vec<u32>)>,
    /// 우리가 표시를 바꾼 창.
    marked: HashSet<u32>,
}

static EXCLUSION: Mutex<Option<Exclusion>> = Mutex::new(None);

unsafe extern "system" fn on_own(h: HWND, out: LPARAM) -> BOOL {
    // SAFETY: out은 `own_windows`가 넘긴 Vec이고 열거가 끝날 때까지 살아 있다.
    let v = unsafe { &mut *(out.0 as *mut Vec<HWND>) };
    // SAFETY: 읽기 전용 조회.
    if win::pid_of(h) == std::process::id() && unsafe { IsWindowVisible(h) }.as_bool() {
        v.push(h);
    }
    true.into()
}

fn own_windows() -> Vec<HWND> {
    let mut v: Vec<HWND> = Vec::new();
    // SAFETY: 콜백은 이 호출 안에서만 불리고 v를 가리키는 포인터는 그동안 유효하다.
    let _ = unsafe { EnumWindows(Some(on_own), LPARAM(&mut v as *mut _ as isize)) };
    v
}

impl Exclusion {
    /// 새로 뜬 창에 표시를 붙이고 필요 없어진 표시를 뗀다. 바꾼 것이 있으면 참.
    fn sync(&mut self) -> bool {
        let mut changed = false;
        for h in own_windows() {
            let id = h.0 as usize as u32;
            let hide = self.users.iter().any(|(_, keep)| !keep.contains(&id));
            // SAFETY: 우리 프로세스의 창이다. 그사이 닫혔으면 실패한다.
            unsafe {
                if hide && !self.marked.contains(&id) {
                    let mut now = 0;
                    // 셸이 스스로 뺀 창은 건드리지 않는다.
                    if GetWindowDisplayAffinity(h, &mut now).is_ok()
                        && now == WDA_NONE.0
                        && SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE).is_ok()
                    {
                        self.marked.insert(id);
                        changed = true;
                    }
                } else if !hide && self.marked.remove(&id) {
                    let _ = SetWindowDisplayAffinity(h, WDA_NONE);
                }
            }
        }
        if self.users.is_empty() {
            self.marked.clear();
        }
        changed
    }
}

/// 살아 있는 동안 X의 창이 캡처에서 빠진다.
pub struct Excluded(u64);

impl Excluded {
    pub fn new(keep: &[u32]) -> Self {
        let mut g = EXCLUSION.lock();
        let e = g.get_or_insert_default();
        e.next += 1;
        e.users.push((e.next, keep.to_vec()));
        if e.sync() {
            // 표시는 다음 합성부터 듣는다.
            // SAFETY: 인자 없는 호출. 합성이 두 번 끝날 때까지 기다린다.
            let _ = unsafe { DwmFlush().and_then(|()| DwmFlush()) };
        }
        Self(e.next)
    }

    /// 녹화 중에 새로 뜬 창도 뺀다.
    pub fn refresh(&self) {
        EXCLUSION.lock().get_or_insert_default().sync();
    }
}

impl Drop for Excluded {
    fn drop(&mut self) {
        let mut g = EXCLUSION.lock();
        let e = g.get_or_insert_default();
        e.users.retain(|(id, _)| *id != self.0);
        e.sync();
    }
}

// ───────────────────────────── 대상 ─────────────────────────────

pub struct Source {
    item: GraphicsCaptureItem,
    /// 디스플레이 안에서 잘라낼 부분 (물리 좌표, 그 디스플레이의 왼쪽 위가 원점).
    crop: Option<Rect>,
    /// 찍히는 부분의 전역 논리 좌표.
    pub frame: RectF,
    pub scale: f64,
}

pub fn source(picks: &Picks, target: &CaptureTarget, o: &CaptureOptions) -> PalResult<Source> {
    com();
    let interop = || factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(os_err("CaptureItem"));
    match target {
        CaptureTarget::Display { id, rect } => {
            if o.hide_desktop_icons {
                return Err(PalError::unsupported("pal.win.desktop_icons"));
            }
            let (h, m, logical) = displays::find(id).ok_or(PalError::NotFound)?;
            // SAFETY: 방금 열거한 모니터. 그사이 분리됐으면 오류다.
            let item = unsafe { interop()?.CreateForMonitor(h) }.map_err(|_| PalError::NotFound)?;
            let k = f64::from(m.scale);
            let crop = rect.map(|r| {
                let at = |v: f64| (v * k).round() as i32;
                let (x, y) = (at(r.x - f64::from(logical.x)), at(r.y - f64::from(logical.y)));
                Rect::new(x, y, at(r.w).max(1), at(r.h).max(1))
            });
            Ok(Source { item, crop, frame: rect.unwrap_or(logical.into()), scale: k })
        }
        CaptureTarget::Window(id) => {
            let h = win::from_u32(*id);
            // SAFETY: 유효하지 않은 핸들도 물어볼 수 있다.
            if !unsafe { IsWindow(Some(h)) }.as_bool() {
                return Err(PalError::NotFound);
            }
            // SAFETY: 앞에서 확인한 창. 그사이 닫혔으면 오류다.
            let item = unsafe { interop()?.CreateForWindow(h) }.map_err(|_| PalError::NotFound)?;
            // SAFETY: 읽기 전용 조회. 0이면 닫힌 창이다.
            let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(h) }.max(96);
            let frame = window_frame(*id).ok_or(PalError::NotFound)?;
            Ok(Source { item, crop: None, frame, scale: f64::from(dpi) / 96.0 })
        }
        CaptureTarget::Picked(id) => {
            let item = picks.get(*id).ok_or(PalError::NotFound)?;
            // 고른 대상이 어느 화면에 있는지는 알 수 없다. 크기만 물리 픽셀로 온다.
            let s = item.Size().map_err(os_err("CaptureItem"))?;
            Ok(Source { item, crop: None, frame: RectF::new(0.0, 0.0, s.Width.into(), s.Height.into()), scale: 1.0 })
        }
    }
}

/// 창의 지금 위치. 닫혔으면 `None`.
pub fn window_frame(id: u32) -> Option<RectF> {
    win::visible_rect(win::from_u32(id)).ok().map(|r| displays::map().rect_to_logical(r).into())
}

// ───────────────────────────── 프레임 ─────────────────────────────

struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
}

// SAFETY: D3D11 장치는 여러 스레드에서 쓸 수 있고, 문맥은 `SetMultithreadProtected`로 OS가 잠근다.
unsafe impl Send for Gpu {}

fn gpu() -> windows::core::Result<Gpu> {
    let (mut device, mut context) = (None, None);
    // SAFETY: 출력 포인터 둘. 하드웨어 장치가 없으면 소프트웨어 장치를 쓴다.
    unsafe {
        let mut create = |ty| {
            D3D11CreateDevice(
                None,
                ty,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        create(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create(D3D_DRIVER_TYPE_WARP))?;
        let device: ID3D11Device = device.ok_or_else(windows::core::Error::empty)?;
        let context: ID3D11DeviceContext = context.ok_or_else(windows::core::Error::empty)?;
        // 프레임은 시스템 스레드에서 온다.
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let winrt = CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast()?;
        Ok(Gpu { device, context, winrt })
    }
}

/// GPU에 있는 프레임을 메모리로 옮긴다. 내용 크기보다 큰 텍스처의 나머지는 버린다.
fn read(g: &Gpu, f: &Direct3D11CaptureFrame, size: SizeInt32, crop: Option<Rect>) -> windows::core::Result<Frame> {
    // SAFETY: 살아 있는 텍스처를 같은 모양의 읽기용 텍스처에 베끼고, 잠근 동안 행 간격 × 높이만큼만 읽는다.
    unsafe {
        let tex: ID3D11Texture2D = f.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()?;
        let mut d = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut d);
        d.Usage = D3D11_USAGE_STAGING;
        d.BindFlags = 0;
        d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        d.MiscFlags = 0;
        let mut copy = None;
        g.device.CreateTexture2D(&d, None, Some(&mut copy))?;
        let copy: ID3D11Texture2D = copy.ok_or_else(windows::core::Error::empty)?;
        g.context.CopyResource(&copy, &tex);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        g.context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        let stride = m.RowPitch as usize;
        let px = std::slice::from_raw_parts(m.pData as *const u8, stride * d.Height as usize);
        let (w, h) = (d.Width.min(size.Width.max(0) as u32), d.Height.min(size.Height.max(0) as u32));
        let out = Frame::from_rows(px, stride, w, h, crop);
        g.context.Unmap(&copy, 0);
        out.ok_or_else(windows::core::Error::empty)
    }
}

/// 돌고 있는 캡처. 버리면 멈춘다.
pub struct Grabber {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
}

impl Drop for Grabber {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// 테두리 없이 찍을 수 있게 허락을 받아 둔다. 거절되면 노란 테두리가 보일 뿐이다.
fn borderless() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless).and_then(|a| a.join());
    });
}

impl Grabber {
    /// 화면이 바뀔 때마다 `each(프레임, 초)`를 시스템 스레드에서 부른다. `wants(초)`가 거짓이면 옮기지 않고 버린다.
    /// `gone`은 대상 창이 닫히거나 디스플레이가 분리되면 불린다.
    pub fn start(
        src: &Source,
        cursor: bool,
        wants: impl Fn(f64) -> bool + Send + 'static,
        each: impl Fn(Frame, f64) + Send + 'static,
        gone: impl Fn() + Send + 'static,
    ) -> PalResult<Self> {
        borderless();
        let run = || -> windows::core::Result<Self> {
            let g = gpu()?;
            let size = src.item.Size()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&g.winrt, FORMAT, 2, size)?;
            let session = pool.CreateCaptureSession(&src.item)?;
            // 없는 버전의 Windows에서는 기본값으로 둔다.
            let _ = session.SetIsCursorCaptureEnabled(cursor);
            let _ = session.SetIsBorderRequired(false);
            let (crop, now) = (src.crop, Mutex::new(size));
            pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, _>::new(move |p, _| {
                let g = &g;
                let Some(p) = p.as_ref() else { return Ok(()) };
                let f = p.TryGetNextFrame()?;
                let t = f.SystemRelativeTime()?.Duration as f64 / 1e7;
                let size = f.ContentSize()?;
                if wants(t) {
                    each(read(g, &f, size, crop)?, t);
                }
                let _ = f.Close();
                let mut last = now.lock();
                if *last != size && size.Width > 0 && size.Height > 0 {
                    *last = size;
                    p.Recreate(&g.winrt, FORMAT, 2, size)?;
                }
                Ok(())
            }))?;
            let gone = Mutex::new(gone);
            src.item.Closed(&TypedEventHandler::<GraphicsCaptureItem, _>::new(move |_, _| {
                (gone.lock())();
                Ok(())
            }))?;
            session.StartCapture()?;
            Ok(Self { pool, session })
        };
        run().map_err(os_err("GraphicsCapture"))
    }
}

pub fn still(picks: &Picks, target: &CaptureTarget, o: &CaptureOptions) -> PalResult<PixelImage> {
    let src = source(picks, target, o)?;
    let _hidden = Excluded::new(&o.keep_own);
    let (tx, rx) = mpsc::sync_channel(1);
    let closed = tx.clone();
    let _g = Grabber::start(
        &src,
        o.cursor,
        |_| true,
        move |f, _| drop(tx.try_send(Some(f))),
        move || drop(closed.try_send(None)),
    )?;
    let f = rx.recv_timeout(WAIT).map_err(|_| PalError::Timeout)?.ok_or(PalError::NotFound)?;
    Ok(f.into_image(src.scale as f32))
}

// ───────────────────────────── 시스템 선택기 (FR-CAP-094) ─────────────────────────────

/// 고른 대상. 마지막 하나만 쥔다.
#[derive(Default)]
pub struct Picks(Arc<Mutex<(u64, Option<GraphicsCaptureItem>)>>);

impl Picks {
    fn get(&self, id: u64) -> Option<GraphicsCaptureItem> {
        let g = self.0.lock();
        g.1.clone().filter(|_| g.0 == id)
    }

    /// 사용자가 고를 때까지 기다린다. 선택기는 주인 창과 메시지 순환이 있는 스레드에서만 뜬다.
    pub fn pick(&self) -> PalResult<CaptureTarget> {
        let t = std::thread::Builder::new().name("x-capture-pick".into()).spawn(picker);
        let item = t.map_err(|e| PalError::Os(e.kind().to_string()))?.join();
        let item = item.map_err(|_| PalError::Os("picker".into()))?.map_err(os_err("CapturePicker"))?;
        let item = item.ok_or(PalError::NotFound)?;
        let mut g = self.0.lock();
        g.0 += 1;
        g.1 = Some(item);
        Ok(CaptureTarget::Picked(g.0))
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> windows::Win32::Foundation::LRESULT {
    // SAFETY: OS가 넘긴 인자를 그대로 돌려준다.
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn picker() -> windows::core::Result<Option<GraphicsCaptureItem>> {
    // SAFETY: 새 스레드에서 한 번 초기화하고, COM 객체가 모두 버려진 뒤 되돌린다. 창은 이 스레드가 만들고 없앤다.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let r = (|| {
            let owner =
                hub::create_window(w!("XAgentPick"), Some(proc), None).ok_or_else(windows::core::Error::from_thread)?;
            let r = (|| {
                let p = GraphicsCapturePicker::new()?;
                p.cast::<IInitializeWithWindow>()?.Initialize(owner)?;
                let _ = SetForegroundWindow(owner);
                let op = p.PickSingleItemAsync()?;
                let me = GetCurrentThreadId();
                op.when(move |_| {
                    let _ = PostThreadMessageW(me, WM_QUIT, WPARAM(0), LPARAM(0));
                })?;
                hub::pump(|_| {});
                // 취소하면 빈 포인터라 오류가 된다.
                Ok(op.GetResults().ok())
            })();
            let _ = DestroyWindow(owner);
            r
        })();
        CoUninitialize();
        r
    }
}
