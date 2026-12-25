//! 창 (EWMH/ICCCM, specs/02 §8). 창 관리자에게 부탁하고, 결과는 다시 읽어 확인한다.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use x_pal::*;
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;

use super::{X11, err};
use crate::desktop::AppIndex;
use crate::util::run;

pub struct X11Windows {
    x: Arc<X11>,
    apps: Arc<AppIndex>,
    /// 마지막으로 활성이던 창.
    last: Arc<AtomicU32>,
}

/// 창 관리자가 붙인 테두리와, 앱이 스스로 그린 그림자 (왼쪽, 오른쪽, 위, 아래).
type Extents = [i32; 4];

fn extents(x: &X11, w: Window, name: Atom) -> Extents {
    let v = x.prop32(w, name).unwrap_or_default();
    <[u32; 4]>::try_from(v).map(|a| a.map(|n| n as i32)).unwrap_or_default()
}

/// 창을 감싼 가장 바깥 창을 찾아 이동을 듣는다. 감싸지 않았으면 자기 자신이다.
fn watch_frame(x: &X11, w: Window) -> Window {
    let mut f = w;
    while let Some(t) = x.conn.query_tree(f).ok().and_then(|c| c.reply().ok()) {
        if t.parent == t.root || t.parent == x11rb::NONE {
            break;
        }
        f = t.parent;
    }
    if f != w {
        let m = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
        let _ = x.conn.change_window_attributes(f, &m).map(|c| c.ignore_error());
    }
    f
}

/// 도크가 예약한 자리: 왼쪽, 오른쪽, 위, 아래.
pub fn struts(x: &X11) -> Vec<Extents> {
    let atom =
        |n: &[u8]| x.conn.intern_atom(true, n).ok().and_then(|c| c.reply().ok()).map(|r| r.atom).filter(|a| *a != 0);
    let (partial, full) = (atom(b"_NET_WM_STRUT_PARTIAL"), atom(b"_NET_WM_STRUT"));
    let list = x.prop32(x.root, x.atoms._NET_CLIENT_LIST_STACKING).unwrap_or_default();
    list.into_iter()
        .filter_map(|w| {
            let v = [partial, full]
                .into_iter()
                .flatten()
                .map(|a| x.prop32(w, a).unwrap_or_default())
                .find(|v| v.len() >= 4)?;
            Some([v[0] as i32, v[1] as i32, v[2] as i32, v[3] as i32])
        })
        .filter(|s| s.iter().any(|v| *v > 0))
        .collect()
}

/// `WM_CLASS`: (인스턴스, 클래스).
fn class(x: &X11, w: Window) -> (String, String) {
    let raw = x.prop_bytes(w, AtomEnum::WM_CLASS.into()).unwrap_or_default();
    let mut p = raw.split(|b| *b == 0).map(|b| String::from_utf8_lossy(b).into_owned());
    (p.next().unwrap_or_default(), p.next().unwrap_or_default())
}

fn app_id(x: &X11, apps: &AppIndex, w: Window) -> String {
    let (instance, class) = class(x, w);
    apps.by_class(&class, &instance)
}

fn active(x: &X11) -> Option<Window> {
    x.prop32(x.root, x.atoms._NET_ACTIVE_WINDOW).ok()?.first().copied().filter(|w| *w != 0)
}

/// 크기 힌트: 최소와 최대가 같으면 크기를 바꿀 수 없다.
fn resizable(x: &X11, w: Window) -> bool {
    let h = x11rb::properties::WmSizeHints::get_normal_hints(&x.conn, w).ok().and_then(|c| c.reply().ok()).flatten();
    match h.map(|h| (h.min_size, h.max_size)) {
        Some((Some(a), Some(b))) => a != b,
        _ => true,
    }
}

impl X11Windows {
    pub fn new(x: Arc<X11>, apps: Arc<AppIndex>) -> Self {
        let last = Arc::new(AtomicU32::new(active(&x).unwrap_or(0)));
        Self { x, apps, last }
    }

    /// 활성 창. X의 팔레트처럼 창 관리자를 거치지 않는 창이 키를 받는 동안과 돌려준 직후에는 창 관리자가
    /// 활성 창이 없다고 적는다. 그때는 직전 창이 아직 보이면 그것이 사용자가 쓰던 창이다 (FR-LAU-003, FR-WIN-011).
    fn current(&self) -> Option<Window> {
        if let Some(w) = active(&self.x) {
            self.last.store(w, Ordering::Relaxed);
            return Some(w);
        }
        Some(self.last.load(Ordering::Relaxed)).filter(|w| *w != 0 && self.shown(*w).unwrap_or(false))
    }

    /// 배치할 수 있는 창인가: 일반 창과 대화상자. 도크·바탕·알림은 아니다.
    fn ordinary(&self, w: Window) -> bool {
        let a = &self.x.atoms;
        let kinds = self.x.prop32(w, a._NET_WM_WINDOW_TYPE).unwrap_or_default();
        let ok = [a._NET_WM_WINDOW_TYPE_NORMAL, a._NET_WM_WINDOW_TYPE_DIALOG, a._NET_WM_WINDOW_TYPE_UTILITY];
        kinds.is_empty() || kinds.iter().any(|k| ok.contains(k))
    }

    /// 화면에 보이는 테두리를 포함한 사각형.
    fn frame(&self, w: Window) -> PalResult<Rect> {
        let c = &self.x.conn;
        let g = c.get_geometry(w).map_err(err)?.reply().map_err(err)?;
        let t = c.translate_coordinates(w, self.x.root, 0, 0).map_err(err)?.reply().map_err(err)?;
        let f = extents(&self.x, w, self.x.atoms._NET_FRAME_EXTENTS);
        let s = extents(&self.x, w, self.x.atoms._GTK_FRAME_EXTENTS);
        Ok(Rect::new(
            i32::from(t.dst_x) - f[0] + s[0],
            i32::from(t.dst_y) - f[2] + s[2],
            i32::from(g.width) + f[0] + f[1] - s[0] - s[1],
            i32::from(g.height) + f[2] + f[3] - s[2] - s[3],
        ))
    }

    fn info(&self, w: Window) -> PalResult<WindowInfo> {
        let (x, a) = (&self.x, &self.x.atoms);
        let frame = self.frame(w)?;
        let state = x.prop32(w, a._NET_WM_STATE)?;
        let kinds = x.prop32(w, a._NET_WM_WINDOW_TYPE)?;
        let fullscreen = state.contains(&a._NET_WM_STATE_FULLSCREEN);
        let title = x.prop_bytes(w, a._NET_WM_NAME).ok().filter(|t| !t.is_empty());
        let title = title.or_else(|| x.prop_bytes(w, AtomEnum::WM_NAME.into()).ok()).unwrap_or_default();
        Ok(WindowInfo {
            id: WindowId(w.into()),
            app_id: app_id(x, &self.apps, w),
            pid: x.prop32(w, a._NET_WM_PID)?.first().map_or(0, |p| *p as i32),
            frame,
            fullscreen,
            movable: !fullscreen,
            resizable: !fullscreen && resizable(x, w),
            is_dialog: kinds.first() == Some(&a._NET_WM_WINDOW_TYPE_DIALOG) || state.contains(&a._NET_WM_STATE_MODAL),
            title: (!title.is_empty()).then(|| String::from_utf8_lossy(&title).into_owned()),
        })
    }

    /// 위에 있는 창부터.
    fn stack(&self) -> PalResult<Vec<Window>> {
        let mut v = self.x.prop32(self.x.root, self.x.atoms._NET_CLIENT_LIST_STACKING)?;
        v.reverse();
        Ok(v)
    }

    fn here(&self, w: Window) -> PalResult<bool> {
        let (x, a) = (&self.x, &self.x.atoms);
        let on = x.prop32(w, a._NET_WM_DESKTOP)?.first().copied();
        let now = x.prop32(x.root, a._NET_CURRENT_DESKTOP)?.first().copied();
        // 0xFFFFFFFF는 모든 데스크톱에 보이는 창이다.
        Ok(on.is_none() || now.is_none() || on == Some(u32::MAX) || on == now)
    }

    fn shown(&self, w: Window) -> PalResult<bool> {
        let hidden = self.x.prop32(w, self.x.atoms._NET_WM_STATE)?.contains(&self.x.atoms._NET_WM_STATE_HIDDEN);
        Ok(!hidden && self.here(w)?)
    }

    /// 없는 창에 보낸 요청은 창 관리자가 조용히 버린다. 먼저 확인한다.
    fn exists(&self, id: WindowId) -> PalResult<Window> {
        let w = u32::try_from(id.0).map_err(|_| PalError::NotFound)?;
        self.x.conn.get_window_attributes(w).map_err(err)?.reply().map_err(err)?;
        Ok(w)
    }
}

/// 창 관리자의 가장자리 타일링이 켜져 있는가. 모르는 창 관리자면 `None`이고, 그때는 사용자에게 묻는다 (FR-WIN-038).
fn native_tiling(wm: &str, read: impl Fn(&str, &[&str]) -> Option<String>) -> Option<bool> {
    let flag = |s: String| match s.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    };
    match wm {
        "GNOME Shell" | "Mutter" => read("gsettings", &["get", "org.gnome.mutter", "edge-tiling"]).and_then(flag),
        "Mutter (Muffin)" | "Muffin" => {
            read("gsettings", &["get", "org.cinnamon.muffin", "edge-tiling"]).and_then(flag)
        }
        "Marco" => read("gsettings", &["get", "org.mate.Marco.general", "allow-tiling"]).and_then(flag),
        "Xfwm4" => read("xfconf-query", &["-c", "xfwm4", "-p", "/general/tile_on_move"]).and_then(flag),
        "KWin" => {
            let v = ["kreadconfig6", "kreadconfig5"].into_iter().find_map(|k| {
                let args = ["--file", "kwinrc", "--group", "Windows", "--key", "ElectricBorderTiling"];
                read(k, &[&args[..], &["--default", "true"]].concat())
            });
            v.and_then(flag)
        }
        // 끌어서 붙이는 기능이 아예 없는 것들.
        "Openbox" | "Fluxbox" | "IceWM" | "i3" | "bspwm" | "dwm" | "LG3D" => Some(false),
        _ => None,
    }
}

impl Windows for X11Windows {
    fn capabilities(&self) -> Capability {
        let (x, a) = (&self.x, &self.x.atoms);
        let supported = x.prop32(x.root, a._NET_SUPPORTED).unwrap_or_default();
        if supported.contains(&a._NET_CLIENT_LIST_STACKING) && supported.contains(&a._NET_ACTIVE_WINDOW) {
            Capability::available()
        } else {
            Capability::unsupported("pal.linux.no_window_manager")
        }
    }

    fn focused(&self) -> PalResult<Option<WindowInfo>> {
        match self.current() {
            Some(w) if self.ordinary(w) => match self.info(w) {
                Err(PalError::NotFound) => Ok(None),
                r => r.map(Some),
            },
            _ => Ok(None),
        }
    }

    fn get(&self, id: WindowId) -> PalResult<WindowInfo> {
        self.info(u32::try_from(id.0).map_err(|_| PalError::NotFound)?)
    }

    fn list(&self) -> PalResult<Vec<WindowInfo>> {
        let v = self.stack()?;
        let v = v.into_iter().filter(|w| self.ordinary(*w) && self.shown(*w).unwrap_or(false));
        // 읽는 사이에 닫힌 창은 뺀다.
        Ok(v.filter_map(|w| self.info(w).ok()).collect())
    }

    fn set_frame(&self, id: WindowId, frame: Rect) -> PalResult<()> {
        let w = self.exists(id)?;
        let (x, a) = (&self.x, &self.x.atoms);
        if frame.w <= 0 || frame.h <= 0 {
            return Err(PalError::Os("empty frame".into()));
        }
        let state = x.prop32(w, a._NET_WM_STATE)?;
        if state.contains(&a._NET_WM_STATE_FULLSCREEN) {
            return Err(PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.linux.window_fullscreen") });
        }
        let (h, v) = (a._NET_WM_STATE_MAXIMIZED_HORZ, a._NET_WM_STATE_MAXIMIZED_VERT);
        if state.contains(&h) || state.contains(&v) {
            // 최대화된 창은 이동 요청을 받지 않는다. 0 = 제거.
            x.ask_wm(w, a._NET_WM_STATE, [0, h, v, 2, 0])?;
            // 풀리면서 테두리 두께가 바뀔 수 있다. 반영된 뒤에 읽어야 크기가 맞는다.
            for _ in 0..20 {
                let s = x.prop32(w, a._NET_WM_STATE)?;
                if !s.contains(&h) && !s.contains(&v) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        let f = extents(x, w, a._NET_FRAME_EXTENTS);
        let s = extents(x, w, a._GTK_FRAME_EXTENTS);
        // 창 관리자는 테두리를 뺀 안쪽 크기를 받는다. 앱이 그린 그림자는 안쪽에 들어 있다.
        let (iw, ih) = (frame.w - f[0] - f[1] + s[0] + s[1], frame.h - f[2] - f[3] + s[2] + s[3]);
        // 중력 10(Static): 좌표가 안쪽 창의 왼쪽 위라 테두리 해석이 갈리지 않는다.
        // 비트 8–11 = x, y, 너비, 높이. 비트 12–13 = 보낸 쪽(2, 사용자 도구).
        let flags = 10 | 0b1111 << 8 | 2 << 12;
        let (ix, iy) = (frame.x + f[0] - s[0], frame.y + f[2] - s[2]);
        x.ask_wm(w, a._NET_MOVERESIZE_WINDOW, [flags, ix as u32, iy as u32, iw.max(1) as u32, ih.max(1) as u32])?;
        x.flush()
    }

    fn focus(&self, id: WindowId) -> PalResult<()> {
        let w = self.exists(id)?;
        self.x.ask_wm(w, self.x.atoms._NET_ACTIVE_WINDOW, [2, 0, 0, 0, 0])?;
        self.x.flush()
    }

    fn watch(&self, listener: Listener<WindowEvent>) {
        let Ok(x) = self.x.another() else { return };
        let me = X11Windows { x: x.clone(), apps: self.apps.clone(), last: self.last.clone() };
        let on = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        if x.conn.change_window_attributes(x.root, &on).is_err() || x.flush().is_err() {
            return;
        }
        let _ = std::thread::Builder::new().name("x-windows".into()).spawn(move || {
            // 앱 창 → 창 관리자가 씌운 가장 바깥 창.
            let mut known: HashMap<Window, Window> = HashMap::new();
            let mut last = active(&x);
            let mut last_app = last.map(|w| app_id(&x, &me.apps, w));
            let sync = |known: &mut HashMap<Window, Window>, tell: bool| {
                let now = me.stack().unwrap_or_default();
                for w in &now {
                    if known.contains_key(w) || !me.ordinary(*w) {
                        continue;
                    }
                    // 이동을 알려면 창마다 골라야 한다. 닫힌 창의 오류는 무시한다.
                    let m = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
                    let _ = x.conn.change_window_attributes(*w, &m).map(|c| c.ignore_error());
                    known.insert(*w, watch_frame(&x, *w));
                    if tell {
                        listener(WindowEvent::Created(WindowId((*w).into())));
                    }
                }
                let gone: Vec<Window> = known.keys().filter(|w| !now.contains(w)).copied().collect();
                for w in gone {
                    known.remove(&w);
                    listener(WindowEvent::Closed(WindowId(w.into())));
                }
                let _ = x.flush();
            };
            sync(&mut known, false);
            while let Ok(e) = x.conn.wait_for_event() {
                match e {
                    Event::PropertyNotify(p) if p.atom == x.atoms._NET_CLIENT_LIST_STACKING => sync(&mut known, true),
                    Event::PropertyNotify(p) if p.atom == x.atoms._NET_ACTIVE_WINDOW => {
                        let now = active(&x);
                        if now == last {
                            continue;
                        }
                        last = now;
                        let Some(w) = now else { continue };
                        me.last.store(w, Ordering::Relaxed);
                        listener(WindowEvent::Focused(WindowId(w.into())));
                        let app = app_id(&x, &me.apps, w);
                        if last_app.as_ref() != Some(&app) {
                            last_app = Some(app.clone());
                            listener(WindowEvent::AppActivated(app));
                        }
                    }
                    // 끄는 동안 앱 창에는 알리지 않고 테두리 창만 옮기는 창 관리자(openbox 등)가 있다 (FR-WIN-033).
                    Event::ConfigureNotify(c) => {
                        let hit = known.iter().find(|(w, f)| **w == c.window || **f == c.window);
                        if let Some((w, _)) = hit {
                            listener(WindowEvent::Moved(WindowId((*w).into())));
                        }
                    }
                    Event::ReparentNotify(r) => {
                        if let Some(f) = known.get_mut(&r.window) {
                            *f = watch_frame(&x, r.window);
                            let _ = x.flush();
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    fn edge_tiling(&self) -> PalResult<EdgeTiling> {
        let (x, a) = (&self.x, &self.x.atoms);
        let check = x.prop32(x.root, a._NET_SUPPORTING_WM_CHECK)?.first().copied();
        let name = check.and_then(|w| x.prop_bytes(w, a._NET_WM_NAME).ok()).unwrap_or_default();
        let enabled = native_tiling(&String::from_utf8_lossy(&name), |p, a| run(p, a).ok());
        Ok(EdgeTiling { enabled, settings_url: None })
    }

    fn frontmost_app(&self) -> PalResult<Option<String>> {
        Ok(self.current().map(|w| app_id(&self.x, &self.apps, w)))
    }

    fn is_visible(&self, id: WindowId) -> PalResult<bool> {
        self.shown(self.exists(id)?)
    }

    fn has_windows_elsewhere(&self, app: &str) -> PalResult<bool> {
        Ok(self
            .stack()?
            .into_iter()
            .any(|w| self.ordinary(w) && !self.here(w).unwrap_or(true) && app_id(&self.x, &self.apps, w) == app))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_win_038_native_tiling_is_read_per_window_manager() {
        let on = |_: &str, _: &[&str]| Some("true\n".to_string());
        let none = |_: &str, _: &[&str]| None;
        assert_eq!(native_tiling("GNOME Shell", on), Some(true));
        assert_eq!(native_tiling("Xfwm4", |_, _| Some("false".into())), Some(false));
        assert_eq!(native_tiling("GNOME Shell", none), None, "읽지 못하면 묻는다");
        assert_eq!(native_tiling("Openbox", none), Some(false));
        assert_eq!(native_tiling("Unknown", on), None);
        // Plasma 5만 있어도 읽는다.
        let five = |p: &str, _: &[&str]| (p == "kreadconfig5").then(|| "false".to_string());
        assert_eq!(native_tiling("KWin", five), Some(false));
    }
}
