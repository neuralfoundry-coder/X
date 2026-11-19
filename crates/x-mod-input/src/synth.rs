//! 합성 스레드 (specs/07 §8.1, §8.4).
//!
//! 진행 중인 보간이 없으면 `park`로 잠들어 깨어나지 않는다. 보간 중에만 약 120 Hz로
//! [`step`]을 돌려 `InputHub::synthesize_scroll`을 부른다.
//! TODO(FR-INP-028): 디스플레이 갱신에 맞춘 페이싱이 PAL에 생기면 고정 주기 대신 쓴다.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use parking_lot::Mutex;
use x_pal::DeviceClass;
use x_pal::input::InputHub;

use crate::scheme::SmoothLookup;
use crate::smooth::{FRAME_US, SmoothState, add_input, cancel, step};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SynthMsg {
    Input {
        dx: f32,
        dy: f32,
        at_us: u64,
        device: DeviceClass,
    },
    /// 남은 거리를 버린다 (FR-INP-029).
    Cancel,
}

/// 합성 스레드 손잡이. 버리면 스레드가 끝난다.
pub struct Synth {
    tx: Mutex<mpsc::Sender<SynthMsg>>,
    thread: std::thread::Thread,
    stop: Arc<AtomicBool>,
}

impl std::fmt::Debug for Synth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Synth").finish_non_exhaustive()
    }
}

impl Synth {
    pub fn spawn(
        hub: Arc<dyn InputHub>,
        lookup: Arc<Mutex<SmoothLookup>>,
        active_app: Arc<Mutex<Option<String>>>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<SynthMsg>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let handle = std::thread::Builder::new()
            .name("x-input-synth".into())
            .spawn(move || {
                run(rx, stop2, hub, lookup, active_app);
            })?;
        Ok(Self {
            tx: Mutex::new(tx),
            thread: handle.thread().clone(),
            stop,
        })
    }

    pub fn send(&self, msg: SynthMsg) {
        let _ = self.tx.lock().send(msg);
        self.thread.unpark();
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.thread.unpark();
    }
}

impl Drop for Synth {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(
    rx: mpsc::Receiver<SynthMsg>,
    stop: Arc<AtomicBool>,
    hub: Arc<dyn InputHub>,
    lookup: Arc<Mutex<SmoothLookup>>,
    active_app: Arc<Mutex<Option<String>>>,
) {
    let mut state: Option<SmoothState> = None;
    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        loop {
            match rx.try_recv() {
                Ok(SynthMsg::Input {
                    dx,
                    dy,
                    at_us,
                    device,
                }) => {
                    let now = x_core::monotonic_us();
                    let params = lookup.lock().get(active_app.lock().as_deref(), device);
                    let mut s = state.unwrap_or_else(|| SmoothState::new(params));
                    s.params = params;
                    state = Some(add_input(s, dx as f64, dy as f64, at_us, now));
                }
                Ok(SynthMsg::Cancel) => {
                    if let Some(s) = state {
                        state = Some(cancel(s, x_core::monotonic_us()));
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        match state {
            Some(s) if s.active => {
                let (d, ns) = step(s, x_core::monotonic_us());
                state = Some(ns);
                if d != (0.0, 0.0) && hub.synthesize_scroll(d.0, d.1).is_err() {
                    state = Some(cancel(ns, x_core::monotonic_us()));
                }
                if ns.active {
                    std::thread::park_timeout(Duration::from_micros(FRAME_US));
                }
            }
            // 진행 중인 보간이 없으면 잠든다. 깨어남 0회.
            _ => std::thread::park(),
        }
    }
    hub.release_synthesized();
}
