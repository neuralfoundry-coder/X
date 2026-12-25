//! 글자와 코드 인식 (FR-CAP-065–067). Vision만 쓰고 기기 밖으로 나가지 않는다.

use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSArray, NSDictionary, NSRange, NSString};
use objc2_vision::*;
use x_pal::{CodeHit, OcrLine, PalError, PalResult, PixelImage, RectF};

use super::image::to_cg;

fn err(e: &objc2_foundation::NSError) -> PalError {
    PalError::Os(format!("Vision {}", e.code()))
}

/// 정규화된 왼쪽 아래 원점 → 이미지 픽셀, 왼쪽 위 원점.
fn to_px(r: CGRect, w: f64, h: f64) -> RectF {
    RectF::new(r.origin.x * w, (1.0 - r.origin.y - r.size.height) * h, r.size.width * w, r.size.height * h)
}

fn text_request() -> Retained<VNRecognizeTextRequest> {
    let r = VNRecognizeTextRequest::new();
    r.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
    r.setUsesLanguageCorrection(true);
    r
}

pub fn languages() -> PalResult<Vec<String>> {
    autoreleasepool(|_| {
        // SAFETY: 설정을 마친 요청에 묻는 조회다.
        let l = unsafe { text_request().supportedRecognitionLanguagesAndReturnError() }.map_err(|e| err(&e))?;
        Ok(l.iter().map(|s| s.to_string()).collect())
    })
}

/// `ko` → `ko-KR`처럼 인식기가 쓰는 이름으로 바꾼다. 지원하지 않으면 뺀다.
fn resolve(wanted: &[String], supported: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in wanted {
        let hit = supported
            .iter()
            .find(|s| s.eq_ignore_ascii_case(w))
            .or_else(|| supported.iter().find(|s| s.split('-').next().is_some_and(|p| p.eq_ignore_ascii_case(w))));
        if let Some(h) = hit.filter(|h| !out.contains(h)) {
            out.push(h.clone());
        }
    }
    out
}

fn run(img: &PixelImage, request: &VNRequest) -> PalResult<()> {
    let cg = to_cg(img)?;
    // SAFETY: 살아 있는 CGImage와 빈 옵션.
    let handler = unsafe {
        VNImageRequestHandler::initWithCGImage_options(VNImageRequestHandler::alloc(), &cg, &NSDictionary::new())
    };
    handler.performRequests_error(&NSArray::from_slice(&[request])).map_err(|e| err(&e))
}

pub fn ocr(img: &PixelImage, wanted: &[String]) -> PalResult<Vec<OcrLine>> {
    let langs = resolve(wanted, &languages()?);
    autoreleasepool(|_| {
        let r = text_request();
        if !langs.is_empty() {
            let l: Vec<_> = langs.iter().map(|s| NSString::from_str(s)).collect();
            r.setRecognitionLanguages(&NSArray::from_retained_slice(&l));
        }
        run(img, &r)?;
        let (w, h) = (f64::from(img.w), f64::from(img.h));
        let mut out = Vec::new();
        for o in r.results().iter().flat_map(|a| a.iter()) {
            let Some(t) = o.topCandidates(1).firstObject() else { continue };
            let text = t.string().to_string();
            // SAFETY: 결과 객체의 조회.
            let rect = to_px(unsafe { o.boundingBox() }, w, h);
            let mut words = Vec::new();
            let (mut chars, mut utf16) = (0u32, 0usize);
            for part in text.split_inclusive(char::is_whitespace) {
                let word = part.trim_end();
                let (n, n16) = (word.chars().count() as u32, word.encode_utf16().count());
                if n > 0 {
                    // SAFETY: 범위는 방금 받은 문자열 안의 UTF-16 구간이다.
                    if let Ok(b) = unsafe { t.boundingBoxForRange_error(NSRange::new(utf16, n16)) } {
                        // SAFETY: 결과 객체의 조회.
                        words.push((chars, chars + n, to_px(unsafe { b.boundingBox() }, w, h)));
                    }
                }
                chars += part.chars().count() as u32;
                utf16 += part.encode_utf16().count();
            }
            out.push(OcrLine { text, rect, words });
        }
        Ok(out)
    })
}

pub fn codes(img: &PixelImage) -> PalResult<Vec<CodeHit>> {
    autoreleasepool(|_| {
        // SAFETY: 새 요청 객체. 결과는 수행이 끝난 뒤에만 읽는다.
        unsafe {
            let r = VNDetectBarcodesRequest::new();
            run(img, &r)?;
            let (w, h) = (f64::from(img.w), f64::from(img.h));
            Ok(r.results()
                .iter()
                .flat_map(|a| a.iter())
                .filter_map(|o| {
                    let kind = o.symbology().to_string();
                    Some(CodeHit {
                        text: o.payloadStringValue()?.to_string(),
                        kind: kind.strip_prefix("VNBarcodeSymbology").unwrap_or(&kind).to_ascii_lowercase(),
                        rect: to_px(o.boundingBox(), w, h),
                    })
                })
                .collect())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::image::rasterize;
    use x_pal::TextSpec;

    /// 흰 바탕에 여러 줄을 그린 합성 이미지.
    fn page(lines: &[&str]) -> PixelImage {
        let mut out = PixelImage::filled(900, 40 + lines.len() as u32 * 90, 2.0, [255; 4]);
        for (i, l) in lines.iter().enumerate() {
            let t = rasterize(&TextSpec {
                text: l.to_string(),
                font: String::new(),
                size: 48.0,
                bold: false,
                color: [0, 0, 0, 255],
            })
            .unwrap();
            for y in 0..t.h {
                for x in 0..t.w.min(850) {
                    let a = u32::from(t.get(x, y)[3]);
                    let v = (255 - a) as u8;
                    out.set(30 + x, 20 + i as u32 * 90 + y, [v, v, v, 255]);
                }
            }
        }
        out
    }

    #[test]
    fn fr_cap_066_korean_and_english_together() {
        let l = ocr(&page(&["설정 파일을 열 수 없습니다", "Error code 42"]), &["ko".into(), "en".into()]).unwrap();
        let text: Vec<&str> = l.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(text, ["설정 파일을 열 수 없습니다", "Error code 42"]);
        assert!(l[0].rect.y < l[1].rect.y, "위에서 아래 순서");
        let w = &l[1].words;
        assert_eq!(w.len(), 3);
        assert_eq!((w[0].0, w[0].1), (0, 5));
        assert!(w[0].2.x < w[1].2.x && w[1].2.x < w[2].2.x);
    }

    #[test]
    fn fr_cap_067_qr_is_decoded() {
        let d = x_pal_image::decode(include_bytes!("testdata/qr.png")).unwrap();
        let img = PixelImage { w: d.w, h: d.h, scale: 1.0, rgba: d.rgba };
        let c = codes(&img).unwrap();
        assert_eq!((c.len(), c[0].text.as_str(), c[0].kind.as_str()), (1, "https://example.com/x", "qr"));
        assert!(codes(&PixelImage::filled(100, 100, 1.0, [255; 4])).unwrap().is_empty());
    }

    #[test]
    fn languages_are_matched_by_prefix() {
        let s = ["en-US", "ko-KR", "zh-Hans"].map(String::from);
        let r = |w: &[&str]| resolve(&w.iter().map(|x| x.to_string()).collect::<Vec<_>>(), &s);
        assert_eq!(r(&["ko", "en", "ko-KR", "xx"]), ["ko-KR", "en-US"]);
        assert!(languages().unwrap().iter().any(|l| l == "ko-KR"));
    }
}
