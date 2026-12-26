//! `locales/<lang>/*.toml`을 하나로 묶어 내장한다. 모듈별 파일로 나눠 병합 충돌을 줄인다.
use std::fs;
use std::path::Path;

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    let out = std::env::var("OUT_DIR").unwrap();
    for lang in ["ko", "en", "ja", "zh-Hans", "zh-Hant", "de", "fr", "es"] {
        let dir = root.join(lang);
        println!("cargo:rerun-if-changed={}", dir.display());
        let mut files: Vec<_> =
            fs::read_dir(&dir).map(|d| d.filter_map(|e| e.ok()).map(|e| e.path()).collect()).unwrap_or_default();
        files.retain(|p| p.extension().is_some_and(|e| e == "toml"));
        files.sort();
        let mut body = String::new();
        for f in files {
            println!("cargo:rerun-if-changed={}", f.display());
            body.push_str("\n#@@FILE@@\n");
            body.push_str(&fs::read_to_string(&f).unwrap());
            body.push('\n');
        }
        fs::write(Path::new(&out).join(format!("{lang}.toml")), body).unwrap();
    }
}
