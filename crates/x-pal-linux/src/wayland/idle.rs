//! 유휴 시간 (`ext-idle-notify-v1`). 컴포지터는 정해 둔 시간이 지났을 때와 다시 움직였을 때만 알린다.

use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::{ext_idle_notification_v1, ext_idle_notifier_v1};
use x_pal::{PalError, PalResult};

/// 이만큼 입력이 없으면 유휴로 센다. 그보다 짧은 유휴는 0으로 보인다.
const STEP_MS: u32 = 1000;

type Once = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Shared {
    since: Mutex<Option<Instant>>,
    waiting: Mutex<Vec<Once>>,
}

#[derive(Clone)]
pub struct IdleTracker(Arc<Shared>);

struct State(Arc<Shared>);

impl IdleTracker {
    pub fn start() -> PalResult<Self> {
        let (_c, globals, mut queue) = super::connect::<State>()?;
        let qh = queue.handle();
        let no = || PalError::unsupported("pal.linux.no_idle");
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|_| no())?;
        let n: ext_idle_notifier_v1::ExtIdleNotifierV1 = globals.bind(&qh, 1..=1, ()).map_err(|_| no())?;
        n.get_idle_notification(STEP_MS, &seat, &qh, ());
        let shared = Arc::new(Shared::default());
        let mut state = State(shared.clone());
        queue.roundtrip(&mut state).map_err(|_| no())?;
        std::thread::Builder::new()
            .name("x-idle".into())
            .spawn(move || while queue.blocking_dispatch(&mut state).is_ok() {})
            .map_err(crate::util::io_err)?;
        Ok(Self(shared))
    }

    pub fn seconds(&self) -> f64 {
        self.0.since.lock().map_or(0.0, |t| t.elapsed().as_secs_f64() + f64::from(STEP_MS) / 1000.0)
    }

    /// 지금 유휴면 다음 입력에, 아니면 바로 알린다 (이미 쓰고 있다).
    pub fn on_active(&self, f: Once) {
        let idle = self.0.since.lock();
        if idle.is_some() {
            self.0.waiting.lock().push(f);
        } else {
            drop(idle);
            std::thread::spawn(f);
        }
    }
}

impl Dispatch<ext_idle_notification_v1::ExtIdleNotificationV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &ext_idle_notification_v1::ExtIdleNotificationV1,
        e: ext_idle_notification_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            ext_idle_notification_v1::Event::Idled => *s.0.since.lock() = Some(Instant::now()),
            ext_idle_notification_v1::Event::Resumed => {
                *s.0.since.lock() = None;
                let w = std::mem::take(&mut *s.0.waiting.lock());
                w.into_iter().for_each(|f| f());
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

super::ignore_events!(State: wl_seat::WlSeat, ext_idle_notifier_v1::ExtIdleNotifierV1);
