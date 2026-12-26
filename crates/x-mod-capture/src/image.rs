//! 이미지 처리: 자르기, 배율, 인코딩 (FR-CAP-003, 025, 026).

use x_pal::PixelImage;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    #[default]
    Png,
    Jpeg,
    Webp,
}

impl Format {
    /// 형식이 담지 못하는 크기면 PNG로 바꾼다. 스크롤 캡처는 32,000 px까지 길어진다 (FR-CAP-007).
    pub fn for_size(self, img: &PixelImage) -> Self {
        let max = match self {
            Self::Png => u32::MAX,
            Self::Jpeg => 65_535,
            Self::Webp => 16_383,
        };
        if img.w.max(img.h) > max { Self::Png } else { self }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "png" => Self::Png,
            "jpeg" | "jpg" => Self::Jpeg,
            "webp" => Self::Webp,
            _ => return None,
        })
    }
    pub fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }
}

/// 이미지 픽셀 사각형으로 자른다. 밖으로 나간 부분은 버린다.
pub fn crop(img: &PixelImage, x: i64, y: i64, w: i64, h: i64) -> PixelImage {
    let x0 = x.clamp(0, img.w.into());
    let y0 = y.clamp(0, img.h.into());
    let x1 = (x + w).clamp(x0, img.w.into());
    let y1 = (y + h).clamp(y0, img.h.into());
    let mut out = PixelImage::new((x1 - x0) as u32, (y1 - y0) as u32, img.scale);
    let stride = img.w as usize * 4;
    let row = out.w as usize * 4;
    if row > 0 {
        for (j, dst) in out.rgba.chunks_exact_mut(row).enumerate() {
            let at = (y0 as usize + j) * stride + x0 as usize * 4;
            dst.copy_from_slice(&img.rgba[at..at + row]);
        }
    }
    out
}

/// 면적 평균으로 크기를 바꾼다(줄일 때). 투명한 픽셀의 색이 번지지 않게 알파로 가중한다.
pub fn resize(img: &PixelImage, w: u32, h: u32) -> PixelImage {
    let (w, h) = (w.max(1), h.max(1));
    if (w, h) == (img.w, img.h) || img.w == 0 || img.h == 0 {
        return img.clone();
    }
    let spans = |src: u32, dst: u32| -> Vec<(usize, usize)> {
        (0..dst)
            .map(|i| {
                let a = u64::from(i) * u64::from(src) / u64::from(dst);
                let b = (u64::from(i + 1) * u64::from(src)).div_ceil(u64::from(dst));
                (a as usize, (b.max(a + 1) as usize).min(src as usize))
            })
            .collect()
    };
    let (xs, ys) = (spans(img.w, w), spans(img.h, h));
    let mut out = PixelImage::new(w, h, img.scale * w as f32 / img.w as f32);
    let stride = img.w as usize;
    for (j, &(y0, y1)) in ys.iter().enumerate() {
        for (i, &(x0, x1)) in xs.iter().enumerate() {
            let (mut c, mut a, mut n) = ([0u64; 3], 0u64, 0u64);
            for y in y0..y1 {
                for p in img.rgba[(y * stride + x0) * 4..(y * stride + x1) * 4].as_chunks::<4>().0 {
                    let al = u64::from(p[3]);
                    for k in 0..3 {
                        c[k] += u64::from(p[k]) * al;
                    }
                    a += al;
                    n += 1;
                }
            }
            let px = if a == 0 { [0; 4] } else { [c[0], c[1], c[2]].map(|v| ((v + a / 2) / a) as u8).into_rgba(a / n) };
            out.set(i as u32, j as u32, px);
        }
    }
    out
}

trait IntoRgba {
    fn into_rgba(self, a: u64) -> [u8; 4];
}
impl IntoRgba for [u8; 3] {
    fn into_rgba(self, a: u64) -> [u8; 4] {
        [self[0], self[1], self[2], a as u8]
    }
}

/// 긴 변이 `max` 이하가 되게 줄인다 (썸네일).
pub fn fit(img: &PixelImage, max: u32) -> PixelImage {
    let long = img.w.max(img.h);
    if long <= max {
        return img.clone();
    }
    let k = f64::from(max) / f64::from(long);
    resize(img, (f64::from(img.w) * k).round() as u32, (f64::from(img.h) * k).round() as u32)
}

/// 논리 크기로 줄인다 (`scale = "1x"`).
pub fn to_logical(img: &PixelImage) -> PixelImage {
    if img.scale <= 1.0 {
        return img.clone();
    }
    let s = f64::from(img.scale);
    let mut out = resize(img, (f64::from(img.w) / s).round() as u32, (f64::from(img.h) / s).round() as u32);
    out.scale = 1.0;
    out
}

/// 인코딩한다. 배율이 1보다 크면 논리 크기로 표시되도록 해상도(72 × 배율 dpi)를 함께 쓴다.
pub fn encode(img: &PixelImage, format: Format, quality: u8) -> Result<Vec<u8>, String> {
    if img.w == 0 || img.h == 0 {
        return Err("empty image".into());
    }
    let dpi = 72.0 * f64::from(img.scale);
    match format {
        Format::Png => {
            let mut out = Vec::new();
            let mut e = png::Encoder::new(&mut out, img.w, img.h);
            e.set_depth(png::BitDepth::Eight);
            e.set_compression(png::Compression::Fast);
            e.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
            let ppm = (dpi / 0.0254).round() as u32;
            e.set_pixel_dims(Some(png::PixelDimensions { xppu: ppm, yppu: ppm, unit: png::Unit::Meter }));
            let opaque = img.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
            e.set_color(if opaque { png::ColorType::Rgb } else { png::ColorType::Rgba });
            let mut w = e.write_header().map_err(|e| e.to_string())?;
            if opaque {
                let rgb: Vec<u8> = img.rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
                w.write_image_data(&rgb).map_err(|e| e.to_string())?;
            } else {
                w.write_image_data(&img.rgba).map_err(|e| e.to_string())?;
            }
            w.finish().map_err(|e| e.to_string())?;
            Ok(out)
        }
        Format::Jpeg => {
            let (w, h) = (u16::try_from(img.w), u16::try_from(img.h));
            let (Ok(w), Ok(h)) = (w, h) else { return Err("too large for jpeg".into()) };
            // 투명한 곳은 흰색 위에 얹는다.
            let rgb: Vec<u8> = img
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| {
                    let a = u32::from(p[3]);
                    [p[0], p[1], p[2]].map(|c| ((u32::from(c) * a + 255 * (255 - a) + 127) / 255) as u8)
                })
                .collect();
            let mut out = Vec::new();
            let mut e = jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100));
            let d = dpi.round() as u16;
            e.set_density(jpeg_encoder::Density::Inch { x: d, y: d });
            e.encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb).map_err(|e| e.to_string())?;
            Ok(out)
        }
        Format::Webp => {
            if img.w > 16383 || img.h > 16383 {
                return Err("too large for webp".into());
            }
            let m = webp::Encoder::from_rgba(&img.rgba, img.w, img.h)
                .encode_simple(false, f32::from(quality.clamp(1, 100)))
                .map_err(|e| format!("{e:?}"))?;
            Ok(webp_with_dpi(&m, img, dpi.round() as u32))
        }
    }
}

/// WebP에는 해상도 칸이 없어 EXIF 조각으로 적는다. 확장(VP8X) 컨테이너로 다시 싼다.
fn webp_with_dpi(simple: &[u8], img: &PixelImage, dpi: u32) -> Vec<u8> {
    let Some(mut body) = simple.get(12..).map(<[u8]>::to_vec) else { return simple.to_vec() };
    // 인코더가 투명도를 넣느라 이미 확장 형식을 썼으면 머리만 바꾼다.
    if body.starts_with(b"VP8X") {
        body.drain(..18);
    }
    let alpha = img.rgba.as_chunks::<4>().0.iter().any(|p| p[3] != 255);
    let mut tiff = b"II*\0\x08\0\0\0\x03\0".to_vec();
    for (tag, ty, off) in [(0x011A_u16, 5u16, 50u32), (0x011B, 5, 58), (0x0128, 3, 2)] {
        tiff.extend(tag.to_le_bytes());
        tiff.extend(ty.to_le_bytes());
        tiff.extend(1u32.to_le_bytes());
        tiff.extend(off.to_le_bytes());
    }
    tiff.extend(0u32.to_le_bytes());
    for _ in 0..2 {
        tiff.extend(dpi.to_le_bytes());
        tiff.extend(1u32.to_le_bytes());
    }
    let chunk = |id: &[u8; 4], data: &[u8]| {
        let mut c = id.to_vec();
        c.extend((data.len() as u32).to_le_bytes());
        c.extend(data);
        if data.len() % 2 == 1 {
            c.push(0);
        }
        c
    };
    let mut head = vec![0x08 | if alpha { 0x10 } else { 0 }, 0, 0, 0];
    head.extend(&(img.w - 1).to_le_bytes()[..3]);
    head.extend(&(img.h - 1).to_le_bytes()[..3]);
    let mut payload = b"WEBP".to_vec();
    payload.extend(chunk(b"VP8X", &head));
    payload.extend(body);
    payload.extend(chunk(b"EXIF", &tiff));
    let mut out = b"RIFF".to_vec();
    out.extend((payload.len() as u32).to_le_bytes());
    out.extend(payload);
    out
}

/// X가 스스로 쓴 PNG(기록 원본)를 읽는다. 바깥에서 온 이미지는 PAL의 OS 해석기로 읽는다.
pub fn decode_png(bytes: &[u8]) -> Result<PixelImage, String> {
    let mut d = png::Decoder::new(std::io::Cursor::new(bytes));
    d.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut r = d.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; r.output_buffer_size().ok_or("too large")?];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    buf.truncate(info.buffer_size());
    let scale = r.info().pixel_dims.map_or(1.0, |p| (f64::from(p.xppu) * 0.0254 / 72.0) as f32);
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::GrayscaleAlpha => {
            buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()
        }
        _ => return Err("unexpected color type".into()),
    };
    Ok(PixelImage { w: info.width, h: info.height, scale: (scale * 100.0).round() / 100.0, rgba })
}

/// 결과 대부분이 검은색인가 (보호된 콘텐츠, §11).
pub fn mostly_black(img: &PixelImage) -> bool {
    let n = img.rgba.len() / 4;
    let step = (n / 4096).max(1);
    let (mut black, mut total) = (0usize, 0usize);
    for p in img.rgba.as_chunks::<4>().0.iter().step_by(step) {
        total += 1;
        black += usize::from(p[3] == 255 && p[0] < 4 && p[1] < 4 && p[2] < 4);
    }
    total > 0 && black * 100 >= total * 97
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> PixelImage {
        let mut i = PixelImage::new(8, 6, 2.0);
        for y in 0..6 {
            for x in 0..8 {
                i.set(x, y, [(x * 30) as u8, (y * 40) as u8, 100, 255]);
            }
        }
        i
    }

    #[test]
    fn fr_cap_025_formats_roundtrip() {
        let mut img = sample();
        img.set(0, 0, [10, 20, 30, 0]);
        let back = decode_png(&encode(&img, Format::Png, 90).unwrap()).unwrap();
        assert_eq!(back, img, "PNG는 손실이 없고 투명도를 지킨다");
        let j = encode(&img, Format::Jpeg, 90).unwrap();
        assert_eq!(&j[..3], [0xFF, 0xD8, 0xFF]);
        let big = PixelImage::filled(64, 64, 1.0, [90, 60, 30, 255]);
        let noisy = {
            let mut b = big.clone();
            for (i, v) in b.rgba.iter_mut().enumerate() {
                if i % 4 != 3 {
                    *v = (i.wrapping_mul(2654435761) >> 13) as u8;
                }
            }
            b
        };
        for f in [Format::Jpeg, Format::Webp] {
            let (lo, hi) = (encode(&noisy, f, 5).unwrap(), encode(&noisy, f, 95).unwrap());
            assert!(lo.len() * 2 < hi.len(), "{f:?} 품질이 크기에 반영된다: {} {}", lo.len(), hi.len());
        }
        assert!(encode(&PixelImage::new(0, 3, 1.0), Format::Png, 90).is_err());
        assert_eq!(Format::parse("bmp"), None);
    }

    #[test]
    fn fr_cap_003_webp_keeps_transparency() {
        let mut img = PixelImage::filled(20, 20, 2.0, [200, 0, 0, 255]);
        for i in 0..5 {
            img.set(i, 0, [0, 0, 0, 0]);
        }
        let w = encode(&img, Format::Webp, 90).unwrap();
        let d = webp::Decoder::new(&w).decode().unwrap();
        assert!(d.is_alpha());
        assert_eq!((d.width(), d.height()), (20, 20));
        assert_eq!(d[3], 0);
        assert_eq!(d[(20 * 10 + 10) * 4 + 3], 255);
    }

    #[test]
    fn fr_cap_026_scale_and_dpi() {
        let img = sample();
        let png = encode(&img, Format::Png, 90).unwrap();
        assert_eq!(decode_png(&png).unwrap().scale, 2.0, "144 dpi가 적힌다");
        let j = encode(&img, Format::Jpeg, 90).unwrap();
        // JFIF: 단위 1(인치), 가로·세로 144
        let at = j.windows(5).position(|w| w == b"JFIF\0").unwrap();
        assert_eq!(&j[at + 7..at + 12], [1, 0, 144, 0, 144]);
        let w = encode(&img, Format::Webp, 90).unwrap();
        assert_eq!(u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize + 8, w.len());
        let at = w.windows(4).position(|c| c == b"EXIF").unwrap() + 8;
        assert_eq!(u32::from_le_bytes(w[at + 50..at + 54].try_into().unwrap()), 144);
        let one = to_logical(&img);
        assert_eq!((one.w, one.h, one.scale), (4, 3, 1.0));
        assert_eq!(one.get(0, 0), [15, 20, 100, 255], "2×2 평균");
    }

    #[test]
    fn resize_does_not_bleed_transparent_color() {
        let mut i = PixelImage::filled(2, 1, 1.0, [255, 0, 0, 0]);
        i.set(1, 0, [0, 100, 0, 255]);
        assert_eq!(resize(&i, 1, 1).get(0, 0), [0, 100, 0, 127]);
        assert_eq!(crop(&sample(), 6, 4, 10, 10).w, 2);
        assert_eq!(crop(&sample(), 1, 2, 3, 2).get(0, 0), sample().get(1, 2));
        assert_eq!(crop(&sample(), 20, 20, 3, 2).rgba.len(), 0);
    }

    #[test]
    fn black_frames_are_noticed() {
        assert!(mostly_black(&PixelImage::filled(50, 50, 1.0, [0, 0, 0, 255])));
        assert!(!mostly_black(&PixelImage::filled(50, 50, 1.0, [0, 0, 0, 0])));
        assert!(!mostly_black(&sample()));
    }
}
