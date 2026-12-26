//! WASAPI: 시스템 소리(되받기)와 마이크를 48 kHz 스테레오 실수로 받는다 (FR-CAP-053).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use windows::Win32::Media::Audio::*;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use x_pal::{PalError, PalResult};

use super::super::{Handle, com, os_err};

fn device(mic: bool) -> windows::core::Result<IMMDevice> {
    com();
    // SAFETY: 이 스레드에서 COM을 초기화했다.
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        e.GetDefaultAudioEndpoint(if mic { eCapture } else { eRender }, eConsole)
    }
}

pub fn has_microphone() -> bool {
    device(true).is_ok()
}

struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    ready: Handle,
}

fn open(mic: bool) -> windows::core::Result<Stream> {
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: 2,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 48_000 * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    // 형식 변환은 OS가 한다.
    let mut flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if !mic {
        flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    }
    // SAFETY: 형식 구조체는 호출 동안 살아 있고, 이벤트 핸들은 스트림보다 늦게 닫힌다.
    unsafe {
        let client: IAudioClient = device(mic)?.Activate(CLSCTX_ALL, None)?;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
        let ready = Handle(CreateEventW(None, false, false, None)?);
        client.SetEventHandle(ready.0)?;
        let capture = client.GetService()?;
        client.Start()?;
        Ok(Stream { client, capture, ready })
    }
}

/// 받은 만큼 넘긴다: (교차 스테레오, 첫 표본의 시각(초)).
fn drain(s: &Stream, each: &impl Fn(Vec<f32>, f64)) -> windows::core::Result<()> {
    // SAFETY: 버퍼는 ReleaseBuffer 전까지 유효하고, 프레임 수 × 2개의 실수가 들어 있다.
    unsafe {
        while s.capture.GetNextPacketSize()? > 0 {
            let (mut p, mut n, mut flags, mut at) = (std::ptr::null_mut(), 0, 0, 0);
            s.capture.GetBuffer(&mut p, &mut n, &mut flags, None, Some(&mut at))?;
            let len = n as usize * 2;
            let v = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || p.is_null() {
                vec![0.0; len]
            } else {
                std::slice::from_raw_parts(p as *const f32, len).to_vec()
            };
            s.capture.ReleaseBuffer(n)?;
            // 시각은 성능 카운터를 100 ns로 바꾼 값이라 화면 프레임과 같은 시계다.
            each(v, at as f64 / 1e7);
        }
    }
    Ok(())
}

/// 소리를 받는 스레드. 버리면 멈춘다.
pub struct Sound {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Sound {
    /// 장치를 여는 데 실패하면 오류를 돌려준다. 녹음 중 장치가 빠지면 그 소리만 끊긴다.
    pub fn start(mic: bool, each: impl Fn(Vec<f32>, f64) + Send + 'static) -> PalResult<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let flag = stop.clone();
        let run = move || {
            let s = match open(mic) {
                Ok(s) => s,
                Err(e) => return drop(tx.send(Err(e))),
            };
            let _ = tx.send(Ok(()));
            while !flag.load(Ordering::Acquire) {
                // SAFETY: 살아 있는 이벤트. 소리가 없으면 신호가 오지 않으므로 멈추라는 표시를 보려고 깨어난다.
                unsafe { WaitForSingleObject(s.ready.0, 200) };
                if let Err(e) = drain(&s, &each) {
                    tracing::warn!(code = e.code().0, mic, "소리 받기가 끊겼다");
                    break;
                }
            }
            // SAFETY: 우리가 시작한 스트림.
            let _ = unsafe { s.client.Stop() };
        };
        let thread = std::thread::Builder::new()
            .name("x-capture-sound".into())
            .spawn(run)
            .map_err(|e| PalError::Os(e.kind().to_string()))?;
        match rx.recv() {
            Ok(Ok(())) => Ok(Self { stop, thread: Some(thread) }),
            Ok(Err(e)) => Err(os_err("WASAPI")(e)),
            Err(_) => Err(PalError::Os("WASAPI".into())),
        }
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
