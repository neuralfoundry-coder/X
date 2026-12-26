//! 스크립트 커맨드 (FR-CMD-050–052). 파일 머리 주석에서 정의를 읽고, 사용자 권한의 하위 프로세스로 실행한다.
//!
//! ```sh
//! #!/bin/bash
//! # x: title = 저장소 상태
//! # x: description = 작업 트리를 요약한다
//! # x: arg dir path required
//! # x: arg mode enum(short|long) = short
//! # x: output = palette
//! ```
//!
//! 인자는 선언한 순서대로 위치 인자로, 같은 값을 `X_ARG_<이름>` 환경 변수로도 넘긴다. 셸을 거치지 않으므로
//! 인자 값이 명령으로 해석되지 않는다.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};
use x_core::*;
use x_i18n::LocalizedText;

/// 머리 주석을 찾는 줄 수.
const HEADER_LINES: usize = 40;
/// 이보다 큰 파일은 스크립트로 보지 않는다.
pub const MAX_SCRIPT_BYTES: u64 = 1024 * 1024;
/// 출력은 여기까지만 받는다.
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024;

/// 출력 방식 (FR-CMD-051).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptOutput {
    None,
    #[default]
    Hud,
    Palette,
    Clipboard,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Script {
    pub path: PathBuf,
    pub spec: CommandSpec,
    pub output: ScriptOutput,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScriptIssue {
    pub file: String,
    pub reason: LocalizedText,
}

/// 파일 이름을 커맨드 ID의 마디로: 확장자를 떼고 소문자, 나머지는 하이픈.
fn slug(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?.to_lowercase();
    let mut out = String::new();
    for c in stem.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_string();
    (!out.is_empty()).then_some(out)
}

fn arg_kind(s: &str) -> Option<ArgKind> {
    if let Some(v) = s.strip_prefix("enum(").and_then(|r| r.strip_suffix(')')) {
        let values: Vec<String> = v.split('|').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
        return (!values.is_empty()).then_some(ArgKind::Enum { values });
    }
    Some(match s {
        "bool" => ArgKind::Bool,
        "int" => ArgKind::Int { min: None, max: None },
        "float" => ArgKind::Float { min: None, max: None },
        "string" => ArgKind::String,
        "duration" => ArgKind::Duration,
        "time" => ArgKind::Time,
        "percent" => ArgKind::Percent,
        "path" => ArgKind::Path,
        _ => return None,
    })
}

/// `이름 타입 [required] [sensitive] [= 기본값]`
fn parse_arg(s: &str) -> Option<ArgSpec> {
    let (head, default) = match s.split_once('=') {
        Some((h, d)) => (h, Some(d.trim())),
        None => (s, None),
    };
    let mut words = head.split_whitespace();
    let name = words.next()?;
    if !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return None;
    }
    let kind = arg_kind(words.next().unwrap_or("string"))?;
    let mut a = ArgSpec::new(name, kind);
    // 사전에 없는 이름이므로 그대로 보인다.
    a.label = LocalizedText::new(name);
    for w in words {
        match w {
            "required" => a.required = true,
            "sensitive" => a.sensitive = true,
            _ => return None,
        }
    }
    if let Some(d) = default {
        a.default = Some(x_core::args::from_json(&a.kind, &serde_json::Value::String(d.to_string()))?);
    }
    Some(a)
}

/// 머리 주석을 해석한다. `x:` 선언이 하나도 없어도 파일 이름을 제목으로 쓴다.
pub fn parse_script(path: &Path, content: &str) -> Result<Script, LocalizedText> {
    let bad = |line: usize| LocalizedText::new("command.script.bad_header").arg("line", line);
    let name = slug(path).ok_or_else(|| LocalizedText::new("command.script.bad_name"))?;
    let mut spec = CommandSpec::new(&format!("user.script.{name}"), "icon.command");
    spec.title = LocalizedText::new(path.file_stem().unwrap_or_default().to_string_lossy());
    spec.description = LocalizedText::new("command.script.desc");
    spec.concurrency = Concurrency::Ignore;
    let mut output = ScriptOutput::default();
    for (i, line) in content.lines().take(HEADER_LINES).enumerate() {
        let body = line.trim_start().trim_start_matches(['#', '/', '-', ';']).trim();
        let is_comment = line.trim_start().starts_with(['#', '/', '-', ';']);
        let Some(decl) = body.strip_prefix("x:").filter(|_| is_comment) else { continue };
        let decl = decl.trim();
        if let Some(a) = decl.strip_prefix("arg ") {
            let a = parse_arg(a).ok_or_else(|| bad(i + 1))?;
            if spec.args.iter().any(|x| x.name == a.name) {
                return Err(bad(i + 1));
            }
            spec.args.push(a);
            continue;
        }
        let (k, v) = decl.split_once('=').ok_or_else(|| bad(i + 1))?;
        let v = v.trim();
        match k.trim() {
            "title" => spec.title = LocalizedText::new(v),
            "description" => spec.description = LocalizedText::new(v),
            "keywords" => spec.keywords = v.split(',').map(|k| k.trim().to_string()).collect(),
            "confirm" if v == "true" => spec.risk = Risk::Confirm,
            "output" => output = serde_json::from_value(serde_json::Value::String(v.into())).map_err(|_| bad(i + 1))?,
            _ => return Err(bad(i + 1)),
        }
    }
    Ok(Script { path: path.to_path_buf(), spec, output })
}

fn executable(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        true
    }
}

/// 디렉터리의 실행 파일을 모은다. 하위 디렉터리와 숨김 파일은 보지 않는다.
pub fn scan(dirs: &[PathBuf]) -> (Vec<Script>, Vec<ScriptIssue>) {
    let (mut scripts, mut issues): (Vec<Script>, Vec<ScriptIssue>) = (Vec::new(), Vec::new());
    for d in dirs {
        let mut files: Vec<PathBuf> = std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect();
        files.sort();
        for p in files {
            let file = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let Ok(meta) = std::fs::metadata(&p) else { continue };
            if file.starts_with('.') || !meta.is_file() || !executable(&meta) {
                continue;
            }
            let mut issue = |key: LocalizedText| issues.push(ScriptIssue { file: file.clone(), reason: key });
            // 선언이 없는 실행 파일(컴파일된 것 포함)은 머리 주석을 읽을 수 없으므로 뺀다.
            let content = (meta.len() <= MAX_SCRIPT_BYTES).then(|| std::fs::read_to_string(&p).ok()).flatten();
            let Some(content) = content.filter(|c| c.starts_with("#!")) else {
                issue(LocalizedText::new("command.script.not_text"));
                continue;
            };
            match parse_script(&p, &content) {
                Ok(s) if scripts.iter().any(|x| x.spec.id == s.spec.id) => {
                    issue(LocalizedText::new("command.script.duplicate"))
                }
                Ok(s) => scripts.push(s),
                Err(r) => issue(r),
            }
        }
    }
    (scripts, issues)
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScriptRun {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

async fn read_limited(r: Option<impl AsyncRead + Unpin>) -> (String, bool) {
    let mut out = Vec::new();
    let Some(mut r) = r else { return Default::default() };
    let mut buf = [0u8; 8192];
    let mut truncated = false;
    // 한도를 넘어도 끝까지 읽어 버린다. 멈추면 스크립트가 파이프에서 막힌다.
    while let Ok(n) = r.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let room = MAX_OUTPUT_BYTES - out.len();
        truncated |= n > room;
        out.extend_from_slice(&buf[..n.min(room)]);
    }
    (String::from_utf8_lossy(&out).into_owned(), truncated)
}

fn arg_text(v: &ArgValue) -> String {
    match v {
        ArgValue::Str(s) => s.clone(),
        v => v.to_json().to_string(),
    }
}

/// 실행한다. `body`는 사용자가 신뢰한 그 내용이다. 파일을 다시 읽어 실행하면 확인과 실행 사이에 바뀔 수 있으므로
/// `run_dir`에 자기만 읽는 사본을 만들어 실행한다.
pub async fn run_script(
    s: &Script,
    body: &[u8],
    args: &ArgValues,
    run_dir: &Path,
    timeout: Duration,
    progress: &Progress,
) -> Result<ScriptRun, CommandError> {
    let fail = |k: &str| CommandError::failed(k);
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // 이름이 보이는 스크립트($0)를 위해 원래 이름을 남긴다.
    let dir = run_dir.join(format!("run-{}-{n}", std::process::id()));
    let copy = dir.join(s.path.file_name().unwrap_or_default());
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(&dir)?;
        std::fs::write(&copy, body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
            std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    };
    write().map_err(|_| fail("command.script.failed_start"))?;

    let mut c = tokio::process::Command::new(&copy);
    c.current_dir(s.path.parent().unwrap_or(Path::new("/")));
    c.env("X_SCRIPT_PATH", &s.path);
    for a in &s.spec.args {
        let v = args.get(&a.name).map(arg_text).unwrap_or_default();
        c.env(format!("X_ARG_{}", a.name.to_uppercase()), &v);
        // 비밀 값은 프로세스 목록에 보이는 명령줄에 싣지 않는다.
        c.arg(if a.sensitive { "" } else { &v });
    }
    #[cfg(unix)]
    c.process_group(0);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    // 사본을 쓰는 사이에 다른 스레드가 프로세스를 띄우면, 그 프로세스가 exec하기 전까지 사본이 쓰기로
    // 열려 있어 Linux가 실행을 거부한다(ETXTBSY). 곧 풀리므로 잠깐 다시 해 본다.
    let mut tries = 0;
    let mut child = loop {
        match c.spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 20 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            r => break r.map_err(|_| fail("command.script.failed_start"))?,
        }
    };
    let (out, err) = (child.stdout.take(), child.stderr.take());
    let pid = child.id();
    let work = async {
        let ((stdout, t1), (stderr, t2)) = tokio::join!(read_limited(out), read_limited(err));
        let code = child.wait().await.ok().and_then(|s| s.code());
        ScriptRun { code, stdout, stderr, truncated: t1 || t2 }
    };
    let r = tokio::select! {
        r = work => return Ok(r),
        _ = tokio::time::sleep(timeout) => fail("command.script.timeout"),
        _ = progress.cancelled() => CommandError::Cancelled,
    };
    // 스크립트가 띄운 자식까지 끝낸다.
    kill_group(pid).await;
    Err(r)
}

#[cfg(unix)]
async fn kill_group(pid: Option<u32>) {
    let Some(pid) = pid else { return };
    let _ = tokio::process::Command::new("/bin/kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

#[cfg(not(unix))]
async fn kill_group(_: Option<u32>) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("x-script-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn put(d: &Path, name: &str, body: &str, mode: u32) -> PathBuf {
        let p = d.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    #[test]
    fn fr_cmd_050_header_and_scan() {
        let d = dir("scan");
        put(
            &d,
            "Repo Status.sh",
            "#!/bin/sh\n# x: title = 저장소 상태\n# x: arg dir path required\n# x: arg mode enum(short|long) = short\n# x: arg wait duration = 2h\n# x: output = palette\necho hi\n",
            0o755,
        );
        put(&d, "plain.py", "#!/usr/bin/env python3\nprint(1)\n", 0o755);
        put(&d, "bad.sh", "#!/bin/sh\n# x: arg n number\n", 0o755);
        put(&d, "not-executable.sh", "#!/bin/sh\n", 0o644);
        put(&d, "binary", "\u{0}ELF", 0o755);
        put(&d, "plain.sh", "#!/bin/sh\n", 0o755);
        put(&d, ".hidden.sh", "#!/bin/sh\n", 0o755);
        let (s, issues) = scan(&[d.clone(), d.join("missing")]);
        let ids: Vec<_> = s.iter().map(|x| x.spec.id.as_str()).collect();
        assert_eq!(ids, ["user.script.repo-status", "user.script.plain"]);
        let r = &s[0];
        assert_eq!((r.spec.title.key.as_str(), r.output), ("저장소 상태", ScriptOutput::Palette));
        assert!(r.spec.args[0].required);
        assert_eq!(r.spec.args[1].default, Some(ArgValue::Str("short".into())));
        assert_eq!(r.spec.args[2].default, Some(ArgValue::Int(7200)));
        let mut bad: Vec<_> = issues.iter().map(|i| i.file.as_str()).collect();
        bad.sort();
        assert_eq!(bad, ["bad.sh", "binary", "plain.sh"], "이름이 겹치는 것과 읽을 수 없는 것");
        std::fs::remove_dir_all(d).unwrap();
    }

    fn script(d: &Path, body: &str) -> (Script, Vec<u8>) {
        let p = put(d, "s.sh", body, 0o755);
        (parse_script(&p, body).unwrap(), body.as_bytes().to_vec())
    }

    #[tokio::test]
    async fn fr_cmd_052_args_are_not_interpreted() {
        let d = dir("args");
        let (s, b) = script(
            &d,
            "#!/bin/sh\n# x: arg a string\n# x: arg k string sensitive\nprintf '%s|%s|%s|%s' \"$1\" \"$X_ARG_A\" \"$2\" \"$X_ARG_K\"\nexit 3\n",
        );
        let args = ArgValues::from([
            ("a".into(), ArgValue::Str("$(touch pwned); rm *".into())),
            ("k".into(), ArgValue::Str("비밀".into())),
        ]);
        let r = run_script(&s, &b, &args, &d.join("run"), Duration::from_secs(10), &Progress::default()).await.unwrap();
        assert_eq!(r.stdout, "$(touch pwned); rm *|$(touch pwned); rm *||비밀");
        assert_eq!(r.code, Some(3));
        assert!(!d.join("pwned").exists());
        assert_eq!(std::fs::read_dir(d.join("run")).unwrap().count(), 0, "사본을 남기지 않는다");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test]
    async fn fr_cmd_052_runs_the_trusted_content() {
        let d = dir("swap");
        let (s, trusted) = script(&d, "#!/bin/sh\necho trusted\n");
        put(&d, "s.sh", "#!/bin/sh\necho swapped\n", 0o755);
        let r =
            run_script(&s, &trusted, &ArgValues::new(), &d.join("run"), Duration::from_secs(10), &Progress::default())
                .await
                .unwrap();
        assert_eq!(r.stdout, "trusted\n");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test]
    async fn fr_cmd_052_timeout_kills_children() {
        let d = dir("timeout");
        let (s, b) = script(&d, "#!/bin/sh\n(sleep 1.5; touch \"$(dirname \"$X_SCRIPT_PATH\")/late\") &\nwait\n");
        let t = std::time::Instant::now();
        let run = d.join("run");
        let r = run_script(&s, &b, &ArgValues::new(), &run, Duration::from_millis(200), &Progress::default()).await;
        assert_eq!(r, Err(CommandError::failed("command.script.timeout")));
        assert!(t.elapsed() < Duration::from_millis(1400));
        tokio::time::sleep(Duration::from_millis(1700)).await;
        assert!(!d.join("late").exists(), "자식 프로세스도 끝난다");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test]
    async fn fr_cmd_052_output_is_bounded_and_cancel_works() {
        let d = dir("big");
        let (s, b) = script(&d, "#!/bin/sh\nyes | head -c 1000000\n");
        let run = d.join("run");
        let r =
            run_script(&s, &b, &ArgValues::new(), &run, Duration::from_secs(10), &Progress::default()).await.unwrap();
        assert!(r.truncated && r.stdout.len() == MAX_OUTPUT_BYTES);
        let (s, b) = script(&d, "#!/bin/sh\nsleep 30\n");
        let p = Progress::new(Box::new(|_| {}));
        let q = p.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            q.cancel();
        });
        let r = run_script(&s, &b, &ArgValues::new(), &run, Duration::from_secs(20), &p).await;
        assert_eq!(r, Err(CommandError::Cancelled));
        std::fs::remove_dir_all(d).unwrap();
    }
}
