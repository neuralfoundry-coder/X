//! `.xbundle`: 설정 디렉터리의 내용과 목록 파일을 담은 zip (FR-SET-069, 070).

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};

use serde::{Deserialize, Serialize};
use toml::Table;
use x_config::{FileSet, valid_name};

use crate::{Imported, MAX_INPUT_BYTES, Parsed, bad};

const MANIFEST: &str = "manifest.json";
const FORMAT: u32 = 1;
const MAX_ENTRIES: usize = 4000;

/// 이 기기에만 해당하는 파일. 번들과 동기화에 넣지 않는다 (09 §7.1).
pub const LOCAL_FILE: &str = "local.toml";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub x_version: String,
    pub os: String,
    pub files: Vec<String>,
}

/// 고른 파일로 번들을 만든다. 같은 설정이면 바이트까지 같다.
pub fn write(set: &FileSet, x_version: &str, os: &str) -> std::io::Result<Vec<u8>> {
    let mut all: FileSet =
        set.iter().filter(|(n, _)| *n != LOCAL_FILE && valid_name(n)).map(|(n, b)| (n.clone(), b.clone())).collect();
    let files = all.keys().cloned().collect();
    let m = Manifest { format: FORMAT, x_version: x_version.into(), os: os.into(), files };
    all.insert(MANIFEST.into(), serde_json::to_vec_pretty(&m)?);
    zip(&all)
}

pub(crate) fn zip(set: &FileSet) -> std::io::Result<Vec<u8>> {
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    // 시각을 고정해야 결과가 결정적이다.
    let opt = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .last_modified_time(zip::DateTime::default());
    for (n, b) in set {
        z.start_file(n.as_str(), opt)?;
        z.write_all(b)?;
    }
    Ok(z.finish()?.into_inner())
}

/// 압축을 메모리에만 푼다. 항목 수와 풀린 크기를 제한한다.
pub(crate) fn unzip(b: &[u8]) -> Parsed<BTreeMap<String, Vec<u8>>> {
    let fail = || bad("import.error.format");
    let mut z = zip::ZipArchive::new(Cursor::new(b)).map_err(|_| fail())?;
    if z.len() > MAX_ENTRIES {
        return Err(bad("import.error.too_large"));
    }
    let (mut out, mut left) = (BTreeMap::new(), 2 * MAX_INPUT_BYTES);
    for i in 0..z.len() {
        let f = z.by_index(i).map_err(|_| fail())?;
        if !f.is_file() {
            continue;
        }
        let name = f.name().map_err(|_| fail())?.into_owned();
        let mut v = Vec::new();
        f.take(left + 1).read_to_end(&mut v).map_err(|_| fail())?;
        // 목록에 적힌 크기는 믿지 않고 실제로 풀린 양을 센다.
        left = left.checked_sub(v.len() as u64).ok_or_else(|| bad("import.error.too_large"))?;
        out.insert(name, v);
    }
    Ok(out)
}

/// 공유 파일의 최상위 키 → 설정 파일.
fn shared_file(key: &str) -> Option<&'static str> {
    Some(match key {
        "rule" => "rules.toml",
        "profile" => "profiles.toml",
        "layout" => "layouts.toml",
        "snippet" => "snippets.toml",
        "quicklink" => "quicklinks.toml",
        "preset" | "macro" => "commands.toml",
        "bindings" | "chords" | "aliases" => "keymap.toml",
        _ => return None,
    })
}

pub fn parse(b: &[u8]) -> Parsed<Imported> {
    let mut out = Imported::default();
    let table = |b: &[u8]| -> Parsed<Table> {
        let s = std::str::from_utf8(b).map_err(|_| bad("import.error.format"))?;
        toml::from_str(s).map_err(|_| bad("import.error.format"))
    };
    if !b.starts_with(b"PK") {
        for (k, v) in table(b)? {
            match shared_file(&k) {
                Some(f) => {
                    out.files.entry(f.into()).or_default().insert(k, v);
                }
                None if k == "schema" => {}
                None => out.skip(k, "import.hint.not_shared"),
            }
        }
        return if out.files.is_empty() { Err(bad("import.error.nothing")) } else { Ok(out) };
    }
    let mut files = unzip(b)?;
    let m: Manifest = files
        .remove(MANIFEST)
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| bad("import.error.format"))?;
    if m.format > FORMAT {
        return Err(bad("import.error.newer"));
    }
    (out.made_on, out.made_by) = (Some(m.os), Some(m.x_version));
    for (n, b) in files {
        if n == LOCAL_FILE || !valid_name(&n) {
            out.skip(n, "import.hint.not_shared");
        } else if let Some(s) = n.strip_prefix("scripts/") {
            match String::from_utf8(b) {
                Ok(t) => {
                    out.scripts.insert(s.into(), t);
                }
                Err(_) => out.skip(n, "import.hint.unreadable"),
            }
        } else {
            match table(&b) {
                Ok(t) => {
                    out.files.insert(n, t);
                }
                // 한 파일이 깨졌다고 나머지를 버리지 않는다.
                Err(_) => out.skip(n, "import.hint.unreadable"),
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(v: &[(&str, &str)]) -> FileSet {
        v.iter().map(|(n, b)| (n.to_string(), b.as_bytes().to_vec())).collect()
    }

    #[test]
    fn fr_set_069_round_trip_without_local() {
        let s = set(&[
            ("config.toml", "[window]\ngap = 4\n[os.linux.window]\ngap = 2\n"),
            ("local.toml", "[settings]\nautostart = false\n"),
            ("scripts/a.sh", "#!/bin/sh\n"),
        ]);
        let b = write(&s, "1.0", "macos").unwrap();
        assert_eq!(b, write(&s, "1.0", "macos").unwrap(), "같은 설정은 같은 파일이 된다");
        let i = parse(&b).unwrap();
        assert_eq!(i.files.keys().collect::<Vec<_>>(), ["config.toml"]);
        assert_eq!(
            i.files["config.toml"]["os"]["linux"]["window"]["gap"].as_integer(),
            Some(2),
            "다른 OS의 키를 지킨다"
        );
        assert_eq!((i.scripts.len(), i.made_on.as_deref()), (1, Some("macos")));
    }

    #[test]
    fn fr_set_070_hostile_bundles() {
        let m = r#"{"format":1,"x_version":"1","os":"macos","files":[]}"#;
        let evil = set(&[
            (MANIFEST, m),
            ("../../evil.toml", "a = 1"),
            ("local.toml", "a = 1"),
            ("bad.toml", "a = "),
            ("ok.toml", "a = 1"),
        ]);
        let i = parse(&zip(&evil).unwrap()).unwrap();
        assert_eq!(i.files.keys().collect::<Vec<_>>(), ["ok.toml"]);
        assert_eq!(i.skipped.len(), 3);
        assert_eq!(parse(&zip(&set(&[("a.toml", "")])).unwrap()).unwrap_err().key, "import.error.format");
        let newer = m.replace("\"format\":1", "\"format\":9");
        assert_eq!(parse(&zip(&set(&[(MANIFEST, &newer)])).unwrap()).unwrap_err().key, "import.error.newer");
        // 압축 폭탄: 작은 파일이 상한을 넘게 풀린다.
        let bomb = [("x.toml".to_string(), vec![0u8; 70 * 1024 * 1024])].into();
        assert_eq!(unzip(&zip(&bomb).unwrap()).unwrap_err().key, "import.error.too_large");
    }

    #[test]
    fn fr_set_070_partial_share_file() {
        let i = parse("schema = 1\n[[rule]]\nid = \"a\"\n[[snippet]]\nname = \"b\"\n[window]\ngap = 1\n".as_bytes())
            .unwrap();
        assert_eq!(i.files.keys().collect::<Vec<_>>(), ["rules.toml", "snippets.toml"]);
        assert_eq!(i.skipped[0].label, "window");
    }

    proptest::proptest! {
        #[test]
        fn garbage_never_panics(b in proptest::collection::vec(0u8.., 0..200)) {
            let _ = parse(&b);
            let mut p = b"PK\x03\x04".to_vec();
            p.extend(b);
            let _ = parse(&p);
        }
    }
}
