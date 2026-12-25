//! 화면 캡처와 녹화 (specs/08 §8.1): Windows.Graphics.Capture, Media Foundation, Windows OCR, Direct2D, WIC.

mod audio;
mod camera;
mod grab;
mod image;
mod record;
mod video;

use std::path::Path;

use windows::Graphics::Capture::GraphicsCaptureSession;
use windows::Win32::Foundation::POINT;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
use windows::core::{HSTRING, PCWSTR, w};
use x_i18n::LocalizedText;
use x_pal::*;

use super::{com, displays, os_err, process, selection, tray, windows as win};
use crate::recognize;

/// 설정 앱의 개인 정보 항목. 데스크톱 앱은 `NonPackaged` 아래의 값을 함께 따른다.
fn denied(sub: PCWSTR, desktop: PCWSTR) -> bool {
    let off = |k| tray::string(HKEY_CURRENT_USER, k, w!("Value")).is_some_and(|v| v.eq_ignore_ascii_case("deny"));
    off(sub) || off(desktop)
}

fn blocked(key: &str, page: &str) -> Capability {
    Capability::Blocked { reason: LocalizedText::new(key), remedy: Remedy::ChangeSystemSetting(page.into()) }
}

/// 실행 파일 이름에서 확장자를 뗀 것.
fn app_name(exe: &str) -> String {
    exe.get(..exe.len().saturating_sub(4)).filter(|_| exe.to_ascii_lowercase().ends_with(".exe")).unwrap_or(exe).into()
}

#[derive(Default)]
pub struct WinCapture {
    picks: grab::Picks,
}

impl ScreenCapture for WinCapture {
    fn capabilities(&self) -> Capability {
        com();
        if GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            Capability::available()
        } else {
            Capability::unsupported("pal.win.os_old")
        }
    }

    fn windows(&self) -> PalResult<Vec<CaptureWindow>> {
        let me = std::process::id();
        Ok(win::app_windows()
            .into_iter()
            .filter(|(h, pid)| *pid != me && grab::shown(*h))
            .filter_map(|(h, pid)| {
                let frame = displays::map().rect_to_logical(win::visible_rect(h).ok()?);
                let app_id = process::exe_name(pid).unwrap_or_default();
                (frame.w >= 20 && frame.h >= 20).then(|| CaptureWindow {
                    id: h.0 as usize as u32,
                    pid: pid as i32,
                    app_name: app_name(&app_id),
                    app_id,
                    title: win::title(h).unwrap_or_default(),
                    frame,
                })
            })
            .collect())
    }

    fn elements(&self, w: &CaptureWindow) -> PalResult<Vec<Rect>> {
        selection::element_frames(win::from_u32(w.id))
    }

    fn pointer(&self) -> PalResult<Point> {
        let mut p = POINT::default();
        // SAFETY: 출력 구조체 하나.
        unsafe { GetCursorPos(&mut p) }.map_err(os_err("GetCursorPos"))?;
        Ok(displays::map().point_to_logical(Point { x: p.x, y: p.y }))
    }

    fn still(&self, target: &CaptureTarget, options: &CaptureOptions) -> PalResult<PixelImage> {
        self.capabilities().require()?;
        grab::still(&self.picks, target, options)
    }

    fn pick(&self) -> PalResult<CaptureTarget> {
        self.capabilities().require()?;
        self.picks.pick()
    }

    fn ocr_capabilities(&self) -> Capability {
        match image::languages() {
            Ok(l) if !l.is_empty() => Capability::available(),
            _ => blocked("pal.win.ocr_language", "ms-settings:regionlanguage"),
        }
    }

    fn ocr_languages(&self) -> PalResult<Vec<String>> {
        image::languages()
    }

    fn ocr(&self, image: &PixelImage, languages: &[String]) -> PalResult<Vec<OcrLine>> {
        image::ocr(image, languages)
    }

    fn codes(&self, image: &PixelImage) -> PalResult<Vec<CodeHit>> {
        Ok(recognize::codes(image))
    }

    fn rasterize_text(&self, spec: &TextSpec) -> PalResult<PixelImage> {
        image::rasterize(spec)
    }

    fn fonts(&self) -> PalResult<Vec<String>> {
        image::fonts()
    }

    fn decode_image(&self, bytes: &[u8]) -> PalResult<PixelImage> {
        image::decode(bytes)
    }

    fn media_capabilities(&self, kind: MediaKind) -> Capability {
        let (off, page, present) = match kind {
            MediaKind::Microphone => (
                denied(
                    w!(
                        "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\microphone"
                    ),
                    w!(
                        "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\microphone\\NonPackaged"
                    ),
                ),
                "ms-settings:privacy-microphone",
                audio::has_microphone(),
            ),
            MediaKind::Camera => (
                denied(
                    w!("Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\webcam"),
                    w!(
                        "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\webcam\\NonPackaged"
                    ),
                ),
                "ms-settings:privacy-webcam",
                camera::present(),
            ),
        };
        if off {
            blocked("pal.win.media_off", page)
        } else if !present {
            Capability::unsupported("pal.win.no_media_device")
        } else {
            Capability::available()
        }
    }

    fn record_capabilities(&self) -> Capability {
        self.capabilities()
    }

    fn record(&self, spec: RecordSpec, events: Listener<RecordEvent>) -> PalResult<Box<dyn Recording>> {
        self.capabilities().require()?;
        Ok(Box::new(record::start(&self.picks, spec, events)?))
    }

    fn video_info(&self, path: &Path) -> PalResult<VideoInfo> {
        video::info(path)
    }

    fn trim(&self, src: &Path, dst: &Path, start_ms: u64, end_ms: u64) -> PalResult<()> {
        video::trim(src, dst, start_ms, end_ms)
    }

    fn video_frames(
        &self,
        path: &Path,
        fps: u32,
        max_width: u32,
        each: &mut dyn FnMut(PixelImage) -> bool,
    ) -> PalResult<()> {
        video::frames(path, fps, max_width, each)
    }

    fn free_bytes(&self, path: &Path) -> PalResult<u64> {
        let mut free = 0u64;
        // SAFETY: 살아 있는 문자열과 출력 정수 하나.
        unsafe { GetDiskFreeSpaceExW(&HSTRING::from(path), Some(&mut free), None, None) }
            .map_err(|_| PalError::NotFound)?;
        Ok(free)
    }
}
