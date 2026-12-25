//! 편집기에서 파일의 그 줄을 여는 방법 (FR-SET-066). 편집기 제작사가 문서로 공개한 것만 쓴다:
//! VS Code와 Zed·Sublime Text의 `파일:줄`, TextMate와 BBEdit의 `open?url=…&line=…`, Xcode의 `xed --line`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenAt {
    /// 그 앱에 넘길 URL.
    Url(String),
    /// 앱 번들 안의 명령과 인자.
    Tool { path: &'static str, args: Vec<String> },
}

/// 모르는 편집기면 `None`. 그때는 파일만 연다.
pub fn open_at(app_id: &str, file: &str, line: u32) -> Option<OpenAt> {
    if !file.starts_with('/') || line == 0 {
        return None;
    }
    let enc = encode(file);
    let tool = |path, args| Some(OpenAt::Tool { path, args });
    let suffixed = || vec![format!("{file}:{line}")];
    match app_id {
        "com.microsoft.VSCode" => Some(OpenAt::Url(format!("vscode://file{enc}:{line}"))),
        "com.microsoft.VSCodeInsiders" => Some(OpenAt::Url(format!("vscode-insiders://file{enc}:{line}"))),
        "com.macromates.TextMate" => Some(OpenAt::Url(format!("txmt://open?url=file://{enc}&line={line}"))),
        "com.barebones.bbedit" => Some(OpenAt::Url(format!("x-bbedit://open?url=file://{enc}&line={line}"))),
        "dev.zed.Zed" | "dev.zed.Zed-Preview" => tool("Contents/MacOS/cli", suffixed()),
        "com.sublimetext.4" | "com.sublimetext.3" => tool("Contents/SharedSupport/bin/subl", suffixed()),
        "com.apple.dt.Xcode" => {
            tool("Contents/Developer/usr/bin/xed", vec!["--line".into(), line.to_string(), file.into()])
        }
        _ => None,
    }
}

/// URL 경로로 쓸 수 없는 바이트를 바꾼다. 쿼리 값에도 쓰므로 `&`와 `#`도 바꾼다.
fn encode(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn fr_set_066_documented_editors() {
        let f = "/Users/a/My X/config.toml";
        let url = |id| match open_at(id, f, 12) {
            Some(OpenAt::Url(u)) => u,
            o => panic!("{o:?}"),
        };
        assert_eq!(url("com.microsoft.VSCode"), "vscode://file/Users/a/My%20X/config.toml:12");
        assert_eq!(url("com.barebones.bbedit"), "x-bbedit://open?url=file:///Users/a/My%20X/config.toml&line=12");
        for id in ["dev.zed.Zed", "com.sublimetext.4", "com.apple.dt.Xcode"] {
            assert!(matches!(open_at(id, f, 12), Some(OpenAt::Tool { args, .. })
                if args.last().is_some_and(|a| a.starts_with(f)) && args.iter().any(|a| a.contains("12"))));
        }
        assert_eq!(open_at("com.apple.TextEdit", f, 12), None);
        assert_eq!(open_at("com.microsoft.VSCode", "-x", 12), None, "옵션으로 읽힐 수 있는 상대 경로");
    }

    proptest! {
        /// 경로에 무엇이 있어도 URL의 매개 변수나 줄 번호를 바꾸지 못한다.
        #[test]
        fn path_cannot_inject(p in ".{0,40}") {
            if let Some(OpenAt::Url(u)) = open_at("com.macromates.TextMate", &format!("/{p}"), 7) {
                prop_assert_eq!(u.matches('&').count(), 1);
                prop_assert!(u.ends_with("&line=7") && u.is_ascii() && !u.contains(['#', ' ', '\n']));
            }
        }
    }
}
