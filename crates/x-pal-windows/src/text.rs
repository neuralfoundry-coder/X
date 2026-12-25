//! 문자열 만들기: 색인 질의, 알림 XML, 비밀 파일 이름, 앱 목록 거르기, 트레이 항목.

use x_pal::{BarItem, ItemKey, Rect, Zone};

use crate::values::file_name;

// ───────────────────────────── 파일 검색 ─────────────────────────────

/// Windows Search의 LIKE에서 뜻이 있는 글자를 글자 그대로로.
fn like(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\'' => o.push_str("''"),
            '%' | '_' | '[' => {
                o.push('[');
                o.push(c);
                o.push(']');
            }
            c if c.is_control() => {}
            c => o.push(c),
        }
    }
    o
}

/// 이름에 모든 낱말이 들어 있는 항목을 찾는 색인 질의. `roots`가 비면 색인 전체다.
pub fn search_sql(text: &str, roots: &[String], limit: usize) -> Option<String> {
    let words: Vec<String> = text.split_whitespace().map(like).filter(|w| !w.is_empty()).collect();
    if words.is_empty() || limit == 0 {
        return None;
    }
    let mut q = format!("SELECT TOP {limit} System.ItemPathDisplay, System.ItemType FROM SystemIndex WHERE ");
    let names: Vec<String> = words.iter().map(|w| format!("System.FileName LIKE '%{w}%'")).collect();
    q.push_str(&names.join(" AND "));
    if !roots.is_empty() {
        let scopes: Vec<String> = roots
            .iter()
            .map(|r| {
                let r: String = r.replace('\\', "/").replace('\'', "''").chars().filter(|c| !c.is_control()).collect();
                format!("SCOPE='file:{r}'")
            })
            .collect();
        q.push_str(&format!(" AND ({})", scopes.join(" OR ")));
    }
    q.push_str(" ORDER BY System.DateModified DESC");
    Some(q)
}

// ───────────────────────────── 알림 ─────────────────────────────

fn xml(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            '\n' => o.push_str("&#10;"),
            // XML 1.0이 허용하지 않는 글자는 문서 전체를 못 쓰게 만든다.
            c if c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}') => {}
            c => o.push(c),
        }
    }
    o
}

/// `launch`는 누를 때 돌려받는 값이다.
pub fn toast_xml(title: &str, body: &str, launch: &str) -> String {
    format!(
        "<toast launch=\"{}\"><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        xml(launch),
        xml(title),
        xml(body)
    )
}

/// 알림의 태그. 길이 제한(64자)이 있어 ID를 줄인다.
pub fn toast_tag(id: &str) -> String {
    format!("{:016x}", x_pal::input::device_key(id))
}

// ───────────────────────────── 비밀 ─────────────────────────────

/// 키를 파일 이름으로. 대소문자를 구분하지 않는 파일 시스템에서도 서로 다른 키는 서로 다른 이름이 된다.
pub fn secret_file(key: &str) -> String {
    let hex: String = key.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{hex}.bin")
}

// ───────────────────────────── 앱 목록 ─────────────────────────────

/// 시작 메뉴 항목 중 앱이 아닌 것(제거 프로그램, 문서, 웹 바로 가기)을 거른다.
pub fn is_app(name: &str, target: Option<&str>) -> bool {
    let n = name.trim().to_lowercase();
    if n.is_empty() || n.starts_with("uninstall") || n.ends_with(" uninstall") || n.ends_with(" 제거") {
        return false;
    }
    let Some(t) = target else { return true };
    let t = t.to_ascii_lowercase();
    if t.starts_with("http:") || t.starts_with("https:") {
        return false;
    }
    let file = file_name(&t);
    match file.rsplit_once('.') {
        Some((stem, "exe")) => !matches!(stem, "uninstall" | "unins000" | "uninst"),
        Some((_, ext)) => matches!(ext, "msc" | "cpl" | "bat" | "cmd" | "appref-ms"),
        None => true,
    }
}

// ───────────────────────────── 트레이 ─────────────────────────────

/// `NotifyIconSettings`의 하위 키 하나.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayEntry {
    /// 하위 키 이름. OS가 아이콘마다 붙인 고유 번호다.
    pub subkey: String,
    pub executable: String,
    pub tooltip: String,
    pub promoted: Option<u32>,
}

/// 등록된 아이콘 → 항목. X 자신은 잠긴 항목이다. 화면 위치는 알 수 없다.
pub fn tray_item(e: &TrayEntry, own_exe: &str) -> Option<BarItem> {
    let exe = file_name(&e.executable);
    if exe.is_empty() || e.subkey.is_empty() {
        return None;
    }
    let shown = e.promoted == Some(1);
    let app_name = exe.rsplit_once('.').map_or(exe, |(s, _)| s).to_string();
    Some(BarItem {
        key: ItemKey::new(exe, &e.subkey),
        app_name,
        title: Some(e.tooltip.clone()).filter(|t| !t.is_empty()),
        frame: Rect::default(),
        zone: if shown { Zone::Shown } else { Zone::Hidden },
        visible: shown,
        locked: exe.eq_ignore_ascii_case(own_exe),
        stable: true,
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn fr_lau_042_search_query_is_escaped() {
        let q = search_sql("100%  o'neil", &[r"C:\Users\me".into(), "D:/자료".into()], 5).unwrap();
        assert_eq!(
            q,
            "SELECT TOP 5 System.ItemPathDisplay, System.ItemType FROM SystemIndex WHERE \
             System.FileName LIKE '%100[%]%' AND System.FileName LIKE '%o''neil%' \
             AND (SCOPE='file:C:/Users/me' OR SCOPE='file:D:/자료') ORDER BY System.DateModified DESC"
        );
        assert_eq!(search_sql("  ", &[], 5), None);
        assert_eq!(search_sql("a", &[], 0), None);
    }

    #[test]
    fn toast_is_well_formed_for_hostile_text() {
        let x = toast_xml("<b>&\"", "줄1\n줄2\u{0}\u{1b}", "{\"a\":1}");
        assert!(x.contains("<text>&lt;b&gt;&amp;&quot;</text><text>줄1&#10;줄2</text>"));
        assert!(x.contains("launch=\"{&quot;a&quot;:1}\""));
        assert_eq!(toast_tag("x").len(), 16);
        assert_ne!(toast_tag("a"), toast_tag("b"));
    }

    #[test]
    fn secret_names_do_not_collide_on_case_insensitive_disks() {
        assert_ne!(secret_file("Key").to_lowercase(), secret_file("key").to_lowercase());
        assert_eq!(secret_file("../a"), "2e2e2f61.bin");
    }

    #[test]
    fn fr_lau_041_start_menu_noise_is_filtered() {
        assert!(is_app("메모장", None));
        assert!(is_app("Zoom", Some(r"C:\Zoom\Zoom.exe")));
        for (n, t) in [
            ("Uninstall Foo", None),
            ("Foo 제거", None),
            ("Foo", Some(r"C:\Foo\unins000.exe")),
            ("Foo Help", Some(r"C:\Foo\help.chm")),
            ("Foo 웹사이트", Some("https://foo.example")),
        ] {
            assert!(!is_app(n, t), "{n}");
        }
    }

    #[test]
    fn fr_mnb_020_tray_entries_become_items() {
        let e = TrayEntry {
            subkey: "123".into(),
            executable: r"{6D809377-6AF0-444B-8957-A3773F02200E}\Vpn\vpn.exe".into(),
            tooltip: "VPN".into(),
            promoted: Some(1),
        };
        let i = tray_item(&e, "X.exe").unwrap();
        assert_eq!((i.key.to_string().as_str(), i.zone, i.locked), ("vpn.exe#123", Zone::Shown, false));
        let own = tray_item(&TrayEntry { executable: r"C:\X\x.exe".into(), promoted: None, ..e.clone() }, "X.exe");
        assert!(own.is_some_and(|i| i.locked && i.zone == Zone::Hidden && !i.visible));
        assert_eq!(tray_item(&TrayEntry { executable: String::new(), ..e }, "X.exe"), None);
    }

    proptest! {
        /// 어떤 입력도 따옴표를 빠져나가지 못한다: 작은따옴표의 수가 언제나 짝수다.
        #[test]
        fn search_query_quotes_stay_balanced(t in ".{0,40}", r in ".{0,40}") {
            if let Some(q) = search_sql(&t, &[r], 10) {
                prop_assert_eq!(q.matches('\'').count() % 2, 0);
            }
        }
    }
}
