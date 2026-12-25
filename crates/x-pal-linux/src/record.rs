//! 화면 녹화 (specs/08 §4.6). 시스템에 설치된 GStreamer를 바깥 프로세스로 쓴다.
//!
//! 원본(화면, 소리, 웹캠)마다 받는 프로세스가 하나씩 있고, 인코더 프로세스가 하나 있다. 그 사이의 스레드
//! 하나가 시계를 쥐고 일정한 간격으로 프레임과 소리를 넘긴다. 그래서 일시 정지는 넘기기를 멈추는 것이고,
//! 클릭·키·웹캠은 넘기기 전에 그린다. 인코더는 조각 MP4를 쓰므로 X가 죽어도 마지막 조각까지 남는다.
//! GStreamer는 링크하지도 함께 배포하지도 않는다. 어떤 인코더를 쓸지는 설치된 것이 정한다.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use x_pal::*;

use crate::util::{io_err, run, which};

const LAUNCH: &str = "gst-launch-1.0";
const RATE: usize = 48_000;
/// 원본이 앞서 보낸 소리를 이만큼까지만 쌓는다. 시계가 조금 달라도 영상과 벌어지지 않는다.
const AUDIO_KEEP: usize = RATE * 2 / 2;
const START: Duration = Duration::from_secs(5);
const FINISH: Duration = Duration::from_secs(20);
const RIPPLE: Duration = Duration::from_millis(450);
const KEY_SHOWN: Duration = Duration::from_millis(1500);

type Args = Vec<String>;

fn words(s: &str) -> Args {
    s.split_whitespace().map(String::from).collect()
}

fn has(element: &str) -> bool {
    let run = |e: &str| Command::new("gst-inspect-1.0").args(["--exists", e]).stderr(Stdio::null()).status();
    run(element).is_ok_and(|s| s.success())
}

/// 설치된 비디오 인코더와 그 설정. 하드웨어가 먼저다. HEVC는 하드웨어만 쓴다 (FR-CAP-051).
fn video_encoder(codec: VideoCodec, bits: u64, gop: u32) -> Option<String> {
    static FOUND: [OnceLock<Option<&str>>; 2] = [OnceLock::new(), OnceLock::new()];
    let (i, names): (_, &[&str]) = match codec {
        VideoCodec::H264 => (0, &["vah264enc", "vaapih264enc", "nvh264enc", "openh264enc", "x264enc"]),
        VideoCodec::Hevc => (1, &["vah265enc", "vaapih265enc", "nvh265enc"]),
    };
    let name = (*FOUND[i].get_or_init(|| names.iter().copied().find(|n| has(n))))?;
    let k = bits / 1000;
    Some(match name {
        "openh264enc" => format!("{name} bitrate={bits} gop-size={gop} complexity=low"),
        "x264enc" => format!("{name} bitrate={k} key-int-max={gop} speed-preset=veryfast tune=zerolatency"),
        "vaapih264enc" | "vaapih265enc" => format!("{name} rate-control=cbr bitrate={k} keyframe-period={gop}"),
        "nvh264enc" | "nvh265enc" => format!("{name} bitrate={k} gop-size={gop}"),
        _ => format!("{name} bitrate={k} key-int-max={gop}"),
    })
}

fn audio_encoder() -> &'static str {
    static FOUND: OnceLock<&str> = OnceLock::new();
    FOUND.get_or_init(|| {
        let aac = ["avenc_aac", "fdkaacenc", "voaacenc"].into_iter().find(|n| has(n));
        aac.map_or("opusenc ! opusparse", |n| match n {
            "avenc_aac" => "avenc_aac ! aacparse",
            "fdkaacenc" => "fdkaacenc ! aacparse",
            _ => "voaacenc bitrate=160000 ! aacparse",
        })
    })
}

pub fn capabilities() -> Capability {
    if which(LAUNCH).is_some() && video_encoder(VideoCodec::H264, 1, 1).is_some() {
        Capability::available()
    } else {
        Capability::unsupported("pal.linux.no_record")
    }
}

pub fn media(kind: MediaKind) -> Capability {
    let (ok, why) = match kind {
        MediaKind::Microphone => {
            let own = std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|d| Path::new(&d).join("pulse/native").exists());
            (own || std::env::var_os("PULSE_SERVER").is_some(), "pal.linux.no_sound")
        }
        MediaKind::Camera => ((0..10).any(|n| Path::new(&format!("/dev/video{n}")).exists()), "pal.linux.no_camera"),
    };
    if ok && which(LAUNCH).is_some() { Capability::available() } else { Capability::unsupported(why) }
}

/// `gst-launch`를 띄운다. `extra`는 자식의 3번 파일이 된다.
fn launch(args: &[String], stdin: Stdio, stdout: Stdio, extra: Option<OwnedFd>) -> PalResult<Child> {
    let mut c = Command::new(LAUNCH);
    c.arg("-q").args(args).stdin(stdin).stdout(stdout).stderr(Stdio::null());
    if let Some(fd) = extra {
        // SAFETY: fork와 exec 사이에서 비동기 신호에 안전한 호출만 한다. 같은 번호면 닫힘 표시만 지운다.
        unsafe {
            c.pre_exec(move || {
                let n = fd.as_raw_fd();
                let r = if n == 3 { libc::fcntl(3, libc::F_SETFD, 0) } else { libc::dup2(n, 3) };
                if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
            });
        }
    }
    c.spawn().map_err(io_err)
}

fn end(c: &mut Child) {
    let _ = c.kill();
    let _ = c.wait();
}

/// 원본 하나. 버리면 프로세스를 끝낸다.
struct Feed<T> {
    child: Child,
    data: Arc<Mutex<T>>,
}

impl<T> Drop for Feed<T> {
    fn drop(&mut self) {
        end(&mut self.child);
    }
}

impl<T: Default + Send + 'static> Feed<T> {
    fn start(
        args: &[String],
        fd: Option<OwnedFd>,
        chunk: usize,
        mut put: impl FnMut(&mut T, Vec<u8>) + Send + 'static,
    ) -> PalResult<Self> {
        let mut child = launch(args, Stdio::null(), Stdio::piped(), fd)?;
        let mut out = child.stdout.take().ok_or(PalError::NotFound)?;
        let data: Arc<Mutex<T>> = Arc::default();
        let d = data.clone();
        std::thread::Builder::new()
            .name("x-record-in".into())
            .spawn(move || {
                loop {
                    let mut b = vec![0; chunk];
                    if out.read_exact(&mut b).is_err() {
                        return;
                    }
                    put(&mut d.lock(), b);
                }
            })
            .map_err(io_err)?;
        Ok(Self { child, data })
    }

    fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
}

type Picture = Option<Arc<Vec<u8>>>;

fn pictures(args: &[String], fd: Option<OwnedFd>, w: u32, h: u32) -> PalResult<Feed<Picture>> {
    Feed::start(args, fd, w as usize * h as usize * 4, |slot: &mut Picture, b| *slot = Some(Arc::new(b)))
}

/// 무엇을 어떻게 받을지. 시험은 가짜 원본을 넣는다.
pub struct Sources {
    /// `RGBA`, 정해진 크기의 프레임을 표준 출력에 쓰는 파이프라인.
    pub video: Args,
    pub fd: Option<OwnedFd>,
    pub audio: Vec<Args>,
    pub webcam: Option<(Args, WebcamSpec)>,
    pub w: u32,
    pub h: u32,
    /// 전역 논리 좌표를 영상 좌표로 바꾼다.
    pub locate: Box<dyn Fn(Point) -> Option<(f64, f64)> + Send>,
    /// 대상이 아직 있는가.
    pub alive: Box<dyn Fn() -> bool + Send>,
    /// 스트림이 끊긴 것을 고장이 아니라 대상이 없어진 것으로 본다. 포털의 공유가 그렇다.
    pub shared: bool,
}

/// 짝수로 맞춘 영상 크기.
pub fn even(w: f64, h: f64) -> (u32, u32) {
    let f = |v: f64| ((v.round() as u32) & !1).max(16);
    (f(w), f(h))
}

/// 원본 뒤에 붙여 정해진 모양의 프레임으로 만든다.
pub fn shaped(source: &str, fps: u32, w: u32, h: u32) -> Args {
    words(&format!(
        "{source} ! videorate ! video/x-raw,framerate={fps}/1 ! videoconvert ! videoscale add-borders=true \
         ! video/x-raw,format=RGBA,width={w},height={h},pixel-aspect-ratio=1/1 ! fdsink fd=1 sync=false"
    ))
}

fn pcm(source: &str) -> Args {
    words(&format!(
        "{source} ! audioconvert ! audioresample ! audio/x-raw,format=S16LE,rate={RATE},channels=2,layout=interleaved \
         ! fdsink fd=1 sync=false"
    ))
}

pub fn sound(system: bool, microphone: bool) -> Vec<Args> {
    let mut v = Vec::new();
    if system {
        v.push(pcm("pulsesrc device=@DEFAULT_MONITOR@"));
    }
    if microphone {
        v.push(pcm("pulsesrc"));
    }
    v
}

fn webcam_size(s: &WebcamSpec, h: u32) -> (u32, u32) {
    let side = f64::from(h) * s.size.clamp(0.05, 1.0);
    even(if s.shape == WebcamShape::Rounded { side * 4.0 / 3.0 } else { side }, side)
}

pub fn webcam(s: &WebcamSpec, fps: u32, h: u32) -> Args {
    let (w, h) = webcam_size(s, h);
    let shape = if s.shape == WebcamShape::Rounded { "4/3" } else { "1/1" };
    let flip = if s.mirror { "horizontal-flip" } else { "none" };
    shaped(
        &format!("v4l2src ! videoconvert ! aspectratiocrop aspect-ratio={shape} ! videoflip method={flip}"),
        fps,
        w,
        h,
    )
}

// ───────────── 인코더 ─────────────

struct Encoder {
    child: Child,
    video: Option<ChildStdin>,
    audio: Option<File>,
}

impl Encoder {
    fn start(out: File, codec: VideoCodec, w: u32, h: u32, fps: u32, audio: bool) -> PalResult<Self> {
        // 화면에는 글자와 단색이 많다. 픽셀당 0.1비트면 글자가 뭉개지지 않는다.
        let bits = (f64::from(w) * f64::from(h) * f64::from(fps) * 0.1).clamp(2e6, 50e6) as u64;
        let enc = video_encoder(codec, bits, fps * 2).ok_or_else(|| {
            let hevc = codec == VideoCodec::Hevc;
            PalError::unsupported(if hevc { "pal.linux.no_hevc" } else { "pal.linux.no_record" })
        })?;
        let parse = if codec == VideoCodec::Hevc { "h265parse" } else { "h264parse" };
        let frame = w as usize * h as usize * 4;
        let mut p = format!(
            "mp4mux name=mux fragment-duration=1000 ! fdsink fd=1 sync=false \
             fdsrc fd=0 blocksize={frame} ! rawvideoparse format=rgba width={w} height={h} framerate={fps}/1 \
             ! queue max-size-buffers=3 max-size-bytes=0 max-size-time=0 ! videoconvert ! {enc} ! {parse} ! queue ! mux."
        );
        let mut pipe = None;
        if audio {
            p += &format!(
                " fdsrc fd=3 ! rawaudioparse format=pcm pcm-format=s16le sample-rate={RATE} num-channels=2 \
                 ! queue max-size-time=3000000000 max-size-buffers=0 max-size-bytes=0 ! audioconvert ! {} ! queue ! mux.",
                audio_encoder()
            );
            let mut fds = [0; 2];
            // SAFETY: 두 칸짜리 배열을 채우고, 성공했을 때만 새 파일들을 소유한다.
            pipe = Some(unsafe {
                if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
                    return Err(io_err(std::io::Error::last_os_error()));
                }
                (OwnedFd::from_raw_fd(fds[0]), File::from_raw_fd(fds[1]))
            });
        }
        let (read, audio) = pipe.unzip();
        let mut child = launch(&words(&p), Stdio::piped(), out.into(), read)?;
        let video = child.stdin.take();
        Ok(Self { child, video, audio })
    }

    fn write(&mut self, frame: &[u8], sound: &[i16]) -> std::io::Result<()> {
        let gone = || std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        if let Some(a) = &mut self.audio {
            let b: Vec<u8> = sound.iter().flat_map(|s| s.to_le_bytes()).collect();
            a.write_all(&b)?;
        }
        self.video.as_mut().ok_or_else(gone)?.write_all(frame)
    }

    /// 입력을 닫고 파일이 마무리되기를 기다린다.
    fn finish(&mut self) -> PalResult<()> {
        (self.video, self.audio) = (None, None);
        let t = Instant::now();
        loop {
            match self.child.try_wait().map_err(io_err)? {
                Some(s) if s.success() => return Ok(()),
                Some(_) => return Err(PalError::Os("gst encoder".into())),
                None if t.elapsed() > FINISH => {
                    end(&mut self.child);
                    return Err(PalError::Timeout);
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        end(&mut self.child);
    }
}

// ───────────── 그리기 ─────────────

fn mix(d: &mut [u8], c: [u8; 3], a: f64) {
    for (d, c) in d.iter_mut().zip(c) {
        *d = (f64::from(*d) + (f64::from(c) - f64::from(*d)) * a).round() as u8;
    }
}

/// 바탕 안에 드는 픽셀마다 색과 불투명도를 받아 섞는다.
fn paint(
    frame: &mut [u8],
    (w, h): (u32, u32),
    (x, y, rw, rh): (i64, i64, i64, i64),
    color: impl Fn(i64, i64) -> ([u8; 3], f64),
) {
    for py in y.max(0)..(y + rh).min(h.into()) {
        for px in x.max(0)..(x + rw).min(w.into()) {
            let (c, a) = color(px - x, py - y);
            if a > 0.0 {
                let i = (py as usize * w as usize + px as usize) * 4;
                mix(&mut frame[i..i + 3], c, a.min(1.0));
            }
        }
    }
}

/// 클릭한 자리에서 퍼지는 고리. `t`는 0에서 1.
fn ripple(frame: &mut [u8], size: (u32, u32), (x, y): (f64, f64), t: f64) {
    let k = f64::from(size.1).max(540.0) / 1080.0;
    let (r, half) = ((10.0 + 30.0 * t) * k, 3.0 * k);
    let edge = (r + half + 1.0).ceil() as i64;
    let at = (x.floor() as i64 - edge, y.floor() as i64 - edge, edge * 2 + 1, edge * 2 + 1);
    paint(frame, size, at, |px, py| {
        let d = ((px - edge) as f64).hypot((py - edge) as f64);
        ([255, 196, 0], (half + 0.5 - (d - r).abs()).clamp(0.0, 1.0) * (1.0 - t))
    });
}

fn picture(frame: &mut [u8], size: (u32, u32), p: &PixelImage, x: i64, y: i64) {
    paint(frame, size, (x, y, p.w.into(), p.h.into()), |px, py| {
        let c = p.get(px as u32, py as u32);
        ([c[0], c[1], c[2]], f64::from(c[3]) / 255.0)
    });
}

fn draw_webcam(frame: &mut [u8], size: (u32, u32), s: &WebcamSpec, cam: &[u8]) {
    let (w, h) = webcam_size(s, size.1);
    let at = |c: f64, of: u32, len: u32| (c * f64::from(of) - f64::from(len) / 2.0).round() as i64;
    let (fw, fh) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
    let r = if s.shape == WebcamShape::Circle { fh.min(fw) } else { fh * 0.2 };
    paint(frame, size, (at(s.cx, size.0, w), at(s.cy, size.1, h), w.into(), h.into()), |px, py| {
        // 둥근 사각형까지의 거리. 원은 반지름이 가장 큰 경우다.
        let q = |p: i64, half: f64| ((p as f64 + 0.5 - half).abs() - (half - r)).max(0.0);
        let a = (r - q(px, fw).hypot(q(py, fh)) + 0.5).clamp(0.0, 1.0);
        let i = (py as usize * w as usize + px as usize) * 4;
        ([cam[i], cam[i + 1], cam[i + 2]], a)
    });
}

/// 어두운 알약 모양 바탕 위의 글자.
fn key_badge(text: &str, h: u32, draw: &dyn Fn(&TextSpec) -> PalResult<PixelImage>) -> Option<PixelImage> {
    let size = (f64::from(h) / 24.0).max(16.0);
    let spec = TextSpec { text: text.into(), font: String::new(), size, bold: true, color: [255; 4] };
    let t = draw(&spec).ok()?;
    let pad = (size * 0.6) as u32;
    let mut out = PixelImage::filled(t.w + pad * 2, t.h + pad, 1.0, [20, 20, 20, 210]);
    let dim = (out.w, out.h);
    paint(&mut out.rgba, dim, (pad.into(), i64::from(pad / 2), t.w.into(), t.h.into()), |x, y| {
        let c = t.get(x as u32, y as u32);
        ([c[0], c[1], c[2]], f64::from(c[3]) / 255.0)
    });
    Some(out)
}

// ───────────── 녹화 스레드 ─────────────

enum Cmd {
    Pause(bool),
    Effect(RecordEffect),
    Check,
    Stop,
}

pub type DrawText = Box<dyn Fn(&TextSpec) -> PalResult<PixelImage> + Send>;

struct Loop {
    fps: u32,
    size: (u32, u32),
    video: Feed<Picture>,
    webcam: Option<(Feed<Picture>, WebcamSpec)>,
    audio: Vec<Feed<VecDeque<i16>>>,
    enc: Encoder,
    rx: mpsc::Receiver<Cmd>,
    locate: Box<dyn Fn(Point) -> Option<(f64, f64)> + Send>,
    alive: Box<dyn Fn() -> bool + Send>,
    shared: bool,
    draw: DrawText,
    clicks: Vec<((f64, f64), Instant)>,
    key: Option<(PixelImage, Instant)>,
}

enum End {
    Asked,
    Gone,
    Failed(&'static str),
}

/// 프레임 `n`까지 넘겨야 할 소리의 표본 수. 나누어떨어지지 않아도 쌓이는 오차가 없다.
fn samples(n: u64, fps: u32) -> u64 {
    n * RATE as u64 / u64::from(fps)
}

impl Loop {
    fn sound(&self, len: usize) -> Vec<i16> {
        let mut out = vec![0i16; len];
        for f in &self.audio {
            let mut q = f.data.lock();
            let n = q.len().min(len);
            // 모자라면 뒤를 무음으로 둔다. 소리 서버가 멈춰도 영상은 멈추지 않는다.
            out.iter_mut().zip(q.drain(..n)).for_each(|(o, s)| *o = o.saturating_add(s));
        }
        out
    }

    fn compose(&mut self) -> Option<Arc<Vec<u8>>> {
        let now = Instant::now();
        self.clicks.retain(|c| now - c.1 < RIPPLE);
        self.key.take_if(|k| now - k.1 >= KEY_SHOWN);
        let mut f = self.video.data.lock().clone()?;
        let cam = self.webcam.as_ref().and_then(|(f, s)| Some((f.data.lock().clone()?, *s)));
        if cam.is_none() && self.clicks.is_empty() && self.key.is_none() {
            return Some(f);
        }
        let (b, size) = (Arc::make_mut(&mut f), self.size);
        if let Some((p, s)) = &cam {
            draw_webcam(b, size, s, p);
        }
        for (at, t) in &self.clicks {
            ripple(b, size, *at, (now - *t).as_secs_f64() / RIPPLE.as_secs_f64());
        }
        if let Some((p, _)) = &self.key {
            let y = i64::from(size.1) * 9 / 10 - i64::from(p.h);
            picture(b, size, p, (i64::from(size.0) - i64::from(p.w)) / 2, y);
        }
        Some(f)
    }

    fn run(&mut self) -> End {
        let mut base = Instant::now();
        let (mut n, mut paused) = (0u64, None::<Instant>);
        loop {
            let next = base + Duration::from_secs_f64((n + 1) as f64 / f64::from(self.fps));
            let cmd = if paused.is_some() {
                self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                self.rx.recv_timeout(next.saturating_duration_since(Instant::now()))
            };
            match cmd {
                Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => return End::Asked,
                Ok(Cmd::Pause(true)) => paused = paused.or_else(|| Some(Instant::now())),
                Ok(Cmd::Pause(false)) => {
                    if let Some(t) = paused.take() {
                        // 멈춘 동안의 소리는 버린다.
                        self.audio.iter().for_each(|f| f.data.lock().clear());
                        base += t.elapsed();
                    }
                }
                Ok(Cmd::Effect(RecordEffect::Click(p))) => {
                    self.clicks.extend((self.locate)(p).map(|p| (p, Instant::now())));
                }
                Ok(Cmd::Effect(RecordEffect::Key(t))) => {
                    self.key = key_badge(&t, self.size.1, &self.draw).map(|p| (p, Instant::now()));
                }
                Ok(Cmd::Check) if !(self.alive)() => return End::Gone,
                Ok(Cmd::Check) => {}
                Err(RecvTimeoutError::Timeout) => {}
            }
            if paused.is_some() {
                continue;
            }
            let mut due = (base.elapsed().as_secs_f64() * f64::from(self.fps)) as u64;
            if due > n + u64::from(self.fps) {
                // 인코더가 1초 넘게 밀렸다. 따라잡으려 하면 더 밀리므로 그만큼을 버린다.
                base += Duration::from_secs_f64((due - n - 1) as f64 / f64::from(self.fps));
                due = n + 1;
            }
            if n < due && self.video.ended() {
                return if self.shared || !(self.alive)() { End::Gone } else { End::Failed("screen source") };
            }
            while n < due {
                let len = (samples(n + 1, self.fps) - samples(n, self.fps)) as usize * 2;
                let sound = self.sound(len);
                let Some(f) = self.compose() else { break };
                if self.enc.write(&f, &sound).is_err() {
                    return End::Failed("encoder");
                }
                n += 1;
            }
        }
    }
}

pub struct Session {
    tx: Mutex<mpsc::Sender<Cmd>>,
    thread: Mutex<Option<std::thread::JoinHandle<PalResult<()>>>>,
    result: Mutex<Option<PalResult<()>>>,
}

/// 녹화를 시작한다. 첫 프레임이 와야 성공이다.
pub fn start(
    path: &Path,
    codec: VideoCodec,
    fps: u32,
    s: Sources,
    draw: DrawText,
    events: Listener<RecordEvent>,
) -> PalResult<Session> {
    let fps = fps.clamp(1, 120);
    capabilities().require()?;
    let mut video = pictures(&s.video, s.fd, s.w, s.h)?;
    let mut audio = Vec::new();
    for a in &s.audio {
        audio.push(Feed::start(a, None, RATE / 100 * 4, |q: &mut VecDeque<i16>, b| {
            q.extend(b.as_chunks::<2>().0.iter().map(|s| i16::from_le_bytes(*s)));
            let over = q.len().saturating_sub(AUDIO_KEEP) & !1;
            q.drain(..over);
        })?);
    }
    let webcam = match s.webcam {
        Some((a, spec)) => {
            let (w, h) = webcam_size(&spec, s.h);
            Some((pictures(&a, None, w, h)?, spec))
        }
        None => None,
    };
    let t = Instant::now();
    while video.data.lock().is_none() {
        if video.ended() || t.elapsed() > START {
            return Err(PalError::Os("gst screen source".into()));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // 고른 소리를 받을 수 없으면 소리 없이 녹화하지 않고 알린다.
    if audio.iter_mut().any(Feed::ended) {
        return Err(PalError::unsupported("pal.linux.no_sound"));
    }
    let enc = Encoder::start(File::create(path).map_err(io_err)?, codec, s.w, s.h, fps, !audio.is_empty())?;
    let (tx, rx) = mpsc::channel();
    let mut l = Loop {
        fps,
        size: (s.w, s.h),
        video,
        webcam,
        audio,
        enc,
        rx,
        locate: s.locate,
        alive: s.alive,
        shared: s.shared,
        draw,
        clicks: Vec::new(),
        key: None,
    };
    let thread = std::thread::Builder::new()
        .name("x-record".into())
        .spawn(move || {
            let why = l.run();
            let r = l.enc.finish();
            // 원본 프로세스를 끝내고 나서 알린다.
            drop(l);
            match why {
                End::Asked => {}
                End::Gone => events(RecordEvent::TargetGone),
                End::Failed(e) => events(RecordEvent::Failed(e.into())),
            }
            r
        })
        .map_err(io_err)?;
    Ok(Session { tx: Mutex::new(tx), thread: Mutex::new(Some(thread)), result: Mutex::new(None) })
}

impl Session {
    fn send(&self, c: Cmd) {
        let _ = self.tx.lock().send(c);
    }
}

impl Recording for Session {
    fn pause(&self) -> PalResult<()> {
        self.send(Cmd::Pause(true));
        Ok(())
    }
    fn resume(&self) -> PalResult<()> {
        self.send(Cmd::Pause(false));
        Ok(())
    }
    fn effect(&self, e: RecordEffect) {
        self.send(Cmd::Effect(e));
    }
    fn check(&self) {
        self.send(Cmd::Check);
    }
    fn stop(&self) -> PalResult<()> {
        self.send(Cmd::Stop);
        let mut r = self.result.lock();
        if let Some(t) = self.thread.lock().take() {
            *r = Some(t.join().unwrap_or_else(|_| Err(PalError::Os("record thread".into()))));
        }
        r.clone().unwrap_or(Ok(()))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

// ───────────── 녹화한 파일 ─────────────

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Details {
    info: VideoInfo,
    fps: u32,
}

/// `gst-discoverer`의 글을 읽는다. 언어는 `LC_ALL=C`로 고정돼 있다.
fn parse_details(t: &str) -> Option<Details> {
    let field = |k: &str| t.lines().find_map(|l| l.trim().strip_prefix(k)).map(str::trim);
    let mut d = Details::default();
    let mut parts = field("Duration:")?.split(':');
    let mut part = || parts.next()?.parse::<f64>().ok();
    let (h, m, s) = (part()?, part()?, part()?);
    d.info.duration_ms = ((h * 3600.0 + m * 60.0 + s) * 1000.0) as u64;
    (d.info.w, d.info.h) = (field("Width:")?.parse().ok()?, field("Height:")?.parse().ok()?);
    let (a, b) = field("Frame rate:").and_then(|r| r.split_once('/')).unwrap_or(("30", "1"));
    d.fps = (a.parse::<f64>().ok()? / b.parse::<f64>().ok()?.max(1.0)).round().clamp(1.0, 120.0) as u32;
    d.info.audio_tracks = t.lines().filter(|l| l.trim().starts_with("audio #")).count() as u32;
    Some(d)
}

fn details(path: &Path) -> PalResult<Details> {
    let p = std::fs::canonicalize(path).map_err(io_err)?;
    let t = run("gst-discoverer-1.0", &["-v", &crate::files::file_uri(&p.to_string_lossy())])?;
    parse_details(&t).ok_or(PalError::NotFound)
}

pub fn info(path: &Path) -> PalResult<VideoInfo> {
    Ok(details(path)?.info)
}

/// 파일을 풀어 표준 출력으로 내보내는 프로세스. 경로 대신 연 파일을 넘긴다.
struct Decoder(Child, std::process::ChildStdout);

impl Decoder {
    fn start(path: &Path, pad: &str, tail: &str) -> PalResult<Self> {
        let f = File::open(path).map_err(io_err)?;
        let a = words(&format!("fdsrc fd=0 ! qtdemux name=d d.{pad} ! queue ! decodebin ! {tail}"));
        let mut c = launch(&a, f.into(), Stdio::piped(), None)?;
        let out = c.stdout.take().ok_or(PalError::NotFound)?;
        Ok(Self(c, out))
    }
    fn video(path: &Path, fps: u32, w: u32, h: u32) -> PalResult<Self> {
        let a = shaped("videoconvert", fps, w, h).join(" ");
        Self::start(path, "video_0", &a)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        end(&mut self.0);
    }
}

/// 앞뒤를 잘라 다시 만든다. 키프레임이 아닌 자리에서도 정확히 자르려면 다시 인코딩해야 한다.
pub fn trim(src: &Path, dst: &Path, start_ms: u64, end_ms: u64) -> PalResult<()> {
    let d = details(src)?;
    let (fps, i) = (u64::from(d.fps), d.info);
    let (from, to) = (start_ms * fps / 1000, (end_ms.min(i.duration_ms) * fps).div_ceil(1000));
    if from >= to {
        return Err(PalError::Os("empty range".into()));
    }
    let mut video = Decoder::video(src, d.fps, i.w, i.h)?;
    let mut audio =
        (i.audio_tracks > 0).then(|| Decoder::start(src, "audio_0", &pcm("audioconvert").join(" "))).transpose()?;
    let out = File::create(dst).map_err(io_err)?;
    let mut enc = Encoder::start(out, VideoCodec::H264, i.w, i.h, d.fps, audio.is_some())?;
    let mut frame = vec![0; i.w as usize * i.h as usize * 4];
    let mut wrote = false;
    for n in 0..to {
        if video.1.read_exact(&mut frame).is_err() {
            break;
        }
        let len = (samples(n + 1, d.fps) - samples(n, d.fps)) as usize * 2;
        let mut sound = Vec::with_capacity(len);
        if let Some(a) = &mut audio {
            let mut b = Vec::with_capacity(len * 2);
            let _ = (&mut a.1).take(len as u64 * 2).read_to_end(&mut b);
            sound.extend(b.as_chunks::<2>().0.iter().map(|s| i16::from_le_bytes(*s)));
        }
        sound.resize(len, 0);
        if n >= from {
            enc.write(&frame, &sound).map_err(io_err)?;
            wrote = true;
        }
    }
    enc.finish()?;
    if wrote { Ok(()) } else { Err(PalError::NotFound) }
}

pub fn frames(path: &Path, fps: u32, max_width: u32, each: &mut dyn FnMut(PixelImage) -> bool) -> PalResult<()> {
    let i = info(path)?;
    let k = (f64::from(max_width) / f64::from(i.w)).min(1.0);
    let (w, h) = even(f64::from(i.w) * k, f64::from(i.h) * k);
    let mut d = Decoder::video(path, fps.max(1), w, h)?;
    let mut any = false;
    loop {
        let mut p = PixelImage::new(w, h, 1.0);
        if d.1.read_exact(&mut p.rgba).is_err() {
            return if any { Ok(()) } else { Err(PalError::Os("gst decoder".into())) };
        }
        any = true;
        if !each(p) {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(_: &TextSpec) -> PalResult<PixelImage> {
        Ok(PixelImage::filled(60, 30, 1.0, [255; 4]))
    }

    fn sources(video: &str, w: u32, h: u32) -> Sources {
        Sources {
            video: shaped(video, 30, w, h),
            fd: None,
            audio: Vec::new(),
            webcam: None,
            w,
            h,
            locate: Box::new(|p| Some((p.x.into(), p.y.into()))),
            alive: Box::new(|| true),
            shared: false,
        }
    }

    fn go(p: &Path, s: Sources, ev: Listener<RecordEvent>) -> Session {
        start(p, VideoCodec::H264, 30, s, Box::new(text), ev).unwrap()
    }

    const RED: &str = "videotestsrc is-live=true pattern=red";

    #[test]
    fn fr_cap_050_053_056_058_records_pauses_and_survives_a_crash() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("녹화 \"1\".mp4");
        let mut s = sources(RED, 320, 200);
        s.audio = vec![pcm("audiotestsrc is-live=true freq=440"), pcm("audiotestsrc is-live=true freq=880")];
        let r = go(&p, s, Box::new(|_| {}));
        std::thread::sleep(Duration::from_millis(1500));
        r.pause().unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        // 아직 끝내지 않았어도 이미 쓴 조각까지는 열린다.
        let crashed = t.path().join("crashed.mp4");
        std::fs::copy(&p, &crashed).unwrap();
        r.resume().unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        r.stop().unwrap();
        r.stop().unwrap();
        let i = info(&p).unwrap();
        assert_eq!((i.w, i.h, i.audio_tracks), (320, 200, 1), "두 소리는 한 트랙이다");
        assert!((2600..3600).contains(&i.duration_ms), "멈춘 동안은 빠진다: {i:?}");
        let i = info(&crashed).unwrap();
        assert!(i.duration_ms >= 900, "{i:?}");

        // 자르기 (FR-CAP-057).
        let cut = t.path().join("cut.mp4");
        trim(&p, &cut, 500, 1500).unwrap();
        let i = info(&cut).unwrap();
        assert!((900..1200).contains(&i.duration_ms) && i.audio_tracks == 1, "{i:?}");
        assert!(trim(&p, &cut, 1000, 1000).is_err());
        assert!(info(&t.path().join("none.mp4")).is_err());
    }

    #[test]
    fn fr_cap_059_060_webcam_clicks_and_keys_are_drawn() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.mp4");
        let spec = WebcamSpec { shape: WebcamShape::Circle, cx: 0.8, cy: 0.3, size: 0.4, mirror: false };
        let mut s = sources(RED, 320, 240);
        let (cw, ch) = webcam_size(&spec, 240);
        s.webcam = Some((shaped("videotestsrc is-live=true pattern=blue", 30, cw, ch), spec));
        let r = go(&p, s, Box::new(|_| {}));
        for _ in 0..20 {
            r.effect(RecordEffect::Click(Point { x: 80, y: 80 }));
            r.effect(RecordEffect::Key("⌘C".into()));
            std::thread::sleep(Duration::from_millis(50));
        }
        r.stop().unwrap();
        let mut all = Vec::new();
        frames(&p, 10, 320, &mut |f| {
            all.push(f);
            true
        })
        .unwrap();
        let f = &all[all.len() - 2];
        let near = |x, y, c: [u8; 3]| f.get(x, y).iter().zip(c).all(|(a, b)| a.abs_diff(b) < 70);
        assert!(near(256, 72, [0, 0, 255]), "웹캠 {:?}", f.get(256, 72));
        assert!(near(210, 28, [255, 0, 0]), "원 밖 {:?}", f.get(210, 28));
        assert!(near(160, 199, [255, 255, 255]), "키 {:?}", f.get(160, 199));
        let ring = |f: &PixelImage| (80..110).any(|x| f.get(x, 80)[1] > 80);
        assert!(all.iter().any(ring), "클릭 물결");
        // 중간에 그만두어도 된다. 너비를 줄이면 비율대로 줄어든다.
        let mut n = 0;
        frames(&p, 10, 160, &mut |f| {
            assert_eq!((f.w, f.h), (160, 120));
            n += 1;
            n < 2
        })
        .unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn a_vanished_source_finishes_the_file_and_tells_why() {
        for gone in [true, false] {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join("a.mp4");
            let mut s = sources("videotestsrc is-live=true num-buffers=30", 320, 200);
            s.alive = Box::new(move || !gone);
            let (tx, rx) = mpsc::channel();
            let r = go(&p, s, Box::new(move |e| drop(tx.send(e))));
            let e = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(e == RecordEvent::TargetGone, gone, "{e:?}");
            r.stop().unwrap();
            assert!(info(&p).unwrap().duration_ms > 500);
        }
        let t = tempfile::tempdir().unwrap();
        let bad = sources("videotestsrc num-buffers=0", 320, 200);
        assert!(start(&t.path().join("b.mp4"), VideoCodec::H264, 30, bad, Box::new(text), Box::new(|_| {})).is_err());
        let mut mute = sources(RED, 320, 200);
        mute.audio = vec![pcm("fakesrc num-buffers=0")];
        assert!(start(&t.path().join("c.mp4"), VideoCodec::H264, 30, mute, Box::new(text), Box::new(|_| {})).is_err());
    }

    #[test]
    fn sizes_and_sample_counts_add_up() {
        assert_eq!(even(1921.0, 1081.4), (1920, 1080));
        assert_eq!(even(1.0, 1.0), (16, 16));
        for fps in [30, 60, 29, 7] {
            let sum: u64 = (0..u64::from(fps) * 10).map(|n| samples(n + 1, fps) - samples(n, fps)).sum();
            assert_eq!(sum, RATE as u64 * 10);
        }
        assert!(parse_details("").is_none());
    }
}
