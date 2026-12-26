//! 이미지 파일 해독 (07 §3.3). 신뢰할 수 없는 바이트를 다루므로 `x-worker`가 격리된 뒤에만 부른다.
//!
//! macOS: ImageIO. HEIC를 포함해 시스템이 아는 형식을 읽고 방향 정보와 색 공간을 적용한다.
//! 샌드박스 안에서도 도는지는 아래 시험이 자식 프로세스로 확인한다.
#![allow(unsafe_code)]

/// 알파를 곱하지 않은 sRGB RGBA.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub w: u32,
    pub h: u32,
    /// 144 dpi 이상으로 적힌 이미지. 한 포인트가 두 픽셀이다.
    pub hidpi: bool,
    pub rgba: Vec<u8>,
}

/// 이보다 긴 변은 줄여서 읽는다. X가 만든 스크롤 캡처(32,000 px)는 그대로 읽힌다.
pub const MAX_SIDE: u32 = 40_000;
/// 이보다 픽셀이 많으면 줄여서 읽는다. 정사각형이면 한 변이 16,384 px다.
pub const MAX_PIXELS: u64 = 1 << 28;

/// 두 상한 안에서 가장 긴 변.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn longest(w: f64, h: f64) -> u32 {
    let (long, short) = (w.max(h), w.min(h));
    if !(long.is_finite() && short >= 1.0) {
        return 16_384;
    }
    // 짧은 변의 반올림으로 상한을 넘지 않게 1을 뺀다.
    let side = (MAX_PIXELS as f64 * long / short).sqrt().floor() - 1.0;
    side.clamp(1.0, MAX_SIDE.into()) as u32
}

#[cfg(target_os = "macos")]
pub fn decode(bytes: &[u8]) -> Option<Decoded> {
    objc2::rc::autoreleasepool(|_| mac::decode(bytes))
}

#[cfg(not(target_os = "macos"))]
pub fn decode(_: &[u8]) -> Option<Decoded> {
    None
}

/// 격리되기 전에 한 번 부른다. ImageIO는 처음 쓸 때 앱 번들과 색 공간 정보를 읽는데, 격리된 뒤에는 읽을 수 없어 죽는다.
/// 내장한 표본만 해석하므로 믿을 수 없는 바이트는 들어오지 않는다.
pub fn warm_up() {
    let _ = decode(include_bytes!("warm.png"));
    let _ = decode(include_bytes!("warm.heic"));
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;

    use objc2_core_foundation::*;
    use objc2_core_graphics::*;
    use objc2_image_io::*;

    use super::{Decoded, MAX_PIXELS, longest};

    pub fn decode(bytes: &[u8]) -> Option<Decoded> {
        let data = CFData::from_bytes(bytes);
        // SAFETY: 옵션 없음.
        let src = unsafe { CGImageSource::with_data(&data, None) }?;
        // SAFETY: 옵션 없음. 키는 CFString이고, 값은 타입을 확인한 뒤에 쓴다. 사전이 살아 있는 동안만 빌린다.
        let prop = |key: &'static str| unsafe {
            src.properties_at_index(0, None).and_then(|d| {
                let v = d.value(CFRetained::as_ptr(&CFString::from_static_str(key)).as_ptr() as *const c_void);
                (v as *const CFType).as_ref().and_then(|v| v.downcast_ref::<CFNumber>()).and_then(CFNumber::as_f64)
            })
        };
        // 크기는 파일이 적은 값이라 믿지 않는다. 틀렸으면 아래의 실제 크기 확인에서 걸린다.
        let max = longest(prop("PixelWidth").unwrap_or(0.0), prop("PixelHeight").unwrap_or(0.0));
        let max = CFNumber::new_i64(max.into());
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
        let img = unsafe { src.thumbnail_at_index(0, Some(opts.as_opaque())) }?;
        let dpi = prop("DPIWidth");
        let (w, h) = (CGImage::width(Some(&img)), CGImage::height(Some(&img)));
        if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|n| n as u64 > MAX_PIXELS) {
            return None;
        }
        let mut buf = vec![0u8; w * h * 4];
        // SAFETY: 프레임워크가 제공하는 상수.
        let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
        // SAFETY: buf는 w*4*h 바이트이고 문맥보다 오래 산다. 문맥을 버린 뒤에만 다시 읽는다.
        let ctx = unsafe {
            CGBitmapContextCreate(
                buf.as_mut_ptr() as *mut c_void,
                w,
                h,
                8,
                w * 4,
                Some(&srgb),
                CGImageAlphaInfo::PremultipliedLast.0,
            )
        }?;
        let whole = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w as f64, height: h as f64 } };
        CGContext::draw_image(Some(&ctx), whole, Some(&img));
        drop(ctx);
        // 시스템 해독 서비스에 닿지 못하면 ImageIO는 오류 없이 빈 그림을 준다. 불투명한 이미지에 빈 곳이 있으면 실패다.
        let opaque = matches!(
            CGImage::alpha_info(Some(&img)),
            CGImageAlphaInfo::None | CGImageAlphaInfo::NoneSkipFirst | CGImageAlphaInfo::NoneSkipLast
        );
        if opaque && buf[3] == 0 {
            return None;
        }
        for p in buf.as_chunks_mut::<4>().0 {
            let a = u32::from(p[3]);
            if a != 0 && a != 255 {
                for c in &mut p[..3] {
                    *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        Some(Decoded { w: w as u32, h: h as u32, hidpi: dpi.is_some_and(|d| d >= 143.0), rgba: buf })
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::process::Command;

    use super::*;

    const QR: &[u8] = include_bytes!("../../x-pal-macos/src/capture/testdata/qr.png");

    #[test]
    fn garbage_is_not_an_image() {
        assert!(decode(b"not an image").is_none());
        assert!(decode(&[]).is_none());
        for n in [8, 40, 100, QR.len() / 2] {
            // 잘린 파일은 읽히는 만큼 나오거나 실패한다. 죽지 않는다.
            let _ = decode(&QR[..n]);
        }
    }

    #[test]
    fn longest_side_keeps_both_limits() {
        assert_eq!(longest(3000.0, 32_000.0), MAX_SIDE);
        assert_eq!(longest(20_000.0, 20_000.0), 16_383);
        assert_eq!(longest(0.0, 0.0), 16_384);
        for (w, h) in [(8389.0, 40_000.0), (30_000.0, 10_000.0), (16_384.0, 16_384.0)] {
            let k = (f64::from(longest(w, h)) / w.max(h)).min(1.0);
            assert!((w * k).round() * (h * k).round() <= MAX_PIXELS as f64, "{w}×{h}");
        }
    }

    /// 스크롤 캡처의 최대 길이를 다시 열어도 줄지 않는다 (FR-CAP-007).
    #[test]
    fn fr_cap_030_long_captures_reopen_at_full_size() {
        let t = tempfile::tempdir().unwrap();
        let (small, long) = (t.path().join("a.png"), t.path().join("b.png"));
        std::fs::write(&small, QR).unwrap();
        let o = Command::new("/usr/bin/sips")
            .args(["-z", "32000", "120"])
            .arg(&small)
            .arg("--out")
            .arg(&long)
            .output()
            .unwrap();
        assert!(o.status.success());
        let d = decode(&std::fs::read(&long).unwrap()).unwrap();
        assert_eq!((d.w, d.h), (120, 32_000));
    }

    /// 격리 안팎에서 같은 픽셀이 나온다. 시험 실행 파일을 다시 띄워 그 안에서 격리에 들어간다.
    #[test]
    fn fr_cap_030_images_decode_inside_the_sandbox() {
        let t = tempfile::tempdir().unwrap();
        let png = t.path().join("a.png");
        std::fs::write(&png, QR).unwrap();
        for f in ["jpeg", "tiff", "gif", "bmp", "heic"] {
            let o = Command::new("/usr/bin/sips")
                .args(["-s", "format", f])
                .arg(&png)
                .arg("--out")
                .arg(t.path().join(format!("a.{f}")))
                .output()
                .unwrap();
            assert!(o.status.success(), "{f}");
        }
        for f in ["png", "jpeg", "tiff", "gif", "bmp", "heic"] {
            let path = t.path().join(format!("a.{f}"));
            let want = decode(&std::fs::read(&path).unwrap()).unwrap();
            let o = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tests::probe", "--ignored", "--nocapture"])
                .env("X_PROBE_IMAGE", &path)
                .output()
                .unwrap();
            let s = String::from_utf8_lossy(&o.stdout);
            let sum = want.rgba.iter().map(|b| u64::from(*b)).sum::<u64>();
            assert!(s.contains(&format!("probe {} {} {sum}", want.w, want.h)), "{f}: {s}");
        }
        // 해독 서비스가 막히면 빈 그림이 아니라 실패다. 가상 머신처럼 서비스 없이 해독하는 기기에서는 옳은 그림이다.
        let o = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::probe", "--ignored", "--nocapture"])
            .env("X_PROBE_IMAGE", t.path().join("a.heic"))
            .env("X_PROBE_CLOSED", "1")
            .output()
            .unwrap();
        let s = String::from_utf8_lossy(&o.stdout);
        let want = decode(&std::fs::read(t.path().join("a.heic")).unwrap()).unwrap();
        let sum = want.rgba.iter().map(|b| u64::from(*b)).sum::<u64>();
        let right = s.contains(&format!("probe {} {} {sum}", want.w, want.h));
        assert!(o.status.code() == Some(101) || (o.status.success() && right), "{s}");
    }

    #[test]
    #[ignore = "위 시험이 자식 프로세스로 띄운다"]
    fn probe() {
        let Ok(p) = std::env::var("X_PROBE_IMAGE") else { return };
        let bytes = std::fs::read(&p).unwrap();
        let images = std::env::var_os("X_PROBE_CLOSED").is_none();
        warm_up();
        x_pal_sandbox::enter(&x_pal_sandbox::Access { images, ..Default::default() }).unwrap();
        assert!(std::fs::read(&p).is_err());
        let d = decode(&bytes).expect("격리 안에서 해독");
        println!("probe {} {} {}", d.w, d.h, d.rgba.iter().map(|b| u64::from(*b)).sum::<u64>());
    }
}
