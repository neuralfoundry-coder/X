//! 항목 미리보기 (FR-ARC-032, 078). 이미지 해석도 이 프로세스에서 한다.
//! 셸은 원본 바이트를 받지 않고, 글자나 이미 해석된 픽셀만 받는다.

use std::io::Cursor;

use image::{ImageReader, Limits};
use x_ipc::archive::{PreviewData, PreviewReason, Secret};

use crate::entry::{Error, Kind, Result};
use crate::formats::{Backend, Sink};
use crate::names;

/// 글자 미리보기로 보낼 양.
const TEXT_BYTES: usize = 512 << 10;
/// 이미지 해석기가 쓸 메모리.
const IMAGE_MEMORY: u64 = 512 << 20;

const IMAGES: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "ico"];

/// 실행 파일, 스크립트, 설치 파일. 미리 보지 않고 열지도 않는다.
const EXECUTABLE: &[&str] = &[
    "exe",
    "com",
    "scr",
    "msi",
    "msix",
    "appx",
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "vbs",
    "vbe",
    "jse",
    "wsf",
    "wsh",
    "hta",
    "lnk",
    "reg",
    "cpl",
    "dll",
    "sys",
    "app",
    "command",
    "tool",
    "sh",
    "bash",
    "zsh",
    "csh",
    "fish",
    "ksh",
    "scpt",
    "applescript",
    "workflow",
    "pkg",
    "mpkg",
    "dmg",
    "terminal",
    "jar",
    "deb",
    "rpm",
    "run",
    "bin",
    "appimage",
    "desktop",
    "apk",
    "ipa",
    "dylib",
    "so",
    "kext",
    "prefpane",
    "mobileconfig",
    "url",
    "webloc",
    "inetloc",
    "fileloc",
    // 첫 줄에 `#!`가 없어도 연결된 해석기가 실행하는 것들
    "js",
    "mjs",
    "cjs",
    "vb",
    "py",
    "pyw",
    "pyc",
    "pyz",
    "rb",
    "pl",
    "pm",
    "php",
    "phtml",
    "phar",
    "lua",
    "tcl",
    "awk",
    "nu",
    "ahk",
    "au3",
    "scptd",
    "jxa",
    "action",
    "psd1",
    "ps1xml",
    "msh",
    "msp",
    "mst",
    "inf",
    "gadget",
    "jnlp",
    "class",
    "war",
    "msixbundle",
    "appxbundle",
    "appinstaller",
];

fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(String::new(), |(_, e)| e.trim_end_matches([' ', '.']).to_ascii_lowercase())
}

pub fn is_executable_name(path: &str) -> bool {
    // 앱 묶음 안의 파일도 막는다.
    let in_bundle = path.split('/').any(|p| extension(p) == "app");
    in_bundle || EXECUTABLE.contains(&extension(path).as_str())
}

/// 이름을 속였어도 내용의 머리로 알아본다.
fn is_executable_data(b: &[u8]) -> bool {
    const MAGIC: &[&[u8]] = &[
        b"MZ",
        b"\x7fELF",
        b"#!",
        b"\xcf\xfa\xed\xfe",
        b"\xce\xfa\xed\xfe",
        b"\xfe\xed\xfa\xce",
        b"\xfe\xed\xfa\xcf",
        b"\xca\xfe\xba\xbe",
        b"\xbe\xba\xfe\xca",
        b"xar!",
    ];
    MAGIC.iter().any(|m| b.starts_with(m))
}

/// 앞부분만 모은다. 다 모으면 읽기를 멈춘다.
struct Head {
    buf: Vec<u8>,
    max: usize,
    more: bool,
    error: Option<Error>,
}

/// 더 읽을 필요가 없다는 신호. 밖으로 나가지 않는다.
fn enough() -> Error {
    Error::Limit
}

impl Sink for Head {
    fn begin(&mut self, _: usize) -> Result<()> {
        Ok(())
    }
    fn data(&mut self, b: &[u8]) -> Result<()> {
        let n = b.len().min(self.max - self.buf.len());
        self.buf.extend(&b[..n]);
        if n < b.len() {
            self.more = true;
            return Err(enough());
        }
        Ok(())
    }
    fn end(&mut self, _: usize, e: Option<Error>) -> Result<()> {
        self.error = e;
        Ok(())
    }
}

pub fn preview(
    backend: &mut dyn Backend,
    index: usize,
    path: &str,
    max_bytes: u64,
    max_pixels: u32,
    locale: &str,
    password: Option<&Secret>,
) -> Result<PreviewData> {
    let no = |r| Ok(PreviewData::Unavailable(r));
    let Some(e) = backend.entries().get(index).cloned() else { return no(PreviewReason::NotPreviewable) };
    if e.kind != Kind::File {
        return no(PreviewReason::NotPreviewable);
    }
    let mode_exec = e.mode.is_some_and(|m| m & 0o111 != 0) && extension(path).is_empty();
    if is_executable_name(path) || mode_exec {
        return no(PreviewReason::Executable);
    }
    if e.size.is_some_and(|s| s > max_bytes) {
        return no(PreviewReason::TooLarge);
    }
    if e.encrypted && !password.is_some_and(|p| backend.try_password(index, p).unwrap_or(false)) {
        return no(PreviewReason::Password);
    }
    let is_image = IMAGES.contains(&extension(path).as_str());
    let max = if is_image { max_bytes as usize } else { TEXT_BYTES };
    let mut head = Head { buf: Vec::new(), max, more: false, error: None };
    match backend.read(&|i| i == index, &mut head) {
        Err(Error::Limit) if head.more => {}
        r => r?,
    }
    if head.error.is_some() && !(head.more && !is_image) {
        return no(PreviewReason::Unreadable);
    }
    if is_executable_data(&head.buf) {
        return no(PreviewReason::Executable);
    }
    if is_image {
        if head.more {
            return no(PreviewReason::TooLarge);
        }
        return Ok(image(&head.buf, max_pixels).unwrap_or(PreviewData::Unavailable(PreviewReason::Unreadable)));
    }
    Ok(match text(&head.buf, head.more, locale) {
        Some(text) => PreviewData::Text { text, truncated: head.more },
        None => PreviewData::Unavailable(PreviewReason::NotPreviewable),
    })
}

fn image(bytes: &[u8], max_pixels: u32) -> Option<PreviewData> {
    let mut r = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(IMAGE_MEMORY);
    limits.max_image_width = Some(30_000);
    limits.max_image_height = Some(30_000);
    r.limits(limits);
    let mut img = r.decode().ok()?;
    // 프레임 하나에 들어가는 크기로 줄인다.
    let max = max_pixels.clamp(16, 1600);
    if img.width() > max || img.height() > max {
        img = img.thumbnail(max, max);
    }
    let img = img.into_rgba8();
    Some(PreviewData::Image { width: img.width(), height: img.height(), rgba: img.into_raw() })
}

/// 글자로 보이면 디코딩한다. 이진 내용이면 `None`.
fn text(b: &[u8], cut: bool, locale: &str) -> Option<String> {
    if let Some((enc, skip)) = encoding_rs::Encoding::for_bom(b) {
        return Some(enc.decode_without_bom_handling(&b[skip..]).0.into_owned());
    }
    if b.contains(&0) {
        return None;
    }
    let ctrl = b.iter().filter(|c| **c < 32 && !matches!(c, 9 | 10 | 12 | 13 | 27)).count();
    if ctrl * 100 > b.len() {
        return None;
    }
    // 잘린 끝이 글자 중간일 수 있다.
    let body = if cut { &b[..b.iter().rposition(|c| *c == b'\n').map_or(b.len(), |i| i + 1)] } else { b };
    match std::str::from_utf8(body) {
        Ok(s) => Some(s.to_string()),
        Err(e) if cut && body.len() - e.valid_up_to() < 4 => {
            Some(String::from_utf8_lossy(&body[..e.valid_up_to()]).into_owned())
        }
        Err(_) => {
            let g = names::guess(body.split(|c| *c == b'\n'), locale);
            Some(g.codec.decode(body).into_owned())
        }
    }
}
