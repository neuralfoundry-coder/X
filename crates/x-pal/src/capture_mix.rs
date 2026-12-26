//! 녹화의 시간 계산과 소리 섞기 (FR-CAP-053, 056). OS 호출이 없는 순수 코드이며 PAL 백엔드가 함께 쓴다.

pub const RATE: f64 = 48_000.0;
/// 한 소스가 이만큼 뒤처지면 기다리지 않고 무음으로 채운다.
const MAX_LAG: i64 = 24_000;
/// 이 안의 어긋남은 시각의 떨림으로 보고 이어 붙인다 (10 ms).
const SNAP: i64 = 480;

/// 호스트 시각(초)을 영상 시각으로 옮긴다. 멈춘 동안은 흐르지 않는다.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Timeline {
    start: Option<f64>,
    offset: f64,
    paused_at: Option<f64>,
    resumed_at: f64,
}

impl Timeline {
    /// 첫 프레임이 0초다.
    pub fn begin(&mut self, t: f64) {
        if self.start.is_none() {
            self.start = Some(t);
        }
    }
    pub fn started(&self) -> bool {
        self.start.is_some()
    }
    pub fn paused(&self) -> bool {
        self.paused_at.is_some()
    }
    pub fn pause(&mut self, t: f64) {
        if self.paused_at.is_none() {
            self.paused_at = Some(t);
        }
    }
    pub fn resume(&mut self, t: f64) {
        if let Some(p) = self.paused_at.take() {
            if self.started() {
                self.offset += (t - p).max(0.0);
            }
            self.resumed_at = t;
        }
    }
    /// 멈춘 동안이나 시작 전의 표본이면 `None`.
    pub fn map(&self, t: f64) -> Option<f64> {
        let s = self.start?;
        if self.paused() || t < self.resumed_at.max(s) {
            return None;
        }
        Some(t - s - self.offset)
    }
    /// 끝나는 시각. 멈춘 채 끝내면 멈춘 자리다.
    pub fn end(&self, now: f64) -> f64 {
        self.start.map_or(0.0, |s| (self.paused_at.unwrap_or(now) - s - self.offset).max(0.0))
    }
}

/// 스테레오 48 kHz 소스 여러 개를 한 트랙으로 섞는다.
#[derive(Debug)]
pub struct Mixer {
    /// `buf`의 첫 표본 위치.
    pos: i64,
    buf: Vec<f32>,
    /// 소스마다 받은 데까지.
    ends: Vec<i64>,
}

impl Mixer {
    pub fn new(sources: usize) -> Self {
        Self { pos: 0, buf: Vec::new(), ends: vec![0; sources] }
    }

    /// `t`초에서 시작하는 교차 스테레오 표본을 넣는다.
    pub fn push(&mut self, source: usize, t: f64, samples: &[f32]) {
        let Some(end) = self.ends.get(source).copied() else { return };
        let mut at = (t * RATE).round() as i64;
        if (at - end).abs() < SNAP {
            at = end;
        }
        let n = (samples.len() / 2) as i64;
        // 이미 내보낸 구간은 버린다.
        let skip = (self.pos.max(end) - at).clamp(0, n);
        let from = at + skip;
        let need = ((at + n - self.pos).max(0) * 2) as usize;
        if self.buf.len() < need {
            self.buf.resize(need, 0.0);
        }
        for i in 0..(n - skip) {
            let d = ((from - self.pos + i) * 2) as usize;
            let s = ((skip + i) * 2) as usize;
            self.buf[d] += samples[s];
            self.buf[d + 1] += samples[s + 1];
        }
        self.ends[source] = end.max(at + n);
    }

    /// 다 섞인 만큼 꺼낸다: (시작 표본, 교차 스테레오).
    pub fn take(&mut self) -> Option<(i64, Vec<f32>)> {
        let lead = self.ends.iter().copied().max().unwrap_or(0);
        let ready = self.ends.iter().copied().min().unwrap_or(0).max(lead - MAX_LAG);
        self.cut(ready)
    }

    /// 끝났다. `end`초까지 남은 것을 모두 꺼낸다.
    pub fn finish(&mut self, end: f64) -> Option<(i64, Vec<f32>)> {
        let lead = self.ends.iter().copied().max().unwrap_or(0);
        self.cut(lead.min((end * RATE).round() as i64))
    }

    fn cut(&mut self, to: i64) -> Option<(i64, Vec<f32>)> {
        let n = ((to - self.pos).max(0) * 2) as usize;
        if n == 0 || self.buf.len() < n {
            return None;
        }
        let rest = self.buf.split_off(n);
        let mut out = std::mem::replace(&mut self.buf, rest);
        for v in &mut out {
            *v = v.clamp(-1.0, 1.0);
        }
        let at = self.pos;
        self.pos = to;
        Some((at, out))
    }
}

/// 어떤 채널 수·표본율이든 교차 스테레오 48 kHz로 바꾼다 (선형 보간).
pub fn to_stereo(channels: &[Vec<f32>], rate: f64) -> Vec<f32> {
    let Some(left) = channels.first() else { return Vec::new() };
    let right = channels.get(1).unwrap_or(left);
    let n = left.len().min(right.len());
    if n == 0 || rate <= 0.0 {
        return Vec::new();
    }
    let count = (n as f64 * RATE / rate).round() as usize;
    let mut out = Vec::with_capacity(count * 2);
    for i in 0..count {
        let p = i as f64 * rate / RATE;
        let a = (p as usize).min(n - 1);
        let b = (a + 1).min(n - 1);
        let f = (p - a as f64) as f32;
        out.push(left[a] + (left[b] - left[a]) * f);
        out.push(right[a] + (right[b] - right[a]) * f);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_cap_056_paused_time_is_cut_out() {
        let mut t = Timeline::default();
        assert_eq!(t.map(5.0), None, "첫 프레임 전");
        t.begin(10.0);
        assert_eq!(t.map(12.0), Some(2.0));
        t.pause(13.0);
        assert_eq!(t.map(14.0), None);
        assert_eq!(t.end(20.0), 3.0);
        t.resume(20.0);
        assert_eq!(t.map(19.5), None, "멈춘 동안 찍힌 늦은 프레임");
        assert_eq!(t.map(21.0), Some(4.0));
        t.pause(22.0);
        t.pause(23.0);
        t.resume(30.0);
        assert_eq!(t.map(31.0), Some(6.0));
        // 첫 프레임 전에 멈췄다 풀어도 0초에서 시작한다.
        let mut t = Timeline::default();
        t.pause(1.0);
        t.resume(5.0);
        t.begin(6.0);
        assert_eq!(t.map(6.0), Some(0.0));
    }

    #[test]
    fn fr_cap_053_two_sources_become_one_track() {
        let mut m = Mixer::new(2);
        m.push(0, 0.0, &[0.25; 2000]);
        assert_eq!(m.take(), None, "마이크가 아직 오지 않았다");
        m.push(1, 0.0, &[0.5; 1000]);
        let (at, v) = m.take().unwrap();
        assert_eq!((at, v.len()), (0, 1000));
        assert!(v.iter().all(|x| *x == 0.75));
        // 떨림은 이어 붙이고, 넘치면 자른다.
        m.push(1, 502.0 / RATE, &[0.9; 1000]);
        let (at, v) = m.take().unwrap();
        assert_eq!((at, v.len()), (500, 1000));
        assert!(v.iter().all(|x| *x == 1.0));
    }

    #[test]
    fn silent_source_does_not_stall_the_track() {
        let mut m = Mixer::new(2);
        m.push(0, 0.0, &vec![0.1; 48_000 * 2]);
        let (at, v) = m.take().unwrap();
        assert_eq!((at, v.len() / 2), (0, 24_000));
        // 늦게 온 조각은 이미 내보낸 만큼 버린다.
        m.push(1, 0.0, &vec![0.1; 25_000 * 2]);
        let (at, v) = m.take().unwrap();
        assert_eq!((at, v.len() / 2), (24_000, 1000));
        assert!((v[0] - 0.2).abs() < 1e-6);
        let (at, v) = m.finish(0.75).unwrap();
        assert_eq!((at, v.len() / 2), (25_000, 11_000));
    }

    #[test]
    fn gaps_become_silence() {
        let mut m = Mixer::new(1);
        m.push(0, 0.1, &[1.0; 960]);
        let (at, v) = m.take().unwrap();
        assert_eq!((at, v.len() / 2), (0, 5280));
        assert_eq!((v[0], v[9599], v[9600]), (0.0, 0.0, 1.0));
    }

    #[test]
    fn mono_44100_becomes_stereo_48000() {
        let ramp: Vec<f32> = (0..441).map(|i| i as f32 / 441.0).collect();
        let v = to_stereo(&[ramp], 44_100.0);
        assert_eq!(v.len(), 960);
        assert_eq!(v[100], v[101]);
        assert!((v[480] - 0.5).abs() < 0.01);
        assert!(to_stereo(&[], RATE).is_empty());
    }
}
