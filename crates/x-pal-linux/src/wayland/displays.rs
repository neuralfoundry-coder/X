//! 디스플레이 (`wl_output` + `xdg-output`). 좌표는 컴포지터의 논리 좌표다.

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::Mutex;
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};
use x_pal::*;

use crate::sway::Ipc;

#[derive(Clone, Debug, Default)]
struct Output {
    name: String,
    /// 물리 픽셀.
    mode: (i32, i32),
    refresh: i32,
    pos: (i32, i32),
    logical: Option<Rect>,
    scale: i32,
    rotated: bool,
}

impl Output {
    fn frame(&self) -> Rect {
        let (w, h) = if self.rotated { (self.mode.1, self.mode.0) } else { self.mode };
        let s = self.scale.max(1);
        self.logical.filter(|r| r.w > 0).unwrap_or(Rect::new(self.pos.0, self.pos.1, w / s, h / s))
    }
    fn factor(&self) -> f32 {
        let w = if self.rotated { self.mode.1 } else { self.mode.0 };
        let f = self.frame();
        if f.w > 0 && w > 0 { w as f32 / f.w as f32 } else { self.scale.max(1) as f32 }
    }
}

#[derive(Default)]
struct Shared {
    outputs: Mutex<BTreeMap<u32, Output>>,
    listeners: Mutex<Vec<Listener<()>>>,
}

pub struct WaylandDisplays {
    shared: Arc<Shared>,
    sway: Option<Ipc>,
}

struct State {
    shared: Arc<Shared>,
    manager: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
    live: BTreeMap<u32, wl_output::WlOutput>,
}

impl State {
    fn add(&mut self, reg: &wl_registry::WlRegistry, id: u32, version: u32, qh: &QueueHandle<Self>) {
        let o: wl_output::WlOutput = reg.bind(id, version.min(4), qh, id);
        if let Some(m) = &self.manager {
            m.get_xdg_output(&o, qh, id);
        }
        self.live.insert(id, o);
        self.shared.outputs.lock().insert(id, Output::default());
    }

    fn changed(&self) {
        self.shared.listeners.lock().iter().for_each(|f| f(()));
    }
}

impl WaylandDisplays {
    pub fn start(sway: Option<Ipc>) -> PalResult<Self> {
        let (_c, globals, mut queue) = super::connect::<State>()?;
        let qh = queue.handle();
        let shared = Arc::new(Shared::default());
        let mut state =
            State { shared: shared.clone(), manager: globals.bind(&qh, 1..=3, ()).ok(), live: BTreeMap::new() };
        for g in globals.contents().clone_list() {
            if g.interface == wl_output::WlOutput::interface().name {
                state.add(globals.registry(), g.name, g.version, &qh);
            }
        }
        for _ in 0..2 {
            queue.roundtrip(&mut state).map_err(|_| PalError::unsupported("pal.linux.no_display"))?;
        }
        std::thread::Builder::new()
            .name("x-displays".into())
            .spawn(move || while queue.blocking_dispatch(&mut state).is_ok() {})
            .map_err(crate::util::io_err)?;
        Ok(Self { shared, sway })
    }
}

impl Displays for WaylandDisplays {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn displays(&self) -> PalResult<Vec<Display>> {
        let areas = self.sway.as_ref().map(Ipc::work_areas).unwrap_or_default();
        let outs: Vec<Output> = self.shared.outputs.lock().values().filter(|o| o.mode.0 > 0).cloned().collect();
        // Wayland에는 주 디스플레이가 없다. 원점에 있는 것을 주 디스플레이로 본다.
        let primary = outs.iter().map(|o| (o.frame().x, o.frame().y)).min();
        Ok(outs
            .into_iter()
            .map(|o| {
                let frame = o.frame();
                Display {
                    // 막대가 차지한 영역을 알려 주는 공통 규약은 없다. sway만 IPC로 안다.
                    work_area: areas.iter().find(|a| a.0 == o.name).map_or(frame, |a| a.1),
                    builtin: crate::x11::displays::builtin(&o.name),
                    scale: o.factor(),
                    primary: Some((frame.x, frame.y)) == primary,
                    id: DisplayId(o.name),
                    frame,
                }
            })
            .collect())
    }

    fn watch(&self, listener: Listener<()>) {
        self.shared.listeners.lock().push(listener);
    }

    fn mirrored(&self) -> PalResult<bool> {
        let o: Vec<Rect> = self.shared.outputs.lock().values().map(Output::frame).collect();
        Ok(o.iter().enumerate().any(|(i, a)| o[i + 1..].contains(a)))
    }

    fn refresh_hz(&self) -> f32 {
        let fastest = self.shared.outputs.lock().values().map(|o| o.refresh).max().unwrap_or(0);
        if fastest > 0 { fastest as f32 / 1000.0 } else { 60.0 }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        s: &mut Self,
        _: &wl_output::WlOutput,
        e: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut done = false;
        {
            let mut all = s.shared.outputs.lock();
            let Some(o) = all.get_mut(id) else { return };
            match e {
                wl_output::Event::Geometry { x, y, transform, .. } => {
                    use wl_output::Transform as T;
                    o.pos = (x, y);
                    o.rotated = matches!(transform, WEnum::Value(T::_90 | T::_270 | T::Flipped90 | T::Flipped270));
                }
                wl_output::Event::Mode { flags: WEnum::Value(f), width, height, refresh }
                    if f.contains(wl_output::Mode::Current) =>
                {
                    o.mode = (width, height);
                    o.refresh = refresh;
                }
                wl_output::Event::Scale { factor } => o.scale = factor,
                wl_output::Event::Name { name } => o.name = name,
                wl_output::Event::Done => done = true,
                _ => {}
            }
        }
        if done {
            s.changed();
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, u32> for State {
    fn event(
        s: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        e: zxdg_output_v1::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut all = s.shared.outputs.lock();
        let Some(o) = all.get_mut(id) else { return };
        let r = o.logical.get_or_insert_default();
        match e {
            zxdg_output_v1::Event::LogicalPosition { x, y } => (r.x, r.y) = (x, y),
            zxdg_output_v1::Event::LogicalSize { width, height } => (r.w, r.h) = (width, height),
            zxdg_output_v1::Event::Name { name } if o.name.is_empty() => o.name = name,
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        s: &mut Self,
        r: &wl_registry::WlRegistry,
        e: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match e {
            wl_registry::Event::Global { name, interface, version }
                if interface == wl_output::WlOutput::interface().name =>
            {
                s.add(r, name, version, qh);
            }
            wl_registry::Event::GlobalRemove { name } if s.live.remove(&name).is_some() => {
                s.shared.outputs.lock().remove(&name);
                s.changed();
            }
            _ => {}
        }
    }
}

super::ignore_events!(State: zxdg_output_manager_v1::ZxdgOutputManagerV1);
