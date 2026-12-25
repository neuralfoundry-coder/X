//! macOS 가상 키 코드와 수식키 → 설정 파일의 단축키 표기.

/// 자판 배열과 무관한 물리 키 코드 (ANSI 자리 이름).
fn key_name(code: u64) -> Option<&'static str> {
    const LETTERS: [&str; 51] = [
        "A", "S", "D", "F", "H", "G", "Z", "X", "C", "V", "", "B", "Q", "W", "E", "R", "Y", "T", "1", "2", "3", "4",
        "6", "5", "=", "9", "7", "-", "8", "0", "]", "O", "U", "[", "I", "P", "Enter", "L", "J", "'", "K", ";", "\\",
        ",", "/", "N", "M", ".", "Tab", "Space", "`",
    ];
    Some(match code {
        51 => "Backspace",
        53 => "Escape",
        96 => "F5",
        97 => "F6",
        98 => "F7",
        99 => "F3",
        100 => "F8",
        101 => "F9",
        103 => "F11",
        109 => "F10",
        111 => "F12",
        115 => "Home",
        116 => "PageUp",
        117 => "Delete",
        118 => "F4",
        119 => "End",
        120 => "F2",
        121 => "PageDown",
        122 => "F1",
        123 => "Left",
        124 => "Right",
        125 => "Down",
        126 => "Up",
        c => LETTERS.get(c as usize).copied().filter(|s| !s.is_empty())?,
    })
}

fn chord(mods: [bool; 4], code: u64) -> Option<String> {
    let key = key_name(code)?;
    let mut s = String::new();
    for (on, n) in mods.into_iter().zip(["Cmd+", "Ctrl+", "Alt+", "Shift+"]) {
        if on {
            s += n;
        }
    }
    // 수식키 없는 글자 키는 전역 단축키로 쓰지 않는다.
    (!s.is_empty() || key.starts_with('F') && key.len() > 1).then(|| s + key)
}

/// 단축키를 담은 값 하나. 앱마다 쓰는 필드 이름이 달라 알려진 꼴을 모두 본다.
pub fn from_value(v: &serde_json::Value) -> Option<String> {
    // 어떤 앱은 JSON 문자열로 넣어 둔다.
    if let Some(s) = v.as_str() {
        let inner: serde_json::Value = serde_json::from_str(s).ok()?;
        return inner.is_object().then(|| from_value(&inner)).flatten();
    }
    let n = |k: &str| v.get(k).and_then(|x| x.as_u64().or_else(|| x.as_f64().map(|f| f as u64)));
    if let (Some(code), Some(m)) = (n("keyCode"), n("modifierFlags")) {
        return chord([m >> 20 & 1 == 1, m >> 18 & 1 == 1, m >> 19 & 1 == 1, m >> 17 & 1 == 1], code);
    }
    let (code, m) = (n("carbonKeyCode").or_else(|| n("keyCode"))?, n("carbonModifiers").or_else(|| n("carbonFlags"))?);
    chord([m & 256 != 0, m & 4096 != 0, m & 2048 != 0, m & 512 != 0], code)
}

/// 눌린 키 코드의 모음 (수식키도 코드로 들어 있다).
pub fn from_codes(codes: &[u64]) -> Option<String> {
    let has = |c: &[u64]| codes.iter().any(|x| c.contains(x));
    let mods = [has(&[54, 55]), has(&[59, 62]), has(&[58, 61]), has(&[56, 60])];
    let mut rest = codes.iter().filter(|c| !(54..=63).contains(*c));
    let key = *rest.next()?;
    rest.next().is_none().then(|| chord(mods, key)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn known_shapes() {
        assert_eq!(from_value(&json!({"keyCode": 123, "modifierFlags": 786432})).as_deref(), Some("Ctrl+Alt+Left"));
        assert_eq!(
            from_value(&json!("{\"carbonKeyCode\":11,\"carbonModifiers\":6400}")).as_deref(),
            Some("Cmd+Ctrl+Alt+B")
        );
        assert_eq!(from_codes(&[59, 58, 36]).as_deref(), Some("Ctrl+Alt+Enter"));
        assert_eq!(from_value(&json!({"keyCode": 0, "modifierFlags": 0})), None, "수식키 없는 A");
        assert_eq!(from_value(&json!({"keyCode": 999, "modifierFlags": 1048576})), None);
        assert_eq!(from_codes(&[0, 1]), None);
    }
}
