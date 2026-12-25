//! 캡처 모듈이 맡기는 일: 이미지 해독과 GIF 만들기 (specs/08 §8, ADR-003).

use std::fs::File;
use std::io::{BufReader, BufWriter, Cursor, Read, Write};
use std::os::fd::OwnedFd;

use x_ipc::archive::{Failure, Report};
use x_ipc::media::{MAX_SIDE, Picture};

/// 이보다 큰 이미지 파일은 읽지 않는다.
const MAX_FILE: u64 = 512 << 20;

/// 이미지 바이트를 픽셀로 바꾸는 함수. OS 해독기가 있으면 워커가 그것을 넘긴다.
pub type Decode<'a> = &'a dyn Fn(&[u8]) -> Option<Picture>;

/// OS 해독기가 없을 때: PNG, JPEG, GIF, WebP, BMP, TIFF, ICO.
pub fn decode_portable(bytes: &[u8]) -> Option<Picture> {
    use image::ImageDecoder;
    let mut r = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(2 << 30);
    r.limits(limits);
    let mut d = r.into_decoder().ok()?;
    let turn = d.orientation().ok()?;
    let mut img = image::DynamicImage::from_decoder(d).ok()?;
    img.apply_orientation(turn);
    let img = img.into_rgba8();
    Some(Picture { w: img.width(), h: img.height(), hidpi: false, rgba: img.into_raw() })
}

fn two(fds: Vec<OwnedFd>) -> Result<(File, File), Failure> {
    let [a, b] = <[OwnedFd; 2]>::try_from(fds).map_err(|_| Failure::Io)?;
    Ok((a.into(), b.into()))
}

pub(crate) fn decode(fds: Vec<OwnedFd>, f: Decode<'_>) -> Result<Report, Failure> {
    let (input, mut out) = two(fds)?;
    let mut bytes = Vec::new();
    input.take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(|_| Failure::Io)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(Failure::Limit);
    }
    let p = f(&bytes).ok_or(Failure::UnknownFormat)?;
    Picture::write(&mut out, p.w, p.h, p.hidpi, &p.rgba).map_err(|_| Failure::Io)?;
    Ok(Report { entries: 1, bytes: p.rgba.len() as u64, ..Report::default() })
}

pub(crate) fn gif(fds: Vec<OwnedFd>, fps: u32) -> Result<Report, Failure> {
    let (input, out) = two(fds)?;
    let mut input = BufReader::with_capacity(1 << 20, input);
    let mut g = GifWriter::new(BufWriter::new(out), fps);
    let mut frames = 0;
    while let Some(p) = Picture::read(&mut input).map_err(|_| Failure::Io)? {
        g.push(p)?;
        frames += 1;
    }
    g.finish()?.flush().map_err(|_| Failure::Io)?;
    Ok(Report { entries: frames, ..Report::default() })
}

struct GifWriter<W: Write> {
    enc: Option<gif::Encoder<W>>,
    out: Option<W>,
    fps: u32,
    size: (u16, u16),
    /// 바뀌지 않은 프레임은 앞 프레임의 표시 시간을 늘린다.
    pending: Option<(Picture, u32)>,
    /// 지금까지 넣은 프레임 수. 100분의 1초 단위의 반올림 오차가 쌓이지 않게 누적으로 나눈다.
    ticks: u32,
    shown_cs: u32,
}

fn failed(e: gif::EncodingError) -> Failure {
    match e {
        gif::EncodingError::Io(e) if e.kind() == std::io::ErrorKind::StorageFull => Failure::NoSpace,
        _ => Failure::Io,
    }
}

impl<W: Write> GifWriter<W> {
    fn new(out: W, fps: u32) -> Self {
        Self { enc: None, out: Some(out), fps: fps.clamp(1, 50), size: (0, 0), pending: None, ticks: 0, shown_cs: 0 }
    }

    fn push(&mut self, f: Picture) -> Result<(), Failure> {
        if let Some((last, n)) = &mut self.pending {
            if *last == f {
                *n += 1;
                return Ok(());
            }
            if (last.w, last.h) != (f.w, f.h) {
                return Err(Failure::Corrupt);
            }
        }
        self.flush()?;
        self.pending = Some((f, 1));
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Failure> {
        let Some((mut img, n)) = self.pending.take() else { return Ok(()) };
        if self.enc.is_none() {
            let side = |n: u32| u16::try_from(n).map_err(|_| Failure::Limit);
            self.size = (side(img.w)?, side(img.h)?);
            let out = self.out.take().ok_or(Failure::Io)?;
            let mut e = gif::Encoder::new(out, self.size.0, self.size.1, &[]).map_err(failed)?;
            e.set_repeat(gif::Repeat::Infinite).map_err(failed)?;
            self.enc = Some(e);
        }
        self.ticks += n;
        let end = (u64::from(self.ticks) * 100 / u64::from(self.fps)) as u32;
        let mut frame = gif::Frame::from_rgba_speed(self.size.0, self.size.1, &mut img.rgba, 10);
        frame.delay = (end - self.shown_cs).min(u16::MAX.into()) as u16;
        self.shown_cs = end;
        self.enc.as_mut().ok_or(Failure::Io)?.write_frame(&frame).map_err(failed)
    }

    /// 프레임이 하나도 없으면 오류다.
    fn finish(mut self) -> Result<W, Failure> {
        self.flush()?;
        self.enc.ok_or(Failure::Empty)?.into_inner().map_err(|_| Failure::Io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, c: [u8; 4]) -> Picture {
        Picture { w, h, hidpi: false, rgba: c.repeat((w * h) as usize) }
    }

    #[test]
    fn fr_cap_052_frames_timing_and_repeats() {
        let mut g = GifWriter::new(Vec::new(), 15);
        for i in [0, 1, 1, 1, 2, 3u8] {
            g.push(solid(20, 10, [i * 60, 0, 255 - i * 60, 255])).unwrap();
        }
        assert!(g.push(solid(3, 3, [0; 4])).is_err());
        let bytes = g.finish().unwrap();
        let mut o = gif::DecodeOptions::new();
        o.set_color_output(gif::ColorOutput::RGBA);
        let mut d = o.read_info(&bytes[..]).unwrap();
        assert_eq!((d.width(), d.height()), (20, 10));
        let (mut delays, mut first) = (Vec::new(), Vec::new());
        while let Some(f) = d.read_next_frame().unwrap() {
            delays.push(f.delay);
            first.push([f.buffer[0], f.buffer[2]]);
        }
        assert_eq!(delays.len(), 4, "같은 프레임은 합친다");
        assert_eq!(delays.iter().sum::<u16>(), 40, "6프레임 / 15fps = 0.4초");
        assert_eq!(first[0], [0, 255]);
        assert_eq!(first[3], [180, 75]);
        assert_eq!(GifWriter::new(Vec::new(), 15).finish().unwrap_err(), Failure::Empty);
    }

    #[test]
    fn portable_decoder_refuses_garbage() {
        assert!(decode_portable(b"not an image").is_none());
        assert!(decode_portable(&[]).is_none());
    }
}
