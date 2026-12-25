//! 화면 캡처와 녹화 (specs/08 §8.1). ScreenCaptureKit, Vision, AVFoundation만 쓴다.

mod image;
mod mix;
mod record;
mod sck;
mod video;
mod vision;

use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio, AVMediaTypeVideo};
use x_pal::*;

use crate::ffi;

#[derive(Default)]
pub struct MacCapture {
    picks: sck::Picks,
}

impl ScreenCapture for MacCapture {
    fn capabilities(&self) -> Capability {
        // SAFETY: 인자 없는 조회. 권한 창을 띄우지 않는다.
        if unsafe { ffi::CGPreflightScreenCaptureAccess() } {
            Capability::available()
        } else {
            Capability::blocked("pal.macos.screen_recording", Remedy::GrantPermission(Permission::ScreenRecording))
        }
    }

    fn windows(&self) -> PalResult<Vec<CaptureWindow>> {
        sck::windows()
    }

    fn elements(&self, w: &CaptureWindow) -> PalResult<Vec<Rect>> {
        crate::windows::ax_element_frames(w.pid, w.frame)
    }

    fn pointer(&self) -> PalResult<Point> {
        sck::pointer()
    }

    fn move_pointer(&self, to: Point) -> PalResult<()> {
        crate::power::move_pointer(ffi::CGPoint { x: f64::from(to.x), y: f64::from(to.y) });
        Ok(())
    }

    fn still(&self, target: &CaptureTarget, options: &CaptureOptions) -> PalResult<PixelImage> {
        sck::still(&self.picks, target, options)
    }

    fn pick(&self) -> PalResult<CaptureTarget> {
        self.picks.pick()
    }

    fn ocr_capabilities(&self) -> Capability {
        Capability::available()
    }

    fn ocr_languages(&self) -> PalResult<Vec<String>> {
        vision::languages()
    }

    fn ocr(&self, image: &PixelImage, languages: &[String]) -> PalResult<Vec<OcrLine>> {
        vision::ocr(image, languages)
    }

    fn codes(&self, image: &PixelImage) -> PalResult<Vec<CodeHit>> {
        vision::codes(image)
    }

    fn rasterize_text(&self, spec: &TextSpec) -> PalResult<PixelImage> {
        image::rasterize(spec)
    }

    fn fonts(&self) -> PalResult<Vec<String>> {
        Ok(image::fonts())
    }

    fn decode_image(&self, bytes: &[u8]) -> PalResult<PixelImage> {
        image::decode(bytes)
    }

    fn media_capabilities(&self, kind: MediaKind) -> Capability {
        // SAFETY: 상태 조회와 장치 조회. 권한 창을 띄우지 않는다.
        unsafe {
            let (ty, permission, key) = match kind {
                MediaKind::Microphone => (AVMediaTypeAudio, Permission::Microphone, "pal.macos.microphone"),
                MediaKind::Camera => (AVMediaTypeVideo, Permission::Camera, "pal.macos.camera"),
            };
            let Some(ty) = ty else { return Capability::unsupported("pal.capture.unsupported") };
            if AVCaptureDevice::authorizationStatusForMediaType(ty) != AVAuthorizationStatus::Authorized {
                return Capability::blocked(key, Remedy::GrantPermission(permission));
            }
            if AVCaptureDevice::defaultDeviceWithMediaType(ty).is_none() {
                return Capability::unsupported("pal.macos.no_media_device");
            }
            Capability::available()
        }
    }

    fn record_capabilities(&self) -> Capability {
        Capability::available()
    }

    fn record(&self, spec: RecordSpec, events: Listener<RecordEvent>) -> PalResult<Box<dyn Recording>> {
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
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| PalError::NotFound)?;
        // SAFETY: NUL로 끝나는 경로와 알맞은 크기의 출력 버퍼.
        unsafe {
            let mut s: libc::statfs = std::mem::zeroed();
            if libc::statfs(c.as_ptr(), &mut s) != 0 {
                return Err(PalError::NotFound);
            }
            Ok(s.f_bavail * u64::from(s.f_bsize))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 조회만 한다. 화면 읽기·마이크·카메라 접근은 부르지 않는다.
    #[test]
    fn queries_do_not_prompt() {
        let c = MacCapture::default();
        let _ = c.capabilities();
        for k in [MediaKind::Microphone, MediaKind::Camera] {
            let _ = c.media_capabilities(k);
        }
        assert!(c.free_bytes(Path::new("/")).unwrap() > 0);
        assert!(c.free_bytes(Path::new("/없는 경로")).is_err());
        let p = c.pointer().unwrap();
        assert!(p.x.abs() < 100_000 && p.y.abs() < 100_000);
        for w in c.windows().unwrap() {
            assert!(w.id > 0 && w.pid != std::process::id() as i32 && w.frame.w > 0);
        }
    }
}
