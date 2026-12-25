//! 클립보드 형식의 순수 변환: 숨김 판정, `CF_HDROP`, `CF_DIB` ↔ PNG.

/// 다른 프로그램이 "기록하지 말라"고 붙이는 형식 (Win+V 기록, 클라우드 동기화, 감시 도구).
pub const F_EXCLUDE: &str = "ExcludeClipboardContentFromMonitorProcessing";
pub const F_IN_HISTORY: &str = "CanIncludeInClipboardHistory";
pub const F_IN_CLOUD: &str = "CanUploadToCloudClipboard";
pub const F_VIEWER_IGNORE: &str = "Clipboard Viewer Ignore";
pub const F_PNG: &str = "PNG";
pub const F_RTF: &str = "Rich Text Format";
pub const F_HTML: &str = "HTML Format";
/// 곧 사라질 임시 내용이라는 표식. 다른 X만 알아본다.
pub const F_TRANSIENT: &str = "dev.x.agent.transient";
/// X 자신이 쓴 항목 표식.
pub const F_SELF: &str = "dev.x.agent.self";

/// 형식만 보고 숨김인지 정한다 (FR-LAU-074). `history`는 `CanIncludeInClipboardHistory`의 값.
/// 클라우드만 막은 항목은 이 기기의 기록에는 남겨도 된다.
pub fn concealed(exclude: bool, viewer_ignore: bool, history: Option<u32>) -> bool {
    exclude || viewer_ignore || history == Some(0)
}

/// `DROPFILES` 머리 + 널로 끝나는 경로들 + 널.
pub fn encode_dropfiles(files: &[String]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&20u32.to_le_bytes());
    b.extend_from_slice(&[0u8; 12]);
    // fWide
    b.extend_from_slice(&1u32.to_le_bytes());
    for f in files {
        b.extend(f.encode_utf16().filter(|c| *c != 0).chain([0]).flat_map(u16::to_le_bytes));
    }
    b.extend_from_slice(&[0, 0]);
    b
}

pub fn decode_dropfiles(b: &[u8]) -> Vec<String> {
    let word = |at: usize| Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?));
    let (Some(offset), Some(wide)) = (word(0), word(16)) else { return Vec::new() };
    let Some(body) = b.get(offset as usize..) else { return Vec::new() };
    if wide == 0 {
        // ANSI 목록은 코드 페이지를 알아야 한다. 요즘 프로그램은 쓰지 않는다.
        return Vec::new();
    }
    let w: Vec<u16> = body.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    w.split(|c| *c == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

const FRAGMENT: (&str, &str) = ("<!--StartFragment-->", "<!--EndFragment-->");

/// HTML을 `HTML Format`으로 싼다: 바이트 위치를 적은 머리 + 조각 표시를 넣은 문서.
pub fn encode_html(html: &str) -> Vec<u8> {
    let head = |a: usize, b: usize, c: usize, d: usize| {
        format!(
            "Version:0.9\r\nStartHTML:{a:010}\r\nEndHTML:{b:010}\r\nStartFragment:{c:010}\r\nEndFragment:{d:010}\r\n"
        )
    };
    let n = head(0, 0, 0, 0).len();
    let (before, after) = ("<html><body>\r\n", "\r\n</body></html>");
    let from = n + before.len() + FRAGMENT.0.len();
    let to = from + html.len();
    let end = to + FRAGMENT.1.len() + after.len();
    let mut s = head(n, end, from, to);
    for p in [before, FRAGMENT.0, html, FRAGMENT.1, after] {
        s.push_str(p);
    }
    let mut b = s.into_bytes();
    b.push(0);
    b
}

/// `HTML Format`에서 조각만 꺼낸다. 위치가 틀리면 `None`.
pub fn decode_html(b: &[u8]) -> Option<String> {
    let field = |name: &str| -> Option<usize> {
        let head = &b[..b.len().min(1024)];
        let at = head.windows(name.len()).position(|w| w == name.as_bytes())? + name.len();
        let digits = head[at..].iter().take_while(|c| c.is_ascii_digit()).count();
        std::str::from_utf8(&head[at..at + digits]).ok()?.parse().ok()
    };
    let part = b.get(field("StartFragment:")?..field("EndFragment:")?)?;
    Some(String::from_utf8_lossy(part).into_owned())
}

/// 사본을 뜰 수 있는 형식인가. 나머지는 바이트가 아니라 GDI 핸들이거나 주인만 그릴 수 있다.
/// OS가 다른 형식에서 만들어 주는 것(`CF_TEXT` 등)은 원본만 떠도 된다.
pub fn copyable(format: u32) -> bool {
    const SYNTHESIZED: [u32; 4] = [1, 7, 16, 17];
    const HANDLES: [u32; 4] = [2, 3, 9, 14];
    !SYNTHESIZED.contains(&format)
        && !HANDLES.contains(&format)
        // 주인 표시(0x80–0x8E), 개인용(0x200–0x2FF), GDI 개체(0x300–0x3FF).
        && !(0x80..=0x8E).contains(&format)
        && !(0x200..=0x3FF).contains(&format)
}

/// 픽셀 수 상한. 넘으면 해석하지 않는다.
const MAX_PIXELS: u64 = 100_000_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

/// 24·32비트 비압축 DIB만 읽는다. 다른 형식은 OS가 `CF_DIB`로 바꿔 줄 때 32비트로 오는 경우가 대부분이다.
pub fn decode_dib(b: &[u8]) -> Option<Rgba> {
    let u32_at = |at: usize| Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?));
    let u16_at = |at: usize| Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?));
    let header = u32_at(0)? as usize;
    let (w, h) = (u32_at(4)? as i32, u32_at(8)? as i32);
    let (bits, compression, used) = (u16_at(14)?, u32_at(16)?, u32_at(32)? as usize);
    let (width, height) = (u32::try_from(w).ok()?, h.unsigned_abs());
    if header < 40 || width == 0 || height == 0 || width as u64 * height as u64 > MAX_PIXELS {
        return None;
    }
    let mut offset = header.checked_add(used.checked_mul(4)?)?;
    let masks = match compression {
        0 => [0x00FF_0000, 0x0000_FF00, 0x0000_00FF],
        3 => {
            // 머리가 40바이트면 마스크가 머리 뒤에, 더 크면(V4·V5) 머리 안의 같은 자리에 있다.
            if header == 40 {
                offset += 12;
            }
            [u32_at(40)?, u32_at(44)?, u32_at(48)?]
        }
        _ => return None,
    };
    if !matches!(bits, 24 | 32) || masks != [0x00FF_0000, 0x0000_FF00, 0x0000_00FF] {
        return None;
    }
    let bpp = bits as usize / 8;
    let stride = (width as usize * bpp).next_multiple_of(4);
    let pixels = b.get(offset..offset.checked_add(stride.checked_mul(height as usize)?)?)?;
    let mut data = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height as usize {
        // 높이가 양수면 아래 줄부터 들어 있다.
        let row = if h > 0 { height as usize - 1 - y } else { y };
        for p in pixels[row * stride..][..width as usize * bpp].chunks_exact(bpp) {
            data.extend_from_slice(&[p[2], p[1], p[0], if bpp == 4 { p[3] } else { 255 }]);
        }
    }
    // 알파를 채우지 않는 프로그램이 많다. 전부 0이면 불투명으로 본다.
    if data.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        data.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
    }
    Some(Rgba { w: width, h: height, data })
}

pub fn encode_dib(i: &Rgba) -> Vec<u8> {
    let mut b = Vec::with_capacity(40 + i.data.len());
    for v in [40, i.w, i.h, 1 | 32 << 16, 0, i.data.len() as u32, 2835, 2835, 0, 0] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    for row in i.data.chunks_exact((i.w as usize * 4).max(1)).rev() {
        for p in row.as_chunks::<4>().0 {
            b.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    b
}

pub fn encode_png(i: &Rgba) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, i.w, i.h);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(png::Compression::Fast);
    let mut w = e.write_header().ok()?;
    w.write_image_data(&i.data).ok()?;
    w.finish().ok()?;
    Some(out)
}

/// 붙여넣을 앱이 PNG를 모를 때를 위한 DIB를 만들려고 푼다. 크기 상한이 있고, 실패하면 PNG만 넣는다.
pub fn decode_png(b: &[u8]) -> Option<Rgba> {
    let mut d = png::Decoder::new_with_limits(std::io::Cursor::new(b), png::Limits { bytes: 512 << 20 });
    d.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut r = d.read_info().ok()?;
    let (w, h) = (r.info().width, r.info().height);
    if w as u64 * h as u64 > MAX_PIXELS {
        return None;
    }
    let mut buf = vec![0; r.output_buffer_size()?];
    let info = r.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    let data = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::GrayscaleAlpha => buf.as_chunks::<2>().0.iter().flat_map(|&[g, a]| [g, g, g, a]).collect(),
        _ => return None,
    };
    (data.len() == w as usize * h as usize * 4).then_some(Rgba { w, h, data })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn fr_lau_074_history_exclusion_formats_are_concealed() {
        assert!(concealed(true, false, None));
        assert!(concealed(false, true, None));
        assert!(concealed(false, false, Some(0)));
        assert!(!concealed(false, false, Some(1)));
        assert!(!concealed(false, false, None));
    }

    #[test]
    fn dib_rows_are_bottom_up() {
        let i = Rgba { w: 1, h: 2, data: vec![1, 2, 3, 255, 4, 5, 6, 255] };
        let b = encode_dib(&i);
        assert_eq!(&b[40..44], &[6, 5, 4, 255]);
        assert_eq!(decode_dib(&b), Some(i));
    }

    #[test]
    fn dib_24_bit_padding_bitfields_and_missing_alpha() {
        let mut b = Vec::new();
        for v in [40u32, 1, (-2i32) as u32, 1 | 24 << 16, 0, 0, 0, 0, 0, 0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&[3, 2, 1, 0, 6, 5, 4, 0]);
        assert_eq!(decode_dib(&b).unwrap().data, [1, 2, 3, 255, 4, 5, 6, 255]);

        let mut b = encode_dib(&Rgba { w: 1, h: 1, data: vec![9, 8, 7, 0] });
        assert_eq!(decode_dib(&b).unwrap().data, [9, 8, 7, 255], "알파가 모두 0이면 불투명");
        // BI_BITFIELDS: 마스크 12바이트가 머리 뒤에 온다.
        b[16] = 3;
        b.splice(40..40, [0x00FF_0000u32, 0xFF00, 0xFF].into_iter().flat_map(u32::to_le_bytes));
        assert_eq!(decode_dib(&b).unwrap().data, [9, 8, 7, 255]);
    }

    #[test]
    fn huge_dib_is_rejected() {
        let mut b = encode_dib(&Rgba { w: 1, h: 1, data: vec![0; 4] });
        b[4..8].copy_from_slice(&60_000u32.to_le_bytes());
        b[8..12].copy_from_slice(&60_000u32.to_le_bytes());
        assert_eq!(decode_dib(&b), None);
    }

    #[test]
    fn fr_lau_070_html_from_browsers_is_read() {
        let b = b"Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000000199\r\nStartFragment:0000000141\r\n\
            EndFragment:0000000163\r\n<html>\r\n<body>\r\n<!--StartFragment--><b>x</b>";
        // 위치가 문서보다 길면 믿지 않는다.
        assert_eq!(decode_html(b), None);
        assert_eq!(decode_html(b"StartFragment:5\r\nEndFragment:2"), None);
        assert_eq!(decode_html(b""), None);
    }

    #[test]
    fn fr_lau_066_snapshot_skips_handles_and_synthesized_formats() {
        // CF_BITMAP, CF_ENHMETAFILE, CF_TEXT, CF_DSPTEXT, CF_GDIOBJFIRST
        assert!([2, 14, 1, 0x81, 0x300].into_iter().all(|f| !copyable(f)));
        // CF_UNICODETEXT, CF_DIB, CF_HDROP, 등록된 형식
        assert!([13, 8, 15, 0xC123].into_iter().all(copyable));
    }

    proptest! {
        #[test]
        fn fr_lau_070_html_round_trips(s in "[a-z<>/가-힣 ]{0,60}") {
            prop_assert_eq!(decode_html(&encode_html(&s)), Some(s));
        }

        #[test]
        fn dropfiles_round_trip(v in prop::collection::vec("[A-Za-z가-힣:\\\\ ._]{1,40}", 0..6)) {
            prop_assert_eq!(decode_dropfiles(&encode_dropfiles(&v)), v);
        }

        #[test]
        fn image_round_trips(w in 1u32..9, h in 1u32..9, seed in any::<u8>()) {
            let data: Vec<u8> = (0..w * h * 4).map(|i| (i as u8).wrapping_mul(37).wrapping_add(seed) | 1).collect();
            let i = Rgba { w, h, data };
            let back = decode_dib(&encode_dib(&i));
            prop_assert_eq!(back.as_ref(), Some(&i));
            prop_assert_eq!(decode_png(&encode_png(&i).unwrap()), Some(i));
        }

        #[test]
        fn decoders_never_panic(b in prop::collection::vec(any::<u8>(), 0..200)) {
            let _ = (decode_dib(&b), decode_dropfiles(&b), decode_png(&b), decode_html(&b));
        }
    }
}
