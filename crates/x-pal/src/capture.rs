//! 화면 캡처·녹화, 글자 인식, 캡처용 매체 처리 (specs/08).
//!
//! 08 §2.3의 `ScreenCapture`·`Ocr`·`MediaInput`을 한 트레이트에 묶었다. 셋 다 캡처 모듈만 쓰고
//! 같은 이미지 형식을 주고받는다. 구현하지 않은 부분은 기본 구현이 `Unsupported`를 돌려준다.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::capability::*;
use crate::geom::{DisplayId, Point, Rect};
use crate::services::Listener;
use crate::unsupported::Unsupported;

/// 소수 좌표 사각형 (논리 픽셀, 전역, 왼쪽 위 원점). 배율 2 화면에서 물리 1픽셀은 0.5다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectF {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
}

impl From<Rect> for RectF {
    fn from(r: Rect) -> Self {
        Self::new(r.x.into(), r.y.into(), r.w.into(), r.h.into())
    }
}

/// RGBA 8비트(알파를 곱하지 않은 값), sRGB, 줄 사이 여백 없음.
#[derive(Clone, PartialEq)]
pub struct PixelImage {
    pub w: u32,
    pub h: u32,
    /// 물리 픽셀 / 논리 픽셀.
    pub scale: f32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for PixelImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PixelImage({}x{} @{})", self.w, self.h, self.scale)
    }
}

impl PixelImage {
    pub fn new(w: u32, h: u32, scale: f32) -> Self {
        Self { w, h, scale, rgba: vec![0; w as usize * h as usize * 4] }
    }
    pub fn filled(w: u32, h: u32, scale: f32, c: [u8; 4]) -> Self {
        Self { w, h, scale, rgba: c.repeat(w as usize * h as usize) }
    }
    pub fn get(&self, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * self.w as usize + x as usize) * 4;
        [self.rgba[i], self.rgba[i + 1], self.rgba[i + 2], self.rgba[i + 3]]
    }
    pub fn set(&mut self, x: u32, y: u32, c: [u8; 4]) {
        let i = (y as usize * self.w as usize + x as usize) * 4;
        self.rgba[i..i + 4].copy_from_slice(&c);
    }
}

/// 캡처할 수 있는 창. 제목은 기록에만 쓰고 로그에 남기지 않는다.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaptureWindow {
    /// OS 창 번호.
    pub id: u32,
    pub pid: i32,
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    pub frame: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CaptureTarget {
    /// 디스플레이 전체 또는 그 안의 전역 사각형.
    Display { id: DisplayId, rect: Option<RectF> },
    /// 다른 창에 가려진 부분도 그 창의 내용으로 채운다.
    Window(u32),
    /// 시스템 선택기로 고른 대상. 값은 PAL이 들고 있는 손잡이다.
    Picked(u64),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptureOptions {
    pub cursor: bool,
    /// 창 캡처의 그림자.
    pub shadow: bool,
    /// 바탕화면 아이콘을 뺀다.
    pub hide_desktop_icons: bool,
    /// X의 창은 언제나 빠진다. 여기 적은 창(고정 창)만 남긴다.
    pub keep_own: Vec<u32>,
}

// ───────────────────────────── 글자·코드 인식 ─────────────────────────────

/// 인식한 한 줄. 좌표는 이미지 픽셀, 왼쪽 위 원점.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OcrLine {
    pub text: String,
    pub rect: RectF,
    /// 글자 범위(유니코드 스칼라 인덱스 시작·끝)별 사각형. 낱말 단위.
    pub words: Vec<(u32, u32, RectF)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CodeHit {
    pub text: String,
    /// `qr`, `ean13` 등.
    pub kind: String,
    pub rect: RectF,
}

// ───────────────────────────── 글자 그리기 ─────────────────────────────

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextSpec {
    pub text: String,
    /// 비어 있으면 시스템 글꼴.
    pub font: String,
    /// 이미지 픽셀.
    pub size: f64,
    pub bold: bool,
    pub color: [u8; 4],
}

// ───────────────────────────── 녹화 ─────────────────────────────

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    #[default]
    H264,
    Hevc,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WebcamShape {
    #[default]
    Circle,
    Rounded,
}

/// 웹캠 합성. 위치와 크기는 영상 크기에 대한 비율이다.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WebcamSpec {
    pub shape: WebcamShape,
    /// 가운데 위치 (0–1).
    pub cx: f64,
    pub cy: f64,
    /// 영상 높이에 대한 지름·높이.
    pub size: f64,
    pub mirror: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordSpec {
    pub target: CaptureTarget,
    pub options: CaptureOptions,
    /// 조각 MP4를 쓸 곳.
    pub path: std::path::PathBuf,
    pub codec: VideoCodec,
    pub fps: u32,
    /// `false`면 논리 크기로 줄인다.
    pub native_scale: bool,
    pub system_audio: bool,
    pub microphone: bool,
    pub webcam: Option<WebcamSpec>,
    /// 클릭·키를 영상에 그린다.
    pub effects: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RecordEvent {
    /// 대상 창이 닫히거나 디스플레이가 분리됐다. 파일은 마무리됐다.
    TargetGone,
    /// 그 밖의 이유로 스트림이 끊겼다.
    Failed(String),
}

/// 영상에 그려질 뿐 저장하지 않는다.
#[derive(Clone, Debug, PartialEq)]
pub enum RecordEffect {
    /// 전역 논리 좌표.
    Click(Point),
    /// 화면에 보일 키 표기 (`⌘C`).
    Key(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoInfo {
    pub duration_ms: u64,
    pub w: u32,
    pub h: u32,
    pub audio_tracks: u32,
}

pub trait Recording: Send + Sync {
    fn pause(&self) -> PalResult<()>;
    fn resume(&self) -> PalResult<()>;
    fn effect(&self, e: RecordEffect);
    /// 대상이 아직 있는지 본다. 없으면 `TargetGone`을 보낸다. 녹화하는 동안 모듈이 1초마다 부른다.
    fn check(&self) {}
    /// 파일을 마무리한다. 두 번 불러도 된다.
    fn stop(&self) -> PalResult<()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Microphone,
    Camera,
}

const REASON: &str = "pal.capture.unsupported";

fn no<T>() -> PalResult<T> {
    Err(PalError::unsupported(REASON))
}

/// 모든 메서드는 블로킹이다. 코어가 블로킹 풀에서 부른다.
pub trait ScreenCapture: Send + Sync {
    /// 화면 읽기 권한·지원 여부.
    fn capabilities(&self) -> Capability;
    /// 화면에 보이는 창, 앞에서 뒤 순서. X의 창은 뺀다.
    fn windows(&self) -> PalResult<Vec<CaptureWindow>> {
        no()
    }
    /// 창 안 UI 요소의 경계 (FR-CAP-012). 읽지 못하면 오류나 빈 목록.
    fn elements(&self, _window: &CaptureWindow) -> PalResult<Vec<Rect>> {
        no()
    }
    fn pointer(&self) -> PalResult<Point> {
        no()
    }
    /// 포인터를 옮긴다. 스크롤은 포인터 아래 창으로 가므로 스크롤 캡처를 시작할 때 한 번 쓴다 (FR-CAP-007).
    fn move_pointer(&self, _to: Point) -> PalResult<()> {
        no()
    }
    fn still(&self, _target: &CaptureTarget, _options: &CaptureOptions) -> PalResult<PixelImage> {
        no()
    }
    /// 시스템 선택기 (FR-CAP-094). 사용자가 취소하면 `NotFound`.
    fn pick(&self) -> PalResult<CaptureTarget> {
        no()
    }

    fn ocr_capabilities(&self) -> Capability {
        Capability::unsupported(REASON)
    }
    fn ocr_languages(&self) -> PalResult<Vec<String>> {
        no()
    }
    fn ocr(&self, _image: &PixelImage, _languages: &[String]) -> PalResult<Vec<OcrLine>> {
        no()
    }
    fn codes(&self, _image: &PixelImage) -> PalResult<Vec<CodeHit>> {
        no()
    }

    /// 투명 바탕에 글자를 그린다. 크기는 글자에 맞는다.
    fn rasterize_text(&self, _spec: &TextSpec) -> PalResult<PixelImage> {
        no()
    }
    fn fonts(&self) -> PalResult<Vec<String>> {
        no()
    }
    /// 임의 형식의 이미지 파일·데이터를 읽는다.
    fn decode_image(&self, _bytes: &[u8]) -> PalResult<PixelImage> {
        no()
    }

    fn media_capabilities(&self, _kind: MediaKind) -> Capability {
        Capability::unsupported(REASON)
    }
    fn record_capabilities(&self) -> Capability {
        Capability::unsupported(REASON)
    }
    fn record(&self, _spec: RecordSpec, _events: Listener<RecordEvent>) -> PalResult<Box<dyn Recording>> {
        no()
    }
    fn video_info(&self, _path: &Path) -> PalResult<VideoInfo> {
        no()
    }
    /// `start_ms..end_ms`만 남긴 파일을 새로 쓴다.
    fn trim(&self, _src: &Path, _dst: &Path, _start_ms: u64, _end_ms: u64) -> PalResult<()> {
        no()
    }
    /// 일정한 간격으로 프레임을 꺼낸다. 콜백이 `false`를 돌려주면 멈춘다.
    fn video_frames(
        &self,
        _path: &Path,
        _fps: u32,
        _max_width: u32,
        _each: &mut dyn FnMut(PixelImage) -> bool,
    ) -> PalResult<()> {
        no()
    }
    /// 그 경로가 있는 볼륨의 여유 공간.
    fn free_bytes(&self, _path: &Path) -> PalResult<u64> {
        no()
    }
}

impl ScreenCapture for Unsupported {
    fn capabilities(&self) -> Capability {
        crate::unsupported::cap()
    }
}
