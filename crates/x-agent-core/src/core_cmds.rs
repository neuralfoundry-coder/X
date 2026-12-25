//! `command.*`, `settings.*` 처리 (코어가 직접 맡는 시스템 모듈).

use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use x_command::CoreHandler;
use x_core::*;
use x_i18n::LocalizedText;
use x_viewmodel::ShellRequest;

use crate::Agent;

fn agent(w: &Weak<Agent>) -> Result<Arc<Agent>, CommandError> {
    w.upgrade().ok_or_else(|| CommandError::failed("error.command.not_ready"))
}

pub struct CommandHandler {
    agent: Weak<Agent>,
    /// 단축키 일시 정지를 자동으로 푸는 타이머.
    pause_timer: parking_lot::Mutex<Option<x_core::scheduler::TimerId>>,
}

impl CommandHandler {
    pub fn new(agent: Weak<Agent>) -> Self {
        Self { agent, pause_timer: parking_lot::Mutex::new(None) }
    }
}

#[async_trait]
impl CoreHandler for CommandHandler {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        let a = agent(&self.agent)?;
        match inv.command.as_str() {
            // 입력 모듈이 꺼져 있거나 안전 모드여도 비상 해제는 풀 수 있어야 한다.
            "input.transform.resume" => {
                a.resume_input();
                Ok(Done::ok().feedback(Feedback::success("icon.input.resume", "input.feedback.resumed")))
            }
            "command.palette.toggle" => {
                a.palette.toggle(&a);
                Ok(Done::ok())
            }
            "command.panel.toggle" => {
                let tile = inv.str_arg("tile").map(String::from);
                let v = tile.is_some() || !a.status.panel_visible();
                a.status.focus_tile(tile);
                a.panel(v);
                Ok(Done::ok())
            }
            "command.hotkeys.pause" => {
                let paused = !a.hotkeys_paused_by_user();
                a.set_hotkeys_paused(paused).map_err(CommandError::from)?;
                if let Some(t) = self.pause_timer.lock().take() {
                    a.manager.env().scheduler.cancel(t);
                }
                if paused && let Some(secs) = inv.i64_arg("duration").filter(|s| *s > 0) {
                    let me = self.agent.clone();
                    let t = a.manager.env().scheduler.after(
                        Duration::from_secs(secs as u64),
                        None,
                        Arc::new(move || {
                            if let Some(a) = me.upgrade() {
                                let _ = a.set_hotkeys_paused(false);
                            }
                        }),
                    );
                    *self.pause_timer.lock() = Some(t);
                }
                Ok(Done::ok().feedback(Feedback::info(
                    "icon.command",
                    if paused { "command.hotkeys.paused" } else { "command.hotkeys.resumed" },
                )))
            }
            "command.keymap.show" => {
                a.views.toggle_cheatsheet(&a);
                Ok(Done::ok())
            }
            "command.keymap.edit" => {
                match inv.str_arg("command") {
                    Some(c) => a.settings.open(&a, Some(&format!("keymap/{c}"))),
                    None => a.settings.open(&a, Some("keymap")),
                }
                Ok(Done::ok())
            }
            "command.radial.show" => {
                let shown = a.views.open_radial(&a, inv.str_arg("menu"));
                shown.map(|()| Done::ok()).map_err(|reason| CommandError::Failed { reason })
            }
            "command.script.reload" => {
                let (n, issues) = a.reload_scripts();
                a.apply_user_commands();
                a.apply_keymap();
                let text = LocalizedText::new("command.script.reloaded").arg("count", n).arg("skipped", issues.len());
                Ok(Done::ok().feedback(Feedback::info("icon.command", text)).result(
                    serde_json::json!({ "count": n, "skipped": issues.iter().map(|i| &i.file).collect::<Vec<_>>() }),
                ))
            }
            "command.run.cancel" => {
                let run = inv.i64_arg("run").unwrap_or(0);
                if a.dispatcher.cancel(run as u64) {
                    Ok(Done::ok())
                } else {
                    Err(CommandError::failed("command.run.finished"))
                }
            }
            "command.history.show" => {
                use x_store::ActivityLog;
                let recent = a.db.recent(50);
                Ok(Done::ok().result(serde_json::to_value(recent).unwrap_or_default()))
            }
            _ => Err(CommandError::Unavailable {
                reason: LocalizedText::new("command.not_in_this_version"),
                capability: x_pal::Capability::unsupported("command.not_in_this_version"),
            }),
        }
    }
}

pub struct SettingsHandler(pub Weak<Agent>);

#[async_trait]
impl CoreHandler for SettingsHandler {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        let a = agent(&self.0)?;
        match inv.command.as_str() {
            "settings.window.open" => {
                a.settings.open(&a, inv.str_arg("path"));
                Ok(Done::ok())
            }
            "settings.permissions.show" => {
                let perm = inv.str_arg("permission").unwrap_or("").to_string();
                if let Some(p) = &a.permissions {
                    // 인자가 없으면 아직 허용되지 않은 권한을 모두 요청한다 (창: 손쉬운 사용, 입력: 입력 모니터링).
                    let wanted: Vec<x_pal::Permission> = match perm.as_str() {
                        "input-monitoring" => vec![x_pal::Permission::InputMonitoring],
                        "screen-recording" => vec![x_pal::Permission::ScreenRecording],
                        "accessibility" => vec![x_pal::Permission::Accessibility],
                        _ => vec![x_pal::Permission::Accessibility, x_pal::Permission::InputMonitoring],
                    };
                    let missing: Vec<_> =
                        wanted.into_iter().filter(|w| p.status(*w) != x_pal::PermissionState::Granted).collect();
                    for m in &missing {
                        p.request(*m);
                    }
                    if let Some(first) = missing.first() {
                        p.open_settings(*first);
                    }
                    // 권한이 바뀌었을 수 있으니 훅을 다시 시도한다.
                    a.apply_keymap();
                } else {
                    a.shell.request(ShellRequest::OpenPermissionSettings { permission: perm });
                }
                Ok(Done::ok())
            }
            "settings.module.enable" | "settings.module.disable" => {
                let m = inv.str_arg("module").unwrap_or_default().to_string();
                let on = inv.command.as_str() == "settings.module.enable";
                crate::settings_ui::set_module_enabled(&a, &m, on).await;
                Ok(Done::ok().feedback(Feedback::success(
                    "icon.settings",
                    LocalizedText::new(if on { "settings.module.enabled" } else { "settings.module.disabled" })
                        .arg("module", a.localizer.text(&format!("module.{m}.title"))),
                )))
            }
            "settings.config.reveal" | "settings.config.edit" => {
                a.shell.request(ShellRequest::RevealFile {
                    path: a.config.file_path(x_config::ConfigFile::Config).display().to_string(),
                });
                Ok(Done::ok())
            }
            "settings.config.reload" => {
                let change = a.config.reload();
                let n = change.errors.iter().filter(|e| e.is_error()).count();
                a.on_config_change(x_config::ConfigChange {
                    sections: a
                        .config
                        .effective_all()
                        .keys()
                        .cloned()
                        .chain([x_config::COMMANDS_SECTION.to_string(), x_config::KEYMAP_SECTION.to_string()])
                        .collect(),
                    errors: change.errors,
                })
                .await;
                Ok(Done::ok().feedback(Feedback::info(
                    "icon.settings",
                    LocalizedText::new("settings.config.reloaded").arg("errors", n),
                )))
            }
            "settings.config.reset" => {
                let section = inv.str_arg("section").unwrap_or("").to_string();
                // 설정 창의 화면 이름도 받는다. "일반"은 두 구획이고 단축키는 다른 파일이다.
                let mut sections: Vec<String> = match section.as_str() {
                    "" => a.config.effective_all().keys().cloned().collect(),
                    "general" => vec!["settings".into(), "command".into()],
                    _ => vec![section.clone()],
                };
                sections.retain(|s| s != x_config::KEYMAP_SECTION);
                let mut changes = Vec::new();
                if section.is_empty() || section == x_config::KEYMAP_SECTION {
                    changes.push(a.config.reset_file(x_config::ConfigFile::Keymap));
                }
                changes.extend(sections.iter().map(|s| a.config.reset_section(s, x_config::Target::Config)));
                for c in changes {
                    match c {
                        Ok(c) => a.on_config_change(c).await,
                        Err(e) => return Err(CommandError::Failed { reason: e.message() }),
                    }
                }
                Ok(Done::ok().feedback(Feedback::success("icon.settings", "settings.config.reset_done")))
            }
            "settings.diagnostics.export" => {
                let path = inv
                    .str_arg("path")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| a.dirs.logs.join(format!("diagnostics-{}.json", unix_now())));
                // 진단 번들: 상태, 설정 문제, 리소스. 개인정보(창 제목, 경로 내용, 클립보드)는 넣지 않는다.
                let bundle = serde_json::json!({
                    "status": crate::control::app_status(&a),
                    "config_issues": a.config.issues(),
                    "os": a.manager.env().platform.os,
                });
                let _ = std::fs::create_dir_all(path.parent().unwrap_or(&a.dirs.logs));
                std::fs::write(&path, serde_json::to_vec_pretty(&bundle).unwrap_or_default())
                    .map_err(|_| CommandError::failed("settings.diagnostics.failed"))?;
                a.shell.request(ShellRequest::RevealFile { path: path.display().to_string() });
                Ok(Done::ok().result(serde_json::json!({ "path": path })))
            }
            "settings.safe-mode.enter" => {
                let _ = std::fs::write(a.dirs.safe_mode_marker(), "1");
                a.shell.request(ShellRequest::Restart);
                Ok(Done::ok())
            }
            "settings.safe-mode.exit" => {
                crate::launch::clear_crashes(&a.dirs.data);
                a.safe_mode.store(false, Ordering::SeqCst);
                a.shell.request(ShellRequest::Restart);
                Ok(Done::ok())
            }
            "settings.app.restart" => {
                a.shell.request(ShellRequest::Restart);
                Ok(Done::ok())
            }
            "settings.app.quit" => {
                a.shell.request(ShellRequest::Quit);
                Ok(Done::ok())
            }
            _ => Err(CommandError::Unavailable {
                reason: LocalizedText::new("command.not_in_this_version"),
                capability: x_pal::Capability::unsupported("command.not_in_this_version"),
            }),
        }
    }
}
