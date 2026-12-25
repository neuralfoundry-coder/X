//! Windows 파일 시스템이 돌려주는 바이트의 해석과 이름 규칙. OS 호출이 없어 모든 OS에서 시험한다.

pub const TAG_SYMLINK: u32 = 0xA000_000C;

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?).into())
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?) as usize)
}

fn text(b: &[u8]) -> String {
    let w: Vec<u16> = b.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    String::from_utf16_lossy(&w)
}

/// `REPARSE_DATA_BUFFER`에 든 심볼릭 링크의 대상(표시용 이름). 구분자는 `/`로 바꾼다. 링크가 아니면 `None`.
pub fn symlink(b: &[u8]) -> Option<String> {
    if u32_at(b, 0)? != TAG_SYMLINK as usize {
        return None;
    }
    // 머리 8바이트, 이름의 위치와 길이 네 개, 플래그 뒤에 이름들이 온다.
    let (at, len) = (20 + u16_at(b, 12)?, u16_at(b, 14)?);
    Some(text(b.get(at..at + len)?).replace('\\', "/"))
}

/// `FILE_FULL_DIR_INFO` 목록의 이름들. `.`과 `..`은 뺀다. 깨진 목록이면 `None`.
pub fn dir_names(b: &[u8], out: &mut Vec<String>) -> Option<()> {
    const NAME: usize = 68;
    let mut at = 0usize;
    loop {
        let (next, len) = (u32_at(b, at)?, u32_at(b, at + 60)?);
        let from = at.checked_add(NAME)?;
        let name = text(b.get(from..from.checked_add(len)?)?);
        if name != "." && name != ".." {
            out.push(name);
        }
        if next == 0 {
            return Some(());
        }
        at = at.checked_add(next)?;
    }
}

/// `/`로 나눈 상대 경로를 커널이 받는 이름으로. 상위로 가거나 다른 스트림·장치를 가리킬 수 있는 이름은 `None`.
pub fn nt_name(rel: &str) -> Option<Vec<u16>> {
    let bad = |p: &str| p.is_empty() || p == "." || p == ".." || p.contains(['\\', ':', '\0']);
    if rel.split('/').any(bad) {
        return None;
    }
    let w: Vec<u16> = rel.replace('/', "\\").encode_utf16().collect();
    // `UNICODE_STRING`의 길이는 바이트 단위의 16비트다.
    (w.len() * 2 < u16::MAX as usize).then_some(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn fr_arc_073_symlink_target_is_read_within_bounds() {
        let (sub, print) = (wide(r"\??\C:\가"), wide(r"..\가\b"));
        let mut b = TAG_SYMLINK.to_le_bytes().to_vec();
        b.extend([0; 4]);
        for n in [0, sub.len(), sub.len(), print.len()] {
            b.extend((n as u16).to_le_bytes());
        }
        b.extend([1, 0, 0, 0]);
        b.extend(&sub);
        b.extend(&print);
        assert_eq!(symlink(&b).unwrap(), "../가/b");
        for n in 0..b.len() {
            assert_eq!(symlink(&b[..n]), None, "{n}바이트에서 잘림");
        }
        // 정션(mount point)은 링크로 보지 않는다.
        b[0] = 3;
        assert_eq!(symlink(&b), None);
    }

    #[test]
    fn directory_listing_is_parsed_within_bounds() {
        let mut b = Vec::new();
        let names = [".", "..", "문서.txt", "a"];
        for (i, n) in names.iter().enumerate() {
            let w = wide(n);
            let len = (68 + w.len()).next_multiple_of(8);
            let mut e = vec![0u8; len];
            let next = if i + 1 == names.len() { 0 } else { len as u32 };
            e[..4].copy_from_slice(&next.to_le_bytes());
            e[60..64].copy_from_slice(&(w.len() as u32).to_le_bytes());
            e[68..68 + w.len()].copy_from_slice(&w);
            b.extend(e);
        }
        let mut v = Vec::new();
        dir_names(&b, &mut v).unwrap();
        assert_eq!(v, ["문서.txt", "a"]);
        assert!(dir_names(&b[..100], &mut Vec::new()).is_none());
        assert!(dir_names(&[], &mut Vec::new()).is_none());
        b[60..64].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(dir_names(&b, &mut Vec::new()).is_none());
    }

    #[test]
    fn fr_arc_072_relative_names_cannot_escape_the_handle() {
        assert_eq!(nt_name("가/b.txt").unwrap(), "가\\b.txt".encode_utf16().collect::<Vec<_>>());
        for bad in ["", "/a", "a/", "a//b", "..", "a/../b", ".", "a\\b", "C:x", "a:stream", "a\0b"] {
            assert!(nt_name(bad).is_none(), "{bad:?}");
        }
        assert!(nt_name(&"a".repeat(40_000)).is_none());
    }
}
