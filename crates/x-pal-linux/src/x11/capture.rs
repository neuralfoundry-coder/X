//! X11 화면 읽기 (specs/08). 보이는 화면은 루트 창에서, 창 하나는 Composite의 창 그림에서 읽는다.
//!
//! X의 창은 화면에 이미 그려져 있다. 그 자리만 아래에 있던 창들로 다시 그린다. 합성 관리자가 없으면 가려진
//! 부분의 내용이 서버에 없으므로, 창 그림을 따로 두게 한 뒤 앱이 다시 그릴 시간을 준다.

use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use x_pal::*;
use x_pal::{Point, Rect};
use x11rb::connection::Connection as _;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::*;

use super::{X11, err};

/// 합성 관리자가 없을 때 앱이 가려졌던 부분을 다시 그릴 시간.
const REPAINT: Duration = Duration::from_millis(150);

pub struct X11Capture {
    /// 큰 그림을 받는 동안 다른 요청을 막지 않게 따로 쓴다.
    x: Arc<X11>,
    /// 마지막으로 화면을 읽은 때.
    last: Mutex<Option<Instant>>,
}

pub fn overlap(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let r = Rect::new(x, y, a.right().min(b.right()) - x, a.bottom().min(b.bottom()) - y);
    (r.w > 0 && r.h > 0).then_some(r)
}

/// `src`(알파를 곱한 RGBA)를 `dst`의 (x, y)에 얹는다. 결과는 불투명하다.
fn blend(dst: &mut PixelImage, src: &PixelImage, x: i32, y: i32) {
    let Some(r) = overlap(Rect::new(0, 0, dst.w as i32, dst.h as i32), Rect::new(x, y, src.w as i32, src.h as i32))
    else {
        return;
    };
    for row in r.y..r.bottom() {
        for col in r.x..r.right() {
            let s = src.get((col - x) as u32, (row - y) as u32);
            let d = dst.get(col as u32, row as u32);
            let keep = 255 - u32::from(s[3]);
            let mix = |i: usize| (u32::from(s[i]) + (u32::from(d[i]) * keep + 127) / 255).min(255) as u8;
            dst.set(col as u32, row as u32, [mix(0), mix(1), mix(2), 255]);
        }
    }
}

fn crop(src: &PixelImage, r: Rect) -> PixelImage {
    let mut out = PixelImage::new(r.w as u32, r.h as u32, src.scale);
    let (w, sw) = (r.w as usize * 4, src.w as usize * 4);
    for (i, line) in out.rgba.chunks_exact_mut(w).enumerate() {
        let at = (r.y as usize + i) * sw + r.x as usize * 4;
        line.copy_from_slice(&src.rgba[at..at + w]);
    }
    out
}

/// 화면에 놓인 맨 바깥 창.
struct Top {
    w: Window,
    /// 테두리를 포함한 자리.
    r: Rect,
    own: bool,
}

impl X11Capture {
    /// 바깥 도구에 넘길 디스플레이 이름.
    pub fn display(&self) -> String {
        self.x.display_name()
    }

    pub fn new(x: &Arc<X11>) -> PalResult<Self> {
        let x = x.another()?;
        x.conn.composite_query_version(0, 4).map_err(err)?.reply().map_err(err)?;
        x.conn.xfixes_query_version(5, 0).map_err(err)?.reply().map_err(err)?;
        Ok(Self { x, last: Mutex::new(None) })
    }

    /// 그림의 일부를 RGBA로. 깊이 24는 불투명하고, 32는 알파를 곱한 값이다.
    fn read(&self, d: Drawable, r: Rect) -> PalResult<PixelImage> {
        let c = &self.x.conn;
        let (x, y, w, h) = (r.x as i16, r.y as i16, r.w as u16, r.h as u16);
        let i = c.get_image(ImageFormat::Z_PIXMAP, d, x, y, w, h, u32::MAX).map_err(err)?.reply().map_err(err)?;
        let s = c.setup();
        let bits = s.pixmap_formats.iter().find(|f| f.depth == i.depth).map_or(0, |f| f.bits_per_pixel);
        if bits != 32 || !matches!(i.depth, 24 | 32) || s.image_byte_order != ImageOrder::LSB_FIRST {
            return Err(PalError::unsupported("pal.linux.capture_format"));
        }
        let mut rgba = i.data;
        rgba.truncate(r.w as usize * r.h as usize * 4);
        for p in rgba.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            if i.depth == 24 {
                p[3] = 255;
            }
        }
        Ok(PixelImage { w: r.w as u32, h: r.h as u32, scale: 1.0, rgba })
    }

    fn screen(&self) -> PalResult<Rect> {
        let g = self.x.conn.get_geometry(self.x.root).map_err(err)?.reply().map_err(err)?;
        Ok(Rect::new(0, 0, g.width.into(), g.height.into()))
    }

    /// 보이는 맨 바깥 창들, 아래에서 위로.
    fn tops(&self, keep: &[u32]) -> PalResult<Vec<Top>> {
        let c = &self.x.conn;
        let mine = std::process::id();
        let mut out = Vec::new();
        for w in c.query_tree(self.x.root).map_err(err)?.reply().map_err(err)?.children {
            // 사이에 닫힌 창은 건너뛴다.
            let Ok(a) = c.get_window_attributes(w).map_err(err)?.reply() else { continue };
            let Ok(g) = c.get_geometry(w).map_err(err)?.reply() else { continue };
            if a.map_state != MapState::VIEWABLE || a.class != WindowClass::INPUT_OUTPUT {
                continue;
            }
            let b = i32::from(g.border_width) * 2;
            let r = Rect::new(g.x.into(), g.y.into(), i32::from(g.width) + b, i32::from(g.height) + b);
            let client = self.client(w);
            let own = !keep.contains(&client)
                && self.x.prop32(client, self.x.atoms._NET_WM_PID).unwrap_or_default().first() == Some(&mine);
            out.push(Top { w, r, own });
        }
        Ok(out)
    }

    /// 창 관리자의 테두리 창 안에 있는 앱 창.
    fn client(&self, top: Window) -> Window {
        let pid = self.x.atoms._NET_WM_PID;
        let has = |w: Window| self.x.prop32(w, pid).is_ok_and(|v| !v.is_empty());
        if has(top) {
            return top;
        }
        let kids = self.x.conn.query_tree(top).ok().and_then(|c| c.reply().ok()).map(|t| t.children);
        kids.unwrap_or_default().into_iter().find(|w| has(*w)).unwrap_or(top)
    }

    fn composited(&self) -> bool {
        let r = self.x.conn.get_selection_owner(self.x.atoms._NET_WM_CM_S0).ok().and_then(|c| c.reply().ok());
        r.is_some_and(|r| r.owner != x11rb::NONE)
    }

    /// 창들의 전체 그림. 가려진 부분도 들어 있다.
    fn window_images(&self, tops: &[&Top]) -> PalResult<Vec<PixelImage>> {
        let c = &self.x.conn;
        let alone = !self.composited();
        if alone {
            for t in tops {
                let _ = c.composite_redirect_window(t.w, Redirect::AUTOMATIC).map_err(err)?.check();
            }
            std::thread::sleep(REPAINT);
        }
        let one = |t: &Top| -> PalResult<PixelImage> {
            let p = c.generate_id().map_err(|_| PalError::Os("x11 id".into()))?;
            c.composite_name_window_pixmap(t.w, p).map_err(err)?.check().map_err(err)?;
            let img = self.read(p, Rect::new(0, 0, t.r.w, t.r.h));
            c.free_pixmap(p).map_err(err)?;
            img
        };
        let out = tops.iter().map(|t| one(t)).collect();
        if alone {
            for t in tops {
                let _ = c.composite_unredirect_window(t.w, Redirect::AUTOMATIC).map(|c| c.ignore_error());
            }
            self.x.flush()?;
        }
        out
    }

    /// 화면의 사각형. X의 창(`keep` 제외)은 빼고, 있던 자리는 그 아래의 창으로 채운다.
    pub fn area(&self, r: Rect, keep: &[u32]) -> PalResult<PixelImage> {
        let r = overlap(r, self.screen()?).ok_or(PalError::NotFound)?;
        // 합성 관리자가 없으면, 방금 닫힌 선택 화면의 그림이 아래 창이 다시 그릴 때까지 화면에 남아 있다.
        // 스크롤 캡처처럼 잇달아 찍을 때는 처음에만 기다린다.
        let fresh = self.last.lock().replace(Instant::now()).is_none_or(|t| t.elapsed() > Duration::from_secs(1));
        if fresh && !self.composited() {
            std::thread::sleep(REPAINT);
        }
        // 창을 먼저 센다. 거꾸로 하면 읽은 뒤에 닫힌 X의 창이 그림에 남는다.
        let tops = self.tops(keep)?;
        let mut out = self.read(self.x.root, r)?;
        let holes: Vec<Rect> = tops.iter().filter(|t| t.own).filter_map(|t| overlap(t.r, r)).collect();
        if holes.is_empty() {
            return Ok(out);
        }
        let others: Vec<&Top> =
            tops.iter().filter(|t| !t.own && holes.iter().any(|h| overlap(t.r, *h).is_some())).collect();
        let images = self.window_images(&others)?;
        for h in holes {
            let mut patch = self.wallpaper(h);
            for (t, img) in others.iter().zip(&images) {
                blend(&mut patch, img, t.r.x - h.x, t.r.y - h.y);
            }
            blend(&mut out, &patch, h.x - r.x, h.y - r.y);
        }
        Ok(out)
    }

    /// 배경 그림. 바탕을 그리는 프로그램이 적어 두지 않았으면 검정이다.
    fn wallpaper(&self, r: Rect) -> PixelImage {
        let p = self.x.prop32(self.x.root, self.x.atoms._XROOTPMAP_ID).ok().and_then(|v| v.first().copied());
        p.and_then(|p| self.read(p, r).ok())
            .unwrap_or_else(|| PixelImage::filled(r.w as u32, r.h as u32, 1.0, [0, 0, 0, 255]))
    }

    /// 창 하나. 가려진 부분도 그 창의 내용이다. `frame`은 그림자를 뺀 보이는 사각형이다.
    pub fn window(&self, w: Window, frame: Rect) -> PalResult<PixelImage> {
        let mut top = w;
        loop {
            let t = self.x.conn.query_tree(top).map_err(err)?.reply().map_err(err)?;
            if t.parent == t.root || t.parent == x11rb::NONE {
                break;
            }
            top = t.parent;
        }
        let g = self.x.conn.get_geometry(top).map_err(err)?.reply().map_err(err)?;
        let b = i32::from(g.border_width) * 2;
        let r = Rect::new(g.x.into(), g.y.into(), i32::from(g.width) + b, i32::from(g.height) + b);
        // 최소화한 창은 그림이 없다.
        let a = self.x.conn.get_window_attributes(top).map_err(err)?.reply().map_err(err)?;
        if a.map_state != MapState::VIEWABLE {
            return Err(PalError::NotFound);
        }
        let img = self.window_images(&[&Top { w: top, r, own: false }])?.pop().ok_or(PalError::NotFound)?;
        let part = overlap(frame, r).unwrap_or(r);
        let mut out = crop(&img, Rect::new(part.x - r.x, part.y - r.y, part.w, part.h));
        // 둥근 모서리의 반투명한 점. 저장 형식은 알파를 곱하지 않은 값이다.
        for p in out.rgba.as_chunks_mut::<4>().0 {
            let a = u32::from(p[3]);
            if a != 0 && a != 255 {
                p[..3].iter_mut().for_each(|c| *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8);
            }
        }
        Ok(out)
    }

    /// 포인터를 그린다. `origin`은 그림의 왼쪽 위가 놓인 화면 좌표다.
    pub fn draw_cursor(&self, img: &mut PixelImage, origin: Point) -> PalResult<()> {
        let c = self.x.conn.xfixes_get_cursor_image().map_err(err)?.reply().map_err(err)?;
        let mut p = PixelImage::new(c.width.into(), c.height.into(), 1.0);
        for (d, s) in p.rgba.as_chunks_mut::<4>().0.iter_mut().zip(&c.cursor_image) {
            let [b, g, r, a] = s.to_le_bytes();
            *d = [r, g, b, a];
        }
        blend(img, &p, i32::from(c.x) - i32::from(c.xhot) - origin.x, i32::from(c.y) - i32::from(c.yhot) - origin.y);
        Ok(())
    }

    pub fn pointer(&self) -> PalResult<Point> {
        self.x.pointer().map(|p| Point { x: p.root_x.into(), y: p.root_y.into() })
    }
}
