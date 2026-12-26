//! 영상 파일: 조각 MP4 쓰기, 정보, 자르기, 프레임 꺼내기 (FR-CAP-051, 052, 057, 058).

use std::ffi::c_void;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_av_foundation::*;
use objc2_core_audio_types::{
    AudioStreamBasicDescription, kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::*;
use objc2_core_video::*;
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString, NSURL};
use x_pal::{PalError, PalResult, PixelImage, VideoCodec, VideoInfo};

use super::image::os;
use x_pal::capture_mix::RATE;

const TICKS: i32 = 90_000;
/// 이만큼마다 조각을 써서, 죽어도 그 앞까지는 재생된다.
const FRAGMENT_S: f64 = 2.0;
const AAC: u32 = u32::from_be_bytes(*b"aac ");

#[link(name = "AVFAudio", kind = "framework")]
unsafe extern "C" {
    static AVFormatIDKey: &'static NSString;
    static AVSampleRateKey: &'static NSString;
    static AVNumberOfChannelsKey: &'static NSString;
    static AVEncoderBitRateKey: &'static NSString;
}

pub fn ns_error(what: &str, e: Option<&NSError>) -> PalError {
    // 설명 문장에는 경로가 들어갈 수 있어 코드만 남긴다.
    // 바깥 코드는 대개 "알 수 없음"(-11800)이라 안쪽 오류의 코드도 적는다.
    let mut codes = Vec::new();
    let mut next = e.map(objc2::Message::retain);
    while let Some(e) = next.filter(|_| codes.len() < 4) {
        codes.push(e.code().to_string());
        next = e.underlyingErrors().firstObject();
    }
    os(&format!("{what} {}", if codes.is_empty() { "0".into() } else { codes.join("/") }))
}

fn time(s: f64) -> CMTime {
    // SAFETY: 순수 계산.
    unsafe { CMTime::with_seconds(s, TICKS) }
}

fn secs(t: CMTime) -> f64 {
    // SAFETY: 순수 계산.
    let s = unsafe { t.seconds() };
    if s.is_finite() { s } else { 0.0 }
}

fn url(p: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()))
}

type Settings = Retained<NSDictionary<NSString, AnyObject>>;

fn settings(pairs: &[(&NSString, &AnyObject)]) -> Settings {
    let (k, v): (Vec<&NSString>, Vec<&AnyObject>) = pairs.iter().copied().unzip();
    NSDictionary::from_slices(&k, &v)
}

fn int(v: i64) -> Retained<NSNumber> {
    NSNumber::new_i64(v)
}

/// 프레임워크 상수. macOS 26에서는 모두 있다.
fn konst<T: ?Sized>(v: Option<&'static T>) -> PalResult<&'static T> {
    v.ok_or_else(|| os("AVFoundation 상수"))
}

pub struct EncoderSpec<'a> {
    pub path: &'a Path,
    pub w: usize,
    pub h: usize,
    pub codec: VideoCodec,
    pub fps: u32,
    pub audio: bool,
}

/// 하드웨어 H.264가 받는 크기로 줄이고 짝수로 맞춘다. HEVC는 8K까지.
pub fn fit_size(w: f64, h: f64, codec: VideoCodec) -> (usize, usize) {
    let max = if codec == VideoCodec::H264 { 4096.0 } else { 8192.0 };
    let k = (max / w.max(h)).min(1.0);
    let even = |v: f64| (((v * k / 2.0).round() as usize) * 2).max(2);
    (even(w), even(h))
}

/// 조각 MP4 하나를 쓴다. 시각은 영상 시각(0초부터)이다.
pub struct Encoder {
    writer: Retained<AVAssetWriter>,
    video: Retained<AVAssetWriterInput>,
    adaptor: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    audio: Option<Retained<AVAssetWriterInput>>,
    last: Option<f64>,
}

impl Encoder {
    pub fn new(s: &EncoderSpec) -> PalResult<Self> {
        // 두 배 화소에 두 배 비트를 주지 않는다: 화면은 대부분 멈춰 있다.
        let bits = (s.w * s.h) as f64 * f64::from(s.fps) * if s.codec == VideoCodec::Hevc { 0.05 } else { 0.08 };
        let bits = int(bits.clamp(2e6, 80e6) as i64);
        let (w, h, fps) = (int(s.w as i64), int(s.h as i64), int(s.fps.into()));
        let (aac, rate, ch, abits) = (int(AAC.into()), int(RATE as i64), int(2), int(192_000));
        let bgra = int(kCVPixelFormatType_32BGRA.into());
        // SAFETY: 설정 사전은 문서에 적힌 키와 타입이다. 입력은 시작 전에 모두 붙인다.
        unsafe {
            let codec: &NSString =
                if s.codec == VideoCodec::Hevc { konst(AVVideoCodecTypeHEVC)? } else { konst(AVVideoCodecTypeH264)? };
            let compression = settings(&[
                (konst(AVVideoAverageBitRateKey)?, &bits),
                (konst(AVVideoExpectedSourceFrameRateKey)?, &fps),
                (konst(AVVideoMaxKeyFrameIntervalDurationKey)?, &int(FRAGMENT_S as i64)),
                // 화면 프레임은 간격이 고르지 않다. 재정렬하면 해독 시각이 어긋나 조각을 쓰다 실패한다 (-16341).
                (konst(AVVideoAllowFrameReorderingKey)?, &NSNumber::new_bool(false)),
            ]);
            let v = settings(&[
                (konst(AVVideoCodecKey)?, codec),
                (konst(AVVideoWidthKey)?, &w),
                (konst(AVVideoHeightKey)?, &h),
                (konst(AVVideoCompressionPropertiesKey)?, &compression),
            ]);
            let writer = AVAssetWriter::assetWriterWithURL_fileType_error(&url(s.path), konst(AVFileTypeMPEG4)?)
                .map_err(|e| ns_error("AVAssetWriter", Some(&e)))?;
            writer.setMovieFragmentInterval(time(FRAGMENT_S));
            let video =
                AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(konst(AVMediaTypeVideo)?, Some(&v));
            video.setExpectsMediaDataInRealTime(true);
            let source = settings(&[
                (cf_key(kCVPixelBufferPixelFormatTypeKey), &bgra),
                (cf_key(kCVPixelBufferWidthKey), &w),
                (cf_key(kCVPixelBufferHeightKey), &h),
            ]);
            let adaptor =
                AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(
                    &video,
                    Some(&source),
                );
            writer.addInput(&video);
            let audio = if s.audio {
                let a = settings(&[
                    (AVFormatIDKey, &aac),
                    (AVSampleRateKey, &rate),
                    (AVNumberOfChannelsKey, &ch),
                    (AVEncoderBitRateKey, &abits),
                ]);
                let i = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(
                    konst(AVMediaTypeAudio)?,
                    Some(&a),
                );
                i.setExpectsMediaDataInRealTime(true);
                writer.addInput(&i);
                Some(i)
            } else {
                None
            };
            if !writer.startWriting() {
                return Err(ns_error("startWriting", writer.error().as_deref()));
            }
            writer.startSessionAtSourceTime(time(0.0));
            Ok(Self { writer, video, adaptor, audio, last: None })
        }
    }

    /// 합성에 쓸 새 버퍼.
    pub fn buffer(&self) -> Option<CFRetained<CVPixelBuffer>> {
        let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: 쓰기를 시작했으므로 풀이 있다. 결과는 Create 규칙(+1)이다.
        unsafe {
            let pool = self.adaptor.pixelBufferPool()?;
            CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut out));
            NonNull::new(out).map(|p| CFRetained::from_raw(p))
        }
    }

    pub fn last(&self) -> Option<f64> {
        self.last
    }

    /// 인코더가 밀려 있거나 시각이 앞으로 가지 않으면 버리고 `false`.
    pub fn video(&mut self, buf: &CVPixelBuffer, t: f64) -> PalResult<bool> {
        if self.last.is_some_and(|l| t < l + 0.002) {
            return Ok(false);
        }
        // SAFETY: 세션이 열려 있고 시각이 증가한다.
        unsafe {
            if !self.video.isReadyForMoreMediaData() {
                return self.check().map(|()| false);
            }
            if !self.adaptor.appendPixelBuffer_withPresentationTime(buf, time(t)) {
                return Err(ns_error("영상 쓰기", self.writer.error().as_deref()));
            }
        }
        self.last = Some(t);
        Ok(true)
    }

    pub fn audio_ready(&self) -> bool {
        // SAFETY: 상태 조회.
        self.audio.as_ref().is_some_and(|a| unsafe { a.isReadyForMoreMediaData() })
    }

    /// 교차 스테레오 48 kHz 조각. `at`은 표본 위치다.
    pub fn audio(&mut self, at: i64, samples: &[f32]) -> PalResult<()> {
        let Some(a) = &self.audio else { return Ok(()) };
        let buf = pcm_buffer(at, samples)?;
        // SAFETY: 세션이 열려 있고 표본 위치가 증가한다.
        if unsafe { a.appendSampleBuffer(&buf) } {
            Ok(())
        } else {
            // SAFETY: 상태 조회.
            Err(ns_error("소리 쓰기", unsafe { self.writer.error() }.as_deref()))
        }
    }

    fn check(&self) -> PalResult<()> {
        // SAFETY: 상태 조회.
        unsafe {
            if self.writer.status() == AVAssetWriterStatus::Failed {
                return Err(ns_error("AVAssetWriter", self.writer.error().as_deref()));
            }
        }
        Ok(())
    }

    /// `end`초에서 끝낸다.
    pub fn finish(self, end: f64) -> PalResult<()> {
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move || {
            let _ = tx.send(());
        });
        // SAFETY: 더 쓰는 스레드가 없다(self를 소비한다).
        unsafe {
            if self.writer.status() != AVAssetWriterStatus::Writing {
                return Err(ns_error("AVAssetWriter", self.writer.error().as_deref()));
            }
            self.video.markAsFinished();
            if let Some(a) = &self.audio {
                a.markAsFinished();
            }
            self.writer.endSessionAtSourceTime(time(end));
            self.writer.finishWritingWithCompletionHandler(&done);
        }
        rx.recv_timeout(Duration::from_secs(60)).map_err(|_| PalError::Timeout)?;
        // SAFETY: 상태 조회.
        if unsafe { self.writer.status() } == AVAssetWriterStatus::Completed {
            Ok(())
        } else {
            // SAFETY: 상태 조회.
            Err(ns_error("finishWriting", unsafe { self.writer.error() }.as_deref()))
        }
    }
}

/// CFString 상수를 NSString으로 (무료 연결).
fn cf_key(k: &'static objc2_core_foundation::CFString) -> &'static NSString {
    // SAFETY: CFString과 NSString은 같은 객체다.
    unsafe { &*(k as *const _ as *const NSString) }
}

fn pcm_buffer(at: i64, samples: &[f32]) -> PalResult<CFRetained<CMSampleBuffer>> {
    let mut asbd = AudioStreamBasicDescription {
        mSampleRate: RATE,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: 8,
        mFramesPerPacket: 1,
        mBytesPerFrame: 8,
        mChannelsPerFrame: 2,
        mBitsPerChannel: 32,
        mReserved: 0,
    };
    let len = std::mem::size_of_val(samples);
    let frames = (samples.len() / 2) as isize;
    if frames == 0 {
        return Err(os("빈 소리"));
    }
    // SAFETY: 각 Create 호출의 출력은 +1이고 바로 감싼다. 블록 버퍼는 len 바이트를 스스로 할당한다.
    unsafe {
        let mut fmt: *const CMAudioFormatDescription = std::ptr::null();
        CMAudioFormatDescriptionCreate(
            None,
            NonNull::from(&mut asbd),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            None,
            NonNull::from(&mut fmt),
        );
        let fmt = NonNull::new(fmt.cast_mut()).ok_or_else(|| os("CMAudioFormatDescription"))?;
        let fmt = CFRetained::from_raw(fmt);
        let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
        // kCMBlockBufferAssureMemoryNowFlag
        CMBlockBuffer::create_with_memory_block(
            None,
            std::ptr::null_mut(),
            len,
            None,
            std::ptr::null(),
            0,
            len,
            1,
            NonNull::from(&mut block),
        );
        let block = CFRetained::from_raw(NonNull::new(block).ok_or_else(|| os("CMBlockBuffer"))?);
        let src = NonNull::from(samples).cast::<c_void>();
        if CMBlockBuffer::replace_data_bytes(src, &block, 0, len) != 0 {
            return Err(os("CMBlockBuffer"));
        }
        let timing = CMSampleTimingInfo {
            duration: CMTime::new(1, RATE as i32),
            presentationTimeStamp: CMTime::new(at, RATE as i32),
            decodeTimeStamp: kCMTimeInvalid,
        };
        let size = 8usize;
        let mut out: *mut CMSampleBuffer = std::ptr::null_mut();
        CMSampleBuffer::create_ready(
            None,
            Some(&block),
            Some(&fmt),
            frames,
            1,
            &timing,
            1,
            &size,
            NonNull::from(&mut out),
        );
        NonNull::new(out).map(|p| CFRetained::from_raw(p)).ok_or_else(|| os("CMSampleBuffer"))
    }
}

// ───────────────────────────── 읽기 ─────────────────────────────

fn asset(path: &Path) -> PalResult<Retained<AVAsset>> {
    if !path.is_file() {
        return Err(PalError::NotFound);
    }
    // SAFETY: 있는 파일의 URL.
    Ok(unsafe { AVAsset::assetWithURL(&url(path)) })
}

/// 블로킹 조회다. 우리 파일만 읽고 코어의 블로킹 풀에서 부르므로 비동기 변형이 필요 없다.
#[allow(deprecated)]
fn tracks(a: &AVAsset, ty: &AVMediaType) -> Retained<NSArray<AVAssetTrack>> {
    // SAFETY: 살아 있는 자산의 조회.
    unsafe { a.tracksWithMediaType(ty) }
}

fn video_track(a: &AVAsset) -> PalResult<Retained<AVAssetTrack>> {
    // SAFETY: 프레임워크가 제공하는 상수.
    let ty = konst(unsafe { AVMediaTypeVideo })?;
    tracks(a, ty).firstObject().ok_or_else(|| os("영상 트랙 없음"))
}

pub fn info(path: &Path) -> PalResult<VideoInfo> {
    autoreleasepool(|_| {
        let a = asset(path)?;
        let t = video_track(&a)?;
        // SAFETY: 블로킹 조회.
        unsafe {
            let s = t.naturalSize();
            Ok(VideoInfo {
                duration_ms: (secs(a.duration()) * 1000.0).round() as u64,
                w: s.width as u32,
                h: s.height as u32,
                audio_tracks: tracks(&a, konst(AVMediaTypeAudio)?).len() as u32,
            })
        }
    })
}

/// 다시 인코딩하지 않고 자른다.
pub fn trim(src: &Path, dst: &Path, start_ms: u64, end_ms: u64) -> PalResult<()> {
    if end_ms <= start_ms {
        return Err(os("자를 구간"));
    }
    autoreleasepool(|_| {
        let a = asset(src)?;
        let _ = std::fs::remove_file(dst);
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move || {
            let _ = tx.send(());
        });
        // SAFETY: 시작 전에 설정을 마치고, 끝날 때까지 세션을 쥐고 있다.
        unsafe {
            let s = AVAssetExportSession::exportSessionWithAsset_presetName(&a, AVAssetExportPresetPassthrough)
                .ok_or_else(|| os("AVAssetExportSession"))?;
            s.setOutputURL(Some(&url(dst)));
            s.setOutputFileType(Some(konst(AVFileTypeMPEG4)?));
            let (from, to) = (start_ms as f64 / 1000.0, end_ms as f64 / 1000.0);
            s.setTimeRange(CMTimeRange { start: time(from), duration: time(to - from) });
            s.exportAsynchronouslyWithCompletionHandler(&done);
            // 길이 제한이 없는 녹화이므로 오래 기다린다.
            rx.recv_timeout(Duration::from_secs(3600)).map_err(|_| PalError::Timeout)?;
            if s.status() == AVAssetExportSessionStatus::Completed {
                Ok(())
            } else {
                Err(ns_error("자르기", s.error().as_deref()))
            }
        }
    })
}

/// `1/fps`초마다 그 시각에 보이던 프레임을 넘긴다. 화면이 멈춰 프레임이 없던 구간은 앞 프레임을 되풀이한다.
pub fn frames(path: &Path, fps: u32, max_width: u32, each: &mut dyn FnMut(PixelImage) -> bool) -> PalResult<()> {
    let a = asset(path)?;
    let track = video_track(&a)?;
    let bgra = int(kCVPixelFormatType_32BGRA.into());
    // SAFETY: 디코딩 설정은 문서에 적힌 키와 타입이다. 읽기를 시작하기 전에 출력을 붙인다.
    let (reader, out, total) = unsafe {
        let r = AVAssetReader::assetReaderWithAsset_error(&a).map_err(|e| ns_error("AVAssetReader", Some(&e)))?;
        let s = settings(&[(cf_key(kCVPixelBufferPixelFormatTypeKey), &bgra)]);
        let o = AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(&track, Some(&s));
        o.setAlwaysCopiesSampleData(false);
        r.addOutput(&o);
        if !r.startReading() {
            return Err(ns_error("startReading", r.error().as_deref()));
        }
        (r, o, secs(a.duration()))
    };
    let step = 1.0 / f64::from(fps.max(1));
    let mut next = 0.0;
    let mut held: Option<PixelImage> = None;
    loop {
        // 프레임마다 임시 객체를 비운다.
        let got = autoreleasepool(|_| {
            // SAFETY: 읽는 중인 출력. 표본은 이 블록 안에서만 쓴다.
            unsafe {
                let s = out.copyNextSampleBuffer()?;
                let t = secs(s.presentation_time_stamp());
                Some((t, s.image_buffer().map(|b| read_bgra(&b, max_width))))
            }
        });
        let Some((t, img)) = got else { break };
        let Some(img) = img else { continue };
        let img = img?;
        while next + 1e-6 < t {
            // 첫 프레임이 0초보다 늦으면 그 프레임으로 채운다.
            if !each(held.clone().unwrap_or_else(|| img.clone())) {
                // SAFETY: 읽기를 그만둔다.
                unsafe { reader.cancelReading() };
                return Ok(());
            }
            next += step;
        }
        held = Some(img);
    }
    // SAFETY: 상태 조회.
    if unsafe { reader.status() } == AVAssetReaderStatus::Failed {
        // SAFETY: 상태 조회.
        return Err(ns_error("영상 읽기", unsafe { reader.error() }.as_deref()));
    }
    let Some(last) = held else { return Err(os("프레임 없음")) };
    loop {
        if !each(last.clone()) {
            return Ok(());
        }
        next += step;
        if next + step / 2.0 > total {
            return Ok(());
        }
    }
}

/// 잠근 동안만 유효한 BGRA 바이트를 빌려 준다.
pub fn with_bgra<R>(b: &CVPixelBuffer, write: bool, f: impl FnOnce(*mut u8, usize, usize, usize) -> R) -> PalResult<R> {
    if CVPixelBufferGetPixelFormatType(b) != kCVPixelFormatType_32BGRA {
        return Err(os("픽셀 형식"));
    }
    let flags = if write { CVPixelBufferLockFlags(0) } else { CVPixelBufferLockFlags::ReadOnly };
    // SAFETY: 잠금과 풀기의 짝이 맞고, 주소는 그 사이에만 쓴다.
    unsafe {
        if CVPixelBufferLockBaseAddress(b, flags) != 0 {
            return Err(os("CVPixelBufferLock"));
        }
        let p = CVPixelBufferGetBaseAddress(b) as *mut u8;
        let r = f(p, CVPixelBufferGetBytesPerRow(b), CVPixelBufferGetWidth(b), CVPixelBufferGetHeight(b));
        CVPixelBufferUnlockBaseAddress(b, flags);
        Ok(r)
    }
}

/// BGRA 버퍼를 RGBA로 읽으며 `max_width`에 맞춰 줄인다 (영역 평균).
pub fn read_bgra(b: &CVPixelBuffer, max_width: u32) -> PalResult<PixelImage> {
    with_bgra(b, false, |p, stride, w, h| {
        let ow = w.min(max_width.max(1) as usize);
        let oh = ((h as f64 * ow as f64 / w as f64).round() as usize).max(1);
        let mut out = PixelImage::new(ow as u32, oh as u32, 1.0);
        for y in 0..oh {
            let (y0, y1) = (y * h / oh, ((y + 1) * h).div_ceil(oh).min(h));
            for x in 0..ow {
                let (x0, x1) = (x * w / ow, ((x + 1) * w).div_ceil(ow).min(w));
                let mut sum = [0u32; 3];
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        // SAFETY: sx < w, sy < h이고 한 줄은 stride ≥ w*4 바이트다.
                        let px = unsafe { std::slice::from_raw_parts(p.add(sy * stride + sx * 4), 3) };
                        for c in 0..3 {
                            sum[c] += u32::from(px[c]);
                        }
                    }
                }
                let n = ((y1 - y0) * (x1 - x0)) as u32;
                out.set(x as u32, y as u32, [(sum[2] / n) as u8, (sum[1] / n) as u8, (sum[0] / n) as u8, 255]);
            }
        }
        out
    })
}

/// 준비될 때까지 잠깐 기다린다 (끝낼 때만 쓴다).
pub fn wait(mut ready: impl FnMut() -> bool, max: Duration) -> bool {
    let end = Instant::now() + max;
    while !ready() {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("x-pal-cap-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    pub fn solid(e: &Encoder, c: [u8; 3]) -> CFRetained<CVPixelBuffer> {
        let b = e.buffer().unwrap();
        with_bgra(&b, true, |p, stride, w, h| {
            for y in 0..h {
                for x in 0..w {
                    // SAFETY: 잠근 버퍼 안이다.
                    unsafe { p.add(y * stride + x * 4).cast::<[u8; 4]>().write([c[2], c[1], c[0], 255]) };
                }
            }
        })
        .unwrap();
        b
    }

    /// 1초는 빨강, 1초는 초록, 1초는 파랑.
    fn sample(path: &Path, codec: VideoCodec, audio: bool) {
        let mut e = Encoder::new(&EncoderSpec { path, w: 320, h: 240, codec, fps: 30, audio }).unwrap();
        for i in 0..90 {
            let c = [[220, 0, 0], [0, 220, 0], [0, 0, 220]][i / 30];
            let b = solid(&e, c);
            assert!(wait(|| e.video(&b, i as f64 / 30.0).unwrap(), Duration::from_secs(5)));
            if audio {
                assert!(wait(|| e.audio_ready(), Duration::from_secs(5)));
                let tone: Vec<f32> = (0..3200).map(|n| (n as f32 * 0.05).sin() * 0.3).collect();
                e.audio(i as i64 * 1600, &tone).unwrap();
            }
        }
        e.finish(3.0).unwrap();
    }

    fn near(p: [u8; 4], c: [u8; 3]) -> bool {
        p.iter().zip(c).all(|(a, b)| a.abs_diff(b) < 40)
    }

    #[test]
    fn fr_cap_051_h264_and_hevc_files_are_playable() {
        let d = dir("codec");
        for (codec, name) in [(VideoCodec::H264, "a.mp4"), (VideoCodec::Hevc, "b.mp4")] {
            let p = d.join(name);
            sample(&p, codec, true);
            let i = info(&p).unwrap();
            assert_eq!((i.w, i.h, i.audio_tracks), (320, 240, 1));
            assert!((2950..=3050).contains(&i.duration_ms), "{i:?}");
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn fr_cap_057_trim_keeps_the_chosen_range() {
        let d = dir("trim");
        let (a, b) = (d.join("a.mp4"), d.join("b.mp4"));
        sample(&a, VideoCodec::H264, false);
        trim(&a, &b, 1100, 1900).unwrap();
        let i = info(&b).unwrap();
        assert!((750..=850).contains(&i.duration_ms), "{i:?}");
        let mut seen = Vec::new();
        frames(&b, 10, 320, &mut |f| {
            seen.push(f.get(100, 100));
            true
        })
        .unwrap();
        // 가운데 1초(초록)만 남는다. 앞 키프레임의 색이 새지 않는다.
        assert!(near(seen[seen.len() / 2], [0, 220, 0]), "{seen:?}");
        assert!(trim(&a, &b, 500, 500).is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn fr_cap_052_frames_come_at_a_steady_rate() {
        let d = dir("frames");
        let p = d.join("a.mp4");
        // 화면이 멈춘 구간: 0초와 2초에만 프레임이 있다.
        let mut e =
            Encoder::new(&EncoderSpec { path: &p, w: 320, h: 240, codec: VideoCodec::H264, fps: 30, audio: false })
                .unwrap();
        let (r, b) = (solid(&e, [220, 0, 0]), solid(&e, [0, 0, 220]));
        assert!(e.video(&r, 0.0).unwrap());
        assert!(!e.video(&b, 0.0).unwrap(), "시각이 앞으로 가지 않으면 버린다");
        assert!(wait(|| e.video(&b, 2.0).unwrap(), Duration::from_secs(5)));
        e.finish(3.0).unwrap();
        let mut seen = Vec::new();
        frames(&p, 10, 160, &mut |f| {
            assert_eq!((f.w, f.h), (160, 120));
            seen.push(f.get(80, 60));
            true
        })
        .unwrap();
        assert!((29..=31).contains(&seen.len()), "{}", seen.len());
        assert!(near(seen[5], [220, 0, 0]) && near(seen[19], [220, 0, 0]) && near(seen[25], [0, 0, 220]));
        let mut n = 0;
        frames(&p, 10, 160, &mut |_| {
            n += 1;
            n < 3
        })
        .unwrap();
        assert_eq!(n, 3, "그만두라면 멈춘다");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn fr_cap_058_unfinished_file_plays_up_to_the_last_fragment() {
        let d = dir("crash");
        let p = d.join("a.mp4");
        let mut e =
            Encoder::new(&EncoderSpec { path: &p, w: 320, h: 240, codec: VideoCodec::H264, fps: 30, audio: false })
                .unwrap();
        for i in 0..240 {
            let b = solid(&e, [(i % 200) as u8, 0, 0]);
            assert!(wait(|| e.video(&b, i as f64 / 30.0).unwrap(), Duration::from_secs(5)));
        }
        // 마무리하지 않은 채로 파일만 떠 낸다: 이 순간 죽었을 때 디스크에 남는 것이다.
        let copy = d.join("copy.mp4");
        assert!(
            wait(
                || { std::fs::copy(&p, &copy).is_ok() && info(&copy).is_ok_and(|i| i.duration_ms >= 3500) },
                Duration::from_secs(10)
            ),
            "{:?}",
            info(&copy)
        );
        let mut n = 0;
        frames(&copy, 10, 160, &mut |_| {
            n += 1;
            true
        })
        .unwrap();
        assert!(n >= 30);
        drop(e);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn sizes_are_even_and_capped() {
        assert_eq!(fit_size(1001.0, 701.0, VideoCodec::H264), (1002, 702));
        assert_eq!(fit_size(6016.0, 3384.0, VideoCodec::H264), (4096, 2304));
        assert_eq!(fit_size(6016.0, 3384.0, VideoCodec::Hevc), (6016, 3384));
        assert_eq!(fit_size(1.0, 1.0, VideoCodec::H264), (2, 2));
    }

    #[test]
    fn missing_or_broken_files_are_errors() {
        assert_eq!(info(Path::new("/none.mp4")), Err(PalError::NotFound));
        let d = dir("broken");
        std::fs::write(d.join("x.mp4"), b"nope").unwrap();
        assert!(info(&d.join("x.mp4")).is_err());
        let _ = std::fs::remove_dir_all(d);
    }
}
