//! 모니터 구성, 배율, 식별 정보.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use arc_swap::ArcSwap;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{ERROR_SUCCESS, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::core::BOOL;
use x_pal::{Capability, Display, DisplayId, DisplayIdentity, Displays, Listener, PalError, PalResult, Rect};

use super::{from_wide, hub};
use crate::coords::{DisplayMap, Monitor};

pub fn rect(r: &RECT) -> Rect {
    Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
}

struct Mon {
    h: HMONITOR,
    gdi_name: String,
    work: Rect,
    m: Monitor,
}

unsafe extern "system" fn on_monitor(h: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
    // SAFETY: out은 `monitors`가 넘긴 Vec이고 열거가 끝날 때까지 살아 있다.
    let v = unsafe { &mut *(out.0 as *mut Vec<Mon>) };
    let mut i = MONITORINFOEXW::default();
    i.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let (mut dx, mut dy) = (96, 96);
    // SAFETY: 유효한 모니터 핸들과 크기를 적은 출력 구조체.
    let ok = unsafe {
        let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        GetMonitorInfoW(h, &mut i as *mut _ as *mut MONITORINFO)
    };
    if ok.as_bool() {
        v.push(Mon {
            h,
            gdi_name: from_wide(&i.szDevice),
            work: rect(&i.monitorInfo.rcWork),
            m: Monitor {
                phys: rect(&i.monitorInfo.rcMonitor),
                scale: dx as f32 / 96.0,
                primary: i.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            },
        });
    }
    true.into()
}

fn monitors() -> Vec<Mon> {
    let mut v: Vec<Mon> = Vec::new();
    // SAFETY: 콜백은 이 호출 안에서만 불리고 v를 가리키는 포인터는 그동안 유효하다.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(on_monitor), LPARAM(&mut v as *mut _ as isize)) };
    v
}

fn cell() -> &'static ArcSwap<DisplayMap> {
    static MAP: OnceLock<ArcSwap<DisplayMap>> = OnceLock::new();
    MAP.get_or_init(|| {
        // 구성이 바뀌면 다시 만든다. 다른 구독자보다 먼저 등록되어 그들이 새 값을 본다.
        hub::subscribe(|e| {
            if e == hub::Event::Display {
                refresh();
            }
        });
        ArcSwap::from_pointee(build(&monitors()))
    })
}

fn build(v: &[Mon]) -> DisplayMap {
    DisplayMap::build(&v.iter().map(|m| m.m).collect::<Vec<_>>())
}

fn refresh() {
    cell().store(Arc::new(build(&monitors())));
}

/// 지금의 좌표 표. 읽기는 잠금과 할당이 없어 훅 콜백에서 쓴다(처음 한 번은 훅을 걸기 전에 부른다).
pub fn map() -> arc_swap::Guard<Arc<DisplayMap>> {
    cell().load()
}

/// 디스플레이 구성 조회가 알려 주는 연결 정보.
struct Target {
    path: String,
    vendor: u16,
    product: u16,
    builtin: bool,
    source: (u32, i32, u32),
}

/// GDI 이름(`\\.\DISPLAY1`) → 연결된 모니터.
fn targets() -> HashMap<String, Vec<Target>> {
    let mut out: HashMap<String, Vec<Target>> = HashMap::new();
    let (mut np, mut nm) = (0, 0);
    // SAFETY: 크기를 물은 뒤 그 크기의 버퍼를 넘긴다. 사이에 구성이 바뀌면 실패하고 빈 표를 돌려준다.
    let paths = unsafe {
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
            return out;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        let r =
            QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None);
        if r != ERROR_SUCCESS {
            return out;
        }
        paths.truncate(np as usize);
        paths
    };
    for p in paths {
        let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        src.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        src.header.adapterId = p.sourceInfo.adapterId;
        src.header.id = p.sourceInfo.id;
        let mut t = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
        t.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        t.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        t.header.adapterId = p.targetInfo.adapterId;
        t.header.id = p.targetInfo.id;
        // SAFETY: 머리에 종류와 크기를 적은 구조체를 넘긴다.
        let ok = unsafe {
            DisplayConfigGetDeviceInfo(&mut src.header) == 0 && DisplayConfigGetDeviceInfo(&mut t.header) == 0
        };
        if !ok {
            continue;
        }
        out.entry(from_wide(&src.viewGdiDeviceName)).or_default().push(Target {
            path: from_wide(&t.monitorDevicePath),
            vendor: t.edidManufactureId,
            product: t.edidProductCodeId,
            builtin: matches!(
                t.outputTechnology,
                DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
            ),
            source: (p.sourceInfo.adapterId.LowPart, p.sourceInfo.adapterId.HighPart, p.sourceInfo.id),
        });
    }
    out
}

/// 이 디스플레이의 핸들, 물리 좌표, 논리 좌표.
pub fn find(id: &DisplayId) -> Option<(HMONITOR, Monitor, Rect)> {
    let (mons, t) = (monitors(), targets());
    let map = build(&mons);
    mons.iter().zip(&map.monitors).find(|(m, _)| id_of(m, &t) == *id).map(|(m, mapped)| (m.h, m.m, mapped.logical))
}

/// 장치 경로는 다시 켜도 같고, GDI 이름은 꽂는 순서에 따라 바뀐다.
fn id_of(m: &Mon, t: &HashMap<String, Vec<Target>>) -> DisplayId {
    let path = t.get(&m.gdi_name).and_then(|v| v.first()).map(|t| t.path.clone()).filter(|p| !p.is_empty());
    DisplayId(path.unwrap_or(m.gdi_name.clone()))
}

pub struct WinDisplays;

impl Displays for WinDisplays {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn displays(&self) -> PalResult<Vec<Display>> {
        let mons = monitors();
        if mons.is_empty() {
            return Err(PalError::Os("EnumDisplayMonitors".into()));
        }
        let map = Arc::new(build(&mons));
        cell().store(map.clone());
        let t = targets();
        Ok(mons
            .iter()
            .zip(&map.monitors)
            .map(|(m, mapped)| {
                let target = t.get(&m.gdi_name).and_then(|v| v.first());
                Display {
                    id: id_of(m, &t),
                    frame: mapped.logical,
                    work_area: map.rect_to_logical(m.work),
                    scale: m.m.scale,
                    primary: m.m.primary,
                    builtin: target.is_some_and(|t| t.builtin),
                }
            })
            .collect())
    }

    fn watch(&self, listener: Listener<()>) {
        let _ = map();
        hub::subscribe(move |e| {
            if e == hub::Event::Display {
                listener(());
            }
        });
    }

    fn identities(&self) -> PalResult<Vec<DisplayIdentity>> {
        let (mons, t) = (monitors(), targets());
        let map = build(&mons);
        Ok(mons
            .iter()
            .zip(&map.monitors)
            .map(|(m, mapped)| {
                let target = t.get(&m.gdi_name).and_then(|v| v.first());
                DisplayIdentity {
                    vendor: target.map_or(0, |t| t.vendor as u32),
                    model: target.map_or(0, |t| t.product as u32),
                    // 구성 조회 API는 일련번호를 주지 않는다.
                    serial: None,
                    native: (m.m.phys.w, m.m.phys.h),
                    frame: mapped.logical,
                    primary: m.m.primary,
                    builtin: target.is_some_and(|t| t.builtin),
                }
            })
            .collect())
    }

    /// 한 그림을 둘 이상의 모니터가 함께 보여 주는가.
    fn mirrored(&self) -> PalResult<bool> {
        let t = targets();
        Ok(t.values().any(|v| v.iter().enumerate().any(|(i, a)| v[..i].iter().any(|b| a.source == b.source))))
    }

    fn refresh_hz(&self) -> f32 {
        monitors().iter().filter_map(|m| refresh_of(&m.gdi_name)).fold(0.0, f32::max).max(60.0)
    }
}

/// 이 모니터의 주사율. 0과 1은 "하드웨어 기본값"이라는 뜻이다.
fn refresh_of(gdi_name: &str) -> Option<f32> {
    let mut d = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    let name = windows::core::HSTRING::from(gdi_name);
    // SAFETY: 크기를 적은 출력 구조체와 살아 있는 문자열.
    let ok = unsafe { EnumDisplaySettingsW(&name, ENUM_CURRENT_SETTINGS, &mut d) };
    (ok.as_bool() && d.dmDisplayFrequency > 1).then_some(d.dmDisplayFrequency as f32)
}

/// 이 점(물리 좌표)이 있는 모니터의 주사율.
pub fn refresh_at(p: windows::Win32::Foundation::POINT) -> Option<f32> {
    let mut i = MONITORINFOEXW::default();
    i.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: 가장 가까운 모니터를 물으므로 핸들이 유효하고, 구조체에 크기를 적었다.
    let ok =
        unsafe { GetMonitorInfoW(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), &mut i as *mut _ as *mut MONITORINFO) };
    if ok.as_bool() { refresh_of(&from_wide(&i.szDevice)) } else { None }
}
