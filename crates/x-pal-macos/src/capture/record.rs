//! 녹화 (FR-CAP-050–060): SCStream → 합성 → 인코더.
//!
//! 프레임·소리·효과는 모두 한 직렬 큐에서 처리한다. 화면이 멈춰 있으면 프레임이 오지 않으므로
//! 마지막 프레임을 쥐고 있다가 필요한 때 다시 쓴다.

use std::collections::VecDeque;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained, DispatchTime};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::*;
use objc2_core_media::*;
use objc2_core_video::*;
use objc2_foundation::{NSDictionary, NSError, NSNumber, NSString};
use objc2_screen_capture_kit::*;
use parking_lot::Mutex;
use x_pal::*;

use super::image::{rasterize, rect, srgb, to_cg};
use super::sck::{Moved, Picks, sck_error, source, window_frame};
use super::video::{Encoder, EncoderSpec, fit_size, ns_error, wait, with_bgra};
use x_pal::capture_mix::{Mixer, Timeline, to_stereo};

/// 물결이 퍼지는 시간과 키 표기가 남는 시간.
const RIPPLE_S: f64 = 0.5;
const KEYS_S: f64 = 1.5;
/// 화면이 멈춰 있어도 이만큼마다 한 프레임을 써서 조각이 디스크에 남게 한다.
const HEARTBEAT_S: f64 = 1.0;

fn now() -> f64 {
    // SAFETY: 호스트 시계 조회. SCK와 AVCapture의 표본 시각이 이 시계를 쓴다.
    unsafe { CMClock::host_time_clock().time().seconds() }
}

/// 화면에 잠깐 그리는 것.
#[derive(Default)]
struct Effects {
    ripples: Vec<(f64, f64, f64)>,
    keys: VecDeque<(f64, String)>,
    label: Option<(String, PixelImage)>,
}

impl Effects {
    fn expire(&mut self, t: f64) {
        self.ripples.retain(|r| t - r.0 < RIPPLE_S);
        if self.keys.back().is_some_and(|k| t - k.0 >= KEYS_S) {
            self.keys.clear();
            self.label = None;
        }
    }
    fn live(&self) -> bool {
        !self.ripples.is_empty() || !self.keys.is_empty()
    }
    fn key(&mut self, t: f64, k: String) {
        // 이어 누른 키는 한 줄에 여섯 개까지 보인다.
        self.keys.push_back((t, k));
        while self.keys.len() > 6 {
            self.keys.pop_front();
        }
    }
    fn text(&self) -> String {
        self.keys.iter().map(|k| k.1.as_str()).collect::<Vec<_>>().join("  ")
    }
}

/// 한 직렬 큐만 만지지만 정지·일시 정지가 다른 스레드에서 오므로 잠금 안에 둔다.
struct Session {
    enc: Option<Encoder>,
    line: Timeline,
    mixer: Option<Mixer>,
    last: Option<CFRetained<CVPixelBuffer>>,
    webcam: Option<WebcamSpec>,
    cam: Option<CFRetained<CGImage>>,
    fx: Effects,
    fps: f64,
    system_audio: bool,
    window: Option<u32>,
    /// 스트림이 끝난 이유. 한 번만 알린다.
    ended: bool,
    ticking: bool,
}

// SAFETY: 담긴 CF/ObjC 객체는 스레드에 묶이지 않고, Mutex가 한 번에 한 스레드만 들인다.
unsafe impl Send for Session {}

impl Session {
    fn compose(&mut self) -> bool {
        self.webcam.is_some() || self.fx.live()
    }

    /// 마지막 화면을 `t`(호스트 시각)에 쓴다.
    fn emit(&mut self, t: f64) -> PalResult<()> {
        let Some(at) = self.line.map(t) else { return Ok(()) };
        self.fx.expire(t);
        let compose = self.compose();
        let (Some(enc), Some(screen)) = (&mut self.enc, &self.last) else { return Ok(()) };
        if compose && let Some(out) = enc.buffer() {
            draw(screen, &out, self.webcam.as_ref().zip(self.cam.as_deref()), &mut self.fx, t)?;
            return enc.video(&out, at).map(drop);
        }
        enc.video(screen, at).map(drop)
    }

    fn screen(&mut self, b: CFRetained<CVPixelBuffer>, t: f64) -> PalResult<()> {
        self.last = Some(b);
        if !self.line.paused() {
            self.line.begin(t);
        }
        self.emit(t)
    }

    /// 새 프레임이 없어도 이어 가야 하면 마지막 프레임을 다시 쓴다.
    fn beat(&mut self, t: f64, every: f64) -> PalResult<()> {
        match (self.line.map(t), self.enc.as_ref().and_then(|e| e.last())) {
            (Some(at), Some(l)) if at - l >= every => self.emit(t),
            _ => Ok(()),
        }
    }

    fn sound(&mut self, mic: bool, samples: &[f32], t: f64) -> PalResult<()> {
        let Some(at) = self.line.map(t) else { return Ok(()) };
        let (Some(m), Some(enc)) = (&mut self.mixer, &mut self.enc) else { return Ok(()) };
        m.push(usize::from(mic && self.system_audio), at, samples);
        if enc.audio_ready()
            && let Some((p, s)) = m.take()
        {
            enc.audio(p, &s)?;
        }
        Ok(())
    }

    fn finish(&mut self) -> PalResult<()> {
        let t = now();
        let end = self.line.end(t);
        // 마지막 화면이 끝까지 보이게 한 프레임을 더 쓴다.
        let tail = end - 1.0 / self.fps;
        if let (Some(enc), Some(b)) = (&mut self.enc, &self.last)
            && enc.last().is_some_and(|l| tail > l)
        {
            wait(|| enc.video(b, tail).unwrap_or(true), Duration::from_secs(1));
        }
        self.last = None;
        let Some(mut enc) = self.enc.take() else { return Ok(()) };
        if let Some((p, s)) = self.mixer.as_mut().and_then(|m| m.finish(end))
            && wait(|| enc.audio_ready(), Duration::from_secs(1))
        {
            let _ = enc.audio(p, &s);
        }
        enc.finish(end)
    }
}

/// 화면을 베끼고 그 위에 웹캠·물결·키를 그린다. 좌표는 출력 픽셀, 물결은 0–1 비율이다.
fn draw(
    src: &CVPixelBuffer,
    dst: &CVPixelBuffer,
    cam: Option<(&WebcamSpec, &CGImage)>,
    fx: &mut Effects,
    t: f64,
) -> PalResult<()> {
    let label = fx.text();
    with_bgra(src, false, |s, ss, sw, sh| {
        with_bgra(dst, true, |d, ds, w, h| {
            for y in 0..h.min(sh) {
                // SAFETY: 두 버퍼 모두 잠겨 있고, 복사 길이는 각 줄의 폭을 넘지 않는다.
                unsafe { std::ptr::copy_nonoverlapping(s.add(y * ss), d.add(y * ds), w.min(sw) * 4) };
            }
            // SAFETY: 잠긴 버퍼 위의 문맥. 이 블록이 끝나기 전에 버려진다.
            let ctx = unsafe {
                CGBitmapContextCreate(
                    d.cast(),
                    w,
                    h,
                    8,
                    ds,
                    srgb().as_deref(),
                    CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
                )
            };
            let c = ctx.as_deref();
            if c.is_none() {
                return;
            }
            let (wf, hf) = (w as f64, h as f64);
            if let Some((spec, img)) = cam {
                draw_webcam(c, spec, img, wf, hf);
            }
            let unit = hf.min(wf);
            for (t0, x, y) in &fx.ripples {
                let k = ((t - t0) / RIPPLE_S).clamp(0.0, 1.0);
                let r = unit * (0.008 + 0.022 * k);
                CGContext::set_rgb_stroke_color(c, 1.0, 0.75, 0.0, 1.0 - k);
                CGContext::set_line_width(c, unit * 0.004);
                CGContext::stroke_ellipse_in_rect(c, rect(x * wf - r, (1.0 - y) * hf - r, 2.0 * r, 2.0 * r));
            }
            if label.is_empty() {
                return;
            }
            if fx.label.as_ref().is_none_or(|(l, _)| *l != label) {
                let spec = TextSpec {
                    text: label.clone(),
                    font: String::new(),
                    size: (unit * 0.045).max(14.0),
                    bold: true,
                    color: [255; 4],
                };
                fx.label = rasterize(&spec).ok().map(|i| (label.clone(), i));
            }
            if let Some(img) = fx.label.as_ref().and_then(|(_, i)| Some((i, to_cg(i).ok()?))) {
                let (tw, th) = (f64::from(img.0.w), f64::from(img.0.h));
                let pad = th * 0.4;
                let (bw, bh) = (tw + 2.0 * pad, th + pad);
                let (bx, by) = ((wf - bw) / 2.0, hf * 0.06);
                // SAFETY: 변환 없음. 모서리 반지름은 짧은 변의 절반을 넘지 않는다.
                let path =
                    unsafe { CGPath::with_rounded_rect(rect(bx, by, bw, bh), bh * 0.25, bh * 0.25, std::ptr::null()) };
                CGContext::set_rgb_fill_color(c, 0.0, 0.0, 0.0, 0.65);
                CGContext::add_path(c, Some(&path));
                CGContext::fill_path(c);
                CGContext::draw_image(c, rect(bx + pad, by + pad / 2.0, tw, th), Some(&img.1));
            }
        })
    })?
}

fn draw_webcam(c: Option<&CGContext>, s: &WebcamSpec, img: &CGImage, w: f64, h: f64) {
    let side = s.size * w.min(h);
    // 위치는 영상 크기에 대한 비율이고 가장자리를 넘지 않게 당긴다.
    let pad = 0.02 * w.min(h);
    let x = (s.cx * w - side / 2.0).clamp(pad, (w - side - pad).max(pad));
    let y = ((1.0 - s.cy) * h - side / 2.0).clamp(pad, (h - side - pad).max(pad));
    let r = rect(x, y, side, side);
    let corner = if s.shape == WebcamShape::Circle { side / 2.0 } else { side * 0.12 };
    // SAFETY: 변환 없음. 모서리 반지름은 변의 절반을 넘지 않는다.
    let path = unsafe { CGPath::with_rounded_rect(r, corner, corner, std::ptr::null()) };
    CGContext::save_g_state(c);
    CGContext::add_path(c, Some(&path));
    CGContext::clip(c);
    // 짧은 변을 꽉 채우고 넘치는 부분은 자른다.
    let (iw, ih) = (CGImage::width(Some(img)) as f64, CGImage::height(Some(img)) as f64);
    let k = side / iw.min(ih).max(1.0);
    let (dw, dh) = (iw * k, ih * k);
    if s.mirror {
        CGContext::translate_ctm(c, 2.0 * x + side, 0.0);
        CGContext::scale_ctm(c, -1.0, 1.0);
    }
    CGContext::draw_image(c, rect(x + (side - dw) / 2.0, y + (side - dh) / 2.0, dw, dh), Some(img));
    CGContext::restore_g_state(c);
}

struct Shared {
    st: Mutex<Session>,
    events: Listener<RecordEvent>,
    queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: 디스패치 큐는 스레드에 안전하다. 나머지는 Mutex와 Send + Sync 콜백이다.
unsafe impl Send for Shared {}
// SAFETY: 위와 같다.
unsafe impl Sync for Shared {}

impl Shared {
    fn run(self: &Arc<Self>, f: impl FnOnce(&mut Session) -> PalResult<()>) {
        let failed = {
            let mut st = self.st.lock();
            if st.ended {
                return;
            }
            let r = f(&mut st);
            st.ended |= r.is_err();
            r.err()
        };
        if let Some(e) = failed {
            (self.events)(RecordEvent::Failed(e.to_string()));
        }
    }

    fn end(&self, ev: RecordEvent) {
        if !std::mem::replace(&mut self.st.lock().ended, true) {
            (self.events)(ev);
        }
    }

    fn sample(self: &Arc<Self>, s: &CMSampleBuffer, ty: SCStreamOutputType) {
        // SAFETY: 콜백 동안 유효한 표본이다. 필요한 것은 retain한다.
        let t = unsafe { s.presentation_time_stamp().seconds() };
        match ty {
            SCStreamOutputType::Screen => {
                // 바뀐 것이 없다는 알림에는 이미지가 없다.
                // SAFETY: 위와 같다.
                match unsafe { s.image_buffer() } {
                    Some(b) => self.run(|st| st.screen(b, t)),
                    None => self.run(|st| st.beat(now(), HEARTBEAT_S)),
                }
            }
            ty => {
                let Some((channels, rate)) = pcm(s) else { return };
                let samples = to_stereo(&channels, rate);
                self.run(|st| {
                    st.sound(ty == SCStreamOutputType::Microphone, &samples, t)?;
                    st.beat(now(), HEARTBEAT_S)
                });
            }
        }
    }

    /// 창이 닫히면 스트림은 조용히 멈추고 표본도 오지 않는다. 그래서 표본과 상관없이 확인한다.
    fn check_window(&self) {
        let Some(id) = self.st.lock().window else { return };
        if window_frame(id).is_none() {
            self.end(RecordEvent::TargetGone);
        }
    }

    /// 효과가 살아 있는 동안만 프레임을 이어 쓴다. 끝나면 스스로 멈춘다.
    fn tick(self: Arc<Self>) {
        self.run(|st| st.beat(now(), 1.0 / 60.0));
        let step = {
            let mut st = self.st.lock();
            // 끝난 물결·키를 지운 화면을 한 번 더 쓰고 멈춘다.
            st.ticking = !st.ended && st.fx.live();
            if !st.ticking {
                return;
            }
            1.0 / st.fps.min(30.0)
        };
        let me = self.clone();
        let when = DispatchTime::try_from(Duration::from_secs_f64(step)).unwrap_or(DispatchTime::NOW);
        let _ = self.queue.after(when, move || me.tick());
    }
}

/// 표본을 채널별 f32로 꺼낸다.
fn pcm(s: &CMSampleBuffer) -> Option<(Vec<Vec<f32>>, f64)> {
    // SAFETY: 형식 설명과 버퍼 목록은 이 함수가 끝날 때까지 쥔 객체의 것이다. 목록 버퍼는 채널 8개까지 넉넉하다.
    unsafe {
        let fmt = s.format_description()?;
        let d = *CMAudioFormatDescriptionGetStreamBasicDescription(&fmt).as_ref()?;
        let mut raw = [0u64; 40];
        let list = raw.as_mut_ptr() as *mut AudioBufferList;
        let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
        let e = s.audio_buffer_list_with_retained_block_buffer(
            std::ptr::null_mut(),
            list,
            std::mem::size_of_val(&raw),
            None,
            None,
            0,
            &mut block,
        );
        let _hold = CFRetained::from_raw(std::ptr::NonNull::new(block)?);
        if e != 0 || d.mFormatID != kAudioFormatLinearPCM {
            return None;
        }
        let n = (*list).mNumberBuffers as usize;
        let bufs = std::slice::from_raw_parts((*list).mBuffers.as_ptr(), n.min(8));
        let float = d.mFormatFlags & kAudioFormatFlagIsFloat != 0;
        let mut out: Vec<Vec<f32>> = Vec::new();
        for b in bufs {
            let ch = b.mNumberChannels.max(1) as usize;
            if b.mData.is_null() {
                return None;
            }
            let v: Vec<f32> = match (float, d.mBitsPerChannel) {
                (true, 32) => std::slice::from_raw_parts(b.mData as *const f32, b.mDataByteSize as usize / 4).to_vec(),
                (false, 16) => std::slice::from_raw_parts(b.mData as *const i16, b.mDataByteSize as usize / 2)
                    .iter()
                    .map(|x| f32::from(*x) / 32768.0)
                    .collect(),
                _ => return None,
            };
            for c in 0..ch {
                out.push(v.iter().skip(c).step_by(ch).copied().collect());
            }
        }
        Some((out, d.mSampleRate))
    }
}

define_class!(
    // SAFETY: NSObject는 상속 조건이 없고 Drop을 구현하지 않는다.
    #[unsafe(super(NSObject))]
    #[name = "XCaptureStreamOutput"]
    #[ivars = Arc<Shared>]
    struct Output;

    // SAFETY: 요구 사항이 없다.
    unsafe impl NSObjectProtocol for Output {}

    // SAFETY: 메서드 시그니처가 헤더와 같다.
    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn sample(&self, _stream: &SCStream, s: &CMSampleBuffer, ty: SCStreamOutputType) {
            autoreleasepool(|_| self.ivars().sample(s, ty));
        }
    }

    // SAFETY: 메서드 시그니처가 헤더와 같다.
    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _stream: &SCStream, error: &NSError) {
            self.ivars().end(match error.code() {
                // NoWindowList, NoDisplayList, NoCaptureSource
                -3815..=-3813 => RecordEvent::TargetGone,
                c => RecordEvent::Failed(format!("ScreenCaptureKit {c}")),
            });
        }
    }

    // SAFETY: 메서드 시그니처가 헤더와 같다.
    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for Output {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn webcam(&self, _output: &AVCaptureOutput, s: &CMSampleBuffer, _c: &AVCaptureConnection) {
            autoreleasepool(|_| {
                // SAFETY: 콜백 동안 유효한 표본이다.
                let img = unsafe { s.image_buffer() }
                    .and_then(|b| super::video::read_bgra(&b, 960).ok())
                    .and_then(|i| to_cg(&i).ok());
                if let Some(img) = img {
                    self.ivars().run(|st| {
                        st.cam = Some(img);
                        // 화면이 멈춰 있어도 웹캠은 움직인다.
                        let every = 0.9 / st.fps.min(30.0);
                        st.beat(now(), every)
                    });
                }
            });
        }
    }
);

pub struct MacRecording {
    shared: Arc<Shared>,
    stream: Moved<Retained<SCStream>>,
    camera: Option<Moved<Retained<AVCaptureSession>>>,
    _output: Moved<Retained<Output>>,
    frame: RectF,
    window: Option<u32>,
    stopped: Mutex<Option<PalResult<()>>>,
}

// SAFETY: 스트림과 세션의 시작·정지는 스레드에 안전하고, 나머지 상태는 Mutex 안에 있다.
unsafe impl Sync for MacRecording {}

fn start_camera(out: &Retained<Output>, queue: &DispatchQueue) -> PalResult<Retained<AVCaptureSession>> {
    // SAFETY: 시작 전에 구성을 마친다. 대리자는 녹화 객체가 쥐고 있다.
    unsafe {
        let ty = AVMediaTypeVideo.ok_or_else(|| super::image::os("AVMediaTypeVideo"))?;
        if AVCaptureDevice::authorizationStatusForMediaType(ty) != AVAuthorizationStatus::Authorized {
            return Err(PalError::Blocked {
                reason: x_i18n::LocalizedText::new("pal.macos.camera"),
                remedy: Remedy::GrantPermission(Permission::Camera),
            });
        }
        let dev = AVCaptureDevice::defaultDeviceWithMediaType(ty).ok_or(PalError::NotFound)?;
        let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&dev).map_err(|e| ns_error("웹캠", Some(&e)))?;
        let s = AVCaptureSession::new();
        let o = AVCaptureVideoDataOutput::new();
        let key: &NSString = &*(kCVPixelBufferPixelFormatTypeKey as *const _ as *const NSString);
        let fmt = NSNumber::new_u32(kCVPixelFormatType_32BGRA);
        let set: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::from_slices(&[key], &[fmt.as_ref()]);
        o.setVideoSettings(Some(&set));
        o.setAlwaysDiscardsLateVideoFrames(true);
        o.setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(&**out)), Some(queue));
        if !s.canAddInput(&input) || !s.canAddOutput(&o) {
            return Err(super::image::os("AVCaptureSession"));
        }
        s.addInput(&input);
        s.addOutput(&o);
        s.startRunning();
        Ok(s)
    }
}

pub fn start(picks: &Picks, spec: RecordSpec, events: Listener<RecordEvent>) -> PalResult<MacRecording> {
    let src = source(picks, &spec.target, &spec.options)?;
    let k = if spec.native_scale { src.scale } else { 1.0 };
    let (w, h) = fit_size(src.frame.w * k, src.frame.h * k, spec.codec);
    let audio = spec.system_audio || spec.microphone;
    let enc = Encoder::new(&EncoderSpec { path: &spec.path, w, h, codec: spec.codec, fps: spec.fps, audio })?;
    let queue = DispatchQueue::new("x.capture.record", DispatchQueueAttr::SERIAL);
    let window = match spec.target {
        CaptureTarget::Window(id) => Some(id),
        _ => None,
    };
    let shared = Arc::new(Shared {
        st: Mutex::new(Session {
            enc: Some(enc),
            line: Timeline::default(),
            mixer: audio.then(|| Mixer::new(usize::from(spec.system_audio) + usize::from(spec.microphone))),
            last: None,
            webcam: spec.webcam,
            cam: None,
            fx: Effects::default(),
            fps: f64::from(spec.fps),
            system_audio: spec.system_audio,
            window,
            ended: false,
            ticking: false,
        }),
        events,
        queue: queue.clone(),
    });
    let out = Output::alloc().set_ivars(shared.clone());
    // SAFETY: NSObject의 init.
    let out: Retained<Output> = unsafe { msg_send![super(out), init] };
    // SAFETY: 설정을 마친 뒤 스트림을 만들고, 출력 객체는 녹화 객체가 쥐고 있다.
    let stream = unsafe {
        let c = SCStreamConfiguration::new();
        c.setWidth(w);
        c.setHeight(h);
        c.setMinimumFrameInterval(CMTime::new(1, spec.fps as i32));
        c.setPixelFormat(kCVPixelFormatType_32BGRA);
        c.setColorSpaceName(kCGColorSpaceSRGB);
        c.setQueueDepth(8);
        c.setShowsCursor(spec.options.cursor);
        c.setIgnoreShadowsSingleWindow(!spec.options.shadow);
        if let Some(r) = src.crop {
            c.setSourceRect(r);
        }
        c.setCapturesAudio(spec.system_audio);
        c.setExcludesCurrentProcessAudio(true);
        c.setSampleRate(48_000);
        c.setChannelCount(2);
        c.setCaptureMicrophone(spec.microphone);
        let s = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &src.filter,
            &c,
            Some(ProtocolObject::from_ref(&*out)),
        );
        let mut types = vec![SCStreamOutputType::Screen];
        types.extend(spec.system_audio.then_some(SCStreamOutputType::Audio));
        types.extend(spec.microphone.then_some(SCStreamOutputType::Microphone));
        for ty in types {
            s.addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*out), ty, Some(&queue))
                .map_err(|e| sck_error(Some(&e)))?;
        }
        s
    };
    let camera = if spec.webcam.is_some() { Some(Moved(start_camera(&out, &queue)?)) } else { None };
    let rec = MacRecording {
        shared,
        stream: Moved(stream),
        camera,
        _output: Moved(out),
        frame: src.frame,
        window,
        stopped: Mutex::new(None),
    };
    // SAFETY: 구성을 마친 스트림.
    let started = wait_for(|b| unsafe { rec.stream.0.startCaptureWithCompletionHandler(Some(b)) });
    if let Err(e) = started {
        rec.stop_camera();
        return Err(e);
    }
    Ok(rec)
}

/// 완료 콜백(`NSError?`)을 기다린다.
fn wait_for(f: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> PalResult<()> {
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |e: *mut NSError| {
        // SAFETY: 콜백 동안 유효하거나 NULL이다.
        let _ = tx.send(unsafe { e.as_ref() }.map(|e| sck_error(Some(e))));
    });
    f(&done);
    match rx.recv_timeout(Duration::from_secs(15)) {
        Ok(None) => Ok(()),
        Ok(Some(e)) => Err(e),
        Err(_) => Err(PalError::Timeout),
    }
}

impl MacRecording {
    fn stop_camera(&self) {
        if let Some(c) = &self.camera {
            // SAFETY: 어느 스레드에서나 멈출 수 있다.
            unsafe { c.0.stopRunning() };
        }
    }
}

impl Recording for MacRecording {
    fn check(&self) {
        self.shared.check_window();
    }

    fn pause(&self) -> PalResult<()> {
        self.shared.st.lock().line.pause(now());
        Ok(())
    }

    fn resume(&self) -> PalResult<()> {
        self.shared.run(|st| {
            let t = now();
            st.line.resume(t);
            // 멈춘 동안 바뀐 화면에서 이어 간다.
            if st.last.is_some() {
                st.line.begin(t);
            }
            st.emit(t)
        });
        Ok(())
    }

    fn effect(&self, e: RecordEffect) {
        let t = now();
        let start = {
            let mut st = self.shared.st.lock();
            match e {
                RecordEffect::Click(p) => {
                    let f = match self.window.and_then(window_frame) {
                        Some(r) => RectF::from(r),
                        None => self.frame,
                    };
                    let (x, y) = ((f64::from(p.x) - f.x) / f.w, (f64::from(p.y) - f.y) / f.h);
                    if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
                        return;
                    }
                    st.fx.ripples.push((t, x, y));
                }
                RecordEffect::Key(k) => st.fx.key(t, k),
            }
            !std::mem::replace(&mut st.ticking, true)
        };
        if start {
            let s = self.shared.clone();
            self.shared.queue.exec_async(move || s.tick());
        }
    }

    fn stop(&self) -> PalResult<()> {
        let mut done = self.stopped.lock();
        if let Some(r) = &*done {
            return r.clone();
        }
        // SAFETY: 이미 멈춘 스트림이면 오류만 돌려준다.
        let _ = wait_for(|b| unsafe { self.stream.0.stopCaptureWithCompletionHandler(Some(b)) });
        self.stop_camera();
        let r = {
            let mut st = self.shared.st.lock();
            st.ended = true;
            st.finish()
        };
        *done = Some(r.clone());
        r
    }
}

impl Drop for MacRecording {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::super::video::tests::{dir, solid};
    use super::super::video::{frames, info};
    use super::*;

    /// 스트림 없이 세션만 만든다: 화면·소리·웹캠은 합성한 것을 넣는다.
    fn session(path: &std::path::Path, webcam: Option<WebcamSpec>, sources: usize) -> Session {
        let enc =
            Encoder::new(&EncoderSpec { path, w: 640, h: 360, codec: VideoCodec::H264, fps: 30, audio: sources > 0 })
                .unwrap();
        Session {
            enc: Some(enc),
            line: Timeline::default(),
            mixer: (sources > 0).then(|| Mixer::new(sources)),
            last: None,
            webcam,
            cam: None,
            fx: Effects::default(),
            fps: 30.0,
            system_audio: sources > 0,
            window: None,
            ended: false,
            ticking: false,
        }
    }

    fn pump(st: &mut Session, c: [u8; 3], from: usize, to: usize, t0: f64) {
        for i in from..to {
            let b = solid(st.enc.as_ref().unwrap(), c);
            // 실시간보다 빨리 넣으므로 인코더가 따라올 틈을 준다.
            let before = st.enc.as_ref().unwrap().last();
            for _ in 0..500 {
                st.screen(b.clone(), t0 + i as f64 / 30.0).unwrap();
                if st.enc.as_ref().unwrap().last() != before || st.line.paused() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn fr_cap_056_pause_leaves_no_gap_in_the_file() {
        let d = dir("pause");
        let p = d.join("a.mp4");
        let mut st = session(&p, None, 0);
        // 끝 시각은 호스트 시계로 정해지므로 1초 전에 시작한 것으로 만든다.
        let t0 = now() - 11.0;
        pump(&mut st, [200, 0, 0], 0, 30, t0);
        st.line.pause(t0 + 1.0);
        pump(&mut st, [0, 200, 0], 30, 40, t0);
        st.line.resume(t0 + 10.0);
        pump(&mut st, [0, 0, 200], 300, 330, t0);
        st.line.pause(t0 + 11.0);
        st.finish().unwrap();
        let i = info(&p).unwrap();
        assert!((1900..=2100).contains(&i.duration_ms), "{i:?}");
        let mut green = 0;
        frames(&p, 10, 64, &mut |f| {
            green += u32::from(f.get(30, 20)[1] > 100);
            true
        })
        .unwrap();
        assert_eq!(green, 0, "멈춘 동안의 화면은 들어가지 않는다");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn fr_cap_059_060_webcam_and_effects_are_drawn_into_the_frame() {
        let d = dir("compose");
        let cam = WebcamSpec { shape: WebcamShape::Circle, cx: 0.9, cy: 0.9, size: 0.25, mirror: true };
        let st = session(&d.join("a.mp4"), Some(cam), 0);
        let enc = st.enc.as_ref().unwrap();
        let (src, dst) = (solid(enc, [40, 40, 40]), enc.buffer().unwrap());
        // 왼쪽 절반은 초록, 오른쪽 절반은 파랑인 웹캠.
        let mut img = PixelImage::filled(80, 60, 1.0, [0, 0, 255, 255]);
        for y in 0..60 {
            (0..40).for_each(|x| img.set(x, y, [0, 255, 0, 255]));
        }
        let img = to_cg(&img).unwrap();
        let mut fx = Effects::default();
        fx.ripples.push((0.0, 0.25, 0.25));
        fx.key(0.0, "⌘C".into());
        draw(&src, &dst, Some((&cam, &img)), &mut fx, 0.25).unwrap();
        let out = super::super::video::read_bgra(&dst, 640).unwrap();
        // 웹캠: 오른쪽 아래, 좌우가 뒤집혀 왼쪽이 파랑이다.
        let (cx, cy) = (640 - 7 - 45, 360 - 7 - 45);
        assert_eq!(out.get(cx - 20, cy), [0, 0, 255, 255]);
        assert_eq!(out.get(cx + 20, cy), [0, 255, 0, 255]);
        assert_eq!(out.get(cx + 43, cy + 43), [40, 40, 40, 255], "원 바깥은 화면이다");
        // 물결: (160, 90)을 중심으로 한 고리.
        let r = (360.0 * (0.008 + 0.022 * 0.5)) as u32;
        assert!(out.get(160 + r, 90)[0] > 100 && out.get(160, 90) == [40, 40, 40, 255]);
        // 키: 아래쪽 가운데에 흰 글자.
        let white = (280..360).flat_map(|x| (300..340).map(move |y| (x, y))).filter(|(x, y)| out.get(*x, *y)[0] > 220);
        assert!(white.count() > 10);
        // 시간이 지나면 사라진다.
        fx.expire(0.6);
        assert!(fx.ripples.is_empty() && fx.live());
        fx.expire(2.0);
        assert!(!fx.live());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn fr_cap_053_system_sound_and_microphone_share_one_track() {
        let d = dir("audio");
        let p = d.join("a.mp4");
        let mut st = session(&p, None, 2);
        let (t0, began) = (now() - 1.0, std::time::Instant::now());
        for i in 0..30 {
            pump(&mut st, [90, 90, 90], i, i + 1, t0);
            let t = t0 + i as f64 / 30.0;
            st.sound(false, &[0.2; 3200], t).unwrap();
            st.sound(true, &[0.1; 3200], t).unwrap();
        }
        st.finish().unwrap();
        let spent = began.elapsed().as_millis() as u64;
        let i = info(&p).unwrap();
        assert_eq!(i.audio_tracks, 1);
        // 끝낸 시각까지가 길이다. 인코더가 느리면 그만큼 길다.
        assert!((950..=1300 + spent).contains(&i.duration_ms), "{i:?}");
        let _ = std::fs::remove_dir_all(d);
    }

    /// 실제 화면을 5초 녹화한다. 화면 기록 권한이 필요하고 화면 내용이 파일에 담기므로 평소에는 돌리지 않는다.
    /// 프레임 재정렬이 켜져 있으면 여기서만 실패한다. 합성 프레임으로는 재현되지 않았다.
    #[test]
    #[ignore = "실기: 화면 기록 권한 필요"]
    fn device_records_the_real_screen() {
        for native_scale in [true, false] {
            let path = std::env::temp_dir().join(format!("x-rec-live-{}-{native_scale}.mp4", std::process::id()));
            let id = crate::displays::read_displays().unwrap()[0].id.clone();
            let (tx, rx) = mpsc::channel();
            let spec = RecordSpec {
                target: CaptureTarget::Display { id, rect: None },
                options: CaptureOptions { cursor: true, ..Default::default() },
                path: path.clone(),
                codec: VideoCodec::H264,
                fps: 60,
                native_scale,
                system_audio: false,
                microphone: false,
                webcam: None,
                effects: false,
            };
            let rec = start(&Picks::default(), spec, Box::new(move |e| drop(tx.send(e)))).unwrap();
            let early = rx.recv_timeout(Duration::from_secs(5));
            assert!(early.is_err(), "native={native_scale} {early:?}");
            rec.stop().unwrap();
            let i = super::super::video::info(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            println!("native={native_scale} {i:?}");
        }
    }
}
