//! 특권 헬퍼의 프로토콜과 상태 기계 (11 §4, specs/06 §8.5, ADR-012 개정).
//!
//! 헬퍼가 하는 일은 하나다: macOS가 스스로 가진 충전 상한의 **값**을 정한다. 충전 전류, 전압, 온도 보호는 늘 펌웨어가
//! 맡으며 헬퍼는 그것을 건드리지 않는다. SMC를 쓰지 않는다. 키, 경로, 명령을 인자로 받지 않는다.
//!
//! 이 파일은 순수 로직이다. OS에 닿는 코드는 [`mac`]에만 있다.
#![allow(unsafe_code)]

#[cfg(target_os = "macos")]
pub mod mac;

/// launchd 이름이자 번들 안 plist 이름의 앞부분.
pub const SERVICE: &str = "dev.x.helper";
/// 프로토콜 버전. 다르면 아무 일도 하지 않는다.
pub const PROTOCOL: i64 = 1;
/// 받는 상한의 범위. 50% 밑으로는 어떤 경우에도 내려가지 않는다.
pub const MIN: u8 = 50;
pub const MAX: u8 = 100;
/// Apple이 공식으로 내놓는 가장 낮은 상한. 원래 값을 모를 때 돌아가는 값이다.
pub const SAFE: u8 = 80;
/// 임대. X가 이만큼 소식이 없으면 되돌린다 (FR-PWR-052).
pub const LEASE_S: i64 = 24 * 3600;
/// 서비스 관리자가 임대를 점검하려고 깨우는 간격.
pub const CHECK_S: i64 = 3600;
const WRITES_PER_MIN: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Query,
    SetLimit(i64),
    RestoreDefault,
    Heartbeat,
    /// 에너지 모드 (macOS 배터리 메뉴와 같은 것). `(배터리로 쓸 때인가, 0 자동·1 저전력·2 고성능)`.
    Energy(bool, i64),
}

impl Request {
    pub fn name(self) -> &'static str {
        match self {
            Request::Query => "charge.query",
            Request::SetLimit(_) => "charge.set_limit",
            Request::RestoreDefault => "charge.restore_default",
            Request::Heartbeat => "charge.heartbeat",
            Request::Energy(true, _) => "energy.battery",
            Request::Energy(false, _) => "energy.adapter",
        }
    }

    /// 함께 보내는 정수.
    pub fn value(self) -> i64 {
        match self {
            Request::SetLimit(v) | Request::Energy(_, v) => v,
            _ => 0,
        }
    }

    pub fn parse(name: &str, percent: i64) -> Option<Request> {
        Some(match name {
            "charge.query" => Request::Query,
            "charge.set_limit" => Request::SetLimit(percent),
            "charge.restore_default" => Request::RestoreDefault,
            "charge.heartbeat" => Request::Heartbeat,
            "energy.battery" => Request::Energy(true, percent),
            "energy.adapter" => Request::Energy(false, percent),
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    /// OS에 실제로 걸린 상한. 읽지 못하면 `None`.
    pub limit: Option<u8>,
    /// 임대가 끝나는 시각. 헬퍼가 바꾼 것이 없으면 `None`.
    pub expires: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// 범위 밖.
    Range,
    /// 너무 잦다.
    Rate,
    /// 이 OS나 기기에서는 하지 않는다.
    Unsupported,
    /// 원래 값을 적지 못했다. 그래서 바꾸지 않았다.
    NoRecord,
    /// 썼지만 OS가 받아들이지 않았다. 원래 값으로 되돌렸다.
    Ignored,
    /// 알 수 없는 요청.
    Unknown,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Refusal::Range => "range",
            Refusal::Rate => "rate",
            Refusal::Unsupported => "unsupported",
            Refusal::NoRecord => "no_record",
            Refusal::Ignored => "ignored",
            Refusal::Unknown => "unknown",
        }
    }
}

/// OS와 저장소. 시험에서는 가짜를 쓴다.
pub trait Os {
    fn supported(&mut self) -> bool;
    /// 지금 실제로 걸린 상한.
    fn read(&mut self) -> Option<u8>;
    /// 상한을 쓰고, OS가 그 값을 적용할 때까지 잠깐 기다린다. 적용된 값을 돌려준다.
    fn write(&mut self, percent: u8) -> Option<u8>;
    fn load(&mut self) -> Option<Record>;
    fn save(&mut self, r: Option<Record>) -> bool;
    /// 에너지 모드를 바꾸고, OS가 받아들였는지 돌려준다.
    fn energy(&mut self, battery: bool, mode: u8) -> bool;
}

/// root만 읽고 쓰는 기록.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    /// 처음 바꾸기 전의 상한.
    pub original: u8,
    /// 헬퍼가 마지막으로 쓴 상한.
    pub limit: u8,
    pub expires: i64,
    /// 임대가 끝난 것을 한 번 보았다. 다음 점검까지 소식이 없으면 되돌린다.
    /// 오래 잠들었다 깨어난 직후에 X보다 먼저 점검이 돌아 멀쩡한 상한을 푸는 일을 막는다.
    pub late: bool,
}

impl Record {
    pub fn encode(&self) -> String {
        format!("1 {} {} {} {}\n", self.original, self.limit, self.expires, u8::from(self.late))
    }

    /// 조금이라도 이상하면 없는 것으로 본다.
    pub fn decode(s: &str) -> Option<Record> {
        let v: Vec<i64> = s.split_whitespace().map(|x| x.parse().ok()).collect::<Option<_>>()?;
        let [1, original, limit, expires, late] = v[..] else { return None };
        let pct = |v: i64| u8::try_from(v).ok().filter(|v| (MIN..=MAX).contains(v));
        Some(Record { original: pct(original)?, limit: pct(limit)?, expires, late: late != 0 })
    }
}

#[derive(Debug, Default)]
pub struct Engine<O> {
    pub os: O,
    writes: Vec<i64>,
}

impl<O: Os> Engine<O> {
    pub fn new(os: O) -> Self {
        Self { os, writes: Vec::new() }
    }

    pub fn handle(&mut self, r: Request, now: i64) -> Result<Reply, Refusal> {
        match r {
            Request::Query => Ok(self.reply()),
            Request::SetLimit(p) => self.set_limit(p, now),
            Request::RestoreDefault => self.restore(),
            Request::Energy(battery, mode) => {
                let mode = u8::try_from(mode).ok().filter(|m| *m <= 2).ok_or(Refusal::Range)?;
                self.pace(now)?;
                // 시스템 메뉴에서 고르는 것과 같은 사용자의 설정이라 임대도 되돌리기도 없다.
                if self.os.energy(battery, mode) { Ok(self.reply()) } else { Err(Refusal::Ignored) }
            }
            Request::Heartbeat => {
                if let Some(r) = self.os.load() {
                    self.os.save(Some(Record { expires: now + LEASE_S, late: false, ..r }));
                }
                Ok(self.reply())
            }
        }
    }

    fn reply(&mut self) -> Reply {
        Reply { limit: self.os.read(), expires: self.os.load().map(|r| r.expires) }
    }

    fn pace(&mut self, now: i64) -> Result<(), Refusal> {
        // 시계가 뒤로 가도 막힌 채로 남지 않는다.
        self.writes.retain(|t| (0..60).contains(&(now - t)));
        if self.writes.len() >= WRITES_PER_MIN {
            return Err(Refusal::Rate);
        }
        self.writes.push(now);
        Ok(())
    }

    fn set_limit(&mut self, percent: i64, now: i64) -> Result<Reply, Refusal> {
        let p = u8::try_from(percent).ok().filter(|p| (MIN..=MAX).contains(p)).ok_or(Refusal::Range)?;
        if !self.os.supported() {
            return Err(Refusal::Unsupported);
        }
        self.pace(now)?;
        let original = match self.os.load() {
            Some(r) => r.original,
            // 50% 밑이거나 읽지 못한 값으로는 되돌리지 않는다.
            None => self.os.read().filter(|v| *v >= MIN).unwrap_or(SAFE),
        };
        // 바꾸기 전에 적는다. 쓰는 도중에 꺼져도 되돌릴 수 있다.
        if !self.os.save(Some(Record { original, limit: p, expires: now + LEASE_S, late: false })) {
            return Err(Refusal::NoRecord);
        }
        for _ in 0..2 {
            if self.os.write(p) == Some(p) {
                return Ok(self.reply());
            }
        }
        // 적용되지 않았어도 요청은 OS에 남아 있을 수 있다. 원래 값으로 반드시 덮어쓴다.
        let _ = self.put_back(original);
        Err(Refusal::Ignored)
    }

    fn put_back(&mut self, original: u8) -> Result<(), Refusal> {
        let back = original.max(MIN);
        if self.os.write(back) != Some(back) && self.os.write(SAFE) != Some(SAFE) {
            // 기록을 남겨 두면 다음 점검이 다시 시도한다.
            return Err(Refusal::Ignored);
        }
        self.os.save(None);
        Ok(())
    }

    fn restore(&mut self) -> Result<Reply, Refusal> {
        let Some(r) = self.os.load() else { return Ok(self.reply()) };
        // 그 사이 다른 곳(시스템 설정, X의 공식 통로)에서 공식 값을 정했으면 그것이 새 기본이다.
        if self.os.read().is_none_or(|now| now == r.limit || now < SAFE) {
            self.put_back(r.original)?;
        } else {
            self.os.save(None);
        }
        Ok(self.reply())
    }

    /// 부팅과 정해진 간격마다. 임대가 끝난 채 두 번 이어서 보이면 되돌린다.
    /// 되돌렸으면 그 결과를 돌려준다.
    pub fn check(&mut self, now: i64) -> Option<Result<Reply, Refusal>> {
        let r = self.os.load()?;
        // 시계가 바뀌어 만료가 터무니없이 멀면 끝난 것으로 본다.
        if (0..=LEASE_S).contains(&(r.expires - now)) {
            return None;
        }
        if r.late {
            return Some(self.restore());
        }
        self.os.save(Some(Record { late: true, ..r }));
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        limit: u8,
        rec: Option<Record>,
        ignore: Vec<u8>,
        full_disk: bool,
        old_os: bool,
        writes: Vec<u8>,
        energy: Vec<(bool, u8)>,
    }

    impl Os for Fake {
        fn supported(&mut self) -> bool {
            !self.old_os
        }
        fn read(&mut self) -> Option<u8> {
            (self.limit > 0).then_some(self.limit)
        }
        fn write(&mut self, p: u8) -> Option<u8> {
            self.writes.push(p);
            if !self.ignore.contains(&p) {
                self.limit = p;
            }
            self.read()
        }
        fn load(&mut self) -> Option<Record> {
            self.rec
        }
        fn save(&mut self, r: Option<Record>) -> bool {
            if !self.full_disk {
                self.rec = r;
            }
            !self.full_disk
        }
        fn energy(&mut self, battery: bool, mode: u8) -> bool {
            self.energy.push((battery, mode));
            mode != 2
        }
    }

    fn engine(limit: u8) -> Engine<Fake> {
        Engine::new(Fake { limit, ..Default::default() })
    }

    #[test]
    fn fr_pwr_054_only_the_range_is_accepted() {
        let mut e = engine(80);
        for bad in [i64::MIN, -1, 0, 5, 49, 101, 255, 306, i64::MAX] {
            assert_eq!(e.handle(Request::SetLimit(bad), 0), Err(Refusal::Range), "{bad}");
        }
        assert!(e.os.writes.is_empty() && e.os.rec.is_none());
        assert_eq!(Request::parse("smc.write", 60), None);
        assert_eq!(e.handle(Request::SetLimit(60), 0).unwrap().limit, Some(60));
    }

    #[test]
    fn fr_pwr_054_rate_is_limited_and_survives_clock_changes() {
        let mut e = engine(80);
        for i in 0..6 {
            e.handle(Request::SetLimit(60 + i), 100).unwrap();
        }
        assert_eq!(e.handle(Request::SetLimit(70), 101), Err(Refusal::Rate));
        assert!(e.handle(Request::SetLimit(70), 161).is_ok());
        assert!(e.handle(Request::SetLimit(71), 5).is_ok(), "시계가 뒤로 가도 막히지 않는다");
    }

    #[test]
    fn fr_pwr_080_energy_mode_is_checked_and_reported() {
        let mut e = engine(80);
        for bad in [-1, 3, 256, i64::MAX] {
            assert_eq!(e.handle(Request::Energy(true, bad), 0), Err(Refusal::Range), "{bad}");
        }
        assert!(e.os.energy.is_empty());
        assert!(e.handle(Request::parse("energy.adapter", 1).unwrap(), 0).is_ok());
        assert_eq!(e.handle(Request::Energy(true, 2), 0), Err(Refusal::Ignored), "이 기기에 없는 모드");
        assert_eq!(e.os.energy, [(false, 1), (true, 2)]);
        assert!(e.os.writes.is_empty() && e.os.rec.is_none(), "충전 상한은 건드리지 않는다");
    }

    #[test]
    fn fr_pwr_050_ignored_write_goes_back() {
        let mut e = engine(85);
        e.os.ignore = vec![60];
        assert_eq!(e.handle(Request::SetLimit(60), 0), Err(Refusal::Ignored));
        assert_eq!(e.os.writes, [60, 60, 85], "한 번 더 시도하고 원래 값을 쓴다");
        assert_eq!((e.os.limit, e.os.rec), (85, None));
    }

    #[test]
    fn nothing_is_written_without_a_record() {
        let mut e = engine(80);
        e.os.full_disk = true;
        assert_eq!(e.handle(Request::SetLimit(60), 0), Err(Refusal::NoRecord));
        assert!(e.os.writes.is_empty());
        let mut e = engine(80);
        e.os.old_os = true;
        assert_eq!(e.handle(Request::SetLimit(60), 0), Err(Refusal::Unsupported));
        assert!(e.os.writes.is_empty());
    }

    #[test]
    fn fr_pwr_052_lease_needs_two_misses() {
        let mut e = engine(90);
        e.handle(Request::SetLimit(60), 0).unwrap();
        e.check(LEASE_S - 1);
        assert_eq!(e.os.limit, 60);
        // 이틀 잠들었다 깨어났다. 첫 점검에서는 풀지 않고, X의 소식이 오면 이어 간다.
        e.check(2 * LEASE_S);
        assert_eq!(e.os.limit, 60);
        e.handle(Request::Heartbeat, 2 * LEASE_S + 5).unwrap();
        e.check(2 * LEASE_S + CHECK_S);
        assert_eq!(e.os.limit, 60);
        // X가 사라졌다.
        e.check(4 * LEASE_S);
        e.check(4 * LEASE_S + CHECK_S);
        assert_eq!((e.os.limit, e.os.rec), (90, None));
        // 시계가 크게 뒤로 가도 영원히 묶이지 않는다.
        e.handle(Request::SetLimit(60), 10 * LEASE_S).unwrap();
        e.check(0);
        e.check(CHECK_S);
        assert_eq!(e.os.limit, 90);
    }

    #[test]
    fn fr_pwr_052_original_is_the_first_one() {
        let mut e = engine(95);
        e.handle(Request::SetLimit(60), 0).unwrap();
        e.handle(Request::SetLimit(55), 1).unwrap();
        e.handle(Request::RestoreDefault, 2).unwrap();
        assert_eq!(e.os.limit, 95);
        assert_eq!(
            e.handle(Request::RestoreDefault, 3).unwrap().expires,
            None,
            "바꾼 것이 없으면 아무것도 쓰지 않는다"
        );
        assert_eq!(e.os.writes, [60, 55, 95]);
    }

    #[test]
    fn restore_keeps_an_official_value_set_elsewhere() {
        let mut e = engine(80);
        e.handle(Request::SetLimit(60), 0).unwrap();
        e.os.limit = 100;
        e.handle(Request::RestoreDefault, 1).unwrap();
        assert_eq!((e.os.limit, e.os.rec), (100, None));
    }

    #[test]
    fn failed_restore_is_retried() {
        let mut e = engine(95);
        e.handle(Request::SetLimit(60), 0).unwrap();
        e.os.ignore = vec![95, 80];
        assert_eq!(e.handle(Request::RestoreDefault, 1), Err(Refusal::Ignored));
        assert!(e.os.rec.is_some());
        e.os.ignore = vec![95];
        e.check(3 * LEASE_S);
        e.check(3 * LEASE_S + CHECK_S);
        assert_eq!((e.os.limit, e.os.rec), (80, None), "원래 값이 안 되면 80%");
    }

    #[test]
    fn broken_records_are_ignored() {
        let r = Record { original: 80, limit: 60, expires: 123, late: true };
        assert_eq!(Record::decode(&r.encode()), Some(r));
        for bad in ["", "1 80 60", "2 80 60 1 0", "1 300 60 1 0", "1 20 60 1 0", "1 80 60 1 0 9", "1 a 60 1 0"] {
            assert_eq!(Record::decode(bad), None, "{bad}");
        }
    }
}
