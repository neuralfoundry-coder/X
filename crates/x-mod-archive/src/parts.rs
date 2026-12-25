//! 파일 이름만으로 하는 판단: 분할 조각 찾기 (FR-ARC-007), 풀 폴더의 이름, 압축 파일로 보이는 확장자.
//! 압축 파일의 내용은 읽지 않는다 (FR-ARC-070).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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

pub fn looks_like_archive(name: &str) -> bool {
    lower_ext(name).is_some_and(|(_, e)| {
        EXTENSIONS.contains(&e.as_str())
            || number(&e, "", 3).is_some()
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
    if number(&ext, "", 3).is_some() {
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

/// 어느 조각을 가리켜도 모든 조각을 순서대로 돌려준다. 빠진 조각이 있으면 그 이름이 오류다.
pub fn find(path: &Path) -> Result<Vec<PathBuf>, String> {
    let alone = || Ok(vec![path.to_path_buf()]);
    let (Some(name), Some(dir)) = (path.file_name().and_then(|n| n.to_str()), path.parent()) else { return alone() };
    let siblings = || -> Vec<String> {
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect()
    };
    Ok(match plan(name, siblings)? {
        Some(names) => names.into_iter().map(|n| dir.join(n)).collect(),
        None => vec![path.to_path_buf()],
    })
}

/// 번호가 이어지는지 보고, 빠진 첫 번호를 돌려준다.
fn sequence(found: BTreeMap<u32, String>, first: u32, name_of: impl Fn(u32) -> String) -> Result<Vec<String>, String> {
    if let Some((want, _)) = (first..).zip(found.keys()).find(|(want, n)| want != *n) {
        return Err(name_of(want));
    }
    Ok(found.into_values().collect())
}

fn plan(name: &str, siblings: impl Fn() -> Vec<String>) -> Result<Option<Vec<String>>, String> {
    let Some((stem, ext)) = lower_ext(name) else { return Ok(None) };
    let collect = |f: &dyn Fn(&str) -> Option<u32>| -> BTreeMap<u32, String> {
        siblings().into_iter().filter_map(|n| Some((f(&n)?, n))).collect()
    };
    // 확장자만 다른 조각: `stem.<접두어>NN`
    let by_ext = |prefix: &'static str, digits: usize| {
        collect(&|n: &str| {
            let (s, e) = lower_ext(n)?;
            (s.to_lowercase() == stem.to_lowercase()).then(|| number(&e, prefix, digits)).flatten()
        })
    };
    // `.zip.001`, `.7z.001`
    if number(&ext, "", 3).is_some() {
        let width = ext.len();
        return sequence(by_ext("", 3), 1, |n| format!("{stem}.{n:0width$}")).map(Some);
    }
    if ext == "rar"
        && let Some((base, _)) = rar_part(stem)
    {
        let found = collect(&|n: &str| {
            let (s, e) = lower_ext(n)?;
            let (b, i) = rar_part(s)?;
            (e == "rar" && b.to_lowercase() == base.to_lowercase()).then_some(i)
        });
        let width = stem.len() - base.len() - ".part".len();
        return sequence(found, 1, |n| format!("{base}.part{n:0width$}.rar")).map(Some);
    }
    // 마지막(또는 첫) 조각의 확장자가 다른 형식들: (주 확장자, 번호 접두어, 첫 번호, 주 조각이 맨 앞인가)
    for (main, prefix, first, main_first) in [("zip", "z", 1, false), ("rar", "r", 0, true), ("alz", "a", 0, true)] {
        let numbered = number(&ext, prefix, 2).is_some();
        if ext != main && !numbered {
            continue;
        }
        let found = by_ext(prefix, 2);
        if found.is_empty() {
            return Ok(None);
        }
        let own = siblings()
            .into_iter()
            .find(|n| lower_ext(n).is_some_and(|(s, e)| e == main && s.to_lowercase() == stem.to_lowercase()));
        let Some(own) = own else { return Err(format!("{stem}.{main}")) };
        let mut all = sequence(found, first, |n| format!("{stem}.{prefix}{n:02}"))?;
        all.insert(if main_first { 0 } else { all.len() }, own);
        return Ok(Some(all));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(open: &str, dir: &[&str]) -> Result<Vec<String>, String> {
        plan(open, || dir.iter().map(|s| s.to_string()).collect()).map(|o| o.unwrap_or_else(|| vec![open.into()]))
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
