//! 녹화 프레임 → GIF (FR-CAP-052).

use std::io::Write;

use x_pal::PixelImage;

pub struct GifWriter<W: Write> {
    enc: Option<gif::Encoder<W>>,
    out: Option<W>,
    fps: u32,
    size: (u16, u16),
    /// 바뀌지 않은 프레임은 앞 프레임의 표시 시간을 늘린다.
    pending: Option<(PixelImage, u32)>,
    /// 지금까지 넣은 프레임 수. 100분의 1초 단위의 반올림 오차가 쌓이지 않게 누적으로 나눈다.
    ticks: u32,
    shown_cs: u32,
}

impl<W: Write> GifWriter<W> {
    pub fn new(out: W, fps: u32) -> Self {
        Self { enc: None, out: Some(out), fps: fps.clamp(1, 50), size: (0, 0), pending: None, ticks: 0, shown_cs: 0 }
    }

    pub fn push(&mut self, f: PixelImage) -> Result<(), String> {
        if let Some((last, n)) = &mut self.pending {
            if *last == f {
                *n += 1;
                return Ok(());
            }
            if (last.w, last.h) != (f.w, f.h) {
                return Err("frame size changed".into());
            }
        }
        self.flush()?;
        self.pending = Some((f, 1));
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        let Some((mut img, n)) = self.pending.take() else { return Ok(()) };
        if self.enc.is_none() {
            self.size = (u16::try_from(img.w).map_err(|_| "too wide")?, u16::try_from(img.h).map_err(|_| "too tall")?);
            let out = self.out.take().ok_or("closed")?;
            let mut e = gif::Encoder::new(out, self.size.0, self.size.1, &[]).map_err(|e| e.to_string())?;
            e.set_repeat(gif::Repeat::Infinite).map_err(|e| e.to_string())?;
            self.enc = Some(e);
        }
        self.ticks += n;
        let end = (u64::from(self.ticks) * 100 / u64::from(self.fps)) as u32;
        let mut frame = gif::Frame::from_rgba_speed(self.size.0, self.size.1, &mut img.rgba, 10);
        frame.delay = (end - self.shown_cs).min(u16::MAX.into()) as u16;
        self.shown_cs = end;
        self.enc.as_mut().ok_or("closed")?.write_frame(&frame).map_err(|e| e.to_string())
    }

    /// 프레임이 하나도 없으면 오류다.
    pub fn finish(mut self) -> Result<W, String> {
        self.flush()?;
        self.enc.ok_or("no frames")?.into_inner().map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_cap_052_frames_timing_and_repeats() {
        let mut g = GifWriter::new(Vec::new(), 15);
        let color = |i: u8| PixelImage::filled(20, 10, 1.0, [i * 60, 0, 255 - i * 60, 255]);
        for i in [0, 1, 1, 1, 2, 3] {
            g.push(color(i)).unwrap();
        }
        assert!(g.push(PixelImage::new(3, 3, 1.0)).is_err());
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
        assert!(GifWriter::new(Vec::new(), 15).finish().is_err());
    }
}
