//! Wayland (ADR-007). 컴포지터가 광고하는 규약만 쓴다. 없으면 그 기능은 이유가 있는 미지원이다.

pub mod clipboard;
pub mod displays;
pub mod idle;
pub mod screencopy;

use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, EventQueue};
use x_pal::{PalError, PalResult};

/// 새 연결과 전역 객체 목록.
pub fn connect<S>() -> PalResult<(Connection, GlobalList, EventQueue<S>)>
where
    S: Dispatch<wl_registry::WlRegistry, GlobalListContents> + 'static,
{
    let no = || PalError::unsupported("pal.linux.no_display");
    let c = Connection::connect_to_env().map_err(|_| no())?;
    let (globals, queue) = registry_queue_init::<S>(&c).map_err(|_| no())?;
    Ok((c, globals, queue))
}

/// 이벤트를 쓰지 않는 객체.
macro_rules! ignore_events {
    ($s:ty: $($i:ty),+ $(,)?) => {$(
        impl wayland_client::Dispatch<$i, ()> for $s {
            fn event(_: &mut Self, _: &$i, _: <$i as wayland_client::Proxy>::Event, _: &(), _: &wayland_client::Connection, _: &wayland_client::QueueHandle<Self>) {}
        }
    )+};
}
pub(crate) use ignore_events;
