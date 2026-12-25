//! 녹화 (FR-CAP-050–060): 프레임·소리·효과를 한 스레드로 모아 합성하고 인코더에 넘긴다.
//!
//! 화면이 멈춰 있으면 프레임이 오지 않으므로 마지막 프레임을 쥐고 있다가 필요한 때 다시 쓴다.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use parking_lot::Mutex;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use x_pal::capture_mix::{Mixer, Timeline};
use x_pal::*;

use super::audio::Sound;
use super::camera::Camera;
use super::grab::{Excluded, Grabber, Picks, source, window_frame};
use super::image::rasterize;
use super::video::{Encoder, EncoderSpec};
use crate::compose::{Effects, Frame, draw_webcam, fit_into, fit_size};

/// 화면이 멈춰 있어도 이만큼마다 한 프레임을 써서 조각이 디스크에 남게 한다.
const HEARTBEAT_S: f64 = 1.0;
/// 인코더가 밀릴 때 쌓아 두는 프레임 수. 넘으면 새 프레임을 버린다.
const MAX_QUEUED: u32 = 3;

/// 화면 프레임·소리와 같은 시계(성능 카운터)의 초.
fn now() -> f64 {
    let (mut t, mut f) = (0, 0);
    // SAFETY: 출력 정수 하나씩. XP 이후로는 실패하지 않는다.
    unsafe {
        let _ = QueryPerformanceCounter(&mut t);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    t as f64 / f.max(1) as f64
}

enum Msg {
    Screen(Frame, f64),
    Sound { mic: bool, samples: Vec<f32>, at: f64 },
    Camera(Frame),
    Effect(RecordEffect),
    Pause(f64),
    Resume(f64),
    Gone,
    Stop(Sender<PalResult<()>>),
}

struct Worker {
    enc: Option<Encoder>,
    line: Timeline,
    mixer: Option<Mixer>,
    last: Option<Frame>,
    webcam: Option<WebcamSpec>,
    cam: Option<Frame>,
    fx: Effects,
    fps: f64,
    system_audio: bool,
    frame: RectF,
    window: Option<u32>,
    events: Listener<RecordEvent>,
    queued: Arc<AtomicU32>,
    hidden: Excluded,
    refreshed: f64,
}

impl Worker {
    /// 마지막 화면을 `t`에 쓴다.
    fn emit(&mut self, t: f64) -> PalResult<()> {
        let Some(at) = self.line.map(t) else { return Ok(()) };
        self.fx.expire(t);
        let (Some(enc), Some(screen)) = (&mut self.enc, &self.last) else { return Ok(()) };
        let cam = self.webcam.as_ref().zip(self.cam.as_ref());
        if cam.is_none() && !self.fx.live() {
            return enc.video(screen, at);
        }
        let mut f = screen.clone();
        if let Some((spec, img)) = cam {
            draw_webcam(&mut f, spec, img);
        }
        self.fx.draw(&mut f, t, |text, size| {
            rasterize(&TextSpec { text: text.into(), font: String::new(), size, bold: true, color: [255; 4] }).ok()
        });
        enc.video(&f, at)
    }

    /// 새 프레임이 없어도 이어 가야 하면 마지막 프레임을 다시 쓴다.
    fn beat(&mut self) -> PalResult<()> {
        let t = now();
        if t - self.refreshed >= HEARTBEAT_S {
            self.refreshed = t;
            self.hidden.refresh();
        }
        let every = self.step();
        match (self.line.map(t), self.enc.as_ref().and_then(Encoder::last)) {
            (Some(at), Some(l)) if at - l >= every => self.emit(t),
            _ => Ok(()),
        }
    }

    /// 물결과 키 표기가 움직이는 동안만 자주 쓴다.
    fn step(&self) -> f64 {
        if self.fx.live() { 1.0 / self.fps.min(30.0) } else { HEARTBEAT_S }
    }

    fn handle(&mut self, m: Msg) -> PalResult<()> {
        match m {
            Msg::Screen(f, t) => {
                self.queued.fetch_sub(1, Ordering::AcqRel);
                let Some(enc) = &self.enc else { return Ok(()) };
                self.last = Some(fit_into(f, enc.w, enc.h));
                if !self.line.paused() {
                    self.line.begin(t);
                }
                self.emit(t)
            }
            Msg::Sound { mic, samples, at } => {
                let Some(at) = self.line.map(at) else { return Ok(()) };
                let (Some(m), Some(enc)) = (&mut self.mixer, &mut self.enc) else { return Ok(()) };
                m.push(usize::from(mic && self.system_audio), at, &samples);
                m.take().map_or(Ok(()), |(p, s)| enc.audio(p, &s))
            }
            Msg::Camera(f) => {
                self.cam = Some(f);
                Ok(())
            }
            Msg::Effect(RecordEffect::Click(p)) => {
                let f = self.window.and_then(window_frame).unwrap_or(self.frame);
                self.fx.click(now(), (f64::from(p.x) - f.x) / f.w, (f64::from(p.y) - f.y) / f.h);
                Ok(())
            }
            Msg::Effect(RecordEffect::Key(k)) => {
                self.fx.key(now(), k);
                Ok(())
            }
            Msg::Pause(t) => {
                self.line.pause(t);
                Ok(())
            }
            Msg::Resume(t) => {
                self.line.resume(t);
                // 멈춘 동안 바뀐 화면에서 이어 간다.
                if self.last.is_some() {
                    self.line.begin(t);
                }
                self.emit(t)
            }
            Msg::Gone | Msg::Stop(_) => Ok(()),
        }
    }

    fn finish(&mut self) -> PalResult<()> {
        let end = self.line.end(now());
        let Some(mut enc) = self.enc.take() else { return Ok(()) };
        // 마지막 화면이 끝까지 보이게 한 프레임을 더 쓴다.
        let tail = end - 1.0 / self.fps;
        if let Some(f) = self.last.take()
            && enc.last().is_some_and(|l| tail > l)
        {
            enc.video(&f, tail)?;
        }
        if let Some((p, s)) = self.mixer.as_mut().and_then(|m| m.finish(end)) {
            enc.audio(p, &s)?;
        }
        enc.finish()
    }

    /// 파일을 마무리하고 이유를 한 번만 알린다. 그 뒤에 온 것은 버린다.
    fn end(&mut self, ev: RecordEvent) {
        if self.enc.is_some() {
            let _ = self.finish();
            (self.events)(ev);
        }
    }

    fn run(mut self, rx: Receiver<Msg>) {
        loop {
            let r = match rx.recv_timeout(Duration::from_secs_f64(self.step())) {
                Ok(Msg::Stop(reply)) => return drop(reply.send(self.finish())),
                Ok(Msg::Gone) => {
                    self.end(RecordEvent::TargetGone);
                    Ok(())
                }
                Ok(m) => self.handle(m),
                Err(RecvTimeoutError::Timeout) => Ok(()),
                Err(RecvTimeoutError::Disconnected) => return drop(self.finish()),
            };
            if let Err(e) = r.and_then(|()| self.beat()) {
                self.end(RecordEvent::Failed(e.to_string()));
            }
        }
    }
}

/// 버리면 순서대로 멈춘다.
struct Inputs {
    _screen: Grabber,
    _sounds: Vec<Sound>,
    _camera: Option<Camera>,
}

pub struct WinRecording {
    tx: Mutex<Sender<Msg>>,
    inputs: Mutex<Option<Inputs>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    stopped: Mutex<Option<PalResult<()>>>,
}

pub fn start(picks: &Picks, spec: RecordSpec, events: Listener<RecordEvent>) -> PalResult<WinRecording> {
    let src = source(picks, &spec.target, &spec.options)?;
    // 고른 대상은 배율을 몰라 언제나 물리 크기다.
    let k = if spec.native_scale { src.scale } else { 1.0 };
    let (w, h) = fit_size(src.frame.w * k, src.frame.h * k, spec.codec);
    let audio = spec.system_audio || spec.microphone;
    let fps = spec.fps.clamp(1, 240);
    let hidden = Excluded::new(&spec.options.keep_own);
    let (tx, rx) = mpsc::channel();
    let queued = Arc::new(AtomicU32::new(0));
    let (ready_tx, ready) = mpsc::channel();
    let (frame, q) = (src.frame, queued.clone());
    let window = match spec.target {
        CaptureTarget::Window(id) => Some(id),
        _ => None,
    };
    let (path, codec) = (spec.path.clone(), spec.codec);
    // 인코더는 쓰는 스레드에서 만든다.
    let thread = std::thread::Builder::new()
        .name("x-capture-record".into())
        .spawn(move || {
            let enc = match Encoder::new(&EncoderSpec { path: &path, w, h, codec, fps, audio }) {
                Ok(e) => e,
                Err(e) => return drop(ready_tx.send(Err(e))),
            };
            let _ = ready_tx.send(Ok(()));
            Worker {
                enc: Some(enc),
                line: Timeline::default(),
                mixer: audio.then(|| Mixer::new(usize::from(spec.system_audio) + usize::from(spec.microphone))),
                last: None,
                webcam: spec.webcam,
                cam: None,
                fx: Effects::default(),
                fps: f64::from(fps),
                system_audio: spec.system_audio,
                frame,
                window,
                events,
                queued: q,
                hidden,
                refreshed: now(),
            }
            .run(rx)
        })
        .map_err(|e| PalError::Os(e.kind().to_string()))?;
    ready.recv().map_err(|_| PalError::Os("녹화 스레드".into()))??;

    let sound = |mic: bool| {
        let tx = tx.clone();
        Sound::start(mic, move |samples, at| drop(tx.send(Msg::Sound { mic, samples, at })))
    };
    let mut sounds = Vec::new();
    if spec.system_audio {
        sounds.push(sound(false)?);
    }
    if spec.microphone {
        sounds.push(sound(true)?);
    }
    let camera = match spec.webcam {
        Some(_) => {
            let tx = tx.clone();
            Some(Camera::start(move |f| drop(tx.send(Msg::Camera(f))))?)
        }
        None => None,
    };
    // 화면은 모니터 주사율로 온다. 고른 프레임 수보다 촘촘하면 GPU에서 옮기지 않는다.
    let next = AtomicU64::new(0);
    let gap = 1.0 / f64::from(fps);
    let wants = {
        let queued = queued.clone();
        move |t: f64| {
            let due = f64::from_bits(next.load(Ordering::Relaxed));
            let ok = t + gap * 0.25 >= due && queued.load(Ordering::Acquire) < MAX_QUEUED;
            if ok {
                next.store((due.max(t - gap) + gap).to_bits(), Ordering::Relaxed);
            }
            ok
        }
    };
    let (frames, gone) = (tx.clone(), tx.clone());
    let screen = Grabber::start(
        &src,
        spec.options.cursor,
        wants,
        move |f, t| {
            queued.fetch_add(1, Ordering::AcqRel);
            let _ = frames.send(Msg::Screen(f, t));
        },
        move || drop(gone.send(Msg::Gone)),
    )?;
    Ok(WinRecording {
        tx: Mutex::new(tx),
        inputs: Mutex::new(Some(Inputs { _screen: screen, _sounds: sounds, _camera: camera })),
        thread: Mutex::new(Some(thread)),
        stopped: Mutex::new(None),
    })
}

impl WinRecording {
    fn send(&self, m: Msg) -> PalResult<()> {
        self.tx.lock().send(m).map_err(|_| PalError::NotFound)
    }
}

impl Recording for WinRecording {
    fn pause(&self) -> PalResult<()> {
        self.send(Msg::Pause(now()))
    }

    fn resume(&self) -> PalResult<()> {
        self.send(Msg::Resume(now()))
    }

    fn effect(&self, e: RecordEffect) {
        let _ = self.send(Msg::Effect(e));
    }

    fn stop(&self) -> PalResult<()> {
        let mut done = self.stopped.lock();
        if let Some(r) = &*done {
            return r.clone();
        }
        drop(self.inputs.lock().take());
        let (tx, rx) = mpsc::channel();
        let r = self.send(Msg::Stop(tx)).and_then(|()| rx.recv().unwrap_or(Err(PalError::Os("녹화 스레드".into()))));
        if let Some(t) = self.thread.lock().take() {
            let _ = t.join();
        }
        *done = Some(r.clone());
        r
    }
}

impl Drop for WinRecording {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
