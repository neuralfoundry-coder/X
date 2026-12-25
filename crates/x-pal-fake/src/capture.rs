//! `ScreenCapture`의 가짜 구현. 화면은 합성 이미지이고 녹화는 파일에 표식만 쓴다.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use x_pal::*;

use crate::Fake;

/// 가짜 캡처 세계.
pub struct CaptureWorld {
    /// 주 디스플레이의 물리 픽셀 이미지. 없으면 [`pattern`] 무늬다.
    pub screen: Option<PixelImage>,
    pub windows: Vec<CaptureWindow>,
    pub window_images: std::collections::HashMap<u32, PixelImage>,
    pub elements: Vec<Rect>,
    pub pointer: Point,
    pub ocr: Vec<OcrLine>,
    /// 글자 인식에 넘어온 이미지.
    pub ocr_images: Vec<PixelImage>,
    pub codes: Vec<CodeHit>,
    /// `decode_image`가 돌려줄 이미지.
    pub decoded: Option<PixelImage>,
    pub stills: Vec<(CaptureTarget, CaptureOptions)>,
    /// 연속 캡처(스크롤)에서 차례로 돌려줄 이미지. 마지막 것은 계속 쓴다.
    pub sequence: VecDeque<PixelImage>,
    pub picked: Option<CaptureTarget>,
    pub picks: u32,
    pub free_bytes: u64,
    /// 폴더별 여유 공간. 없으면 `free_bytes`.
    pub free_in: Vec<(std::path::PathBuf, u64)>,
    /// `record`가 이만큼 걸린다.
    pub record_delay: std::time::Duration,
    /// 녹화 대상을 확인한 횟수.
    pub record_checks: Arc<std::sync::atomic::AtomicU32>,
    pub recordings: Vec<RecordSpec>,
    pub record_log: Arc<Mutex<Vec<String>>>,
    pub record_events: Option<Arc<Listener<RecordEvent>>>,
    pub video: VideoInfo,
    pub video_frames: Vec<PixelImage>,
    pub trims: Vec<(u64, u64)>,
}

/// 좌표를 알 수 있는 화면 무늬.
pub fn pattern(x: u32, y: u32) -> [u8; 4] {
    [(x % 256) as u8, (y % 256) as u8, 120, 255]
}

impl Default for CaptureWorld {
    fn default() -> Self {
        Self {
            screen: None,
            windows: vec![CaptureWindow {
                id: 11,
                pid: 100,
                app_id: "com.example.editor".into(),
                app_name: "Editor".into(),
                title: "secret title".into(),
                frame: Rect::new(200, 200, 800, 600),
            }],
            window_images: Default::default(),
            elements: Vec::new(),
            pointer: Point { x: 300, y: 300 },
            ocr: Vec::new(),
            ocr_images: Vec::new(),
            codes: Vec::new(),
            decoded: None,
            stills: Vec::new(),
            sequence: VecDeque::new(),
            picked: None,
            picks: 0,
            free_bytes: 100 << 30,
            free_in: Vec::new(),
            record_delay: Default::default(),
            record_checks: Arc::default(),
            recordings: Vec::new(),
            record_log: Arc::default(),
            record_events: None,
            video: VideoInfo { duration_ms: 4000, w: 64, h: 48, audio_tracks: 1 },
            video_frames: vec![PixelImage::filled(64, 48, 1.0, [10, 20, 30, 255]); 4],
            trims: Vec::new(),
        }
    }
}

struct FakeRecording {
    log: Arc<Mutex<Vec<String>>>,
    checks: Arc<std::sync::atomic::AtomicU32>,
}

impl Recording for FakeRecording {
    fn pause(&self) -> PalResult<()> {
        self.log.lock().push("pause".into());
        Ok(())
    }
    fn resume(&self) -> PalResult<()> {
        self.log.lock().push("resume".into());
        Ok(())
    }
    fn effect(&self, e: RecordEffect) {
        self.log.lock().push(format!("{e:?}"));
    }
    fn check(&self) {
        self.checks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    fn stop(&self) -> PalResult<()> {
        self.log.lock().push("stop".into());
        Ok(())
    }
}

impl Fake {
    /// OS가 녹화를 끊은 상황.
    pub fn emit_record(&self, ev: RecordEvent) {
        let l = self.with(|w| w.capture.record_events.clone());
        if let Some(l) = l {
            l(ev);
        }
    }
}

impl ScreenCapture for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("capture")
    }
    fn windows(&self) -> PalResult<Vec<CaptureWindow>> {
        self.check("capture")?;
        Ok(self.with(|w| w.capture.windows.clone()))
    }
    fn elements(&self, _window: &CaptureWindow) -> PalResult<Vec<Rect>> {
        self.check("capture_elements")?;
        Ok(self.with(|w| w.capture.elements.clone()))
    }
    fn pointer(&self) -> PalResult<Point> {
        Ok(self.with(|w| w.capture.pointer))
    }
    fn move_pointer(&self, to: Point) -> PalResult<()> {
        self.with(|w| w.capture.pointer = to);
        Ok(())
    }
    fn still(&self, target: &CaptureTarget, options: &CaptureOptions) -> PalResult<PixelImage> {
        // 시스템 선택기로 고른 대상은 권한 없이도 찍힌다.
        if !matches!(target, CaptureTarget::Picked(_)) {
            self.check("capture")?;
        }
        self.with(|w| {
            let origin = |id: &DisplayId| {
                w.displays.iter().find(|d| d.id == *id).map(|d| (d.frame, d.scale)).ok_or(PalError::NotFound)
            };
            let c = &mut w.capture;
            c.stills.push((target.clone(), options.clone()));
            if let Some(img) = if c.sequence.len() > 1 { c.sequence.pop_front() } else { c.sequence.front().cloned() } {
                return Ok(img);
            }
            match target {
                CaptureTarget::Display { id, rect } => {
                    let (frame, scale) = origin(id)?;
                    let s = f64::from(scale);
                    let px = |v: f64| (v * s).round().max(0.0) as u32;
                    let f = RectF::from(frame);
                    let r = rect.unwrap_or(f);
                    let (x, y) = (px(r.x - f.x), px(r.y - f.y));
                    let mut out = PixelImage::new(px(r.w), px(r.h), scale);
                    for j in 0..out.h {
                        for i in 0..out.w {
                            let c = match &c.screen {
                                Some(s) if x + i < s.w && y + j < s.h => s.get(x + i, y + j),
                                Some(_) => [0; 4],
                                None => pattern(x + i, y + j),
                            };
                            out.set(i, j, c);
                        }
                    }
                    Ok(out)
                }
                CaptureTarget::Window(id) => {
                    if let Some(i) = c.window_images.get(id) {
                        return Ok(i.clone());
                    }
                    let win = c.windows.iter().find(|w| w.id == *id).ok_or(PalError::NotFound)?;
                    Ok(PixelImage::filled(win.frame.w as u32 * 2, win.frame.h as u32 * 2, 2.0, [200, 100, 50, 255]))
                }
                CaptureTarget::Picked(_) => Ok(PixelImage::filled(200, 100, 2.0, [1, 2, 3, 255])),
            }
        })
    }
    fn pick(&self) -> PalResult<CaptureTarget> {
        self.with(|w| {
            w.capture.picks += 1;
            w.capture.picked.clone().ok_or(PalError::NotFound)
        })
    }
    fn ocr_capabilities(&self) -> Capability {
        self.cap("ocr")
    }
    fn ocr_languages(&self) -> PalResult<Vec<String>> {
        Ok(vec!["ko".into(), "en".into(), "ja".into()])
    }
    fn ocr(&self, image: &PixelImage, _languages: &[String]) -> PalResult<Vec<OcrLine>> {
        self.check("ocr")?;
        Ok(self.with(|w| {
            w.capture.ocr_images.push(image.clone());
            w.capture.ocr.clone()
        }))
    }
    fn codes(&self, _image: &PixelImage) -> PalResult<Vec<CodeHit>> {
        self.check("ocr")?;
        Ok(self.with(|w| w.capture.codes.clone()))
    }
    /// 글자마다 너비 `size/2`인 꽉 찬 상자를 그린다.
    fn rasterize_text(&self, spec: &TextSpec) -> PalResult<PixelImage> {
        let cols = spec.text.lines().map(|l| l.chars().count()).max().unwrap_or(0).max(1) as f64;
        let rows = spec.text.lines().count().max(1) as f64;
        Ok(PixelImage::filled(
            (cols * spec.size / 2.0).ceil() as u32,
            (rows * spec.size * 1.25).ceil() as u32,
            1.0,
            spec.color,
        ))
    }
    fn fonts(&self) -> PalResult<Vec<String>> {
        Ok(vec!["Apple SD Gothic Neo".into(), "Helvetica".into()])
    }
    fn decode_image(&self, _bytes: &[u8]) -> PalResult<PixelImage> {
        self.with(|w| w.capture.decoded.clone().ok_or(PalError::NotFound))
    }
    fn media_capabilities(&self, kind: MediaKind) -> Capability {
        self.cap(match kind {
            MediaKind::Microphone => "microphone",
            MediaKind::Camera => "camera",
        })
    }
    fn record_capabilities(&self) -> Capability {
        self.cap("capture")
    }
    fn record(&self, spec: RecordSpec, events: Listener<RecordEvent>) -> PalResult<Box<dyn Recording>> {
        self.check("record")?;
        std::thread::sleep(self.with(|w| w.capture.record_delay));
        std::fs::write(&spec.path, b"fake mp4").map_err(|e| PalError::Os(e.kind().to_string()))?;
        Ok(self.with(|w| {
            w.capture.recordings.push(spec);
            w.capture.record_events = Some(Arc::new(events));
            Box::new(FakeRecording {
                log: w.capture.record_log.clone(),
                checks: w.capture.record_checks.clone(),
            })
        }))
    }
    fn video_info(&self, path: &Path) -> PalResult<VideoInfo> {
        if !path.exists() {
            return Err(PalError::NotFound);
        }
        self.check("video")?;
        Ok(self.with(|w| w.capture.video))
    }
    fn trim(&self, src: &Path, dst: &Path, start_ms: u64, end_ms: u64) -> PalResult<()> {
        std::fs::copy(src, dst).map_err(|e| PalError::Os(e.kind().to_string()))?;
        self.with(|w| {
            w.capture.trims.push((start_ms, end_ms));
            w.capture.video.duration_ms = end_ms - start_ms;
        });
        Ok(())
    }
    fn video_frames(
        &self,
        _path: &Path,
        _fps: u32,
        _max_width: u32,
        each: &mut dyn FnMut(PixelImage) -> bool,
    ) -> PalResult<()> {
        let frames = self.with(|w| w.capture.video_frames.clone());
        for f in frames {
            if !each(f) {
                break;
            }
        }
        Ok(())
    }
    fn free_bytes(&self, path: &Path) -> PalResult<u64> {
        if !path.exists() {
            return Err(PalError::NotFound);
        }
        Ok(self.with(|w| {
            let c = &w.capture;
            c.free_in.iter().find(|(d, _)| path.starts_with(d)).map_or(c.free_bytes, |(_, n)| *n)
        }))
    }
}
