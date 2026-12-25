//! 글자 인식(Windows.Media.Ocr), 글자 그리기(DirectWrite). 이미지 파일은 작업 프로세스가 읽는다.

use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{HSTRING, Interface, w};
use windows_numerics::Vector2;
use x_pal::{OcrLine, PalError, PalResult, PixelImage, RectF, TextSpec};

use super::super::{com, from_wide, os_err};
use crate::compose::{Frame, resize};
use crate::recognize;

/// 그린 글자의 최대 크기 (긴 변, 픽셀).
const MAX_SIDE: u32 = 16_384;

// ───────────────────────────── 글자 인식 ─────────────────────────────

pub fn languages() -> PalResult<Vec<String>> {
    com();
    let get = || -> windows::core::Result<Vec<String>> {
        OcrEngine::AvailableRecognizerLanguages()?.into_iter().map(|l| Ok(l.LanguageTag()?.to_string())).collect()
    };
    get().map_err(os_err("OCR"))
}

pub fn ocr(img: &PixelImage, wanted: &[String]) -> PalResult<Vec<OcrLine>> {
    let lang =
        recognize::pick_language(wanted, &languages()?).ok_or_else(|| PalError::unsupported("pal.win.ocr_language"))?;
    if img.w == 0 || img.h == 0 {
        return Ok(Vec::new());
    }
    let run = || -> windows::core::Result<Vec<OcrLine>> {
        let engine = OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from(lang.as_str()))?)?;
        // 인식기가 받는 크기로 줄이고 좌표는 되돌린다.
        let max = OcrEngine::MaxImageDimension()?.max(1);
        let k = (f64::from(img.w.max(img.h)) / f64::from(max)).max(1.0);
        let (w, h) = ((f64::from(img.w) / k) as u32, (f64::from(img.h) / k) as u32);
        let (w, h) = (w.max(1), h.max(1));
        let mut px = if k > 1.0 { resize(&img.rgba, img.w, img.h, w, h) } else { img.rgba.clone() };
        px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
        let writer = DataWriter::new()?;
        writer.WriteBytes(&px)?;
        let bmp = SoftwareBitmap::CreateCopyFromBuffer(
            &writer.DetachBuffer()?,
            BitmapPixelFormat::Bgra8,
            w as i32,
            h as i32,
        )?;
        let mut out = Vec::new();
        for l in engine.RecognizeAsync(&bmp)?.join()?.Lines()? {
            let mut words = Vec::new();
            for x in l.Words()? {
                let r = x.BoundingRect()?;
                let r = RectF::new(r.X.into(), r.Y.into(), r.Width.into(), r.Height.into());
                words.push((x.Text()?.to_string(), r));
            }
            out.push(recognize::line(&words, k));
        }
        Ok(out)
    };
    run().map_err(os_err("OCR"))
}

// ───────────────────────────── 글자 그리기 ─────────────────────────────

fn wic() -> windows::core::Result<IWICImagingFactory> {
    com();
    // SAFETY: 이 스레드에서 COM을 초기화했다.
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

fn dwrite() -> windows::core::Result<IDWriteFactory> {
    // SAFETY: 공유 팩토리를 받는다.
    unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
}

/// 미리 곱한 BGRA로 바꿔 꺼낸다.
fn pixels(s: &IWICBitmapSource) -> windows::core::Result<Frame> {
    let (mut w, mut h) = (0, 0);
    // SAFETY: 크기를 물은 뒤 그 크기의 버퍼를 넘긴다.
    unsafe {
        s.GetSize(&mut w, &mut h)?;
        let mut f = Frame::new(w, h);
        s.CopyPixels(std::ptr::null(), w * 4, &mut f.px)?;
        Ok(f)
    }
}

/// 투명 바탕에 글자를 그린다. 없는 글꼴은 시스템 글꼴로 바뀐다.
pub fn rasterize(spec: &TextSpec) -> PalResult<PixelImage> {
    if spec.text.is_empty() || !(1.0..=2000.0).contains(&spec.size) {
        return Err(PalError::NotFound);
    }
    let draw = || -> windows::core::Result<Frame> {
        let (wic, dw) = (wic()?, dwrite()?);
        let family = if spec.font.is_empty() { "Segoe UI" } else { &spec.font };
        let weight = if spec.bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
        let text: Vec<u16> = spec.text.encode_utf16().collect();
        // SAFETY: 살아 있는 문자열과 COM 객체. 그리기는 BeginDraw와 EndDraw 사이에만 한다.
        unsafe {
            let format = dw.CreateTextFormat(
                &HSTRING::from(family),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                spec.size as f32,
                w!(""),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let layout = dw.CreateTextLayout(&text, &format, f32::MAX, f32::MAX)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            let w = (m.widthIncludingTrailingWhitespace.ceil() as u32).clamp(1, MAX_SIDE);
            let h = (m.height.ceil() as u32).clamp(1, MAX_SIDE);
            let bmp = wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let rt = d2d.CreateWicBitmapRenderTarget(&bmp, &props)?;
            // 투명 바탕에는 회색조로만 다듬는다.
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let [r, g, b, a] = spec.color.map(|c| f32::from(c) / 255.0);
            let brush = rt.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a }, None)?;
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F::default()));
            let options = D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT;
            rt.DrawTextLayout(Vector2 { X: 0.0, Y: 0.0 }, &layout, &brush, options);
            rt.EndDraw(None, None)?;
            pixels(&bmp.cast()?)
        }
    };
    draw().map(|f| f.into_image(1.0)).map_err(os_err("DirectWrite"))
}

pub fn fonts() -> PalResult<Vec<String>> {
    let get = || -> windows::core::Result<Vec<String>> {
        // SAFETY: 살아 있는 COM 객체의 조회. 이름은 길이를 물은 뒤 그 크기의 버퍼에 받는다.
        unsafe {
            let mut c = None;
            dwrite()?.GetSystemFontCollection(&mut c, false)?;
            let c = c.ok_or_else(windows::core::Error::empty)?;
            let mut out = Vec::new();
            for i in 0..c.GetFontFamilyCount() {
                let names = c.GetFontFamily(i)?.GetFamilyNames()?;
                let mut at = 0;
                let mut exists = false.into();
                names.FindLocaleName(w!("en-us"), &mut at, &mut exists)?;
                let at = if exists.as_bool() { at } else { 0 };
                let mut b = vec![0u16; names.GetStringLength(at)? as usize + 1];
                names.GetString(at, &mut b)?;
                out.push(from_wide(&b));
            }
            out.sort();
            Ok(out)
        }
    };
    get().map_err(os_err("DirectWrite"))
}
