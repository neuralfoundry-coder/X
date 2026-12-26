//! `NtQuerySystemInformation(SystemProcessInformation)`의 버퍼 해석 (64비트 배치).
//!
//! 문서에는 일부 필드만 있지만 이 조회만이 다른 사용자의 프로세스까지 한 번에, 핸들을 열지 않고 준다.
//! 범위를 벗어난 값은 버린다.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawProcess {
    pub pid: u32,
    pub session: u32,
    pub name: String,
    /// FILETIME.
    pub created: u64,
    /// 100 ns 단위 누적.
    pub user: u64,
    pub kernel: u64,
    pub working_set: u64,
}

const HEADER: usize = 152;

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// `base`는 OS가 채울 때의 버퍼 주소다. 이름 포인터를 버퍼 안의 위치로 바꾸는 데 쓴다.
pub fn parse(buf: &[u8], base: u64) -> Vec<RawProcess> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some(e) = buf.get(at..).filter(|e| e.len() >= HEADER) {
        let Some(p) = entry(buf, e, base) else { break };
        out.push(p);
        match u32_at(e, 0) {
            Some(next) if next as usize >= HEADER => at += next as usize,
            _ => break,
        }
    }
    out
}

fn entry(buf: &[u8], e: &[u8], base: u64) -> Option<RawProcess> {
    let len = u16::from_le_bytes(e.get(56..58)?.try_into().ok()?) as usize;
    let start = u64_at(e, 64)?.checked_sub(base).map(|v| v as usize);
    let pid = u64_at(e, 80)? as u32;
    let name = start
        .and_then(|s| buf.get(s..s.checked_add(len)?))
        .map(|n| {
            let w: Vec<u16> = n.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            String::from_utf16_lossy(&w)
        })
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| if pid == 0 { "System Idle Process".into() } else { "System".into() });
    Some(RawProcess {
        pid,
        session: u32_at(e, 100)?,
        name,
        created: u64_at(e, 32)?,
        user: u64_at(e, 40)?,
        kernel: u64_at(e, 48)?,
        working_set: u64_at(e, 144)?,
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn put(b: &mut [u8], at: usize, v: &[u8]) {
        b[at..at + v.len()].copy_from_slice(v);
    }

    fn sample(base: u64) -> Vec<u8> {
        let mut b = vec![0u8; 512];
        let name: Vec<u8> = "메모.exe".encode_utf16().flat_map(u16::to_le_bytes).collect();
        // 첫 항목: 유휴 프로세스, 이름 없음.
        put(&mut b, 0, &200u32.to_le_bytes());
        // 둘째 항목.
        let e = 200;
        put(&mut b, e + 32, &111u64.to_le_bytes());
        put(&mut b, e + 40, &222u64.to_le_bytes());
        put(&mut b, e + 48, &333u64.to_le_bytes());
        put(&mut b, e + 56, &(name.len() as u16).to_le_bytes());
        put(&mut b, e + 64, &(base + 400).to_le_bytes());
        put(&mut b, e + 80, &1234u64.to_le_bytes());
        put(&mut b, e + 100, &1u32.to_le_bytes());
        put(&mut b, e + 144, &4096u64.to_le_bytes());
        put(&mut b, 400, &name);
        b
    }

    #[test]
    fn fr_mon_070_parses_process_records() {
        let got = parse(&sample(0x1_0000), 0x1_0000);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].name, "System Idle Process");
        let want = RawProcess {
            pid: 1234,
            session: 1,
            name: "메모.exe".into(),
            created: 111,
            user: 222,
            kernel: 333,
            working_set: 4096,
        };
        assert_eq!(got[1], want);
    }

    #[test]
    fn bad_name_pointer_is_not_followed() {
        let got = parse(&sample(0x1_0000), 0x9_0000);
        assert_eq!(got[1].name, "System");
    }

    proptest! {
        #[test]
        fn never_panics(b in prop::collection::vec(any::<u8>(), 0..700), base in any::<u64>()) {
            let _ = parse(&b, base);
        }
    }
}
