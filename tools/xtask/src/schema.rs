//! 설정 JSON Schema (09 §2.3): 코어의 기본값·범위·선택지에서 만들어 `docs/config.schema.json`에 둔다.
//! `--check`는 저장된 파일이 최신인지, 명세 §6의 예시 키와 기본값이 스키마와 같은지 본다.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde_json::Value;

const FILE: &str = "docs/config.schema.json";
/// 명세에는 있으나 아직 구현하지 않은 키. 특권 헬퍼의 충전 API가 생기면 지운다 (FR-PWR-052).
const PENDING: &[&str] = &["power.charge.lease"];

pub fn run(root: &Path, check: bool) -> Result<()> {
    let made = super::output(Command::new(super::cargo()).current_dir(root).args([
        "run",
        "-q",
        "-p",
        "x-agent-core",
        "--example",
        "config-schema",
    ]))?;
    let path = root.join(FILE);
    if !check {
        std::fs::write(&path, &made)?;
        println!("{FILE} 생성");
        return Ok(());
    }
    if std::fs::read_to_string(&path).unwrap_or_default() != made {
        bail!("{FILE}이 오래됐다. `cargo xtask schema`로 다시 만들고 커밋한다");
    }
    let schema: Value = serde_json::from_str(&made)?;
    let mut bad = Vec::new();
    let mut files: Vec<_> = std::fs::read_dir(root.join("docs/specs"))?.flatten().map(|e| e.path()).collect();
    files.sort();
    for f in files.iter().filter(|f| f.extension().is_some_and(|e| e == "md")) {
        let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // 틀은 자리 표시자뿐이다.
        if name.starts_with("00-") {
            continue;
        }
        for block in settings_blocks(&std::fs::read_to_string(f)?) {
            let t: toml::Table = toml::from_str(&block).with_context(|| format!("{name}의 §6 예시"))?;
            compare(&schema, &t, "", &mut |m| bad.push(format!("{name}: {m}")));
        }
    }
    if !bad.is_empty() {
        bail!("명세 §6과 설정 스키마가 다르다:\n  {}", bad.join("\n  "));
    }
    println!("설정 스키마: 최신이며 명세 §6과 일치");
    Ok(())
}

/// `## 6. 설정` 절의 `config.toml` 예시. 규칙·프로필 파일은 스키마가 따로라 뺀다.
fn settings_blocks(md: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut section, mut other_file) = (false, false);
    let mut block: Option<String> = None;
    for line in md.lines() {
        if let Some(b) = &mut block {
            if line.starts_with("```") {
                out.extend(block.take());
            } else {
                b.push_str(line);
                b.push('\n');
            }
        } else if line.starts_with("## ") {
            section = line.starts_with("## 6. 설정");
            other_file = false;
        } else if line.starts_with("### ") {
            other_file = section && !line.contains("config.toml");
        } else if section && !other_file && line.starts_with("```toml") {
            block = Some(String::new());
        }
    }
    out
}

fn compare(schema: &Value, t: &toml::Table, prefix: &str, report: &mut dyn FnMut(String)) {
    for (k, v) in t {
        let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        if PENDING.contains(&key.as_str()) {
            continue;
        }
        let Some(node) = schema.get("properties").and_then(|p| p.get(k)) else {
            report(format!("스키마에 없는 키 {key}"));
            continue;
        };
        let open = node.get("properties").is_none() && node.get("default").is_none();
        match v {
            _ if open => {}
            toml::Value::Table(t) => compare(node, t, &key, report),
            v => {
                let want = serde_json::to_value(v).unwrap_or_default();
                let have = node.get("default").cloned().unwrap_or_default();
                if want != have {
                    report(format!("{key}의 기본값: 명세 {want}, 코드 {have}"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn spec_blocks_and_differences() {
        let md = "## 5. 앞\n```toml\nx = 1\n```\n## 6. 설정\n```toml\n[window]\ngap = 8\nold = 1\n[window.quirk]\na = 1\n```\n### 6.2 `rules.toml`\n```toml\n[[rule]]\n```\n## 7. 뒤\n";
        let blocks = settings_blocks(md);
        assert_eq!(blocks.len(), 1);
        let schema = json!({ "properties": { "window": { "properties": {
            "gap": { "type": "integer", "default": 4 }, "quirk": { "additionalProperties": true },
        } } } });
        let mut bad = Vec::new();
        compare(&schema, &toml::from_str(&blocks[0]).unwrap(), "", &mut |m| bad.push(m));
        bad.sort();
        assert_eq!(bad, ["window.gap의 기본값: 명세 8, 코드 4", "스키마에 없는 키 window.old"]);
    }
}
