//! 파일 이름 틀 (FR-CAP-023).

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use unicode_normalization::UnicodeNormalization;

/// 확장자와 겹침 번호를 붙일 자리를 남긴 길이 상한 (바이트).
const MAX_BYTES: usize = 200;

#[derive(Clone, Debug, Default)]
pub struct NameParts {
    pub mode: String,
    pub app: String,
    pub title: String,
    pub seq: u64,
    pub w: u32,
    pub h: u32,
}

/// 틀을 채운 이름 (확장자 없음). 모르는 토큰은 그대로 둔다.
pub fn render(template: &str, p: &NameParts, at: DateTime<Local>) -> String {
    let mut out = String::new();
    let mut rest = template;
    // 값에 들어 있는 `{…}`를 다시 치환하지 않도록 한 번만 훑는다.
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(end) = tail.find('}') else {
            rest = tail;
            break;
        };
        match &tail[1..end] {
            "date" => out.push_str(&at.format("%Y-%m-%d").to_string()),
            "time" => out.push_str(&at.format("%H.%M.%S").to_string()),
            "mode" => out.push_str(&p.mode),
            "app" => out.push_str(&p.app),
            "title" => out.push_str(&p.title),
            "seq" => out.push_str(&p.seq.to_string()),
            "w" => out.push_str(&p.w.to_string()),
            "h" => out.push_str(&p.h.to_string()),
            _ => out.push_str(&tail[..=end]),
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    sanitize(&out)
}

/// 세 OS 모두에서 쓸 수 있는 이름으로 바꾼다.
pub fn sanitize(name: &str) -> String {
    let s: String =
        name.nfc()
            .map(|c| {
                if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                    '_'
                } else {
                    c
                }
            })
            .collect();
    let mut s = s.trim().to_string();
    while s.len() > MAX_BYTES {
        s.pop();
    }
    // 윈도우는 끝의 점과 빈칸을 버리고, 앞의 점은 숨김 파일이 된다.
    let mut s = s.trim_end_matches(['.', ' ']).to_string();
    if s.starts_with('.') {
        s.replace_range(..1, "_");
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    if s.is_empty() || reserved {
        s.insert(0, '_');
    }
    s
}

/// 이미 있는 파일을 덮어쓰지 않는 경로.
pub fn unique(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..).map(|n| dir.join(format!("{stem} ({n}).{ext}"))).find(|p| !p.exists()).unwrap_or(first)
}

/// `~`를 홈으로 편다.
pub fn expand(dir: &str) -> PathBuf {
    match dir.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(dir),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use proptest::prelude::*;

    fn at() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 3, 4, 5, 6, 7).unwrap()
    }

    #[test]
    fn fr_cap_023_tokens() {
        let p = NameParts {
            mode: "window".into(),
            app: "Safari".into(),
            title: "a/b: {seq}?".into(),
            seq: 12,
            w: 640,
            h: 360,
        };
        assert_eq!(render("X {date} {time}", &p, at()), "X 2026-03-04 05.06.07");
        assert_eq!(render("{app}-{title}-{seq}", &p, at()), "Safari-a_b_ {seq}_-12", "값 안의 토큰은 치환하지 않는다");
        assert_eq!(render("{mode} {w}x{h} {nope} {", &p, at()), "window 640x360 {nope} {");
    }

    #[test]
    fn fr_cap_023_names_are_nfc_and_portable() {
        assert_eq!(sanitize("\u{1112}\u{1161}\u{11AB}"), "한");
        assert_eq!(sanitize("con"), "_con");
        assert_eq!(sanitize(".hidden. "), "_hidden");
        assert_eq!(sanitize("  "), "_");
    }

    #[test]
    fn existing_files_are_not_overwritten() {
        let d = std::env::temp_dir().join(format!("x-cap-name-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.png"), b"1").unwrap();
        std::fs::write(d.join("a (2).png"), b"1").unwrap();
        assert_eq!(unique(&d, "a", "png"), d.join("a (3).png"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    proptest! {
        #[test]
        fn fr_cap_023_any_title_makes_a_safe_name(title in any::<String>()) {
            let n = render("{title}", &NameParts { title, ..Default::default() }, at());
            prop_assert!(!n.is_empty() && n.len() <= MAX_BYTES + 1);
            prop_assert!(!n.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) && !n.contains(char::is_control));
            prop_assert!(n != "." && n != "..");
            prop_assert_eq!(n.nfc().collect::<String>(), n.clone());
        }
    }
}
