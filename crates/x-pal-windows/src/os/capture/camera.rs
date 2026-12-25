//! 웹캠 화면 (FR-CAP-059).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use x_pal::{PalError, PalResult};

use super::super::os_err;
use super::video::{Reader, attributes, startup};
use crate::compose::Frame;

/// 연결된 카메라 중 첫 번째. 없으면 `None`.
fn first() -> windows::core::Result<Option<IMFActivate>> {
    startup()?;
    let a = attributes(1)?;
    // SAFETY: 배열은 OS가 잡고, 원소를 모두 꺼내 버린 뒤 푼다.
    unsafe {
        a.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let (mut list, mut n) = (std::ptr::null_mut::<Option<IMFActivate>>(), 0);
        MFEnumDeviceSources(&a, &mut list, &mut n)?;
        let mut out = None;
        for i in 0..n as usize {
            let d = std::ptr::read(list.add(i));
            out = out.or(d);
        }
        CoTaskMemFree(Some(list.cast()));
        Ok(out)
    }
}

pub fn present() -> bool {
    first().is_ok_and(|d| d.is_some())
}

/// 카메라를 읽는 스레드. 버리면 카메라를 끈다.
pub struct Camera {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Camera {
    pub fn start(each: impl Fn(Frame) + Send + 'static) -> PalResult<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let flag = stop.clone();
        let run = move || {
            let open = || -> PalResult<(IMFMediaSource, Reader)> {
                let d = first().map_err(os_err("카메라"))?;
                let d = d.ok_or_else(|| PalError::unsupported("pal.win.no_media_device"))?;
                // SAFETY: 열거에서 받은 살아 있는 활성화 객체.
                let s: IMFMediaSource = unsafe { d.ActivateObject() }.map_err(os_err("카메라"))?;
                let r = Reader::from_source(&s)?;
                Ok((s, r))
            };
            let (source, mut reader) = match open() {
                Ok(v) => v,
                Err(e) => return drop(tx.send(Err(e))),
            };
            let _ = tx.send(Ok(()));
            while !flag.load(Ordering::Acquire) {
                match reader.video() {
                    Ok(Some((_, f))) => each(f),
                    // 장치가 빠졌다. 녹화는 이어진다.
                    _ => break,
                }
            }
            // SAFETY: 우리가 연 장치를 끈다.
            let _ = unsafe { source.Shutdown() };
        };
        let thread = std::thread::Builder::new()
            .name("x-capture-camera".into())
            .spawn(run)
            .map_err(|e| PalError::Os(e.kind().to_string()))?;
        rx.recv().map_err(|_| PalError::Os("카메라".into()))??;
        Ok(Self { stop, thread: Some(thread) })
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
