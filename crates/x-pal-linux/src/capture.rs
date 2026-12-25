//! `ScreenCapture` (specs/08): X11은 서버에서 직접, Wayland는 `wlr-screencopy`나 포털로 읽는다.
//!
//! 글자 인식과 바코드는 설치된 도구(`tesseract`, `zbarimg`)를 쓴다. 이미지는 표준 입력으로만 넘기고 파일로
//! 남기지 않는다. 녹화는 아직 없다.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use x_pal::*;

use crate::bus::Buses;
use crate::desktop::AppIndex;
use crate::util::{io_err, run, which};
use crate::x11::capture::X11Capture;

pub enum Screen {
    X11(X11Capture),
    /// 컴포지터가 `wlr-screencopy`를 준다.
    Copy,
    /// 데스크톱 포털 (GNOME, KDE).
    Portal,
    None,
}

pub struct LinuxCapture {
    screen: Screen,
    windows: Arc<dyn Windows>,
    displays: Arc<dyn Displays>,
    apps: Arc<AppIndex>,
    buses: Buses,
    /// 시스템 선택 화면에서 고른 그림 하나.
    picked: Mutex<Option<(u64, PixelImage)>>,
}

impl LinuxCapture {
    pub fn new(
        screen: Screen,
        windows: Arc<dyn Windows>,
        displays: Arc<dyn Displays>,
        apps: Arc<AppIndex>,
        buses: Buses,
    ) -> Self {
        Self { screen, windows, displays, apps, buses, picked: Mutex::new(None) }
    }

    fn portal_image(&self, interactive: bool) -> PalResult<PixelImage> {
        let p = crate::portal::screenshot(&self.buses, interactive)?;
        let img = read_png(&p)?;
        // 포털이 X에 주려고 그림 폴더에 만든 파일이다. 저장은 설정에 따라 캡처 모듈이 한다. 읽지 못했으면 남겨 둔다.
        let _ = std::fs::remove_file(&p);
        Ok(img)
    }

    fn display(&self, id: &DisplayId) -> PalResult<Display> {
        self.displays.displays()?.into_iter().find(|d| d.id == *id).ok_or(PalError::NotFound)
    }

    fn shot(&self, d: &Display, r: Rect, o: &CaptureOptions) -> PalResult<PixelImage> {
        match &self.screen {
            Screen::X11(x) => {
                let mut img = x.area(r, &o.keep_own)?;
                if o.cursor {
                    x.draw_cursor(&mut img, Point { x: r.x.max(0), y: r.y.max(0) })?;
                }
                Ok(img)
            }
            Screen::Copy => {
                let local = Rect::new(r.x - d.frame.x, r.y - d.frame.y, r.w, r.h);
                crate::wayland::screencopy::grab(&d.id, local, o.cursor)
            }
            Screen::Portal => {
                let all = self.portal_image(false)?;
                let ds = self.displays.displays()?;
                desktop_part(&all, &ds.iter().map(|d| d.frame).collect::<Vec<_>>(), r).ok_or(PalError::NotFound)
            }
            Screen::None => Err(PalError::unsupported("pal.linux.no_capture")),
        }
    }
}

/// 모든 디스플레이를 이어 붙인 그림에서 한 사각형을 자른다.
fn desktop_part(all: &PixelImage, frames: &[Rect], r: Rect) -> Option<PixelImage> {
    let (x, y) = (frames.iter().map(|f| f.x).min()?, frames.iter().map(|f| f.y).min()?);
    let w = frames.iter().map(|f| f.right()).max()? - x;
    let k = all.w as f64 / f64::from(w);
    let at = |v: i32| (f64::from(v) * k).round().max(0.0) as u32;
    let (x0, y0) = (at(r.x - x).min(all.w), at(r.y - y).min(all.h));
    let (x1, y1) = (at(r.right() - x).min(all.w), at(r.bottom() - y).min(all.h));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let mut out = PixelImage::new(x1 - x0, y1 - y0, k as f32);
    for (i, line) in out.rgba.chunks_exact_mut((x1 - x0) as usize * 4).enumerate() {
        let s = ((y0 as usize + i) * all.w as usize + x0 as usize) * 4;
        line.copy_from_slice(&all.rgba[s..s + line.len()]);
    }
    Some(out)
}

fn read_png(p: &Path) -> PalResult<PixelImage> {
    let bad = |_| PalError::Os("png".into());
    let mut d = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(p).map_err(io_err)?));
    d.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut r = d.read_info().map_err(bad)?;
    let mut buf = vec![0; r.output_buffer_size().ok_or(PalError::Os("png".into()))?];
    let i = r.next_frame(&mut buf).map_err(bad)?;
    buf.truncate(i.buffer_size());
    let rgba = match i.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::GrayscaleAlpha => {
            buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()
        }
        _ => return Err(PalError::Os("png".into())),
    };
    Ok(PixelImage { w: i.width, h: i.height, scale: 1.0, rgba })
}

/// 투명한 곳은 흰 바탕으로. 인식 도구가 읽는 가장 단순한 형식이다.
fn ppm(i: &PixelImage) -> Vec<u8> {
    let mut v = format!("P6\n{} {}\n255\n", i.w, i.h).into_bytes();
    for p in i.rgba.as_chunks::<4>().0 {
        let a = u32::from(p[3]);
        v.extend(p[..3].iter().map(|c| ((u32::from(*c) * a + 255 * (255 - a)) / 255) as u8));
    }
    v
}

/// 도구에 이미지를 넘기고 결과를 받는다. 돌아오지 않으면 끝낸다.
fn tool(program: &str, args: &[&str], input: Vec<u8>) -> PalResult<(i32, String)> {
    let mut c = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(io_err)?;
    let (Some(mut i), Some(mut o)) = (c.stdin.take(), c.stdout.take()) else { return Err(PalError::NotFound) };
    std::thread::spawn(move || i.write_all(&input));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = o.read_to_end(&mut s);
        let _ = tx.send(s);
    });
    let got = rx.recv_timeout(Duration::from_secs(30));
    if got.is_err() {
        let _ = c.kill();
    }
    let status = c.wait().map_err(io_err)?;
    let s = got.map_err(|_| PalError::Timeout)?;
    Ok((status.code().unwrap_or(-1), String::from_utf8_lossy(&s).into_owned()))
}

/// 언어 코드 → tesseract 이름. 없는 것은 그대로 넘긴다.
const LANGS: [(&str, &str); 8] = [
    ("ko", "kor"),
    ("en", "eng"),
    ("ja", "jpn"),
    ("zh-Hans", "chi_sim"),
    ("zh-Hant", "chi_tra"),
    ("de", "deu"),
    ("fr", "fra"),
    ("es", "spa"),
];

fn tess_name(lang: &str) -> String {
    let hit = LANGS.iter().find(|(l, _)| lang == *l || lang.split('-').next() == Some(l));
    hit.map_or(lang, |l| l.1).to_string()
}

/// tesseract의 표: 단계, 쪽, 덩이, 문단, 줄, 낱말, 왼쪽, 위, 폭, 높이, 확신도, 글.
fn parse_tsv(t: &str) -> Vec<OcrLine> {
    let mut out: Vec<OcrLine> = Vec::new();
    let mut last = None;
    for l in t.lines().skip(1) {
        let f: Vec<&str> = l.splitn(12, '\t').collect();
        let (Some(&text), Some(&"5")) = (f.get(11), f.first()) else { continue };
        let n: Vec<f64> = f[1..11].iter().filter_map(|v| v.parse().ok()).collect();
        if n.len() != 10 || text.trim().is_empty() || n[9] < 0.0 {
            continue;
        }
        let r = RectF::new(n[5], n[6], n[7], n[8]);
        let key = (f[1], f[2], f[3], f[4]);
        if last != Some(key) {
            out.push(OcrLine::default());
            last = Some(key);
        }
        let Some(line) = out.last_mut() else { continue };
        if !line.text.is_empty() {
            line.text.push(' ');
        }
        let start = line.text.chars().count() as u32;
        line.text.push_str(text.trim());
        line.words.push((start, line.text.chars().count() as u32, r));
        let a = line.rect;
        line.rect = if line.words.len() == 1 {
            r
        } else {
            let (x, y) = (a.x.min(r.x), a.y.min(r.y));
            RectF::new(x, y, (a.x + a.w).max(r.x + r.w) - x, (a.y + a.h).max(r.y + r.h) - y)
        };
    }
    out
}

/// `zbarimg --xml`: `<symbol type='QR-Code' …><polygon points='+x,y …'/><data><![CDATA[…]]></data></symbol>`.
fn parse_codes(xml: &str) -> Vec<CodeHit> {
    let between = |s: &str, a: &str, b: &str| -> Option<String> {
        let i = s.find(a)? + a.len();
        Some(s[i..].split_once(b)?.0.to_string())
    };
    xml.split("<symbol ")
        .skip(1)
        .filter_map(|s| {
            let kind = between(s, "type='", "'")?;
            let text = between(s, "<![CDATA[", "]]></data>")?;
            let pts: Vec<(f64, f64)> = between(s, "points='", "'")
                .unwrap_or_default()
                .split_whitespace()
                .filter_map(|p| p.split_once(','))
                .filter_map(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?)))
                .collect();
            let fold =
                |f: fn(f64, f64) -> f64, i: f64, y: bool| pts.iter().map(|p| if y { p.1 } else { p.0 }).fold(i, f);
            let rect = if pts.is_empty() {
                RectF::default()
            } else {
                let (x, y) = (fold(f64::min, f64::MAX, false), fold(f64::min, f64::MAX, true));
                RectF::new(x, y, fold(f64::max, 0.0, false) - x, fold(f64::max, 0.0, true) - y)
            };
            let kind = match kind.as_str() {
                "QR-Code" => "qr".into(),
                k => k.to_lowercase().replace('-', ""),
            };
            Some(CodeHit { text, kind, rect })
        })
        .collect()
}

fn text_layout(spec: &TextSpec) -> PalResult<(pango::Layout, i32, i32, i32, i32)> {
    let bad = |_| PalError::Os("pango".into());
    let s = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).map_err(bad)?;
    let c = cairo::Context::new(&s).map_err(bad)?;
    let l = pangocairo::functions::create_layout(&c);
    let mut f = pango::FontDescription::from_string(if spec.font.is_empty() { "Sans" } else { &spec.font });
    f.set_absolute_size(spec.size.clamp(1.0, 2000.0) * f64::from(pango::SCALE));
    if spec.bold {
        f.set_weight(pango::Weight::Bold);
    }
    l.set_font_description(Some(&f));
    l.set_text(&spec.text);
    // 기울거나 튀어나온 글자가 잘리지 않게 잉크와 줄 상자를 모두 덮는다.
    let (ink, logical) = l.pixel_extents();
    let (x, y) = (ink.x().min(logical.x()), ink.y().min(logical.y()));
    let r = (ink.x() + ink.width()).max(logical.x() + logical.width());
    let b = (ink.y() + ink.height()).max(logical.y() + logical.height());
    Ok((l, x, y, (r - x).clamp(1, 16_384), (b - y).clamp(1, 16_384)))
}

impl ScreenCapture for LinuxCapture {
    fn capabilities(&self) -> Capability {
        match self.screen {
            Screen::None => Capability::unsupported("pal.linux.no_capture"),
            _ => Capability::available(),
        }
    }

    fn windows(&self) -> PalResult<Vec<CaptureWindow>> {
        let mine = std::process::id() as i32;
        let list = self.windows.list()?.into_iter().filter(|w| w.pid != mine);
        Ok(list
            .filter(|w| self.windows.is_visible(w.id).unwrap_or(false))
            .filter_map(|w| {
                Some(CaptureWindow {
                    id: u32::try_from(w.id.0).ok()?,
                    pid: w.pid,
                    app_name: self.apps.get(&w.app_id).map_or_else(|| w.app_id.clone(), |e| e.name),
                    app_id: w.app_id,
                    title: w.title.unwrap_or_default(),
                    frame: w.frame,
                })
            })
            .collect())
    }

    fn pointer(&self) -> PalResult<Point> {
        match &self.screen {
            Screen::X11(x) => x.pointer(),
            _ => Err(PalError::unsupported("pal.linux.no_pointer_position")),
        }
    }

    fn still(&self, target: &CaptureTarget, o: &CaptureOptions) -> PalResult<PixelImage> {
        match target {
            CaptureTarget::Display { id, rect } => {
                let d = self.display(id)?;
                let r = rect.map_or(d.frame, |r| {
                    let (x, y) = (r.x.floor() as i32, r.y.floor() as i32);
                    Rect::new(x, y, (r.x + r.w).ceil() as i32 - x, (r.y + r.h).ceil() as i32 - y)
                });
                self.shot(&d, r, o)
            }
            CaptureTarget::Window(w) => {
                let frame = self.windows.get(WindowId((*w).into()))?.frame;
                if let Screen::X11(x) = &self.screen {
                    let mut img = x.window(*w, frame)?;
                    if o.cursor {
                        x.draw_cursor(&mut img, Point { x: frame.x, y: frame.y })?;
                    }
                    return Ok(img);
                }
                // Wayland에는 창 하나만 읽는 방법이 없다. 화면에서 그 자리를 자른다. 가려진 부분은 채우지 못한다.
                let ds = self.displays.displays()?;
                let c = Point { x: frame.x + frame.w / 2, y: frame.y + frame.h / 2 };
                let d = ds.iter().find(|d| d.frame.contains_point(c)).ok_or(PalError::NotFound)?;
                self.shot(d, frame, o)
            }
            CaptureTarget::Picked(n) => {
                let p = self.picked.lock();
                p.as_ref().filter(|(id, _)| id == n).map(|(_, i)| i.clone()).ok_or(PalError::NotFound)
            }
        }
    }

    fn pick(&self) -> PalResult<CaptureTarget> {
        if !crate::portal::has_screenshot(&self.buses) {
            return Err(PalError::unsupported("pal.linux.no_picker"));
        }
        let img = self.portal_image(true).map_err(|e| match e {
            PalError::Rejected { .. } => PalError::NotFound,
            e => e,
        })?;
        let mut p = self.picked.lock();
        let n = p.as_ref().map_or(1, |(n, _)| n + 1);
        *p = Some((n, img));
        Ok(CaptureTarget::Picked(n))
    }

    fn ocr_capabilities(&self) -> Capability {
        match which("tesseract") {
            Some(_) => Capability::available(),
            None => Capability::unsupported("pal.linux.no_ocr"),
        }
    }

    fn ocr_languages(&self) -> PalResult<Vec<String>> {
        self.ocr_capabilities().require()?;
        let t = run("tesseract", &["--list-langs"])?;
        let name = |l: &str| LANGS.iter().find(|x| x.1 == l).map_or(l.to_string(), |x| x.0.into());
        Ok(t.lines().skip(1).map(str::trim).filter(|l| !l.is_empty() && *l != "osd").map(name).collect())
    }

    fn ocr(&self, image: &PixelImage, languages: &[String]) -> PalResult<Vec<OcrLine>> {
        let have = self.ocr_languages()?;
        let want: Vec<String> = languages.iter().map(|l| tess_name(l)).collect();
        let mut use_: Vec<String> = have.iter().map(|l| tess_name(l)).filter(|l| want.contains(l)).collect();
        if use_.is_empty() {
            // 고른 언어의 자료가 하나도 없으면 결과가 엉터리다.
            return Err(PalError::unsupported("pal.linux.no_ocr_language"));
        }
        use_.sort_by_key(|l| want.iter().position(|w| w == l));
        let langs = use_.join("+");
        let (code, t) = tool("tesseract", &["stdin", "stdout", "-l", &langs, "--psm", "3", "tsv"], ppm(image))?;
        if code == 0 { Ok(parse_tsv(&t)) } else { Err(PalError::Os(format!("tesseract {code}"))) }
    }

    fn codes(&self, image: &PixelImage) -> PalResult<Vec<CodeHit>> {
        if which("zbarimg").is_none() {
            return Err(PalError::unsupported("pal.linux.no_barcode"));
        }
        // 4는 "코드가 없다"는 뜻이다.
        match tool("zbarimg", &["--quiet", "--xml", "-"], ppm(image))? {
            (0 | 4, t) => Ok(parse_codes(&t)),
            (c, _) => Err(PalError::Os(format!("zbarimg {c}"))),
        }
    }

    fn rasterize_text(&self, spec: &TextSpec) -> PalResult<PixelImage> {
        let bad = |_| PalError::Os("cairo".into());
        let (l, x, y, w, h) = text_layout(spec)?;
        let mut s = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).map_err(bad)?;
        {
            let c = cairo::Context::new(&s).map_err(bad)?;
            let [r, g, b, a] = spec.color.map(|v| f64::from(v) / 255.0);
            c.set_source_rgba(r, g, b, a);
            c.move_to(f64::from(-x), f64::from(-y));
            pangocairo::functions::show_layout(&c, &l);
        }
        s.flush();
        let stride = s.stride() as usize;
        let data = s.data().map_err(|_| PalError::Os("cairo".into()))?;
        let mut img = PixelImage::new(w as u32, h as u32, 1.0);
        for (d, s) in img.rgba.chunks_exact_mut(w as usize * 4).zip(data.chunks(stride)) {
            for (d, s) in d.as_chunks_mut::<4>().0.iter_mut().zip(s.as_chunks::<4>().0) {
                let [b, g, r, a] = u32::from_ne_bytes(*s).to_le_bytes();
                let un = |c: u8| {
                    if a == 0 { 0 } else { ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8 }
                };
                *d = [un(r), un(g), un(b), a];
            }
        }
        Ok(img)
    }

    fn fonts(&self) -> PalResult<Vec<String>> {
        use pango::prelude::*;
        let mut v: Vec<String> =
            pangocairo::FontMap::default().list_families().iter().map(|f| f.name().to_string()).collect();
        v.sort_by_key(|n| n.to_lowercase());
        v.dedup();
        Ok(v)
    }

    fn media_capabilities(&self, _: MediaKind) -> Capability {
        Capability::unsupported("pal.linux.no_record")
    }

    fn record_capabilities(&self) -> Capability {
        Capability::unsupported("pal.linux.no_record")
    }

    fn free_bytes(&self, path: &Path) -> PalResult<u64> {
        // 아직 없는 파일이면 놓일 폴더를 본다.
        let dir = path.ancestors().find(|p| p.exists()).ok_or(PalError::NotFound)?;
        let v = crate::file_ops::volume(dir)?;
        Ok(v.free_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_cap_066_reads_the_recognizer_table() {
        let t = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
            4\t1\t1\t1\t1\t0\t10\t10\t90\t20\t-1\t\n\
            5\t1\t1\t1\t1\t1\t10\t10\t40\t20\t95.1\t안녕\n\
            5\t1\t1\t1\t1\t2\t60\t12\t40\t20\t90\tworld\n\
            5\t1\t1\t1\t2\t1\t10\t40\t30\t20\t90\t둘째\n";
        let v = parse_tsv(t);
        assert_eq!(v.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["안녕 world", "둘째"]);
        assert_eq!(v[0].rect, RectF::new(10.0, 10.0, 90.0, 22.0));
        assert_eq!(v[0].words[1], (3, 8, RectF::new(60.0, 12.0, 40.0, 20.0)));
        assert_eq!((tess_name("ko"), tess_name("en-US"), tess_name("nld")), ("kor".into(), "eng".into(), "nld".into()));
    }

    #[test]
    fn fr_cap_067_reads_barcodes() {
        let x = "<barcodes><source href='-'><index num='0'><symbol type='QR-Code' quality='1' orientation='UP'>\
            <polygon points='+10,20 +10,50 +40,50 +40,20'/><data><![CDATA[https://a.b/?x=1&y=<2>]]></data></symbol>\
            <symbol type='EAN-13' quality='9'><data><![CDATA[4006381333931]]></data></symbol></index></source></barcodes>";
        let v = parse_codes(x);
        assert_eq!((v[0].kind.as_str(), v[0].text.as_str()), ("qr", "https://a.b/?x=1&y=<2>"));
        assert_eq!(v[0].rect, RectF::new(10.0, 20.0, 30.0, 30.0));
        assert_eq!((v[1].kind.as_str(), v[1].rect), ("ean13", RectF::default()));
        assert!(parse_codes("").is_empty());
    }

    #[test]
    fn portal_images_are_cut_by_display() {
        // 논리 200x100 두 대를 배율 2로 찍은 800x200 그림.
        let mut all = PixelImage::filled(800, 200, 1.0, [1, 1, 1, 255]);
        all.set(400, 0, [9, 9, 9, 255]);
        let f = [Rect::new(-200, 0, 200, 100), Rect::new(0, 0, 200, 100)];
        let p = desktop_part(&all, &f, f[1]).unwrap();
        assert_eq!((p.w, p.h, p.scale, p.get(0, 0)), (400, 200, 2.0, [9, 9, 9, 255]));
        assert!(desktop_part(&all, &f, Rect::new(500, 0, 10, 10)).is_none());
    }

    #[test]
    fn fr_cap_037_text_is_drawn_with_korean_glyphs() {
        let c = LinuxCapture::new(
            Screen::None,
            Arc::new(x_pal::unsupported::Unsupported),
            Arc::new(x_pal::unsupported::Unsupported),
            Arc::new(AppIndex::new(crate::util::Roots::under(Path::new("/nonexistent")))),
            Buses::with(Some("unix:path=/nonexistent".into()), Some("unix:path=/nonexistent".into())),
        );
        assert!(!c.fonts().unwrap().is_empty());
        let spec = |t: &str, size| TextSpec {
            text: t.into(),
            font: String::new(),
            size,
            bold: false,
            color: [200, 0, 0, 255],
        };
        let ink = |i: &PixelImage| i.rgba.as_chunks::<4>().0.iter().filter(|p| p[3] > 128).count();
        let a = c.rasterize_text(&spec("한글", 40.0)).unwrap();
        assert!(a.w > 50 && a.h >= 40 && ink(&a) > 200, "{a:?}");
        assert!(a.rgba.as_chunks::<4>().0.iter().all(|p| p[3] < 255 || p[0] == 200 && p[1] == 0));
        // 글꼴에 없는 글자를 그린 네모가 아니다: 다른 글자는 다르게 그려진다.
        assert_ne!(a, c.rasterize_text(&spec("각물", 40.0)).unwrap());
        assert!(c.rasterize_text(&spec("한글\n둘째 줄", 40.0)).unwrap().h > a.h);
        assert!(c.rasterize_text(&spec("", 12.0)).is_ok());
        assert!(
            !c.capabilities().is_available() && c.still(&CaptureTarget::Window(1), &CaptureOptions::default()).is_err()
        );
        assert!(c.free_bytes(Path::new("/tmp/not/yet.mp4")).unwrap() > 0);
    }
}
