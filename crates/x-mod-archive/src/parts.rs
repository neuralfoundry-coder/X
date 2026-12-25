//! 파일 이름만으로 하는 판단: 분할 조각 찾기 (FR-ARC-007), 풀 폴더의 이름, 압축 파일로 보이는 확장자.
//! 압축 파일의 내용은 읽지 않는다 (FR-ARC-070).

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

/// 압축 파일로 보는 확장자. 끌어다 놓았을 때 풀지 압축할지, 문서 연결을 어디에 할지에만 쓴다.
pub const EXTENSIONS: [&str; 34] = [
    "zip", "7z", "tar", "gz", "tgz", "bz2", "tbz", "tbz2", "xz", "txz", "zst", "tzst", "lz4", "lzma", "tlz", "rar",
    "alz", "egg", "cab", "iso", "lzh", "lha", "arj", "cpio", "deb", "rpm", "dmg", "zipx", "cbz", "cbr", "tlz4", "z01",
    "001", "a00",
];

fn lower_ext(name: &str) -> Option<(&str, String)> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then(|| (stem, ext.to_ascii_lowercase()))
}

fn number(ext: &str, prefix: &str, digits: usize) -> Option<u32> {
    let n = ext.strip_prefix(prefix)?;
    (n.len() >= digits && n.bytes().all(|b| b.is_ascii_digit())).then(|| n.parse().ok()).flatten()
}

/// `이름.part03.rar` → (`이름`, 3)
fn rar_part(stem: &str) -> Option<(&str, u32)> {
    let (base, p) = stem.rsplit_once('.')?;
    let p = p.to_ascii_lowercase();
    Some((base, number(&p, "part", 1)?))
}

/// 번호로 된 확장자가 분할 조각인가. `backup.2024`처럼 연도나 판 번호를 붙인 이름과 구별한다:
/// 앞자리가 0이거나(`.001`), 번호를 뗀 이름이 압축 파일이어야 한다(`.7z.1000`).
fn numbered_part(stem: &str, ext: &str) -> bool {
    number(ext, "", 3).is_some()
        && (ext.starts_with('0') || lower_ext(stem).is_some_and(|(_, e)| EXTENSIONS.contains(&e.as_str())))
}

/// 이름을 비교하는 꼴. 파일 시스템마다 한글을 다른 정규화 형태로 돌려준다.
fn same(a: &str, b: &str) -> bool {
    let key = |s: &str| s.nfc().collect::<String>().to_lowercase();
    a == b || key(a) == key(b)
}

pub fn looks_like_archive(name: &str) -> bool {
    lower_ext(name).is_some_and(|(s, e)| {
        EXTENSIONS.contains(&e.as_str())
            || numbered_part(s, &e)
            || number(&e, "z", 2).is_some()
            || number(&e, "r", 2).is_some()
            || number(&e, "a", 2).is_some()
    })
}

/// 풀 폴더의 이름: 확장자와 `.partN`, 조각 번호를 뗀다 (FR-ARC-010).
pub fn folder_name(name: &str) -> String {
    let Some((stem, ext)) = lower_ext(name) else { return name.to_string() };
    if !looks_like_archive(name) {
        // 확장자와 다른 형식이다. 원본과 같은 이름의 폴더는 만들 수 없으므로 확장자만 뗀다.
        return stem.to_string();
    }
    if numbered_part(stem, &ext) {
        return folder_name(stem);
    }
    if ext == "rar"
        && let Some((base, _)) = rar_part(stem)
    {
        return base.to_string();
    }
    match lower_ext(stem) {
        Some((s, e)) if e == "tar" => s.to_string(),
        _ => stem.to_string(),
    }
}

/// 조각을 모으지 못한 이유.
#[derive(Debug)]
pub enum PartError {
    /// 빠진 조각의 이름.
    Missing(String),
    /// 폴더의 목록을 읽지 못해 조각을 찾을 수 없다.
    List(io::Error),
}

/// 어느 조각을 가리켜도 모든 조각을 순서대로 돌려준다. 비어 있는 목록은 돌려주지 않는다.
pub fn find(path: &Path) -> Result<Vec<PathBuf>, PartError> {
    let alone = || Ok(vec![path.to_path_buf()]);
    let (Some(name), Some(dir)) = (path.file_name().and_then(|n| n.to_str()), path.parent()) else { return alone() };
    let siblings = || -> io::Result<Vec<String>> {
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        let mut v = Vec::new();
        for e in std::fs::read_dir(dir)? {
            v.extend(e?.file_name().into_string().ok());
        }
        Ok(v)
    };
    match plan(name, siblings)? {
        Some(names) if !names.is_empty() => Ok(names.into_iter().map(|n| dir.join(n)).collect()),
        _ => alone(),
    }
}

/// 번호가 이어지는지 보고, 빠진 첫 번호를 돌려준다. `last`까지는 반드시 있어야 한다.
fn sequence(
    found: BTreeMap<u32, String>,
    first: u32,
    last: u32,
    name_of: impl Fn(u32) -> String,
) -> Result<Vec<String>, PartError> {
    let end = found.keys().next_back().copied().unwrap_or(first).max(last);
    if let Some(n) = (first..=end).find(|n| !found.contains_key(n)) {
        return Err(PartError::Missing(name_of(n)));
    }
    Ok(found.into_values().collect())
}

fn plan(name: &str, siblings: impl Fn() -> io::Result<Vec<String>>) -> Result<Option<Vec<String>>, PartError> {
    let Some((stem, ext)) = lower_ext(name) else { return Ok(None) };
    let list = || siblings().map_err(PartError::List);
    let collect = |all: Vec<String>, f: &dyn Fn(&str) -> Option<u32>| -> BTreeMap<u32, String> {
        let mut m = BTreeMap::new();
        for n in all {
            if let Some(i) = f(&n) {
                // 대소문자만 다른 이름이 둘이면 고른 것을 쓴다.
                if n == name {
                    m.insert(i, n);
                } else {
                    m.entry(i).or_insert(n);
                }
            }
        }
        m
    };
    // `.zip.001`, `.7z.001`. 앞자리가 0이 아니고 압축 확장자도 없으면 첫 조각이 있을 때만 분할로 본다.
    if let Some(own) = number(&ext, "", 3) {
        let sure = numbered_part(stem, &ext);
        let all: Vec<(String, u32, String)> = match list() {
            Ok(v) => v,
            Err(_) if !sure => return Ok(None),
            Err(e) => return Err(e),
        }
        .into_iter()
        .filter_map(|n| {
            let (s, e) = lower_ext(&n)?;
            let i = same(s, stem).then(|| number(&e, "", 3)).flatten()?;
            Some((n, i, e))
        })
        .collect();
        // 한 벌은 같은 폭으로 번호를 적는다. 앞자리가 0이 아니면 첫 조각을 보고 폭을 안다.
        let width = match ext.starts_with('0') {
            true => ext.len(),
            false => (3..=ext.len()).find(|w| all.iter().any(|a| a.2 == format!("{:0w$}", 1))).unwrap_or(3),
        };
        let mut found =
            collect(all.into_iter().filter(|(_, i, e)| *e == format!("{i:0width$}")).map(|a| a.0).collect(), &|n| {
                number(&lower_ext(n)?.1, "", 3)
            });
        if !sure && !found.contains_key(&1) {
            return Ok(None);
        }
        // 999번이 없는데 네 자리 번호가 있으면 연도처럼 다른 뜻으로 붙인 것이다.
        if own < 1000 && !found.contains_key(&999) {
            found.retain(|n, _| *n < 1000);
        }
        return sequence(found, 1, own, |n| format!("{stem}.{n:0width$}")).map(Some);
    }
    if ext == "rar"
        && let Some((base, own)) = rar_part(stem)
    {
        let found = collect(list()?, &|n: &str| {
            let (s, e) = lower_ext(n)?;
            let (b, i) = rar_part(s)?;
            (e == "rar" && same(b, base)).then_some(i)
        });
        let width = stem.len() - base.len() - ".part".len();
        return sequence(found, 1, own, |n| format!("{base}.part{n:0width$}.rar")).map(Some);
    }
    // 마지막(또는 첫) 조각의 확장자가 다른 형식들: (주 확장자, 번호 접두어, 첫 번호, 주 조각이 맨 앞인가)
    for (main, prefix, first, main_first) in [("zip", "z", 1, false), ("rar", "r", 0, true), ("alz", "a", 0, true)] {
        let numbered = number(&ext, prefix, 2);
        if ext != main && numbered.is_none() {
            continue;
        }
        let all = match list() {
            Ok(v) => v,
            // 주 확장자는 대부분 나누지 않은 파일이다. 목록 없이도 열 수 있고, 나뉜 것이면 워커가 알아차린다.
            Err(_) if ext == main => return Ok(None),
            Err(e) => return Err(e),
        };
        let own = all
            .iter()
            .find(|n| *n == name && ext == main)
            .or_else(|| all.iter().find(|n| lower_ext(n).is_some_and(|(s, e)| e == main && same(s, stem))));
        let own = own.cloned();
        let found = collect(all, &|n: &str| {
            let (s, e) = lower_ext(n)?;
            same(s, stem).then(|| number(&e, prefix, 2)).flatten()
        });
        if found.is_empty() && numbered.is_none() {
            return Ok(None);
        }
        let mut parts = sequence(found, first, numbered.unwrap_or(first), |n| format!("{stem}.{prefix}{n:02}"))?;
        let Some(own) = own else { return Err(PartError::Missing(format!("{stem}.{main}"))) };
        parts.insert(if main_first { 0 } else { parts.len() }, own);
        return Ok(Some(parts));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(open: &str, dir: &[&str]) -> Result<Vec<String>, String> {
        match plan(open, || Ok(dir.iter().map(|s| s.to_string()).collect())) {
            Ok(o) => Ok(o.unwrap_or_else(|| vec![open.into()])),
            Err(PartError::Missing(n)) => Err(n),
            Err(PartError::List(e)) => panic!("{e}"),
        }
    }

    #[test]
    fn fr_arc_007_any_part_finds_the_whole_set() {
        let zip = ["a.z01", "a.z02", "a.zip", "b.z01", "a.txt"];
        for open in ["a.zip", "a.z01", "a.z02"] {
            assert_eq!(names(open, &zip).unwrap(), ["a.z01", "a.z02", "a.zip"]);
        }
        let raw = ["자료.7z.002", "자료.7z.001", "자료.7z.003", "자료.7z"];
        assert_eq!(names("자료.7z.003", &raw).unwrap(), ["자료.7z.001", "자료.7z.002", "자료.7z.003"]);
        assert_eq!(names("자료.7z", &raw).unwrap(), ["자료.7z"]);
        let rar = ["m.part2.rar", "m.part1.rar", "m.part10.rar", "n.part1.rar"];
        assert_eq!(names("m.part2.rar", &rar), Err("m.part3.rar".into()));
        assert_eq!(names("m.part02.rar", &["m.part01.rar", "m.part02.rar"]).unwrap().len(), 2);
        assert_eq!(names("o.r01", &["o.rar", "o.r00", "o.r01"]).unwrap(), ["o.rar", "o.r00", "o.r01"]);
        assert_eq!(names("k.a00", &["K.alz", "k.a00", "k.a01"]).unwrap(), ["K.alz", "k.a00", "k.a01"]);
        assert_eq!(names("one.zip", &["one.zip"]).unwrap(), ["one.zip"]);
    }

    #[test]
    fn fr_arc_007_numbers_that_are_not_parts() {
        assert_eq!(names("backup.2024", &["backup.2024", "backup.2023"]).unwrap(), ["backup.2024"]);
        assert_eq!(names("a.100", &["a.100"]).unwrap(), ["a.100"]);
        assert!(
            !looks_like_archive("backup.2024") && looks_like_archive("a.zip.001") && looks_like_archive("a.7z.1000")
        );
        // 옆에 연도가 붙은 파일이 있어도 조각은 조각끼리만 센다.
        let near = ["b.001", "b.002", "b.2024"];
        assert_eq!(names("b.001", &near).unwrap(), ["b.001", "b.002"]);
    }

    #[test]
    fn fr_arc_007_missing_part_is_named() {
        assert_eq!(names("a.zip", &["a.zip", "a.z02"]), Err("a.z01".into()));
        assert_eq!(names("a.z01", &["a.z01", "a.z02"]), Err("a.zip".into()));
        assert_eq!(names("a.zip.003", &["a.zip.001", "a.zip.003"]), Err("a.zip.002".into()));
        assert_eq!(names("a.7z.0002", &["a.7z.0002"]), Err("a.7z.0001".into()));
        assert_eq!(names("m.part03.rar", &["m.part03.rar"]), Err("m.part01.rar".into()));
    }

    #[test]
    fn fr_arc_010_folder_names() {
        for (name, want) in [
            ("자료.zip", "자료"),
            ("data.tar.gz", "data"),
            ("a.tgz", "a"),
            ("b.7z.001", "b"),
            ("c.part12.RAR", "c"),
            ("v1.2.zip", "v1.2"),
            ("noext", "noext"),
            ("backup.2024", "backup"),
            ("책.epub", "책"),
        ] {
            assert_eq!(folder_name(name), want, "{name}");
        }
        assert!(looks_like_archive("a.Z02") && looks_like_archive("x.TAR.XZ") && !looks_like_archive("a.docx"));
    }
}
