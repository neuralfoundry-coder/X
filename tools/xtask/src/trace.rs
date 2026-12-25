//! 요구사항 추적 (15 §11): 추적표를 명세 표, 테스트 코드와 대조한다. macOS와 Linux의 표가 따로 있다.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

const STATUSES: [&str; 6] = ["missing", "partial", "implemented", "tested", "external", "n/a"];

/// 표의 첫 칸이 `FR-XXX-000`이면 그 ID.
fn table_id(line: &str) -> Option<&str> {
    let id = line.strip_prefix("| ")?.split(" |").next()?;
    let mut parts = id.splitn(3, '-');
    let ok = parts.next() == Some("FR")
        && parts.next().is_some_and(|m| m.len() == 3 && m.chars().all(|c| c.is_ascii_uppercase()))
        && parts.next().is_some_and(|n| n.len() == 3 && n.chars().all(|c| c.is_ascii_digit()));
    ok.then_some(id)
}

/// 명세의 요구사항 ID → 파일 이름.
fn spec_ids(root: &Path) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for e in fs::read_dir(root.join("docs/specs"))? {
        let p = e?.path();
        let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
        if !name.ends_with(".md") || name.starts_with("00-") {
            continue;
        }
        for id in fs::read_to_string(&p)?.lines().filter_map(table_id) {
            out.insert(id.to_string(), name.clone());
        }
    }
    Ok(out)
}

fn collect_tests(dir: &Path, out: &mut BTreeSet<String>) -> Result<()> {
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n != "target") {
                collect_tests(&p, out)?;
            }
        } else if p.extension().is_some_and(|e| e == "rs") {
            tests_in(&fs::read_to_string(&p)?, out);
        }
    }
    Ok(())
}

/// `#[test]`나 `#[tokio::test]`가 붙은 함수 이름. 시험 틀 없이 도는 시험은 주석 `// #[test]`로 표시한다.
fn tests_in(src: &str, out: &mut BTreeSet<String>) {
    let mut marked = false;
    for l in src.lines().map(str::trim) {
        if l.starts_with("#[test") || l.starts_with("// #[test]") || l.starts_with("#[tokio::test") {
            marked = true;
        } else if let Some(rest) = l.strip_prefix("async fn ").or_else(|| l.strip_prefix("fn ")) {
            if marked {
                out.insert(rest.split(['(', '<']).next().unwrap_or("").to_string());
            }
            marked = false;
        }
    }
}

fn check(table: &toml::Table, spec: &BTreeMap<String, String>, tests: &BTreeSet<String>) -> Vec<String> {
    let mut errors = Vec::new();
    for (id, file) in spec {
        if !table.contains_key(id) {
            errors.push(format!("{id}: 추적표에 없다 ({file})"));
        }
    }
    for (id, v) in table {
        if !spec.contains_key(id) {
            errors.push(format!("{id}: 명세에 없다"));
        }
        let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("");
        if !STATUSES.contains(&status) {
            errors.push(format!("{id}: 알 수 없는 상태 {status:?}"));
        }
        let linked: Vec<&str> = v
            .get("tests")
            .and_then(|t| t.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        for t in &linked {
            if !tests.contains(*t) {
                errors.push(format!("{id}: 테스트 {t}가 없다"));
            }
        }
        if status == "tested" && linked.is_empty() {
            errors.push(format!("{id}: tested인데 연결된 테스트가 없다"));
        }
        if status == "external" && v.get("note").is_none() {
            errors.push(format!("{id}: 외부 대기인데 사유(note)가 없다"));
        }
    }
    errors
}

/// OS별 추적표.
const TABLES: [(&str, &str); 3] = [
    ("macOS", "docs/traceability.toml"),
    ("Linux", "docs/traceability-linux.toml"),
    ("Windows", "docs/traceability-windows.toml"),
];

pub fn run(root: &Path, strict: bool) -> Result<()> {
    let spec = spec_ids(root)?;
    let mut tests = BTreeSet::new();
    for d in ["crates", "bins", "apps", "tools"] {
        collect_tests(&root.join(d), &mut tests)?;
    }
    let mut failed = 0;
    for (os, file) in TABLES {
        let table: toml::Table = fs::read_to_string(root.join(file)).context(file)?.parse().context(file)?;
        let mut rows: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        for (id, v) in &table {
            let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("?").to_string();
            for key in [id.get(3..6).unwrap_or("?"), "합계"] {
                *rows.entry(key.to_string()).or_default().entry(status.clone()).or_default() += 1;
            }
        }
        println!("{os:<5} {}", STATUSES.map(|s| format!("{s:>12}")).join(""));
        for (m, c) in &rows {
            println!("{m:<5} {}", STATUSES.map(|s| format!("{:>12}", c.get(s).copied().unwrap_or(0))).join(""));
        }
        let errors = check(&table, &spec, &tests);
        for e in &errors {
            eprintln!("✗ {file}: {e}");
        }
        eprintln!("{os} 추적표: 요구사항 {}개, 오류 {}건", spec.len(), errors.len());
        failed += errors.len();
    }
    if strict && failed > 0 {
        bail!("추적표 오류 {failed}건");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_ids_and_tests() {
        assert_eq!(table_id("| FR-WIN-001 | 내용 |"), Some("FR-WIN-001"));
        assert_eq!(table_id("- FR-WIN-001: 설명"), None);
        assert_eq!(table_id("| FR-WIN-1 | 내용 |"), None);
        let mut t = BTreeSet::new();
        tests_in("#[test]\nfn a() {}\nfn helper() {}\n#[tokio::test(start_paused = true)]\nasync fn b() {}", &mut t);
        assert_eq!(t.into_iter().collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn rejects_untested_claims() {
        let spec = BTreeMap::from([("FR-WIN-001".to_string(), "02".to_string()), ("FR-WIN-002".into(), "02".into())]);
        let table =
            "[\"FR-WIN-001\"]\nstatus = \"tested\"\ntests = [\"gone\"]\n[\"FR-XXX-001\"]\nstatus = \"external\"";
        let errors = check(&table.parse().unwrap(), &spec, &BTreeSet::new());
        assert_eq!(errors.len(), 4, "{errors:?}");
    }
}
