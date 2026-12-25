//! CGImage와 주고받기, 글자 그리기, 이미지 파일 읽기.

use std::ffi::c_void;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{AnyThread, class, msg_send};
use objc2_app_kit::{NSAttributedStringNSStringDrawing, NSColor, NSFont, NSGraphicsContext};
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::*;
use objc2_foundation::{NSAttributedString, NSDictionary, NSString};
use objc2_image_io::*;
use x_pal::{PalError, PalResult, PixelImage, TextSpec};

/// 이보다 큰 이미지는 다루지 않는다 (한 변, 픽셀).
const MAX_SIDE: usize = 40_000;
const MAX_PIXELS: usize = 400_000_000;

pub fn os(what: &str) -> PalError {
    PalError::Os(what.into())
}

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect { origin: CGPoint { x, y }, size: CGSize { width: w, height: h } }
}

pub fn srgb() -> Option<CFRetained<CGColorSpace>> {
    // SAFETY: 프레임워크가 제공하는 상수.
    CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
}

/// 알파를 곱하지 않은 RGBA를 CGImage로. 바이트는 복사된다.
pub fn to_cg(img: &PixelImage) -> PalResult<CFRetained<CGImage>> {
    let row = img.w as usize * 4;
    if img.w == 0 || img.h == 0 || img.rgba.len() < row * img.h as usize {
        return Err(os("빈 이미지"));
    }
    let data = CFData::from_bytes(&img.rgba);
    let provider = CGDataProvider::with_cf_data(Some(&data)).ok_or_else(|| os("CGDataProvider"))?;
    // SAFETY: provider가 row*h 바이트를 쥐고 있고 decode는 쓰지 않는다.
    unsafe {
        CGImage::new(
            img.w as usize,
            img.h as usize,
            8,
            32,
            row,
            srgb().as_deref(),
            CGBitmapInfo(CGImageAlphaInfo::Last.0),
            Some(&provider),
            std::ptr::null(),
            true,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
    .ok_or_else(|| os("CGImage"))
}

/// sRGB RGBA 버퍼 위의 그리기 바탕. 알파가 곱해진 값으로 채워진다.
struct Canvas {
    ctx: CFRetained<CGContext>,
    // ctx가 이 버퍼를 가리킨다. 그리는 동안 옮기거나 버리지 않는다.
    buf: Vec<u8>,
    w: usize,
    h: usize,
}

impl Canvas {
    fn new(w: usize, h: usize) -> PalResult<Self> {
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || w * h > MAX_PIXELS {
            return Err(os("이미지 크기"));
        }
        let mut buf = vec![0u8; w * h * 4];
        // SAFETY: buf는 w*4*h 바이트이고 Canvas가 ctx와 함께 쥔다. Vec의 힙 주소는 옮겨도 바뀌지 않는다.
        let ctx = unsafe {
            CGBitmapContextCreate(
                buf.as_mut_ptr() as *mut c_void,
                w,
                h,
                8,
                w * 4,
                srgb().as_deref(),
                CGImageAlphaInfo::PremultipliedLast.0,
            )
        }
        .ok_or_else(|| os("CGBitmapContext"))?;
        Ok(Self { ctx, buf, w, h })
    }

    fn finish(self, scale: f32) -> PixelImage {
        let Canvas { ctx, mut buf, w, h } = self;
        drop(ctx);
        for p in buf.as_chunks_mut::<4>().0 {
            let a = u32::from(p[3]);
            if a != 0 && a != 255 {
                for c in &mut p[..3] {
                    *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        PixelImage { w: w as u32, h: h as u32, scale, rgba: buf }
    }
}

/// 색 공간을 sRGB로 바꾸며 픽셀을 꺼낸다.
pub fn from_cg(img: &CGImage, scale: f32) -> PalResult<PixelImage> {
    let (w, h) = (CGImage::width(Some(img)), CGImage::height(Some(img)));
    from_cg_sized(img, w, h, scale)
}

pub fn from_cg_sized(img: &CGImage, w: usize, h: usize, scale: f32) -> PalResult<PixelImage> {
    let c = Canvas::new(w, h)?;
    CGContext::draw_image(Some(&c.ctx), rect(0.0, 0.0, w as f64, h as f64), Some(img));
    Ok(c.finish(scale))
}

fn font(spec: &TextSpec) -> Retained<NSFont> {
    let system =
        || if spec.bold { NSFont::boldSystemFontOfSize(spec.size) } else { NSFont::systemFontOfSize(spec.size) };
    if spec.font.is_empty() {
        return system();
    }
    let family = NSString::from_str(&spec.font);
    // SAFETY: NSFontDescriptor는 불변 객체라 어느 스레드에서 만들어도 된다. 반환 타입은 헤더와 같다.
    unsafe {
        let none: Option<&NSDictionary<NSString, AnyObject>> = None;
        let d: Option<Retained<AnyObject>> =
            msg_send![class!(NSFontDescriptor), fontDescriptorWithFontAttributes: none];
        let Some(d) = d else { return system() };
        let mut d: Retained<AnyObject> = msg_send![&*d, fontDescriptorWithFamily: &*family];
        if spec.bold {
            // NSFontDescriptorTraitBold
            let bold: Option<Retained<AnyObject>> = msg_send![&*d, fontDescriptorWithSymbolicTraits: 1u32 << 1];
            d = bold.unwrap_or(d);
        }
        let f: Option<Retained<NSFont>> = msg_send![class!(NSFont), fontWithDescriptor: &*d, size: spec.size];
        f.unwrap_or_else(system)
    }
}

/// 투명 바탕에 글자를 그린다. 문자열 그리기는 스레드마다 다른 그래픽 문맥을 쓰므로 메인 스레드가 아니어도 된다.
pub fn rasterize(spec: &TextSpec) -> PalResult<PixelImage> {
    if spec.text.is_empty() || !(1.0..=2000.0).contains(&spec.size) {
        return Err(PalError::NotFound);
    }
    autoreleasepool(|_| {
        let font = font(spec);
        let [r, g, b, a] = spec.color.map(|c| f64::from(c) / 255.0);
        let color = NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a);
        let (fk, ck) = (NSString::from_str("NSFont"), NSString::from_str("NSColor"));
        let attrs: Retained<NSDictionary<NSString, AnyObject>> =
            NSDictionary::from_slices(&[&*fk, &*ck], &[font.as_ref(), color.as_ref()]);
        // SAFETY: 속성 키 `NSFont`·`NSColor`의 값 타입이 맞다.
        let s = unsafe {
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                &NSString::from_str(&spec.text),
                Some(&attrs),
            )
        };
        let size = s.size();
        let (w, h) = (size.width.ceil() as usize, size.height.ceil() as usize);
        let c = Canvas::new(w.max(1), h.max(1))?;
        // AppKit 좌표는 아래가 원점이고 비트맵도 그렇다.
        let gc = NSGraphicsContext::graphicsContextWithCGContext_flipped(&c.ctx, false);
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&gc));
        s.drawAtPoint(CGPoint { x: 0.0, y: 0.0 });
        NSGraphicsContext::restoreGraphicsState_class();
        Ok(c.finish(1.0))
    })
}

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontManagerCopyAvailableFontFamilyNames() -> *const c_void;
}

pub fn fonts() -> Vec<String> {
    // SAFETY: Copy 규칙으로 CFArray<CFString>을 돌려준다.
    let arr = crate::cf::owned(unsafe { CTFontManagerCopyAvailableFontFamilyNames() });
    let Some(arr) = arr.and_then(|a| a.downcast::<core_foundation::array::CFArray>()) else { return Vec::new() };
    let mut v: Vec<String> = arr
        .iter()
        .filter_map(|p| crate::cf::borrowed(*p).as_ref().and_then(crate::cf::as_string))
        // 점으로 시작하는 것은 시스템 내부 글꼴이다.
        .filter(|n| !n.starts_with('.'))
        .collect();
    v.sort();
    v
}

/// HEIC 등 시스템이 아는 모든 형식. 방향 정보를 적용한다.
pub fn decode(bytes: &[u8]) -> PalResult<PixelImage> {
    autoreleasepool(|_| {
        let data = CFData::from_bytes(bytes);
        // SAFETY: 옵션 없음.
        let src = unsafe { CGImageSource::with_data(&data, None) }.ok_or(PalError::NotFound)?;
        let max = CFNumber::new_i64(16_384);
        let yes = CFBoolean::new(true);
        // SAFETY: 프레임워크가 제공하는 상수 키.
        let keys: [&CFString; 3] = unsafe {
            [
                kCGImageSourceCreateThumbnailFromImageAlways,
                kCGImageSourceCreateThumbnailWithTransform,
                kCGImageSourceThumbnailMaxPixelSize,
            ]
        };
        let values: [&CFType; 3] = [yes.as_ref(), yes.as_ref(), max.as_ref()];
        let opts = CFDictionary::from_slices(&keys, &values);
        // SAFETY: 키마다 문서에 적힌 타입의 값을 넣었다.
        let img = unsafe { src.thumbnail_at_index(0, Some(opts.as_opaque())) }.ok_or(PalError::NotFound)?;
        // SAFETY: 옵션 없음. 결과 사전의 값은 CF 객체다.
        let dpi = unsafe { src.properties_at_index(0, None) }.and_then(|d| {
            let d = CFRetained::as_ptr(&d).as_ptr() as core_foundation_sys::dictionary::CFDictionaryRef;
            crate::cf::dict_get(d, "DPIWidth").as_ref().and_then(crate::cf::as_f64)
        });
        from_cg(&img, if dpi.is_some_and(|d| d >= 143.0) { 2.0 } else { 1.0 })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_survive_the_round_trip() {
        let mut img = PixelImage::filled(5, 3, 2.0, [10, 200, 30, 255]);
        img.set(0, 0, [255, 0, 0, 255]);
        img.set(4, 2, [0, 0, 0, 0]);
        img.set(1, 0, [200, 100, 50, 128]);
        let back = from_cg(&to_cg(&img).unwrap(), 2.0).unwrap();
        assert_eq!((back.w, back.h), (5, 3));
        assert_eq!(back.get(0, 0), [255, 0, 0, 255]);
        assert_eq!(back.get(2, 1), [10, 200, 30, 255]);
        assert_eq!(back.get(4, 2)[3], 0);
        let p = back.get(1, 0);
        assert!(p.iter().zip([200u8, 100, 50, 128]).all(|(a, b)| a.abs_diff(b) <= 2), "{p:?}");
        assert!(to_cg(&PixelImage::new(0, 3, 1.0)).is_err());
    }

    #[test]
    fn fr_cap_030_text_is_drawn_upright_with_korean() {
        let spec =
            |t: &str, bold| TextSpec { text: t.into(), font: String::new(), size: 40.0, bold, color: [255, 0, 0, 255] };
        let a = rasterize(&spec("가나다 ABC", false)).unwrap();
        assert!(a.w > 100 && (40..80).contains(&a.h), "{a:?}");
        assert!(a.rgba.chunks(4).any(|p| p == [255, 0, 0, 255]));
        // `ㄱ` 모양 글자는 위쪽에 잉크가 더 많다: 뒤집히지 않았다.
        let g = rasterize(&spec("ㄱ", true)).unwrap();
        let ink = |r: std::ops::Range<u32>| {
            r.flat_map(|y| (0..g.w).map(move |x| (x, y))).map(|(x, y)| u32::from(g.get(x, y)[3])).sum::<u32>()
        };
        let rows: Vec<u32> = (0..g.h).filter(|y| (0..g.w).any(|x| g.get(x, *y)[3] > 0)).collect();
        let (top, bottom) = (rows[0], rows[rows.len() - 1] + 1);
        let mid = (top + bottom) / 2;
        assert!(ink(top..mid) > ink(mid..bottom));
        assert!(rasterize(&spec("", false)).is_err());
    }

    #[test]
    fn fonts_are_listed_and_unknown_font_falls_back() {
        let f = fonts();
        assert!(f.len() > 10 && f.iter().all(|n| !n.starts_with('.')));
        let spec =
            TextSpec { text: "A".into(), font: "없는 글꼴".into(), size: 20.0, bold: true, color: [0, 0, 0, 255] };
        assert!(rasterize(&spec).is_ok());
    }

    #[test]
    fn garbage_is_not_an_image() {
        assert!(matches!(decode(b"not an image"), Err(PalError::NotFound)));
        assert!(decode(&[]).is_err());
    }
}
