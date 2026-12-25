//! 원본 읽기와 작업 제어.
//!
//! 모든 백엔드는 [`Input`]으로만 원본을 읽는다. 읽을 때마다 [`Control::check`]를 지나므로,
//! 형식 라이브러리 안에서 오래 도는 중에도 취소와 일시 정지가 먹고 진행 보고가 이어진다.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use x_ipc::archive::Progress;

use crate::entry::{Error, Result, carry};

/// 진행률 보고 간격. 초당 약 7회 (FR-ARC-060).
const REPORT_EVERY: Duration = Duration::from_millis(150);

type Report = Box<dyn Fn(Progress) + Send + Sync>;

/// 취소, 일시 정지, 진행률. 작업 스레드와 메시지를 받는 스레드가 나눠 쓴다.
pub struct Control {
    cancelled: AtomicBool,
    paused: Mutex<bool>,
    wake: Condvar,
    pub bytes: AtomicU64,
    pub total_bytes: AtomicU64,
    pub entries: AtomicU64,
    pub total_entries: AtomicU64,
    current: Mutex<String>,
    last: Mutex<Instant>,
    report: Report,
}

impl Control {
    pub fn new(report: impl Fn(Progress) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            cancelled: AtomicBool::new(false),
            paused: Mutex::new(false),
            wake: Condvar::new(),
            bytes: AtomicU64::new(0),
            total_bytes: AtomicU64::new(0),
            entries: AtomicU64::new(0),
            total_entries: AtomicU64::new(0),
            current: Mutex::default(),
            last: Mutex::new(Instant::now()),
            report: Box::new(report),
        })
    }

    /// 보고하지 않는 제어. 시험과 짧은 작업에 쓴다.
    pub fn quiet() -> Arc<Self> {
        Self::new(|_| {})
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
        self.pause(false);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }

    pub fn pause(&self, on: bool) {
        *self.paused.lock().unwrap_or_else(PoisonError::into_inner) = on;
        self.wake.notify_all();
    }

    pub fn current(&self, name: &str) {
        name.clone_into(&mut self.current.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// 멈춰 있으면 기다리고, 취소됐으면 오류를 돌려주고, 보고할 때가 됐으면 보고한다.
    pub fn check(&self) -> Result<()> {
        let mut p = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        while *p && !self.is_cancelled() {
            p = self.wake.wait(p).unwrap_or_else(PoisonError::into_inner);
        }
        drop(p);
        if self.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Ok(mut last) = self.last.try_lock()
            && last.elapsed() >= REPORT_EVERY
        {
            *last = Instant::now();
            self.send();
        }
        Ok(())
    }

    pub fn send(&self) {
        (self.report)(Progress {
            bytes: self.bytes.load(Relaxed),
            total_bytes: self.total_bytes.load(Relaxed),
            entries: self.entries.load(Relaxed),
            total_entries: self.total_entries.load(Relaxed),
            current: self.current.lock().unwrap_or_else(PoisonError::into_inner).clone(),
        });
    }

    pub fn reset(&self, total_bytes: u64, total_entries: u64) {
        self.bytes.store(0, Relaxed);
        self.entries.store(0, Relaxed);
        self.total_bytes.store(total_bytes, Relaxed);
        self.total_entries.store(total_entries, Relaxed);
    }
}

struct Part {
    file: File,
    /// 이어 붙인 전체에서의 시작 위치.
    start: u64,
    len: u64,
    /// 조각 파일 안에서 건너뛸 앞부분.
    skip: u64,
}

/// 이어 붙인 조각들을 파일 하나처럼 읽는다. 복제해도 읽는 위치가 섞이지 않는다.
#[derive(Clone)]
pub struct Input {
    parts: Arc<Vec<Part>>,
    pos: u64,
    len: u64,
    ctl: Arc<Control>,
}

impl Input {
    pub fn new(files: Vec<File>, ctl: Arc<Control>) -> io::Result<Self> {
        let mut parts = Vec::new();
        let mut start = 0u64;
        for file in files {
            let len = file.metadata()?.len();
            parts.push(Part { file, start, len, skip: 0 });
            start += len;
        }
        Ok(Self { parts: Arc::new(parts), pos: 0, len: start, ctl })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn control(&self) -> &Arc<Control> {
        &self.ctl
    }

    pub fn part_count(&self) -> usize {
        self.parts.len()
    }

    /// 조각의 시작 위치. ZIP의 디스크 번호를 절대 위치로 바꿀 때 쓴다.
    pub fn part_start(&self, i: usize) -> Option<u64> {
        self.parts.get(i).map(|p| p.start)
    }

    /// 조각 하나만 따로 읽는다 (RAR의 분할은 조각마다 머리가 있다).
    pub fn part(&self, i: usize) -> io::Result<Option<Self>> {
        let Some(p) = self.parts.get(i) else { return Ok(None) };
        Self::new(vec![p.file.try_clone()?], self.ctl.clone()).map(Some)
    }

    /// 조각마다 붙은 머리와 꼬리를 뺀 입력 (ALZ의 분할).
    pub fn trimmed(&self, head: u64, tail: u64) -> io::Result<Self> {
        let last = self.parts.len().saturating_sub(1);
        let mut parts = Vec::new();
        let mut start = 0;
        for (i, p) in self.parts.iter().enumerate() {
            let skip = if i == 0 { 0 } else { head };
            let cut = if i == last { 0 } else { tail };
            let len = p.len.checked_sub(skip + cut).ok_or(io::ErrorKind::InvalidData)?;
            parts.push(Part { file: p.file.try_clone()?, start, len, skip });
            start += len;
        }
        Ok(Self { parts: Arc::new(parts), pos: 0, len: start, ctl: self.ctl.clone() })
    }

    /// 처음부터 읽는 새 리더.
    pub fn fresh(&self) -> Self {
        self.at(0)
    }

    pub fn at(&self, pos: u64) -> Self {
        Self { pos, ..self.clone() }
    }

    pub fn buffered(&self) -> BufReader<Self> {
        BufReader::with_capacity(128 << 10, self.fresh())
    }

    /// `pos`에서 최대 `len`바이트. 파일 끝이면 짧게 돌려준다.
    pub fn peek(&self, pos: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        self.at(pos).take(len as u64).read_to_end(&mut v)?;
        Ok(v)
    }
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.ctl.check().map_err(carry)?;
        let i = self.parts.partition_point(|p| p.start + p.len <= self.pos);
        let Some(p) = self.parts.get(i) else { return Ok(0) };
        let at = self.pos - p.start;
        let n = (buf.len() as u64).min(p.len - at) as usize;
        let n = p.file.read_at(&mut buf[..n], p.skip + at)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Input {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = p.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

/// 바이트를 넘지 않게 읽는 작은 도우미들. 파서는 이것만 써서 범위를 벗어나지 않는다.
pub mod le {
    pub fn u16(b: &[u8], at: usize) -> Option<u16> {
        Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
    }
    pub fn u32(b: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
    }
    pub fn u64(b: &[u8], at: usize) -> Option<u64> {
        Some(u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?))
    }
}

/// 날짜를 유닉스 초로. 범위를 벗어난 값은 `None`.
pub fn civil(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> Option<i64> {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    // 3월을 해의 시작으로 보면 윤일이 끝에 온다.
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (mo as i64 + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86400 + (h * 3600 + mi * 60 + s) as i64)
}

/// 유닉스 초를 (년, 월, 일, 시, 분, 초)로.
pub fn date_of(t: i64) -> (i64, u32, u32, u32, u32, u32) {
    let (days, s) = (t.div_euclid(86400) + 719_468, t.rem_euclid(86400) as u32);
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + (mo <= 2) as i64, mo, d, s / 3600, s / 60 % 60, s % 60)
}

/// MS-DOS 날짜·시각(지역 시각)을 유닉스 초로.
pub fn dos_time(date: u16, time: u16, utc_offset: i32) -> Option<i64> {
    let (d, t) = (date as u32, time as u32);
    let y = 1980 + (d >> 9) as i64;
    let v = civil(y, d >> 5 & 15, d & 31, t >> 11, t >> 5 & 63, ((t & 31) * 2).min(59))?;
    Some(v - utc_offset as i64)
}

/// 1601년부터 센 100ns 단위를 유닉스 초로.
pub fn filetime(t: u64) -> Option<i64> {
    (t != 0).then(|| (t / 10_000_000) as i64 - 11_644_473_600)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn dates_round_trip() {
        for t in [0, 951_782_400, 1_700_000_000, -1, 4_102_444_799] {
            let (y, mo, d, h, mi, s) = date_of(t);
            assert_eq!(civil(y, mo, d, h, mi, s), Some(t));
        }
        // 2024-02-29 13:30:10 KST
        assert_eq!(dos_time((44 << 9) | (2 << 5) | 29, (13 << 11) | (30 << 5) | 5, 9 * 3600), Some(1_709_181_010));
        assert_eq!(dos_time(0, 0, 0), None);
    }

    #[test]
    fn fr_arc_007_parts_read_as_one_file() {
        let files = ["abc", "", "defgh", "i"]
            .map(|s| {
                let mut f = tempfile::tempfile().unwrap();
                f.write_all(s.as_bytes()).unwrap();
                f
            })
            .into();
        let mut i = Input::new(files, Control::quiet()).unwrap();
        let mut s = String::new();
        i.read_to_string(&mut s).unwrap();
        assert_eq!(s, "abcdefghi");
        assert_eq!(i.peek(2, 4).unwrap(), b"cdef");
        i.seek(SeekFrom::End(-2)).unwrap();
        s.clear();
        i.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hi");
        assert!(i.seek(SeekFrom::Current(-100)).is_err());
    }

    #[test]
    fn fr_arc_061_pause_blocks_and_cancel_wakes() {
        let ctl = Control::quiet();
        ctl.pause(true);
        let c = ctl.clone();
        let t = std::thread::spawn(move || c.check());
        std::thread::sleep(Duration::from_millis(30));
        assert!(!t.is_finished());
        ctl.cancel();
        assert!(matches!(t.join().unwrap(), Err(Error::Cancelled)));
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(b"x").unwrap();
        let e = Input::new(vec![f], ctl).unwrap().read(&mut [0]).unwrap_err();
        assert!(matches!(Error::from(e), Error::Cancelled));
    }

    #[test]
    fn fr_arc_060_reports_a_few_times_a_second() {
        let n = Arc::new(AtomicU64::new(0));
        let c = n.clone();
        let ctl = Control::new(move |_| {
            c.fetch_add(1, Relaxed);
        });
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(1) {
            ctl.check().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        // 바쁜 기계에서는 덜 올 수 있지만 많이 오지는 않는다.
        let n = n.load(Relaxed);
        assert!((4..=10).contains(&n), "{n}");
    }
}
