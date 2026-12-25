//! `xctl`: X 제어 API 클라이언트 (specs/10 §8.8, 09 §10).
//!
//! 종료 코드: 0 성공, 69 에이전트 미실행, 커맨드 실패는 서버가 준 `error.data.exit_code`
//! (`CommandError::exit_code`, sysexits 관례), 그 밖의 실패 1.
#![forbid(unsafe_code)]

use std::io::{IsTerminal, Read};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Args, Parser, Subcommand};
use serde_json::{Map, Value, json};
use x_config::Dirs;
use x_control::{ClientError, ControlClient, RpcError};
use x_i18n::{Catalog, Lang, LocalizedText};

const EXIT_NOT_RUNNING: u8 = 69;
const START_WAIT: Duration = Duration::from_secs(3);

#[derive(Parser, Debug)]
#[command(name = "xctl", version, about = "X control CLI")]
struct Cli {
    /// 결과를 한 줄 JSON으로 출력
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// 커맨드 실행
    Run(RunArgs),
    /// 실행 중인 커맨드 취소 (실행 번호는 진행 줄에 나온다)
    Cancel { run: u64 },
    /// 커맨드 목록
    List {
        #[arg(long)]
        module: Option<String>,
        #[arg(long)]
        query: Option<String>,
    },
    /// 커맨드 설명 (인자, 위험도, 가용 상태)
    Describe { id: String },
    /// 설정
    #[command(subcommand)]
    Config(ConfigCmd),
    /// 신호
    #[command(subcommand)]
    Signal(SignalCmd),
    /// 자동화 규칙
    #[command(subcommand)]
    Rule(RuleCmd),
    /// 버전, 모듈 상태, 안전 모드 여부
    Status,
    /// 다음 시작을 안전 모드로
    SafeMode,
    /// 신뢰할 수 없는 파일을 해석하는 내부 프로세스. 표준 입력으로 요청을 받는다.
    #[command(name = "__import", hide = true)]
    ParseImport,
    /// 복구 장부로 원상 복구 (에이전트 없이도 장부를 보여 준다)
    Recover,
}

#[derive(Args, Debug)]
struct RunArgs {
    id: String,
    /// 인자 `이름=값` (여러 번)
    #[arg(long = "arg", value_name = "K=V")]
    args: Vec<String>,
    /// 표준 입력 전체를 이 인자의 값으로 (암호 등)
    #[arg(long = "arg-stdin", value_name = "K")]
    arg_stdin: Option<String>,
    /// 실행 중이 아니면 X를 시작하고 기다린다
    #[arg(long)]
    start: bool,
}

#[derive(Subcommand, Debug)]
enum ConfigCmd {
    Get {
        key: String,
        #[arg(long)]
        explain: bool,
    },
    Set {
        key: String,
        value: String,
        /// 이 기기에만 (local.toml)
        #[arg(long)]
        local: bool,
    },
    Check,
    Path,
    Schema,
    /// 설정을 파일 하나로 내보내기 (`.xbundle`)
    Export {
        path: std::path::PathBuf,
        /// 넣을 파일 (여러 번). 없으면 local.toml을 뺀 전부
        #[arg(long = "file")]
        files: Vec<String>,
    },
    /// 번들이나 공유 파일 가져오기. 앱의 미리보기 창에서 고르고 적용한다
    Import {
        path: std::path::PathBuf,
        /// 바뀔 것만 보여 주고 창을 열지 않는다
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand, Debug)]
enum SignalCmd {
    Get {
        id: String,
    },
    List {
        prefix: Option<String>,
    },
    Watch {
        #[arg(required = true)]
        ids: Vec<String>,
    },
}

#[derive(Subcommand, Debug)]
enum RuleCmd {
    /// 규칙과 상태
    List,
    /// 활동 기록 (최근 것부터)
    Log {
        rule: Option<String>,
        /// `entered` `exited` `fired` `manual` `skipped` `yielded` `loop_paused` `failed`
        #[arg(long)]
        event: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

struct Ui {
    catalog: Catalog,
    lang: Lang,
    json: bool,
}

impl Ui {
    fn text(&self, t: &LocalizedText) -> String {
        self.catalog.render(self.lang, t)
    }
    fn err(&self, t: LocalizedText) {
        eprintln!("{}", self.text(&t));
    }
    fn print(&self, v: &Value) {
        if self.json {
            println!("{v}");
        } else {
            println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
        }
    }
}

fn detect_lang() -> Lang {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
        .or_else(os_lang)
        .and_then(|v| Lang::from_code(&v))
        .unwrap_or(Lang::En)
}

/// Windows의 셸은 언어를 환경 변수로 주지 않는다.
#[cfg(windows)]
fn os_lang() -> Option<String> {
    x_pal_windows::ui_language()
}

#[cfg(not(windows))]
fn os_lang() -> Option<String> {
    None
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if matches!(cli.cmd, Cmd::ParseImport) {
        let r = x_import::serve(std::io::stdin(), std::io::stdout());
        return if r.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    let ui = Ui { catalog: Catalog::builtin(), lang: detect_lang(), json: cli.json };
    let dirs = Dirs::resolve();
    match run(cli.cmd, &ui, &dirs) {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => ExitCode::from(code),
    }
}

fn connect(ui: &Ui, dirs: &Dirs, start: bool) -> Result<ControlClient, u8> {
    let sock = dirs.control_socket();
    match ControlClient::connect(&sock) {
        Ok(c) => Ok(c),
        Err(ClientError::NotRunning(_)) if start => {
            ui.err(LocalizedText::new("xctl.starting"));
            if !launch_agent() {
                ui.err(LocalizedText::new("xctl.start_failed"));
                return Err(EXIT_NOT_RUNNING);
            }
            let deadline = Instant::now() + START_WAIT;
            loop {
                match ControlClient::connect(&sock) {
                    Ok(c) => return Ok(c),
                    Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
                    Err(_) => {
                        ui.err(LocalizedText::new("xctl.not_running"));
                        return Err(EXIT_NOT_RUNNING);
                    }
                }
            }
        }
        Err(e) => Err(client_error(ui, e)),
    }
}

/// macOS: `open -b <번들 ID>`.
#[cfg(not(windows))]
fn launch_agent() -> bool {
    cfg!(target_os = "macos")
        && std::process::Command::new("open")
            .args(["-b", x_i18n::BUNDLE_ID])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
}

/// Windows: 같은 폴더의 `X.exe`. 설치 프로그램이 둘을 나란히 둔다. 이 콘솔을 닫아도 끝나지 않게 떼어 놓는다.
#[cfg(windows)]
fn launch_agent() -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    const DETACHED_PROCESS: u32 = 0x8;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
    let Ok(app) = std::env::current_exe().map(|p| p.with_file_name("X.exe")) else { return false };
    app.is_file()
        && std::process::Command::new(app)
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
}

/// 오류를 알리고 종료 코드를 돌려준다.
fn client_error(ui: &Ui, e: ClientError) -> u8 {
    match e {
        ClientError::NotRunning(_) => {
            ui.err(LocalizedText::new("xctl.not_running"));
            EXIT_NOT_RUNNING
        }
        ClientError::Rpc(r) => rpc_error(ui, &r),
        ClientError::Io(e) => {
            ui.err(LocalizedText::new("xctl.io_error").arg("detail", e));
            1
        }
        ClientError::Protocol(m) => {
            ui.err(LocalizedText::new("xctl.io_error").arg("detail", m));
            1
        }
    }
}

fn rpc_error(ui: &Ui, r: &RpcError) -> u8 {
    if ui.json {
        println!("{}", json!({ "error": r }));
    } else {
        // 서버가 사전 키를 주면(`data.message`) 지역화해 보여 준다.
        let msg = r
            .data
            .as_ref()
            .and_then(|d| d.get("message"))
            .and_then(|m| serde_json::from_value::<LocalizedText>(m.clone()).ok())
            .map(|t| ui.text(&t))
            .unwrap_or_else(|| r.message.clone());
        ui.err(LocalizedText::new("xctl.rpc_error").arg("message", msg));
    }
    r.exit_code().and_then(|c| u8::try_from(c).ok()).filter(|c| *c != 0).unwrap_or(1)
}

fn call(ui: &Ui, c: &mut ControlClient, method: &str, params: Value) -> Result<Value, u8> {
    c.call(method, params).map_err(|e| client_error(ui, e))
}

fn run(cmd: Cmd, ui: &Ui, dirs: &Dirs) -> Result<(), u8> {
    match cmd {
        Cmd::Run(a) => {
            let mut args = Map::new();
            for kv in &a.args {
                let Some((k, v)) = kv.split_once('=') else {
                    ui.err(LocalizedText::new("xctl.bad_arg").arg("arg", kv));
                    return Err(64);
                };
                push_arg(&mut args, k, Value::String(absolute_arg(k, v)));
            }
            if let Some(k) = &a.arg_stdin {
                let mut s = String::new();
                if std::io::stdin().read_to_string(&mut s).is_err() {
                    ui.err(LocalizedText::new("xctl.stdin_failed"));
                    return Err(66);
                }
                let s = s.strip_suffix('\n').map(|s| s.strip_suffix('\r').unwrap_or(s)).unwrap_or(&s);
                args.insert(k.clone(), Value::String(s.to_string()));
            }
            let mut c = connect(ui, dirs, a.start)?;
            // 진행률은 표준 오류로. 표준 출력은 결과 JSON만 쓴다.
            let show = !ui.json && std::io::stderr().is_terminal();
            let out = c
                .call_with("command.run", json!({ "id": a.id, "args": args }), |n| {
                    if show && n.method == x_control::PROGRESS_METHOD {
                        eprintln!("{}", progress_line(&n.params));
                    }
                })
                .map_err(|e| client_error(ui, e))?;
            ui.print(&out);
            match out.get("status").and_then(Value::as_str) {
                Some("failed") => Err(1),
                Some("cancelled") => Err(75),
                _ => Ok(()),
            }
        }
        Cmd::Cancel { run } => {
            let mut c = connect(ui, dirs, false)?;
            let v = call(ui, &mut c, "command.cancel", json!({ "run": run }))?;
            if v["cancelled"] == json!(true) {
                return Ok(());
            }
            ui.err(LocalizedText::new("command.run.finished"));
            Err(1)
        }
        Cmd::List { module, query } => {
            let mut c = connect(ui, dirs, false)?;
            let v = call(ui, &mut c, "command.list", json!({ "module": module, "query": query }))?;
            match v.as_array().filter(|_| !ui.json) {
                Some(items) => {
                    for it in items {
                        let id = it.get("id").and_then(Value::as_str).unwrap_or("");
                        let title = it.get("title").map(|t| title_text(ui, t)).unwrap_or_default();
                        println!("{id}\t{title}");
                    }
                }
                None => ui.print(&v),
            }
            Ok(())
        }
        Cmd::Describe { id } => {
            let mut c = connect(ui, dirs, false)?;
            ui.print(&call(ui, &mut c, "command.describe", json!({ "id": id }))?);
            Ok(())
        }
        Cmd::Config(cc) => config(cc, ui, dirs),
        Cmd::Signal(sc) => {
            let mut c = connect(ui, dirs, false)?;
            match sc {
                SignalCmd::Get { id } => ui.print(&call(ui, &mut c, "signal.get", json!({ "id": id }))?),
                SignalCmd::List { prefix } => ui.print(&call(ui, &mut c, "signal.list", json!({ "prefix": prefix }))?),
                SignalCmd::Watch { ids } => {
                    c.subscribe(&ids).map_err(|e| client_error(ui, e))?;
                    loop {
                        let ev = c.next_event().map_err(|e| client_error(ui, e))?;
                        println!("{ev}");
                    }
                }
            }
            Ok(())
        }
        Cmd::Rule(rc) => {
            let mut c = connect(ui, dirs, false)?;
            match rc {
                RuleCmd::List => {
                    let v = call(ui, &mut c, "rule.list", json!({}))?;
                    match v.as_array().filter(|_| !ui.json) {
                        Some(items) => items.iter().for_each(|r| {
                            let s = |k: &str| r[k].as_str().unwrap_or("").to_string();
                            println!("{}\t{}\t{}\t{}", s("id"), s("state"), s("name"), s("reason"));
                        }),
                        None => ui.print(&v),
                    }
                }
                RuleCmd::Log { rule, event, limit } => {
                    let params = json!({ "rule": rule, "event": event, "limit": limit });
                    ui.print(&call(ui, &mut c, "rule.log", params)?);
                }
            }
            Ok(())
        }
        Cmd::Status => {
            let mut c = connect(ui, dirs, false)?;
            ui.print(&call(ui, &mut c, "app.status", json!({}))?);
            Ok(())
        }
        Cmd::SafeMode => {
            let marker = dirs.safe_mode_marker();
            let res = marker
                .parent()
                .map(std::fs::create_dir_all)
                .transpose()
                .and_then(|_| x_config::atomic_write(&marker, b"1\n"));
            if let Err(e) = res {
                ui.err(LocalizedText::new("xctl.io_error").arg("detail", e));
                return Err(73);
            }
            ui.err(LocalizedText::new("xctl.safe_mode_set"));
            Ok(())
        }
        Cmd::Recover => recover(ui, dirs),
        Cmd::ParseImport => Ok(()),
    }
}

/// `[12]  40%  설명`
fn progress_line(p: &Value) -> String {
    let pct = p["fraction"].as_f64().map(|f| format!("{:3.0}%  ", f * 100.0)).unwrap_or_default();
    format!("[{}]  {pct}{}", p["run"], p["text"].as_str().unwrap_or_default()).trim_end().to_string()
}

/// 같은 이름을 되풀이하면 목록이 된다 (FR-CMD-013).
fn push_arg(args: &mut Map<String, Value>, k: &str, v: Value) {
    match args.get_mut(k) {
        Some(Value::Array(a)) => a.push(v),
        Some(first) => *first = Value::Array(vec![first.take(), v]),
        None => drop(args.insert(k.to_string(), v)),
    }
}

/// 파일 인자의 상대 경로와 `~/`는 여기서 푼다. 에이전트는 호출한 셸의 작업 폴더를 모른다.
fn absolute_arg(k: &str, v: &str) -> String {
    if !matches!(k, "path" | "dest") {
        return v.to_string();
    }
    let p = match v.strip_prefix("~/") {
        Some(rest) => std::env::home_dir().map(|h| h.join(rest)),
        None => std::path::absolute(v).ok(),
    };
    p.and_then(|p| p.into_os_string().into_string().ok()).unwrap_or_else(|| v.to_string())
}

/// 커맨드 제목: 서버가 렌더링한 문자열이거나 사전 키 객체.
fn title_text(ui: &Ui, t: &Value) -> String {
    match t {
        Value::String(s) => s.clone(),
        other => serde_json::from_value::<LocalizedText>(other.clone()).map(|t| ui.text(&t)).unwrap_or_default(),
    }
}

fn config(cc: ConfigCmd, ui: &Ui, dirs: &Dirs) -> Result<(), u8> {
    match cc {
        ConfigCmd::Path => {
            println!("{}", dirs.config.display());
            Ok(())
        }
        ConfigCmd::Get { key, explain } => {
            let mut c = connect(ui, dirs, false)?;
            let v = call(ui, &mut c, "config.get", json!({ "key": key, "explain": explain }))?;
            match (&v, ui.json || explain) {
                (Value::String(s), false) => println!("{s}"),
                _ => ui.print(&v),
            }
            Ok(())
        }
        ConfigCmd::Set { key, value, local } => {
            let mut c = connect(ui, dirs, false)?;
            let target = if local { "local" } else { "config" };
            call(ui, &mut c, "config.set", json!({ "key": key, "value": value, "target": target }))?;
            Ok(())
        }
        ConfigCmd::Check => {
            let mut c = connect(ui, dirs, false)?;
            let v = call(ui, &mut c, "config.check", json!({}))?;
            if ui.json {
                ui.print(&v);
            }
            let issues = v.as_array().cloned().unwrap_or_default();
            let mut has_error = false;
            for i in &issues {
                has_error |= i.get("severity").and_then(Value::as_str) == Some("error");
                if !ui.json {
                    println!("{}", issue_line(ui, i));
                }
            }
            if issues.is_empty() && !ui.json {
                println!("{}", ui.text(&LocalizedText::new("xctl.check_ok")));
            }
            if has_error { Err(78) } else { Ok(()) }
        }
        ConfigCmd::Export { path, files } => {
            let mut c = connect(ui, dirs, false)?;
            let files = (!files.is_empty()).then_some(files);
            ui.print(&call(ui, &mut c, "config.export", json!({ "path": absolute(&path), "files": files }))?);
            Ok(())
        }
        ConfigCmd::Import { path, dry_run } => {
            let mut c = connect(ui, dirs, false)?;
            let v = call(ui, &mut c, "config.import", json!({ "path": absolute(&path), "dry_run": dry_run }))?;
            ui.print(&v);
            Ok(())
        }
        ConfigCmd::Schema => {
            let mut c = connect(ui, dirs, false)?;
            let v = call(ui, &mut c, "config.schema", json!({}))?;
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            Ok(())
        }
    }
}

/// 에이전트의 작업 디렉터리는 다르다.
fn absolute(p: &std::path::Path) -> std::path::PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.into())
}

/// `file:line: [severity] message`
fn issue_line(ui: &Ui, i: &Value) -> String {
    let file = i
        .get("file")
        .and_then(Value::as_str)
        .map(|f| std::path::Path::new(f).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
        .unwrap_or_default();
    let line = i.get("line").and_then(Value::as_u64).map(|l| format!(":{l}")).unwrap_or_default();
    let sev = i.get("severity").and_then(Value::as_str).unwrap_or("");
    let msg = i
        .get("message")
        .and_then(|m| serde_json::from_value::<LocalizedText>(m.clone()).ok())
        .map(|t| ui.text(&t))
        .unwrap_or_default();
    format!("{file}{line}: [{sev}] {msg}")
}

/// 에이전트가 있으면 `app.recover`, 없으면 장부를 직접 열어 보여 준다.
fn recover(ui: &Ui, dirs: &Dirs) -> Result<(), u8> {
    match ControlClient::connect(dirs.control_socket()) {
        Ok(mut c) => match c.call("app.recover", json!({})) {
            Ok(v) => {
                ui.print(&v);
                ui.err(LocalizedText::new("xctl.recover.done"));
                return Ok(());
            }
            Err(ClientError::Rpc(r)) if r.code == RpcError::METHOD_NOT_FOUND => {}
            Err(e) => return Err(client_error(ui, e)),
        },
        Err(ClientError::NotRunning(_)) => {}
        Err(e) => return Err(client_error(ui, e)),
    }
    let path = dirs.state_db();
    if !path.exists() {
        ui.err(LocalizedText::new("xctl.recover.none"));
        return Ok(());
    }
    let db = x_store::StateDb::open(&path).map_err(|e| {
        ui.err(LocalizedText::new("xctl.store_error").arg("detail", e));
        74u8
    })?;
    let entries = x_core::store::Ledger::all(&db);
    if entries.is_empty() {
        ui.err(LocalizedText::new("xctl.recover.none"));
        return Ok(());
    }
    ui.print(&serde_json::to_value(&entries).unwrap_or(Value::Null));
    ui.err(LocalizedText::new("xctl.recover.listed").arg("count", entries.len()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_cmd_034_progress_line() {
        assert_eq!(progress_line(&json!({"run": 12, "fraction": 0.4, "text": "압축"})), "[12]   40%  압축");
        assert_eq!(progress_line(&json!({"run": 3, "fraction": null, "text": null})), "[3]");
    }

    #[test]
    fn fr_arc_084_repeated_args_become_a_list_and_paths_absolute() {
        let mut m = Map::new();
        for v in ["a", "b", "c"] {
            push_arg(&mut m, "path", json!(v));
        }
        push_arg(&mut m, "format", json!("7z"));
        assert_eq!(Value::Object(m), json!({ "path": ["a", "b", "c"], "format": "7z" }));
        let here = std::env::current_dir().unwrap();
        assert_eq!(absolute_arg("path", "./x.zip"), here.join("x.zip").to_str().unwrap());
        assert_eq!(absolute_arg("dest", "/abs"), "/abs");
        assert!(absolute_arg("path", "~/x").ends_with("/x") && !absolute_arg("path", "~/x").contains('~'));
        // 파일이 아닌 인자는 건드리지 않는다.
        assert_eq!(absolute_arg("text", "./x"), "./x");
    }
}
