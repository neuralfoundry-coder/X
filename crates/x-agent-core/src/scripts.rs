//! 스크립트 커맨드 실행과 신뢰 (FR-CMD-050–052). 해석과 하위 프로세스는 `x_command::script`가 맡는다.

use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use x_command::{CoreHandler, Script, ScriptOutput};
use x_core::*;
use x_i18n::LocalizedText;
use x_viewmodel::{ButtonStyle, SheetVm};

use crate::Agent;
use crate::core_views::button;

pub const TRUST_SHEET: &str = "script-trust";
pub const OUTPUT_SHEET: &str = "script-output";
/// 신뢰 창에 보일 내용의 한도. 넘으면 잘렸다고 알린다.
const SHOWN_BYTES: usize = 64 * 1024;
/// HUD에 보일 출력 길이.
const HUD_CHARS: usize = 200;

#[derive(Default)]
pub struct Scripts {
    list: Mutex<Vec<Script>>,
    /// 신뢰를 묻는 중인 호출과, 그때 보여 준 내용의 해시.
    pending: Mutex<Option<(Invocation, String)>>,
    last_output: Mutex<String>,
}

fn hash(body: &[u8]) -> String {
    Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect()
}

/// 신뢰 기록의 출처: 내용 해시와 경로. 내용이 바뀌면 기록이 맞지 않아 다시 묻는다.
fn trust_source(h: &str, s: &Script) -> String {
    format!("{h}:{}", s.path.display())
}

impl Agent {
    pub(crate) fn script_dirs(&self) -> Vec<PathBuf> {
        self.config
            .get("command.script_dirs")
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|v| v.as_str())
            .map(|s| self.dirs.config.join(x_config::expand_tilde(std::path::Path::new(s))))
            .collect()
    }

    /// 스크립트 디렉터리를 다시 읽는다. (등록한 수, 쓸 수 없는 파일)
    pub(crate) fn reload_scripts(&self) -> (usize, Vec<x_command::ScriptIssue>) {
        let (list, issues) = x_command::scan(&self.script_dirs());
        for i in &issues {
            tracing::warn!(reason = %i.reason.key, "스크립트를 쓸 수 없음");
        }
        let n = list.len();
        self.dispatcher.set_scripts(list.iter().map(|s| s.spec.clone()).collect());
        *self.scripts.list.lock() = list;
        (n, issues)
    }
}

pub struct ScriptHandler(pub Weak<Agent>);

#[async_trait]
impl CoreHandler for ScriptHandler {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        let a = self.0.upgrade().ok_or_else(|| CommandError::failed("error.command.not_ready"))?;
        let s = a.scripts.list.lock().iter().find(|s| s.spec.id == inv.command).cloned();
        let s = s.ok_or_else(|| CommandError::UnknownCommand(inv.command.to_string()))?;
        let missing = || CommandError::failed("command.script.missing");
        let meta = std::fs::metadata(&s.path).map_err(|_| missing())?;
        if meta.len() > x_command::MAX_SCRIPT_BYTES {
            return Err(CommandError::failed("command.script.not_text"));
        }
        let body = std::fs::read(&s.path).map_err(|_| missing())?;
        let h = hash(&body);
        if !a.db.trusted("script", &trust_source(&h, &s), s.spec.id.as_str()) {
            ask_trust(&a, &s, inv, &body, h);
            return Err(CommandError::Denied { reason: LocalizedText::new("command.script.needs_trust") });
        }
        run(&a, &s, &inv, &body).await
    }
}

fn ask_trust(a: &Agent, s: &Script, inv: Invocation, body: &[u8], h: String) {
    let shown = String::from_utf8_lossy(&body[..body.len().min(SHOWN_BYTES)]).into_owned();
    let changed = a.db.trust_list().iter().any(|(k, src, c)| {
        k == "script" && c == s.spec.id.as_str() && src.ends_with(&format!(":{}", s.path.display()))
    });
    *a.scripts.pending.lock() = Some((inv, h));
    a.views.show_sheet(
        a,
        SheetVm {
            id: TRUST_SHEET.into(),
            visible: true,
            title: a.localizer.render(&LocalizedText::new("command.script.trust_title").arg("name", &s.spec.title.key)),
            text: a.localizer.text(if changed { "command.script.trust_changed" } else { "command.script.trust_text" }),
            code: Some(shown),
            error: (body.len() > SHOWN_BYTES).then(|| a.localizer.text("command.script.trust_truncated")),
            buttons: vec![button(a, "cancel", ButtonStyle::Cancel), button(a, "trust", ButtonStyle::Destructive)],
            ..Default::default()
        },
    );
}

/// 신뢰 창의 버튼. 보여 준 내용의 해시만 기록하므로, 그사이 파일이 바뀌었으면 실행할 때 다시 묻는다.
pub async fn trust_button(a: &Arc<Agent>, b: &str) {
    a.views.close_sheet(a, TRUST_SHEET);
    let Some((inv, h)) = a.scripts.pending.lock().take() else { return };
    if b != "trust" {
        return;
    }
    let s = a.scripts.list.lock().iter().find(|s| s.spec.id == inv.command).cloned();
    let Some(s) = s else { return };
    // 옛 내용의 허용은 지운다.
    for (k, src, c) in a.db.trust_list() {
        if k == "script" && c == s.spec.id.as_str() {
            a.db.trust_remove(&k, &src, &c);
        }
    }
    if let Err(e) = a.db.trust_add("script", &trust_source(&h, &s), s.spec.id.as_str()) {
        tracing::warn!(error = %e, "허용 기록 실패");
        return;
    }
    // 규칙이나 명령줄이 부른 것은 이미 실패로 끝났다. 사용자가 직접 부른 것만 이어서 실행한다.
    if inv.origin.is_user_surface() {
        a.run_detached(inv.command, inv.args, inv.origin);
    }
}

async fn run(a: &Arc<Agent>, s: &Script, inv: &Invocation, body: &[u8]) -> CmdResult {
    let secs = a.config.get("command.script_timeout_s").and_then(|v| v.as_integer()).unwrap_or(30).max(1);
    let timeout = Duration::from_secs(secs as u64);
    let p = &inv.context.progress;
    p.report(None, Some(s.spec.title.clone()));
    let r = x_command::run_script(s, body, &inv.args, &a.dirs.cache.join("scripts"), timeout, p).await?;
    let out = r.stdout.trim_end().to_string();
    if r.code != Some(0) {
        let line = r.stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default();
        return Err(CommandError::Failed {
            reason: LocalizedText::new("command.script.failed")
                .arg("code", r.code.map_or("-".into(), |c| c.to_string()))
                .arg("detail", short(line)),
        });
    }
    let done = Done::ok().result(serde_json::json!({ "stdout": r.stdout, "truncated": r.truncated }));
    Ok(match s.output {
        ScriptOutput::None => done,
        ScriptOutput::Hud if out.is_empty() => done,
        ScriptOutput::Hud => done.feedback(Feedback::success("icon.command", LocalizedText::new(short(&out)))),
        ScriptOutput::Clipboard => {
            write_clipboard(a, &out)?;
            done.feedback(Feedback::success("icon.command", "command.script.copied"))
        }
        ScriptOutput::Palette => {
            *a.scripts.last_output.lock() = out.clone();
            a.views.show_sheet(
                a,
                SheetVm {
                    id: OUTPUT_SHEET.into(),
                    visible: true,
                    title: a.localizer.render(&s.spec.title),
                    code: Some(out),
                    error: r.truncated.then(|| a.localizer.text("command.script.output_truncated")),
                    buttons: vec![button(a, "copy", ButtonStyle::Normal), button(a, "close", ButtonStyle::Cancel)],
                    ..Default::default()
                },
            );
            done
        }
    })
}

/// HUD 한 줄에 들어갈 만큼.
fn short(s: &str) -> String {
    let line = s.lines().next().unwrap_or_default();
    if line.chars().count() <= HUD_CHARS {
        return line.to_string();
    }
    line.chars().take(HUD_CHARS).chain(['…']).collect()
}

fn write_clipboard(a: &Agent, text: &str) -> Result<(), CommandError> {
    let c = x_pal::ClipContent { text: Some(text.to_string()), ..Default::default() };
    a.manager.env().platform.clipboard.write(&c).map_err(CommandError::from)
}

pub fn copy_last_output(a: &Agent) {
    let text = a.scripts.last_output.lock().clone();
    if let Err(e) = write_clipboard(a, &text) {
        tracing::warn!(error = %e.message().key, "클립보드에 쓰지 못함");
    }
}
