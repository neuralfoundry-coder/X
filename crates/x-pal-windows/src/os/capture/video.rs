//! Media Foundation: 조각 MP4 쓰기, 길이·크기 조회, 자르기, 프레임 꺼내기 (FR-CAP-051, 052, 057, 058).

use std::path::Path;
use std::sync::OnceLock;

use windows::Win32::Media::MediaFoundation::*;
use windows::core::{GUID, HSTRING};
use x_pal::capture_mix::{RATE, to_stereo};
use x_pal::{PalError, PalResult, PixelImage, VideoCodec, VideoInfo};

use super::super::{com, os_err};
use crate::compose::{Frame, fit_into, fit_size, resize};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const ALL: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
const SOURCE: u32 = MF_SOURCE_READER_MEDIASOURCE.0 as u32;

/// 프로세스에서 한 번 켜고 끄지 않는다.
pub fn startup() -> windows::core::Result<()> {
    static ON: OnceLock<windows::core::Result<()>> = OnceLock::new();
    com();
    // SAFETY: 정적 인자. 종료는 프로세스와 함께 한다.
    ON.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }).clone()
}

pub fn attributes(n: u32) -> windows::core::Result<IMFAttributes> {
    let mut a = None;
    // SAFETY: 출력 포인터 하나.
    unsafe { MFCreateAttributes(&mut a, n) }?;
    a.ok_or_else(windows::core::Error::empty)
}

fn pair(a: u32, b: u32) -> u64 {
    u64::from(a) << 32 | u64::from(b)
}

fn media_type(major: &GUID, sub: &GUID) -> windows::core::Result<IMFMediaType> {
    // SAFETY: 새 객체에 값을 넣는다.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, major)?;
        t.SetGUID(&MF_MT_SUBTYPE, sub)?;
        Ok(t)
    }
}

/// 위 줄부터 담은 BGRA. 간격을 양수로 적지 않으면 아래 줄부터로 읽는다.
fn bgra_type(w: u32, h: u32, fps: u32) -> windows::core::Result<IMFMediaType> {
    let t = media_type(&MFMediaType_Video, &MFVideoFormat_RGB32)?;
    // SAFETY: 새 객체에 값을 넣는다.
    unsafe {
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        t.SetUINT32(&MF_MT_DEFAULT_STRIDE, w * 4)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    }
    Ok(t)
}

fn pcm_type(channels: u32, rate: u32) -> windows::core::Result<IMFMediaType> {
    let t = media_type(&MFMediaType_Audio, &MFAudioFormat_Float)?;
    // SAFETY: 새 객체에 값을 넣는다.
    unsafe {
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32)?;
        t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, channels * 4)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, channels * 4 * rate)?;
    }
    Ok(t)
}

fn hns(t: f64) -> i64 {
    (t * 1e7).round() as i64
}

fn sample(bytes: &[u8], at: f64, len: f64) -> windows::core::Result<IMFSample> {
    // SAFETY: 새 버퍼를 잠근 동안 그 크기만큼 쓴다.
    unsafe {
        let b = MFCreateMemoryBuffer(bytes.len() as u32)?;
        let mut p = std::ptr::null_mut();
        b.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        b.Unlock()?;
        b.SetCurrentLength(bytes.len() as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&b)?;
        s.SetSampleTime(hns(at))?;
        s.SetSampleDuration(hns(len))?;
        Ok(s)
    }
}

pub struct EncoderSpec<'a> {
    pub path: &'a Path,
    pub w: u32,
    pub h: u32,
    pub codec: VideoCodec,
    pub fps: u32,
    pub audio: bool,
}

/// 조각 MP4 하나를 쓴다. 시각은 영상 시각(0초부터)이다.
pub struct Encoder {
    writer: IMFSinkWriter,
    video: u32,
    audio: Option<u32>,
    pub w: u32,
    pub h: u32,
    frame: f64,
    last: Option<f64>,
}

impl Encoder {
    pub fn new(s: &EncoderSpec) -> PalResult<Self> {
        Self::open(s).map_err(os_err("영상 인코더"))
    }

    fn open(s: &EncoderSpec) -> windows::core::Result<Self> {
        startup()?;
        // 두 배 화소에 두 배 비트를 주지 않는다: 화면은 대부분 멈춰 있다.
        let k = if s.codec == VideoCodec::Hevc { 0.05 } else { 0.08 };
        let bits = (f64::from(s.w) * f64::from(s.h) * f64::from(s.fps) * k).clamp(2e6, 80e6) as u32;
        let sub = if s.codec == VideoCodec::Hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };
        // SAFETY: 문서에 적힌 속성과 타입이다. 스트림은 쓰기 시작 전에 모두 붙인다.
        unsafe {
            let a = attributes(2)?;
            a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_FMPEG4)?;
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(s.path), None, &a)?;
            let out = media_type(&MFMediaType_Video, &sub)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bits)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, pair(s.w, s.h))?;
            out.SetUINT64(&MF_MT_FRAME_RATE, pair(s.fps, 1))?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            // 키 프레임이 2초마다 있어야 중간에 끊겨도 앞부분이 남는다.
            out.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, s.fps * 2)?;
            let video = writer.AddStream(&out)?;
            writer.SetInputMediaType(video, &bgra_type(s.w, s.h, s.fps)?, None)?;
            let audio = if s.audio {
                let out = media_type(&MFMediaType_Audio, &MFAudioFormat_AAC)?;
                out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
                out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                // 192 kbps. 인코더는 정해진 네 값만 받는다.
                out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000)?;
                let i = writer.AddStream(&out)?;
                writer.SetInputMediaType(i, &pcm_type(2, RATE as u32)?, None)?;
                Some(i)
            } else {
                None
            };
            writer.BeginWriting()?;
            Ok(Self { writer, video, audio, w: s.w, h: s.h, frame: 1.0 / f64::from(s.fps), last: None })
        }
    }

    pub fn last(&self) -> Option<f64> {
        self.last
    }

    /// 시각이 앞으로 가지 않으면 버린다. 크기는 만들 때의 것이어야 한다.
    pub fn video(&mut self, f: &Frame, t: f64) -> PalResult<()> {
        if self.last.is_some_and(|l| t < l + 0.002) {
            return Ok(());
        }
        // SAFETY: 쓰기를 시작했고 시각이 증가한다.
        let r = sample(&f.px, t, self.frame).and_then(|s| unsafe { self.writer.WriteSample(self.video, &s) });
        r.map_err(os_err("영상 쓰기"))?;
        self.last = Some(t);
        Ok(())
    }

    /// 교차 스테레오 48 kHz 조각. `at`은 표본 위치다.
    pub fn audio(&mut self, at: i64, samples: &[f32]) -> PalResult<()> {
        let Some(i) = self.audio else { return Ok(()) };
        let bytes: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        let r = sample(&bytes, at as f64 / RATE, (samples.len() / 2) as f64 / RATE)
            // SAFETY: 쓰기를 시작했고 표본 위치가 증가한다.
            .and_then(|s| unsafe { self.writer.WriteSample(i, &s) });
        r.map_err(os_err("소리 쓰기"))
    }

    pub fn finish(self) -> PalResult<()> {
        // SAFETY: 더 쓰는 스레드가 없다(self를 소비한다).
        unsafe { self.writer.Finalize() }.map_err(os_err("영상 마무리"))
    }
}

// ───────────────────────────── 읽기 ─────────────────────────────

pub struct Reader(IMFSourceReader);

/// 화면에 보이는 부분. 인코더는 크기를 16의 배수로 늘려 두기도 한다.
fn visible(t: &IMFMediaType, w: u32, h: u32) -> (u32, u32) {
    let mut b = [0u8; 16];
    // SAFETY: MFVideoArea는 16바이트이고 뒤의 8바이트가 크기다.
    if unsafe { t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut b, None) }.is_err() {
        return (w, h);
    }
    let at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    (at(8).clamp(1, w), at(12).clamp(1, h))
}

impl Reader {
    fn attrs() -> windows::core::Result<IMFAttributes> {
        startup()?;
        let a = attributes(1)?;
        // SAFETY: 새 객체에 값을 넣는다. 색 변환을 읽기 객체에 맡긴다.
        unsafe { a.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) }?;
        Ok(a)
    }

    pub fn open(path: &Path) -> PalResult<Self> {
        if !path.is_file() {
            return Err(PalError::NotFound);
        }
        let r = Self::attrs()
            // SAFETY: 있는 파일의 경로.
            .and_then(|a| unsafe { MFCreateSourceReaderFromURL(&HSTRING::from(path), &a) })
            .map_err(os_err("영상 열기"))?;
        Self::ready(r)
    }

    pub fn from_source(s: &IMFMediaSource) -> PalResult<Self> {
        let r = Self::attrs()
            // SAFETY: 살아 있는 원본.
            .and_then(|a| unsafe { MFCreateSourceReaderFromMediaSource(s, &a) })
            .map_err(os_err("영상 열기"))?;
        Self::ready(r)
    }

    fn ready(r: IMFSourceReader) -> PalResult<Self> {
        let set = || -> windows::core::Result<()> {
            // SAFETY: 읽기 전에 출력을 고른다.
            unsafe {
                r.SetStreamSelection(ALL, false)?;
                r.SetStreamSelection(VIDEO, true)?;
                r.SetCurrentMediaType(VIDEO, None, &media_type(&MFMediaType_Video, &MFVideoFormat_RGB32)?)
            }
        };
        set().map_err(os_err("영상 형식"))?;
        Ok(Self(r))
    }

    fn size(&self) -> windows::core::Result<(u32, u32, IMFMediaType)> {
        // SAFETY: 출력을 고른 스트림의 조회.
        unsafe {
            let t = self.0.GetCurrentMediaType(VIDEO)?;
            let s = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
            Ok(((s >> 32) as u32, s as u32, t))
        }
    }

    fn duration(&self) -> f64 {
        // SAFETY: 원본의 조회.
        let v = unsafe { self.0.GetPresentationAttribute(SOURCE, &MF_PD_DURATION) };
        v.ok().and_then(|v| u64::try_from(&v).ok()).map_or(0.0, |d| d as f64 / 1e7)
    }

    fn audio_tracks(&self) -> u32 {
        (0..64)
            // SAFETY: 없는 스트림이면 오류다.
            .map_while(|i| unsafe { self.0.GetNativeMediaType(i, 0) }.ok())
            // SAFETY: 살아 있는 형식의 조회.
            .filter(|t| unsafe { t.GetMajorType() }.is_ok_and(|m| m == MFMediaType_Audio))
            .count() as u32
    }

    /// 다음 표본: (시각, 표본). 끝이면 `None`.
    fn next(&mut self, stream: u32) -> windows::core::Result<Option<(f64, IMFSample)>> {
        loop {
            let (mut flags, mut t, mut s) = (0u32, 0i64, None);
            // SAFETY: 동기 방식의 읽기. 출력 포인터들은 호출 동안 살아 있다.
            unsafe { self.0.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut t), Some(&mut s)) }?;
            if let Some(s) = s {
                return Ok(Some((t as f64 / 1e7, s)));
            }
            if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32 != 0 {
                return Ok(None);
            }
        }
    }

    /// 다음 프레임. 끝이면 `None`.
    pub fn video(&mut self) -> PalResult<Option<(f64, Frame)>> {
        let mut get = || -> windows::core::Result<Option<(f64, Frame)>> {
            let Some((t, s)) = self.next(VIDEO)? else { return Ok(None) };
            let (w, h, ty) = self.size()?;
            let (vw, vh) = visible(&ty, w, h);
            // SAFETY: 잠근 동안 전체 길이 안에서만 읽는다.
            unsafe {
                let b = s.ConvertToContiguousBuffer()?;
                let (mut p, mut n) = (std::ptr::null_mut(), 0);
                b.Lock(&mut p, None, Some(&mut n))?;
                let px = std::slice::from_raw_parts(p, n as usize);
                let row = w as usize * 4;
                // 간격이 음수면 아래 줄부터 들어 있다. 적혀 있지 않으면 RGB의 기본인 아래부터다.
                let up = ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(true, |s| (s as i32) < 0);
                let f = if up && px.len() >= row * h as usize {
                    let v: Vec<u8> = px[..row * h as usize].chunks_exact(row.max(1)).rev().flatten().copied().collect();
                    Frame::from_rows(&v, row, vw, vh, None)
                } else {
                    Frame::from_rows(px, row, vw, vh, None)
                };
                b.Unlock()?;
                f.map(|f| Some((t, f))).ok_or_else(windows::core::Error::empty)
            }
        };
        get().map_err(os_err("영상 읽기"))
    }

    /// 소리를 실수 PCM으로 읽게 한다: (채널, 표본율).
    fn select_audio(&self) -> windows::core::Result<(usize, f64)> {
        // SAFETY: 읽기 전에 출력을 고른다.
        unsafe {
            self.0.SetStreamSelection(VIDEO, false)?;
            self.0.SetStreamSelection(AUDIO, true)?;
            self.0.SetCurrentMediaType(AUDIO, None, &media_type(&MFMediaType_Audio, &MFAudioFormat_Float)?)?;
            let t = self.0.GetCurrentMediaType(AUDIO)?;
            let ch = t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?.max(1);
            Ok((ch as usize, f64::from(t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?)))
        }
    }

    fn pcm(&mut self) -> windows::core::Result<Option<(f64, Vec<f32>)>> {
        let Some((t, s)) = self.next(AUDIO)? else { return Ok(None) };
        // SAFETY: 잠근 동안 전체 길이 안에서만 읽는다.
        unsafe {
            let b = s.ConvertToContiguousBuffer()?;
            let (mut p, mut n) = (std::ptr::null_mut(), 0);
            b.Lock(&mut p, None, Some(&mut n))?;
            let bytes = std::slice::from_raw_parts(p, n as usize);
            let v = bytes.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
            b.Unlock()?;
            Ok(Some((t, v)))
        }
    }
}

pub fn info(path: &Path) -> PalResult<VideoInfo> {
    let r = Reader::open(path)?;
    let (w, h, t) = r.size().map_err(os_err("영상 형식"))?;
    let (w, h) = visible(&t, w, h);
    Ok(VideoInfo { duration_ms: (r.duration() * 1000.0).round() as u64, w, h, audio_tracks: r.audio_tracks() })
}

/// 고른 구간을 다시 인코딩한다. 키 프레임이 아닌 곳에서도 정확히 시작한다.
pub fn trim(src: &Path, dst: &Path, start_ms: u64, end_ms: u64) -> PalResult<()> {
    if end_ms <= start_ms {
        return Err(PalError::Os("자를 구간".into()));
    }
    let (from, to) = (start_ms as f64 / 1000.0, end_ms as f64 / 1000.0);
    let mut video = Reader::open(src)?;
    let (w, h, t) = video.size().map_err(os_err("영상 형식"))?;
    let (w, h) = visible(&t, w, h);
    // SAFETY: 살아 있는 형식의 조회.
    let native = unsafe { video.0.GetNativeMediaType(VIDEO, 0) }.map_err(os_err("영상 형식"))?;
    // SAFETY: 위와 같다.
    let (sub, rate) = unsafe { (native.GetGUID(&MF_MT_SUBTYPE), native.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0)) };
    let codec = if sub.is_ok_and(|s| s == MFVideoFormat_HEVC) { VideoCodec::Hevc } else { VideoCodec::H264 };
    let fps = ((rate >> 32) as f64 / (rate as u32).max(1) as f64).round().clamp(1.0, 240.0) as u32;
    let fps = if rate == 0 { 30 } else { fps };
    let has_audio = video.audio_tracks() > 0;
    let (ew, eh) = fit_size(w.into(), h.into(), codec);
    let _ = std::fs::remove_file(dst);
    let mut enc = Encoder::new(&EncoderSpec { path: dst, w: ew, h: eh, codec, fps, audio: has_audio })?;
    let mut sound = if has_audio {
        let r = Reader::open(src)?;
        let f = r.select_audio().map_err(os_err("소리 형식"))?;
        Some((r, f))
    } else {
        None
    };
    let mut mix = x_pal::capture_mix::Mixer::new(1);
    // 소리를 `until`(영상 시각)까지 쓴다. 두 트랙을 번갈아 써야 쓰는 쪽이 기다리지 않는다.
    let mut write_sound = |enc: &mut Encoder, until: f64| -> PalResult<()> {
        while let Some((r, (ch, rate))) = &mut sound {
            let Some((t, v)) = r.pcm().map_err(os_err("소리 읽기"))? else {
                sound = None;
                break;
            };
            let planes: Vec<Vec<f32>> = (0..*ch).map(|c| v.iter().skip(c).step_by(*ch).copied().collect()).collect();
            let mut s = to_stereo(&planes, *rate);
            // 앞뒤로 넘친 표본을 버린다.
            let skip = (((from - t) * RATE).ceil().max(0.0) as usize * 2).min(s.len());
            let keep = (((to - t) * RATE).floor().max(0.0) as usize * 2).min(s.len());
            s.truncate(keep);
            if skip < s.len() {
                mix.push(0, t.max(from) - from, &s[skip..]);
                if let Some((at, s)) = mix.take() {
                    enc.audio(at, &s)?;
                }
            }
            if t >= to {
                sound = None;
            } else if t - from >= until {
                break;
            }
        }
        Ok(())
    };
    // 자르기 시작점에 보이던 프레임은 그보다 앞의 것이다.
    let mut held: Option<Frame> = None;
    while let Some((t, f)) = video.video()? {
        if t >= to {
            break;
        }
        let f = fit_into(f, ew, eh);
        if t <= from {
            held = Some(f);
            continue;
        }
        if let Some(h) = held.take() {
            enc.video(&h, 0.0)?;
        }
        enc.video(&f, t - from)?;
        write_sound(&mut enc, t - from)?;
    }
    if let Some(h) = held.take() {
        enc.video(&h, 0.0)?;
    }
    write_sound(&mut enc, f64::MAX)?;
    if enc.last().is_none() {
        return Err(PalError::Os("프레임 없음".into()));
    }
    enc.finish()
}

/// `1/fps`초마다 그 시각에 보이던 프레임을 넘긴다. 화면이 멈춰 프레임이 없던 구간은 앞 프레임을 되풀이한다.
pub fn frames(path: &Path, fps: u32, max_width: u32, each: &mut dyn FnMut(PixelImage) -> bool) -> PalResult<()> {
    let mut r = Reader::open(path)?;
    let total = r.duration();
    let step = 1.0 / f64::from(fps.max(1));
    let small = |mut f: Frame| {
        if max_width > 0 && f.w > max_width {
            let h = (u64::from(f.h) * u64::from(max_width) / u64::from(f.w)).max(1) as u32;
            f = Frame { px: resize(&f.px, f.w, f.h, max_width, h), w: max_width, h };
        }
        // RGB32의 넷째 바이트에는 뜻이 없다.
        f.px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
        f.into_image(1.0)
    };
    let (mut next, mut held) = (0.0, None::<PixelImage>);
    while let Some((t, f)) = r.video()? {
        let img = small(f);
        while next + 1e-6 < t {
            // 첫 프레임이 0초보다 늦으면 그 프레임으로 채운다.
            if !each(held.clone().unwrap_or_else(|| img.clone())) {
                return Ok(());
            }
            next += step;
        }
        held = Some(img);
    }
    let Some(last) = held else { return Err(PalError::Os("프레임 없음".into())) };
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
