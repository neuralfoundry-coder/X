//! 세션 감지 (ADR-007 결정 1). 화면 서버와 컴포지터를 환경 변수로 가린다.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayServer {
    X11,
    Wayland,
    /// 화면 없음 (서비스, 원격 셸).
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compositor {
    Gnome,
    Kde,
    Sway,
    Hyprland,
    Niri,
    Cosmic,
    Other,
}

#[derive(Clone, Debug)]
pub struct Session {
    pub server: DisplayServer,
    pub compositor: Compositor,
    /// X 서버 (`DISPLAY`).
    pub display: Option<String>,
    /// sway IPC 소켓.
    pub sway_socket: Option<PathBuf>,
}

impl Session {
    pub fn detect() -> Self {
        Self::from_vars(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
    }

    /// Wayland 앱도 `DISPLAY`(XWayland)를 갖는다. XWayland로는 네이티브 창을 볼 수 없으므로 Wayland가 먼저다.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Self {
        let server = if var("WAYLAND_DISPLAY").is_some() || var("XDG_SESSION_TYPE").as_deref() == Some("wayland") {
            DisplayServer::Wayland
        } else if var("DISPLAY").is_some() {
            DisplayServer::X11
        } else {
            DisplayServer::None
        };
        let desktop = var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
        let is = |n: &str| desktop.split(':').any(|d| d == n);
        let sway_socket = var("SWAYSOCK").map(PathBuf::from);
        let compositor = if sway_socket.is_some() || is("sway") {
            Compositor::Sway
        } else if var("HYPRLAND_INSTANCE_SIGNATURE").is_some() || is("hyprland") {
            Compositor::Hyprland
        } else if var("NIRI_SOCKET").is_some() || is("niri") {
            Compositor::Niri
        } else if is("gnome") || is("ubuntu") {
            Compositor::Gnome
        } else if is("kde") {
            Compositor::Kde
        } else if is("cosmic") {
            Compositor::Cosmic
        } else {
            Compositor::Other
        };
        Self { server, compositor, display: var("DISPLAY"), sway_socket }
    }

    /// 다른 앱의 창을 다룰 수 없는 이유.
    pub fn window_reason(&self) -> &'static str {
        match (self.server, self.compositor) {
            (DisplayServer::None, _) => "pal.linux.no_display",
            (_, Compositor::Gnome) => "pal.linux.windows_gnome",
            (_, Compositor::Kde) => "pal.linux.windows_kde",
            _ => "pal.linux.windows_wayland",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(vars: &[(&str, &str)]) -> Session {
        Session::from_vars(|k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()))
    }

    #[test]
    fn wayland_wins_over_xwayland() {
        let s = detect(&[("DISPLAY", ":0"), ("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME")]);
        assert_eq!((s.server, s.compositor), (DisplayServer::Wayland, Compositor::Gnome));
        assert_eq!(s.window_reason(), "pal.linux.windows_gnome");
        let s = detect(&[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "KDE")]);
        assert_eq!((s.server, s.compositor), (DisplayServer::X11, Compositor::Kde));
        let s = detect(&[("WAYLAND_DISPLAY", "w"), ("SWAYSOCK", "/run/s")]);
        assert_eq!(s.compositor, Compositor::Sway);
        assert_eq!(detect(&[]).server, DisplayServer::None);
    }
}
