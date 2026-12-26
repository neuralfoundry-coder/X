//! 화면 읽기 (`wlr-screencopy`: sway, Hyprland, niri 등). GNOME과 KDE에는 없어 포털을 쓴다.
//!
//! 창마다 구분하지 않는 규약이라 X의 창도 함께 찍힌다.

use std::os::fd::AsFd;

use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1 as frame, zwlr_screencopy_manager_v1 as manager,
};
use x_pal::*;

#[derive(Default)]
struct State {
    /// (연결 안 번호, 이름)
    names: Vec<(u32, String)>,
    /// 형식, 폭, 높이, 줄 바이트.
    buffer: Option<(wl_shm::Format, u32, u32, u32)>,
    flipped: bool,
    done: Option<bool>,
}

pub fn available() -> bool {
    super::connect::<State>()
        .is_ok_and(|(_, g, q)| g.bind::<manager::ZwlrScreencopyManagerV1, _, _>(&q.handle(), 1..=1, ()).is_ok())
}

fn memfd(size: u64) -> PalResult<std::fs::File> {
    use std::os::fd::FromRawFd;
    // SAFETY: 이름은 널로 끝난다. 성공하면 새 파일 번호를 우리가 갖는다.
    let f = unsafe {
        let fd = libc::memfd_create(c"x-capture".as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 {
            return Err(crate::util::io_err(std::io::Error::last_os_error()));
        }
        std::fs::File::from_raw_fd(fd)
    };
    f.set_len(size).map_err(crate::util::io_err)?;
    Ok(f)
}

/// 디스플레이 하나의 사각형을 찍는다. `r`은 디스플레이 안의 논리 좌표다.
pub fn grab(display: &DisplayId, r: Rect, cursor: bool) -> PalResult<PixelImage> {
    use std::os::unix::fs::FileExt;
    let gone = |_| PalError::Os("wayland".into());
    let (_c, globals, mut q) = super::connect::<State>()?;
    let qh = q.handle();
    let no = |_| PalError::unsupported("pal.linux.no_capture");
    let m: manager::ZwlrScreencopyManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(no)?;
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).map_err(no)?;
    let mut s = State::default();
    let outputs: Vec<(u32, wl_output::WlOutput)> = globals
        .contents()
        .clone_list()
        .into_iter()
        .filter(|g| g.interface == wl_output::WlOutput::interface().name)
        .map(|g| (g.name, globals.registry().bind(g.name, g.version.min(4), &qh, g.name)))
        .collect();
    q.roundtrip(&mut s).map_err(gone)?;
    let id = s.names.iter().find(|n| n.1 == display.0).map(|n| n.0).ok_or(PalError::NotFound)?;
    let out = outputs.iter().find(|o| o.0 == id).ok_or(PalError::NotFound)?;
    let f = m.capture_output_region(cursor.into(), &out.1, r.x, r.y, r.w, r.h, &qh, ());
    while s.buffer.is_none() && s.done.is_none() {
        q.blocking_dispatch(&mut s).map_err(gone)?;
    }
    let (format, w, h, stride) = s.buffer.ok_or(PalError::NotFound)?;
    use wl_shm::Format as F;
    let swap = match format {
        F::Xrgb8888 | F::Argb8888 => true,
        F::Xbgr8888 | F::Abgr8888 => false,
        _ => return Err(PalError::unsupported("pal.linux.capture_format")),
    };
    let size = u64::from(stride) * u64::from(h);
    let file = memfd(size)?;
    let pool = shm.create_pool(file.as_fd(), size as i32, &qh, ());
    let b = pool.create_buffer(0, w as i32, h as i32, stride as i32, format, &qh, ());
    f.copy(&b);
    while s.done.is_none() {
        q.blocking_dispatch(&mut s).map_err(gone)?;
    }
    if s.done != Some(true) {
        return Err(PalError::Os("screencopy".into()));
    }
    let mut img = PixelImage::new(w, h, w as f32 / r.w as f32);
    for (i, line) in img.rgba.chunks_exact_mut(w as usize * 4).enumerate() {
        let row = if s.flipped { h as usize - 1 - i } else { i };
        file.read_exact_at(line, row as u64 * u64::from(stride)).map_err(crate::util::io_err)?;
        for p in line.as_chunks_mut::<4>().0 {
            if swap {
                p.swap(0, 2);
            }
            p[3] = 255;
        }
    }
    Ok(img)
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
        if let wl_output::Event::Name { name } = e {
            s.names.push((*id, name));
        }
    }
}

impl Dispatch<frame::ZwlrScreencopyFrameV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &frame::ZwlrScreencopyFrameV1,
        e: frame::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            frame::Event::Buffer { format: WEnum::Value(f), width, height, stride } => {
                s.buffer = Some((f, width, height, stride));
            }
            frame::Event::Flags { flags: WEnum::Value(f) } => s.flipped = f.contains(frame::Flags::YInvert),
            frame::Event::Ready { .. } => s.done = Some(true),
            frame::Event::Failed => s.done = Some(false),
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

super::ignore_events!(State: manager::ZwlrScreencopyManagerV1, wl_shm::WlShm, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer);
