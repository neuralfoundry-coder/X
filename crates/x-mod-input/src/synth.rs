//! 합성 스레드 (specs/07 §8.1, §8.4).
//!
//! 진행 중인 보간이 없으면 `park`로 잠들어 깨어나지 않는다. 보간 중에만 포인터가 있는 디스플레이의
//! 주사율로 [`step`]을 돌려 스크롤을 합성한다(FR-INP-028). 버튼에 배정한 키 조합도 이 스레드가 낸다.
//! 한 스레드가 순서대로 하므로 누름과 뗌, "모두 떼기"의 순서가 뒤바뀌지 않는다.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use parking_lot::Mutex;
use x_pal::input::{Chord, HookShared, InputHub, Mods};

use crate::smooth::{FRAME_US, SmoothParams, SmoothState, add_input, cancel, step};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SynthMsg {
    Input {
        dx: f32,
        dy: f32,
        at_us: u64,
        params: SmoothParams,
        mods: Mods,
    },
    /// 남은 거리를 버린다 (FR-INP-029).
    Cancel,
    Chord {
        chord: Chord,
        down: bool,
    },
    /// 조합을 `times`번 누르고 뗀다.
    Tap {
        chord: Chord,
        times: u8,
    },
    Click {
        button: u8,
    },
    /// 눌린 채 남은 합성 입력을 모두 뗀다 (FR-INP-069).
    Release,
}

/// 합성 스레드 손잡이. 버리면 스레드가 끝난다.
pub struct Synth {
    tx: Mutex<mpsc::Sender<SynthMsg>>,
    thread: std::thread::Thread,
    stop: Arc<AtomicBool>,
    shared: Arc<HookShared>,
}

impl std::fmt::Debug for Synth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Synth").finish_non_exhaustive()
    }
}

impl Synth {
    pub fn spawn(hub: Arc<dyn InputHub>, shared: Arc<HookShared>) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<SynthMsg>();
        let stop = Arc::new(AtomicBool::new(false));
        let (stop2, shared2) = (stop.clone(), shared.clone());
        let handle = std::thread::Builder::new().name("x-input-synth".into()).spawn(move || {
            run(&rx, &stop2, hub.as_ref(), &shared2);
            hub.release_synthesized();
            shared2.synth_drained();
        })?;
        Ok(Self { tx: Mutex::new(tx), thread: handle.thread().clone(), stop, shared })
    }

    pub fn send(&self, msg: SynthMsg) {
        if self.stop.load(Ordering::Acquire) {
            return;
        }
        // 이 스레드가 100 ms 넘게 비우지 못하면 훅이 변환 없이 통과시킨다 (FR-INP-066).
        self.shared.synth_queued(x_core::monotonic_us());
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

/// 진행 중인 보간 하나의 문맥.
struct Running {
    state: SmoothState,
    mods: Mods,
    /// 보간을 시작할 때 포인터 아래에 있던 창. 바뀌면 멈춘다 (FR-INP-029).
    window: Option<u64>,
    frame_us: u64,
    next_us: u64,
}

fn run(rx: &mpsc::Receiver<SynthMsg>, stop: &AtomicBool, hub: &dyn InputHub, shared: &HookShared) {
    let mut run: Option<Running> = None;
    let report = |r: x_pal::PalResult<()>| {
        if let Err(e) = r {
            tracing::debug!(error = %e, "입력 합성 실패");
        }
    };
    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        loop {
            match rx.try_recv() {
                Ok(SynthMsg::Input { dx, dy, at_us, params, mods }) => {
                    let now = x_core::monotonic_us();
                    let r = run.get_or_insert_with(|| Running {
                        state: SmoothState::new(params),
                        mods,
                        window: None,
                        frame_us: FRAME_US,
                        next_us: 0,
                    });
                    if !r.state.active {
                        r.window = hub.window_under_pointer();
                        r.frame_us = hub.frame_interval_us().unwrap_or(FRAME_US).clamp(2_000, 50_000);
                        r.next_us = now + r.frame_us;
                    }
                    r.mods = mods;
                    r.state.params = params;
                    r.state = add_input(r.state, dx as f64, dy as f64, at_us, now);
                }
                Ok(SynthMsg::Cancel) => {
                    if let Some(r) = &mut run {
                        r.state = cancel(r.state, x_core::monotonic_us());
                    }
                }
                Ok(SynthMsg::Chord { chord, down }) => report(hub.synthesize_chord(chord, down)),
                Ok(SynthMsg::Tap { chord, times }) => {
                    for _ in 0..times {
                        report(hub.synthesize_chord(chord, true).and_then(|()| hub.synthesize_chord(chord, false)));
                    }
                }
                Ok(SynthMsg::Click { button }) => report(hub.synthesize_click(button)),
                Ok(SynthMsg::Release) => hub.release_synthesized(),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        shared.synth_drained();
        let Some(r) = run.as_mut().filter(|r| r.state.active) else {
            // 진행 중인 보간이 없으면 잠든다. 깨어남 0회.
            std::thread::park();
            continue;
        };
        let now = x_core::monotonic_us();
        if now < r.next_us {
            std::thread::park_timeout(Duration::from_micros(r.next_us - now));
            continue;
        }
        // 늦었으면 놓친 프레임은 건너뛴다. 위치는 시각으로 계산하므로 합은 같다.
        r.next_us += r.frame_us * (1 + (now - r.next_us) / r.frame_us);
        if r.window.is_some() && hub.window_under_pointer() != r.window {
            r.state = cancel(r.state, now);
            continue;
        }
        let ((dx, dy), next) = step(r.state, now);
        r.state = next;
        if (dx, dy) != (0.0, 0.0) && hub.synthesize_scroll_with(dx, dy, r.mods).is_err() {
            r.state = cancel(next, now);
        }
    }
}
