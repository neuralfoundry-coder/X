//! 오픈소스 고지와 의존성 라이선스 검사 (14 §4.3).
//!
//! 정책 검사는 모든 OS의 의존성을 보고, 고지 파일은 배포하는 실행 파일에 실제로 들어가는 크레이트만 담는다.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde_json::Value;

/// 이 OS의 배포물에 들어가는 크레이트. `x-ffi`는 셸에, `x-ffi-preview`는 Quick Look 확장에 링크한다.
fn shipped(platform: &str) -> &'static [&'static str] {
    if platform.contains("apple") {
        &["x-ffi", "x-ffi-preview", "xctl", "x-worker", "x-exthost-bin"]
    } else if platform.contains("windows") {
        &["x-ffi", "xctl", "x-worker", "x-exthost-bin"]
    } else {
        &["x-shell-linux", "x-inputd", "xctl", "x-worker", "x-exthost-bin"]
    }
}

/// 정책이 허용하는 라이선스. 고칠 때는 14 §4.3의 표도 고친다.
const ALLOWED: [&str; 16] = [
    "0BSD",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "bzip2-1.0.6",
    "CC0-1.0",
    "CDLA-Permissive-2.0",
    "IJG",
    "ISC",
    "MIT",
    "MIT-0",
    "MPL-2.0",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
];

/// SPDX 식이 허용 목록만으로 만족되는가. `/`는 옛 표기의 OR다.
fn allowed(expr: &str) -> bool {
    let spaced = expr.replace('/', " OR ").replace('(', " ( ").replace(')', " ) ");
    let tokens: Vec<&str> = spaced.split_whitespace().collect();
    let mut at = 0;
    let ok = any(&tokens, &mut at);
    ok && at == tokens.len()
}

fn any(t: &[&str], at: &mut usize) -> bool {
    let mut ok = all(t, at);
    while t.get(*at) == Some(&"OR") {
        *at += 1;
        ok |= all(t, at);
    }
    ok
}

fn all(t: &[&str], at: &mut usize) -> bool {
    let mut ok = one(t, at);
    while t.get(*at) == Some(&"AND") {
        *at += 1;
        ok &= one(t, at);
    }
    ok
}

fn one(t: &[&str], at: &mut usize) -> bool {
    let Some(&id) = t.get(*at) else { return false };
    *at += 1;
    if id == "(" {
        let ok = any(t, at);
        let closed = t.get(*at) == Some(&")");
        *at += 1;
        return ok && closed;
    }
    // 예외 조항은 조건을 늘리지 않고 덜어 낸다.
    if t.get(*at) == Some(&"WITH") {
        *at += 2;
    }
    ALLOWED.contains(&id)
}

struct Package<'a> {
    name: &'a str,
    version: &'a str,
    license: &'a str,
    url: &'a str,
    authors: Vec<&'a str>,
    dir: &'a Path,
}

fn metadata(cargo: &str, root: &Path, platform: Option<&str>) -> Result<Value> {
    let mut c = Command::new(cargo);
    c.current_dir(root).args(["metadata", "--format-version", "1", "--locked"]);
    if let Some(p) = platform {
        c.args(["--filter-platform", p]);
    }
    let o = c.output()?;
    if !o.status.success() {
        bail!("cargo metadata 실패\n{}", String::from_utf8_lossy(&o.stderr));
    }
    Ok(serde_json::from_slice(&o.stdout)?)
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or_default()
}

/// 외부 크레이트마다 라이선스를 정책과 대조한다.
pub fn check(cargo: &str, root: &Path) -> Result<()> {
    let m = metadata(cargo, root, None)?;
    let bad: Vec<String> = list(&m, "packages")
        .iter()
        .filter(|p| p["source"].is_string() && !allowed(text(p, "license")))
        .map(|p| format!("{} {}: {:?}", text(p, "name"), text(p, "version"), text(p, "license")))
        .collect();
    if !bad.is_empty() {
        bail!("허용하지 않은 라이선스 (14 §4.3):\n{}", bad.join("\n"));
    }
    println!("의존성 라이선스: 통과");
    Ok(())
}

/// 고지문. 두 번째 값은 크레이트 안에 라이선스 전문이 없는 것들이다.
pub fn notices(cargo: &str, root: &Path, platform: &str) -> Result<(String, Vec<String>)> {
    let m = metadata(cargo, root, Some(platform))?;
    let by_id: BTreeMap<&str, &Value> = list(&m, "packages").iter().map(|p| (text(p, "id"), p)).collect();
    let nodes: BTreeMap<&str, &Value> = list(&m["resolve"], "nodes").iter().map(|n| (text(n, "id"), n)).collect();
    let shipped = shipped(platform);
    let mut todo: Vec<&str> =
        by_id.iter().filter(|(_, p)| shipped.contains(&text(p, "name"))).map(|(id, _)| *id).collect();
    if todo.len() != shipped.len() {
        bail!("배포 크레이트를 모두 찾지 못함: {todo:?}");
    }
    let mut seen = BTreeSet::new();
    while let Some(id) = todo.pop() {
        let proc_macro = |id: &str| {
            by_id.get(id).is_some_and(|p| {
                list(p, "targets").iter().any(|t| list(t, "kind").iter().any(|k| k.as_str() == Some("proc-macro")))
            })
        };
        // 빌드할 때만 도는 것은 배포물에 들어가지 않는다.
        if proc_macro(id) || !seen.insert(id) {
            continue;
        }
        for d in nodes.get(id).map(|n| list(n, "deps")).unwrap_or_default() {
            if list(d, "dep_kinds").iter().any(|k| k["kind"].is_null()) {
                todo.push(text(d, "pkg"));
            }
        }
    }
    let mut packages = Vec::new();
    for id in seen {
        let p = by_id[id];
        if p["source"].is_string() {
            packages.push(Package {
                name: text(p, "name"),
                version: text(p, "version"),
                license: text(p, "license"),
                url: text(p, "repository"),
                authors: list(p, "authors").iter().filter_map(Value::as_str).collect(),
                dir: Path::new(text(p, "manifest_path")).parent().context("manifest_path")?,
            });
        }
    }
    packages.sort_by_key(|p| (p.name, p.version));
    render(&packages)
}

/// 전문을 싣지 않은 MIT 크레이트에 쓰는 표준 문구.
const MIT: &str = include_str!("mit.txt");

/// 크레이트와 그 안에 든 C 소스의 라이선스 파일.
fn legal_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in std::fs::read_dir(dir)? {
        let path = e?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_uppercase();
        if path.is_dir() {
            if depth > 0 && !name.starts_with('.') && !["TESTS", "EXAMPLES", "BENCHES"].contains(&name.as_str()) {
                legal_files(&path, depth - 1, out)?;
            }
            continue;
        }
        let code = [".RS", ".C", ".H", ".PY", ".GO", ".PL"].iter().any(|x| name.ends_with(x));
        let legal = ["LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "UNLICENSE"];
        if !code && legal.iter().any(|l| name.starts_with(l)) {
            out.push(path);
        }
    }
    Ok(())
}

/// 같은 전문은 한 번만 싣고 해당 크레이트를 모아 적는다.
fn render(packages: &[Package<'_>]) -> Result<(String, Vec<String>)> {
    let mut out = String::from("X THIRD-PARTY NOTICES\n\nX includes the following open source software.\n\n");
    let mut texts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut without = Vec::new();
    for p in packages {
        let id = format!("{} {}", p.name, p.version);
        writeln!(out, "- {id} ({}) {}", p.license, p.url)?;
        let mut files = Vec::new();
        legal_files(p.dir, 3, &mut files)?;
        files.sort();
        for path in &files {
            let body = String::from_utf8_lossy(&std::fs::read(path)?).replace("\r\n", "\n");
            texts.entry(body.trim().to_string()).or_default().push(id.clone());
        }
        if files.is_empty() {
            without.push(id.clone());
            let who = if p.authors.is_empty() { p.url.to_string() } else { p.authors.join(", ") };
            let body = if p.license.contains("MIT") {
                format!("Copyright (c) {who}\n\n{MIT}")
            } else {
                format!("Copyright (c) {who}\nLicensed under {}. Its full text is in this document.", p.license)
            };
            texts.entry(body).or_default().push(id);
        }
    }
    // 전문을 따로 싣지 않은 크레이트가 가리키는 글이 이 문서 안에 정말 있어야 한다.
    for title in ["Mozilla Public License Version 2.0", "Apache License"] {
        if !texts.keys().any(|t| t.trim_start().starts_with(title) && t.len() > 5_000) {
            bail!("고지에 {title} 전문이 없음");
        }
    }
    let mut groups: Vec<_> = texts.into_iter().collect();
    groups.sort_by(|a, b| a.1.cmp(&b.1));
    for (body, mut who) in groups {
        who.dedup();
        write!(out, "\n{}\n{}\n\n{body}\n", "=".repeat(78), who.join("\n"))?;
    }
    Ok((out, without))
}

#[cfg(test)]
mod tests {
    use super::allowed;

    #[test]
    fn license_expressions_follow_the_policy() {
        for ok in [
            "MIT",
            "MIT/Apache-2.0",
            "MIT OR GPL-3.0",
            "(MIT OR Apache-2.0) AND Unicode-3.0",
            "Apache-2.0 WITH LLVM-exception OR MIT",
            "MIT OR Apache-2.0 OR LGPL-2.1-or-later",
        ] {
            assert!(allowed(ok), "{ok}");
        }
        for bad in [
            "",
            "GPL-3.0",
            "MIT AND GPL-3.0",
            "LGPL-2.1",
            "(MIT",
            "MIT Apache-2.0",
            "CC-BY-NC-4.0",
            "(MIT OR ISC) AND AGPL-3.0",
        ] {
            assert!(!allowed(bad), "{bad}");
        }
    }
}
