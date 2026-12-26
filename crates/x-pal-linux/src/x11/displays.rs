//! 디스플레이 (XRandR). 좌표는 루트 창의 픽셀이다. X11에는 디스플레이별 논리 좌표가 없다.

use std::sync::Arc;

use x_pal::*;
use x11rb::connection::Connection as _;
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;

use super::{X11, err};

pub struct X11Displays {
    x: Arc<X11>,
}

struct Monitor {
    name: String,
    frame: Rect,
    primary: bool,
    output: Option<randr::Output>,
}

/// 노트북 화면의 커넥터 이름.
pub fn builtin(name: &str) -> bool {
    ["eDP", "LVDS", "DSI"].iter().any(|p| name.starts_with(p))
}

/// EDID의 (제조사, 제품, 일련번호).
pub fn parse_edid(e: &[u8]) -> Option<(u32, u32, Option<u32>)> {
    if e.len() < 128 || e[..8] != [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] {
        return None;
    }
    let serial = u32::from_le_bytes([e[12], e[13], e[14], e[15]]);
    Some((
        u16::from_be_bytes([e[8], e[9]]).into(),
        u16::from_le_bytes([e[10], e[11]]).into(),
        Some(serial).filter(|s| *s != 0),
    ))
}

impl X11Displays {
    pub fn new(x: Arc<X11>) -> Self {
        Self { x }
    }

    fn monitors(&self) -> PalResult<Vec<Monitor>> {
        let c = &self.x.conn;
        let r = c.randr_get_monitors(self.x.root, true).map_err(err)?.reply().map_err(err)?;
        let mut out = Vec::new();
        for m in r.monitors {
            let name = c.get_atom_name(m.name).map_err(err)?.reply().map_err(err)?.name;
            out.push(Monitor {
                name: String::from_utf8_lossy(&name).into_owned(),
                frame: Rect::new(m.x.into(), m.y.into(), m.width.into(), m.height.into()),
                primary: m.primary,
                output: m.outputs.first().copied(),
            });
        }
        if !out.iter().any(|m| m.primary)
            && let Some(first) = out.iter_mut().min_by_key(|m| (m.frame.x, m.frame.y))
        {
            first.primary = true;
        }
        Ok(out)
    }

    /// `Xft.dpi` (리소스 데이터베이스). 앱이 글자를 키우는 배율이다.
    fn scale(&self) -> f32 {
        let db = self.x.prop_bytes(self.x.root, AtomEnum::RESOURCE_MANAGER.into()).unwrap_or_default();
        String::from_utf8_lossy(&db)
            .lines()
            .find_map(|l| l.strip_prefix("Xft.dpi:")?.trim().parse::<f32>().ok())
            .map_or(1.0, |d| (d / 96.0).clamp(0.5, 4.0))
    }

    /// 창 관리자가 남긴 작업 영역. 모든 디스플레이를 합친 사각형 하나라, 디스플레이마다의 영역은
    /// 도크가 예약한 자리(strut)로 구한다.
    fn work_area(&self, m: Rect, struts: &[(Rect, [i32; 4])], whole: Option<Rect>) -> Rect {
        let mut a = m;
        for (screen, [l, r, t, b]) in struts {
            let mut cut = |dock: Rect, f: &dyn Fn(&mut Rect)| {
                if dock.w > 0 && dock.h > 0 && dock.intersects(&m) {
                    f(&mut a);
                }
            };
            cut(Rect::new(0, 0, *l, screen.h), &|a| {
                let x = a.x.max(*l);
                a.w -= x - a.x;
                a.x = x;
            });
            cut(Rect::new(screen.w - r, 0, *r, screen.h), &|a| a.w = a.w.min(screen.w - r - a.x));
            cut(Rect::new(0, 0, screen.w, *t), &|a| {
                let y = a.y.max(*t);
                a.h -= y - a.y;
                a.y = y;
            });
            cut(Rect::new(0, screen.h - b, screen.w, *b), &|a| a.h = a.h.min(screen.h - b - a.y));
        }
        // 창 관리자가 여백을 따로 두었으면 그만큼 더 줄인다.
        if let Some(w) = whole {
            let (x, y) = (a.x.max(w.x), a.y.max(w.y));
            a = Rect::new(x, y, a.right().min(w.right()) - x, a.bottom().min(w.bottom()) - y);
        }
        if a.w > 0 && a.h > 0 { a } else { m }
    }
}

impl Displays for X11Displays {
    fn capabilities(&self) -> Capability {
        Capability::available()
    }

    fn displays(&self) -> PalResult<Vec<Display>> {
        let scale = self.scale();
        let x = &self.x;
        let ms = self.monitors()?;
        let screen = ms
            .iter()
            .fold(Rect::default(), |a, m| Rect::new(0, 0, a.w.max(m.frame.right()), a.h.max(m.frame.bottom())));
        // 작업 영역은 디스플레이가 하나일 때 정확하다. 여럿이면 창 관리자가 준 큰 사각형과 겹치는 부분이다.
        let desktop = x.prop32(x.root, x.atoms._NET_CURRENT_DESKTOP)?.first().copied().unwrap_or(0) as usize;
        let areas = x.prop32(x.root, x.atoms._NET_WORKAREA)?;
        let whole = {
            let all = areas.as_chunks::<4>().0;
            all.get(desktop).or(all.first())
        };
        let whole = whole.map(|a| Rect::new(a[0] as i32, a[1] as i32, a[2] as i32, a[3] as i32));
        let struts = super::windows::struts(x).into_iter().map(|s| (screen, s)).collect::<Vec<_>>();
        Ok(ms
            .into_iter()
            .map(|m| Display {
                work_area: self.work_area(m.frame, &struts, whole.filter(|_| struts.is_empty())),
                builtin: builtin(&m.name),
                id: DisplayId(m.name),
                frame: m.frame,
                scale,
                primary: m.primary,
            })
            .collect())
    }

    fn watch(&self, listener: Listener<()>) {
        let Ok(x) = self.x.another() else { return };
        use randr::NotifyMask as N;
        let ok = x.conn.randr_select_input(x.root, N::SCREEN_CHANGE | N::CRTC_CHANGE | N::OUTPUT_CHANGE).is_ok()
            && x.conn
                .change_window_attributes(
                    x.root,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                )
                .is_ok()
            && x.flush().is_ok();
        if !ok {
            return;
        }
        let _ = std::thread::Builder::new().name("x-displays".into()).spawn(move || {
            while let Ok(e) = x.conn.wait_for_event() {
                let hit = |e: &x11rb::protocol::Event| match e {
                    x11rb::protocol::Event::RandrScreenChangeNotify(_) | x11rb::protocol::Event::RandrNotify(_) => true,
                    x11rb::protocol::Event::PropertyNotify(p) => p.atom == x.atoms._NET_WORKAREA,
                    _ => false,
                };
                let mut any = hit(&e);
                // 한 번의 변경이 여러 이벤트로 온다.
                while let Ok(Some(e)) = x.conn.poll_for_event() {
                    any |= hit(&e);
                }
                if any {
                    listener(());
                }
            }
        });
    }

    fn identities(&self) -> PalResult<Vec<DisplayIdentity>> {
        Ok(self
            .monitors()?
            .into_iter()
            .map(|m| {
                let edid = m.output.and_then(|o| {
                    let c =
                        self.x.conn.randr_get_output_property(o, self.x.atoms.EDID, AtomEnum::ANY, 0, 64, false, false);
                    parse_edid(&c.ok()?.reply().ok()?.data)
                });
                let (vendor, model, serial) = edid.unwrap_or_default();
                DisplayIdentity {
                    vendor,
                    model,
                    serial,
                    native: (m.frame.w, m.frame.h),
                    frame: m.frame,
                    primary: m.primary,
                    builtin: builtin(&m.name),
                }
            })
            .collect())
    }

    fn mirrored(&self) -> PalResult<bool> {
        let m = self.monitors()?;
        Ok(m.iter().enumerate().any(|(i, a)| m[i + 1..].iter().any(|b| a.frame == b.frame)))
    }

    fn refresh_hz(&self) -> f32 {
        let fastest = || -> Option<f32> {
            let c = &self.x.conn;
            let r = c.randr_get_screen_resources_current(self.x.root).ok()?.reply().ok()?;
            let used: Vec<u32> = r
                .crtcs
                .iter()
                .filter_map(|id| Some(c.randr_get_crtc_info(*id, r.config_timestamp).ok()?.reply().ok()?.mode))
                .collect();
            r.modes
                .iter()
                .filter(|m| used.contains(&m.id) && m.htotal > 0 && m.vtotal > 0)
                .map(|m| m.dot_clock as f32 / (m.htotal as f32 * m.vtotal as f32))
                .reduce(f32::max)
        };
        fastest().filter(|h| (20.0..=1000.0).contains(h)).unwrap_or(60.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edid_header_is_required() {
        let mut e = vec![0u8; 128];
        assert_eq!(parse_edid(&e), None);
        e[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
        e[8..16].copy_from_slice(&[0x10, 0xac, 0x34, 0x12, 1, 0, 0, 0]);
        assert_eq!(parse_edid(&e), Some((0x10ac, 0x1234, Some(1))));
        e[12] = 0;
        assert_eq!(parse_edid(&e).unwrap().2, None);
        assert!(builtin("eDP-1") && !builtin("DP-1"));
    }
}
