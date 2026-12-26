//! 경로 정책 (specs/04 §4.8). 모든 형식이 이 코드 하나를 지난다. 끄는 설정은 없다.
//!
//! 순서: 디코딩 → 유니코드 정규화 → `/`와 `\`로 나누기 → 탈출 검사 → 대상 파일 시스템에 맞는 이름으로 바꾸기
//! → 압축 파일 안의 충돌 처리. 여기서 나온 경로는 언제나 추출 루트 아래의 평범한 구성 요소 목록이다.

use std::collections::{HashMap, HashSet};

use unicode_normalization::UnicodeNormalization;
use x_ipc::archive::{Collision, NameRules, Normalize, Reason, numbered_name};

use crate::entry::{Kind, RawEntry};
use crate::names::Codec;

/// 경로 전체의 상한 (UTF-8 바이트). macOS의 `PATH_MAX`(1024)에서 대상 폴더 몫을 남긴 값이다.
const MAX_PATH: usize = 700;
const MAX_DEPTH: usize = 128;

pub fn normalize(s: &str, form: Normalize) -> String {
    match form {
        Normalize::Nfc => s.nfc().collect(),
        Normalize::Nfd => s.nfd().collect(),
        Normalize::Keep => s.to_string(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafePath {
    pub parts: Vec<String>,
    /// 파일 시스템 규칙 때문에 이름을 바꿨다 (FR-ARC-019).
    pub renamed: bool,
}

fn is_drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// 이름을 안전한 상대 경로로 바꾼다. 빈 경로(`./`)는 빈 목록으로 돌려준다 (FR-ARC-072).
pub fn safe_path(decoded: &str, form: Normalize, rules: NameRules) -> Result<SafePath, Reason> {
    let name = normalize(decoded, form);
    if name.contains('\0') {
        return Err(Reason::NameInvalid);
    }
    // 절대 경로, UNC, 드라이브 문자
    if name.starts_with(['/', '\\']) || is_drive(&name) {
        return Err(Reason::PathTraversal);
    }
    let raw: Vec<&str> = name.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").collect();
    // Windows는 끝의 점과 공백을 떼므로 `.. `나 `...`도 상위 폴더로 읽힐 수 있다.
    let up =
        |p: &&str| **p == *".." || (rules.windows && p.starts_with("..") && p.trim_end_matches(['.', ' ']).is_empty());
    if raw.iter().any(up) || raw.iter().any(|p| is_drive(p) && rules.windows) {
        return Err(Reason::PathTraversal);
    }
    if raw.len() > MAX_DEPTH {
        return Err(Reason::NameInvalid);
    }
    let max = rules.max_bytes as usize;
    // 경로 전체가 길면 구성 요소를 점점 더 줄인다.
    let fitted = [max, 60, 40, 24].into_iter().find_map(|limit| {
        let v: Vec<String> = raw.iter().map(|p| component(p, rules, max.min(limit))).collect();
        (v.iter().map(|p| p.len() + 1).sum::<usize>() <= MAX_PATH).then_some(v)
    });
    let parts = fitted.ok_or(Reason::NameInvalid)?;
    let renamed = parts.iter().zip(&raw).any(|(a, b)| a != b);
    Ok(SafePath { parts, renamed })
}

/// 이름 하나를 파일 시스템이 받는 형태로 바꾼다.
fn component(p: &str, rules: NameRules, max: usize) -> String {
    let mut s: String = p
        .chars()
        .map(|c| match c {
            c if c.is_control() => '_',
            '<' | '>' | ':' | '"' | '|' | '?' | '*' if rules.windows => '_',
            c => c,
        })
        .collect();
    if rules.windows {
        let keep = s.trim_end_matches(['.', ' ']).len();
        let tail = s[keep..].chars().count();
        s.truncate(keep);
        s.extend(std::iter::repeat_n('_', tail));
        if is_device(&s) {
            s.insert(0, '_');
        }
    }
    shorten(s, max)
}

/// Windows의 장치 이름. 확장자가 붙어도 장치로 열린다.
fn is_device(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) {
        return true;
    }
    let mut c = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).unwrap_or("").chars();
    matches!((c.next(), c.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
}

/// 확장자를 남기고 줄인다. 글자 중간에서 자르지 않는다.
fn shorten(s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let ext = match s.rfind('.') {
        Some(i) if i > 0 && s.len() - i <= 16.min(max / 2) => s[i..].to_string(),
        _ => String::new(),
    };
    let mut cut = max - ext.len();
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{ext}", &s[..cut])
}

/// 겹치는 이름에 번호를 붙인다. 파일 시스템의 길이 한도를 지킨다.
pub fn numbered(name: &str, n: u32, rules: NameRules) -> String {
    let max = rules.max_bytes as usize;
    let s = numbered_name(name, n);
    // 줄이다가 번호가 잘리면 모두 같은 이름이 된다. 이름을 먼저 줄이고 번호를 붙인다.
    if s.len() <= max { s } else { numbered_name(&shorten(name.to_string(), max.saturating_sub(12)), n) }
}

/// 링크 대상이 추출 루트 안에 머무르는가 (FR-ARC-073).
///
/// `..`는 앞부분에만 허용한다. 링크의 상위 폴더는 진짜 폴더이므로 앞의 `..`는 글자대로 셀 수 있지만,
/// 이름 뒤의 `..`는 그 이름이 다른 링크이면 엉뚱한 곳의 상위로 올라간다.
pub fn link_ok(link: &[String], target: &str) -> bool {
    if target.is_empty() || target.contains('\0') || target.starts_with(['/', '\\']) || is_drive(target) {
        return false;
    }
    let depth = link.len().saturating_sub(1);
    let (mut up, mut named) = (0, false);
    for p in target.split(['/', '\\']) {
        match p {
            "" | "." => {}
            ".." if named => return false,
            ".." => up += 1,
            _ => named = true,
        }
    }
    up <= depth
}

/// 항목 하나를 어떻게 할지.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Item {
    /// 추출 루트 아래의 경로. 거부하거나 건너뛸 항목이면 뜻이 없다.
    pub parts: Vec<String>,
    /// 화면과 결과에 보일 원래 이름 (디코딩만 한 것).
    pub shown: String,
    pub rejected: Option<Reason>,
    /// 충돌 정책이나 사용자 선택으로 뺀다.
    pub skipped: bool,
    /// macOS 부가 정보이거나 루트 자신이라 풀지 않는다.
    pub ignored: bool,
    /// 원래와 다른 이름으로 푼다.
    pub renamed: bool,
}

impl Item {
    pub fn path(&self) -> String {
        self.parts.join("/")
    }
    pub fn wanted(&self) -> bool {
        self.rejected.is_none() && !self.skipped && !self.ignored
    }
}

/// macOS가 만든 부가 정보 (FR-ARC-010). 풀면 사용자의 폴더 보기 설정을 덮어쓴다.
pub fn is_metadata(parts: &[String]) -> bool {
    parts.first().is_some_and(|p| p == "__MACOSX") || parts.last().is_some_and(|p| p == ".DS_Store")
}

pub fn decode(e: &RawEntry, codec: Codec) -> String {
    if e.utf8 { String::from_utf8_lossy(&e.name).into_owned() } else { codec.decode(&e.name).into_owned() }
}

/// 대소문자와 정규화 형태를 구분하지 않는 비교 키.
pub fn fold(parts: &[String], case_sensitive: bool) -> String {
    let joined = parts.join("/");
    let n: String = joined.nfc().collect();
    if case_sensitive { n } else { n.to_lowercase().nfc().collect() }
}

/// 모든 항목의 경로를 정한다.
pub fn plan(
    entries: &[RawEntry],
    codec: Codec,
    form: Normalize,
    rules: NameRules,
    on_collision: Collision,
) -> Vec<Item> {
    let mut items: Vec<Item> = entries
        .iter()
        .map(|e| {
            let shown = decode(e, codec);
            let mut item = Item { shown, ..Item::default() };
            match safe_path(&item.shown, form, rules) {
                Ok(p) => {
                    item.ignored = p.parts.is_empty() || is_metadata(&p.parts);
                    item.renamed = p.renamed;
                    item.parts = p.parts;
                    if e.kind == Kind::Special && !item.ignored {
                        item.rejected = Some(Reason::SpecialFile);
                    }
                }
                Err(r) => item.rejected = Some(r),
            }
            item
        })
        .collect();
    resolve(entries, &mut items, rules, on_collision);
    items
}

/// 같은 경로가 되는 항목을 처리한다. 폴더끼리는 합치고, 폴더와 파일이 겹치면 파일 이름을 바꾼다.
fn resolve(entries: &[RawEntry], items: &mut [Item], rules: NameRules, on_collision: Collision) {
    let cs = rules.case_sensitive;
    let mut dirs: HashSet<String> = HashSet::new();
    for (e, it) in entries.iter().zip(items.iter()).filter(|(_, i)| i.wanted()) {
        let depth = if e.kind == Kind::Dir { it.parts.len() } else { it.parts.len() - 1 };
        for d in (1..=depth).rev() {
            // 이미 넣은 폴더면 그 상위도 들어 있다.
            if !dirs.insert(fold(&it.parts[..d], cs)) {
                break;
            }
        }
    }
    let mut files: HashMap<String, usize> = HashMap::new();
    for i in 0..items.len() {
        if !items[i].wanted() || entries[i].kind == Kind::Dir {
            continue;
        }
        let key = fold(&items[i].parts, cs);
        let clash = files.get(&key).copied();
        if clash.is_none() && !dirs.contains(&key) {
            files.insert(key, i);
            continue;
        }
        match (clash, on_collision) {
            (Some(prev), Collision::Overwrite) => {
                items[prev].skipped = true;
                files.insert(key, i);
            }
            (Some(_), Collision::Skip) => items[i].skipped = true,
            _ => {
                let mut parts = items[i].parts.clone();
                let last = parts.pop().unwrap_or_default();
                for n in 2.. {
                    parts.push(numbered(&last, n, rules));
                    let k = fold(&parts, cs);
                    if !files.contains_key(&k) && !dirs.contains(&k) {
                        files.insert(k, i);
                        break;
                    }
                    parts.pop();
                }
                items[i].parts = parts;
                items[i].renamed = true;
            }
        }
    }
}

/// 고른 항목만 남기고, 결과 경로에서 고른 항목의 상위 폴더를 뗀다 (FR-ARC-033).
pub fn select(entries: &[RawEntry], items: &mut [Item], picked: &[String], rules: NameRules, on_collision: Collision) {
    // 겹쳐 고른 항목(폴더와 그 안의 파일)은 가장 바깥 것 하나로 친다.
    let mut roots: Vec<Vec<&str>> = picked.iter().map(|p| p.split('/').filter(|s| !s.is_empty()).collect()).collect();
    roots.retain(|r| !r.is_empty());
    roots.sort_by_key(|r| r.len());
    for it in items.iter_mut().filter(|i| i.wanted()) {
        match roots.iter().find(|r| it.parts.len() >= r.len() && r.iter().zip(&it.parts).all(|(a, b)| a == b)) {
            Some(r) => {
                it.parts.drain(..r.len() - 1);
            }
            None => it.skipped = true,
        }
    }
    resolve(entries, items, rules, on_collision);
}

/// 최상위 이름 (부가 정보 제외). 알아서 풀기는 하나인지 둘 이상인지만 본다.
pub fn top_level(items: &[Item], rules: NameRules) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for it in items.iter().filter(|i| i.wanted()) {
        let Some(first) = it.parts.first() else { continue };
        if seen.insert(fold(std::slice::from_ref(first), rules.case_sensitive)) {
            out.push(first.clone());
            if out.len() == 2 {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const MAC: NameRules = NameRules { windows: false, case_sensitive: false, max_bytes: 255 };
    const WIN: NameRules = NameRules { windows: true, case_sensitive: false, max_bytes: 255 };

    fn utf8() -> Codec {
        Codec::from_name("utf-8").unwrap()
    }

    fn path(s: &str, r: NameRules) -> Result<String, Reason> {
        safe_path(s, Normalize::Nfc, r).map(|p| p.parts.join("/"))
    }

    fn files(names: &[&str]) -> Vec<RawEntry> {
        names.iter().map(|n| RawEntry::new(*n, if n.ends_with('/') { Kind::Dir } else { Kind::File })).collect()
    }

    #[test]
    fn fr_arc_072_traversal_is_rejected() {
        for s in [
            "../a",
            "a/../../b",
            "a/..",
            "..",
            "/etc/passwd",
            "\\\\server\\share\\x",
            "\\windows",
            "C:\\x",
            "c:x",
            "a\\..\\..\\b",
            "a/b/../c",
            "//x",
        ] {
            assert_eq!(path(s, MAC), Err(Reason::PathTraversal), "{s}");
            assert_eq!(path(s, WIN), Err(Reason::PathTraversal), "{s}");
        }
        assert_eq!(path("a/.. /b", WIN), Err(Reason::PathTraversal));
        assert_eq!(path("a\0b", MAC), Err(Reason::NameInvalid));
        assert_eq!(path("./a//b/./c", MAC).unwrap(), "a/b/c");
        assert_eq!(path("a\\b", MAC).unwrap(), "a/b");
        assert_eq!(path("..a/b..", MAC).unwrap(), "..a/b..");
        assert_eq!(path("./", MAC).unwrap(), "");
    }

    #[test]
    fn fr_arc_072_checks_run_after_decoding() {
        // Shift-JIS `表`의 둘째 바이트는 0x5c(`\`)다. 디코딩 전에 나누면 이름이 쪼개진다.
        let mut e = RawEntry::new(vec![0x95, 0x5c, b'.', b't', b'x', b't'], Kind::File);
        let sjis = Codec::from_name("shift-jis").unwrap();
        let it = plan(std::slice::from_ref(&e), sjis, Normalize::Nfc, MAC, Collision::Rename);
        assert_eq!(it[0].path(), "表.txt");
        e.name = b"\x95\x5c/../../x".to_vec();
        let it = plan(&[e], sjis, Normalize::Nfc, MAC, Collision::Rename);
        assert_eq!(it[0].rejected, Some(Reason::PathTraversal));
    }

    #[test]
    fn fr_arc_019_names_follow_the_target_filesystem() {
        for (s, want) in [
            ("CON", "_CON"),
            ("nul.txt", "_nul.txt"),
            ("com1.log", "_com1.log"),
            ("command.txt", "command.txt"),
            ("ab:c?.txt", "ab_c_.txt"),
            ("끝.. ", "끝___"),
            ("a\u{7}b", "a_b"),
        ] {
            assert_eq!(path(s, WIN).unwrap(), want, "{s}");
        }
        assert_eq!(path("CON", MAC).unwrap(), "CON");
        assert_eq!(path("줄\n바꿈", MAC).unwrap(), "줄_바꿈");
        let long = format!("{}.pdf", "가".repeat(200));
        let p = safe_path(&long, Normalize::Nfc, MAC).unwrap();
        assert!(p.renamed && p.parts[0].len() <= 255 && p.parts[0].ends_with(".pdf"));
        let deep = ["가나다라마바사아자차카타파하가나다라마바사아자차카타파하"; 12].join("/");
        let p = safe_path(&deep, Normalize::Nfc, MAC).unwrap();
        assert!(p.renamed && p.parts.join("/").len() < MAX_PATH);
        assert_eq!(path(&"a/".repeat(500), MAC), Err(Reason::NameInvalid));
    }

    #[test]
    fn fr_arc_027_normalization_forms() {
        let nfd: String = "한글.txt".nfd().collect();
        assert_eq!(safe_path(&nfd, Normalize::Nfc, MAC).unwrap().parts, ["한글.txt"]);
        assert_eq!(safe_path("한글.txt", Normalize::Nfd, MAC).unwrap().parts, std::slice::from_ref(&nfd));
        assert_eq!(safe_path(&nfd, Normalize::Keep, MAC).unwrap().parts, std::slice::from_ref(&nfd));
        // 정규화하면 같아지는 두 이름은 충돌이다.
        let e = files(&["한글.txt", &nfd]);
        let it = plan(&e, utf8(), Normalize::Nfc, MAC, Collision::Rename);
        assert_eq!(it[1].path(), "한글 2.txt");
        assert!(it[1].renamed);
    }

    #[test]
    fn fr_arc_015_collisions_inside_the_archive() {
        let e = files(&["a/", "A/x.txt", "a/X.txt", "a", "a/b"]);
        let it = plan(&e, utf8(), Normalize::Nfc, MAC, Collision::Rename);
        let paths: Vec<_> = it.iter().map(Item::path).collect();
        assert_eq!(paths, ["a", "A/x.txt", "a/X 2.txt", "a 2", "a/b"]);
        let it = plan(&e, utf8(), Normalize::Nfc, MAC, Collision::Skip);
        assert!(it[2].skipped && !it[1].skipped);
        let it = plan(&e, utf8(), Normalize::Nfc, MAC, Collision::Overwrite);
        assert!(it[1].skipped && !it[2].skipped);
        let cs = NameRules { case_sensitive: true, ..MAC };
        assert!(plan(&e[..3], utf8(), Normalize::Nfc, cs, Collision::Skip).iter().all(|i| !i.skipped));
    }

    #[test]
    fn fr_arc_010_top_level_ignores_macos_metadata() {
        let e = files(&["문서/a.txt", "문서/b.txt", "__MACOSX/문서/._a.txt", ".DS_Store"]);
        let it = plan(&e, utf8(), Normalize::Nfc, MAC, Collision::Rename);
        assert_eq!(top_level(&it, MAC), ["문서"]);
        assert!(it[2].ignored);
        let e = files(&["a.txt", "b.txt", "c.txt"]);
        let it = plan(&e, utf8(), Normalize::Nfc, MAC, Collision::Rename);
        assert_eq!(top_level(&it, MAC).len(), 2);
    }

    #[test]
    fn fr_arc_033_selection_takes_folders_whole() {
        let e = files(&["a/b/1.txt", "a/b/c/2.txt", "a/3.txt", "4.txt", "x/1.txt", "a/bc"]);
        let mut it = plan(&e, utf8(), Normalize::Nfc, MAC, Collision::Rename);
        select(&e, &mut it, &["a/b".into(), "a/b/1.txt".into(), "x/1.txt".into()], MAC, Collision::Rename);
        let got: Vec<_> = it.iter().filter(|i| i.wanted()).map(Item::path).collect();
        assert_eq!(got, ["b/1.txt", "b/c/2.txt", "1.txt"]);
    }

    #[test]
    fn fr_arc_073_link_targets() {
        let link = |p: &str| p.split('/').map(String::from).collect::<Vec<_>>();
        assert!(link_ok(&link("a/b/l"), "../c"));
        assert!(link_ok(&link("a/b/l"), "../../c/d"));
        assert!(link_ok(&link("l"), "a/b"));
        assert!(!link_ok(&link("a/b/l"), "../../../c"));
        assert!(!link_ok(&link("l"), "../c"));
        assert!(!link_ok(&link("l"), "/etc"));
        assert!(!link_ok(&link("l"), "C:\\x"));
        assert!(!link_ok(&link("l"), "..\\x"));
        // 이름 뒤의 `..`: `a`가 얕은 곳을 가리키는 링크이면 밖으로 나간다.
        assert!(!link_ok(&link("p/q/l"), "a/.."));
        assert!(!link_ok(&link("l"), ""));
    }

    proptest! {
        /// 어떤 이름이 와도 결과는 루트 아래의 평범한 구성 요소뿐이다.
        #[test]
        fn fr_arc_072_output_is_always_inside_root(s in "[a-c./\\\\: \u{0}\u{7}가-나]{0,40}", win: bool) {
            let r = if win { WIN } else { MAC };
            if let Ok(p) = safe_path(&s, Normalize::Nfc, r) {
                for c in &p.parts {
                    prop_assert!(!c.is_empty() && c != "." && c != "..");
                    prop_assert!(!c.contains(['/', '\\', '\0']));
                    prop_assert!(c.len() <= 256);
                    if win {
                        prop_assert!(!c.contains(':') && !c.ends_with(['.', ' ']));
                    }
                }
            }
        }

        /// 풀기로 한 항목의 경로는 서로 겹치지 않고, 파일이 다른 항목의 상위 폴더가 되지 않는다.
        #[test]
        fn fr_arc_015_planned_paths_are_unique(names in proptest::collection::vec("[ab]{1,2}(/[aB]{1,2}){0,2}/?", 0..12)) {
            let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
            let e = files(&refs);
            let it = plan(&e, utf8(), Normalize::Nfc, MAC, Collision::Rename);
            let mut seen = HashSet::new();
            for (e, i) in e.iter().zip(&it).filter(|(e, i)| e.kind == Kind::File && i.wanted()) {
                prop_assert!(seen.insert(fold(&i.parts, false)), "{} {:?}", i.path(), e.name);
            }
            for i in it.iter().filter(|i| i.wanted()) {
                for d in 1..i.parts.len() {
                    prop_assert!(!seen.contains(&fold(&i.parts[..d], false)));
                }
            }
        }
    }
}
