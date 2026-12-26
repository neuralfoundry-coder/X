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
                let secs = inv.i64_arg("duration").filter(|s| *s > 0);
                // 이미 멈췄어도 시간을 주면 풀지 않고 그 시간으로 다시 잰다.
                let paused = secs.is_some() || !a.hotkeys_paused_by_user();
                a.set_hotkeys_paused(paused).map_err(CommandError::from)?;
                if let Some(t) = self.pause_timer.lock().take() {
                    a.manager.env().scheduler.cancel(t);
                }
                if let Some(secs) = secs {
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
                let shown = a.views.open_radial(&a, inv.str_arg("menu"), inv.origin == Origin::Hotkey);
                shown.map(|()| Done::ok()).map_err(|reason| CommandError::Failed { reason })
            }
            "command.radial.choose" => {
                a.views.choose_radial(&a, inv.i64_arg("generation"), inv.i64_arg("item"));
                Ok(Done::ok())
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
                if inv.origin.is_user_surface() || matches!(inv.origin, Origin::Url(_)) {
                    show_activity(&a, &recent);
                }
                Ok(Done::ok().result(serde_json::to_value(recent).unwrap_or_default()))
            }
            _ => Err(CommandError::Unavailable {
                reason: LocalizedText::new("command.not_in_this_version"),
                capability: x_pal::Capability::unsupported("command.not_in_this_version"),
            }),
        }
    }
}

/// 최근 활동: 언제, 어디서, 무엇이, 어떤 결과로 (FR-CMD-037).
fn show_activity(a: &Agent, recent: &[x_store::ActivityRecord]) {
    use x_viewmodel::{ButtonStyle, SettingRowVm, SheetVm};
    let t = |k: &str| a.localizer.text(k);
    let reg = a.dispatcher.registry();
    let rows: Vec<_> = recent
        .iter()
        .map(|r| {
            let title = reg.get(&CommandId::new(&r.command)).map(|e| a.localizer.render(&e.spec.title));
            let from = t(&format!("command.activity.from.{}", r.origin));
            let done = r.status == "done";
            let key = format!("command.activity.status.{}", r.status);
            let status = Some(t(&key)).filter(|s| *s != key).unwrap_or_else(|| t("command.activity.status.failed"));
            // 사전 키로 남긴 이유는 문장으로 바꾼다.
            let why = r.message.as_deref().map(t).unwrap_or_else(|| status.clone());
            SettingRowVm {
                description: format!("{} · {from}", crate::data::ago(a, r.ts)),
                error: (!done).then_some(why),
                ..crate::rows::info(title.unwrap_or_else(|| r.command.clone()), status)
            }
        })
        .collect();
    let vm = SheetVm {
        id: "activity".into(),
        visible: true,
        title: t("cmd.command.history.show.title"),
        text: t(if rows.is_empty() { "command.activity.empty" } else { "command.activity.text" }),
        sections: vec![crate::rows::section("", rows)],
        buttons: vec![crate::core_views::button(a, "close", ButtonStyle::Cancel)],
        ..Default::default()
    };
    a.views.show_sheet(a, vm);
}

pub struct SettingsHandler(pub Weak<Agent>);

#[async_trait]
impl CoreHandler for SettingsHandler {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        let a = agent(&self.0)?;
        // 화면에서 사람만 하는 것. 라이선스는 명령줄에서도 풀 수 없다 (specs/11 §5).
        let id = inv.command.as_str();
        let by_rule = matches!(inv.origin, Origin::Rule(_)) && crate::manifests::BY_HAND.contains(&id);
        if by_rule || inv.origin == Origin::Cli && id == "settings.license.deactivate" {
            return Err(CommandError::Denied { reason: "error.command.by_hand".into() });
        }
        match id {
            "settings.preset.bind" => crate::menubar_host::internal(&a, &inv).await,
            "settings.window.open" => {
                a.settings.open(&a, inv.str_arg("path"));
                Ok(Done::ok())
            }
            "settings.onboarding.start" => {
                let r = crate::setup::start(&a, inv.str_arg("step")).await;
                r.map(|()| Done::ok()).map_err(|reason| CommandError::Failed { reason })
            }
            "settings.import.start" => {
                let file = inv.str_arg("file").map(std::path::PathBuf::from);
                let r = crate::import::begin(&a, inv.str_arg("app"), file.as_deref()).await;
                r.map_err(|reason| CommandError::Failed { reason })?;
                crate::import::show(&a);
                Ok(Done::ok())
            }
            "settings.import.apply" => {
                // 미리보기를 본 사람만 적용할 수 있다.
                if inv.origin != Origin::Settings {
                    return Err(CommandError::Denied { reason: "import.only_from_preview".into() });
                }
                crate::import::apply(&a).await
            }
            "settings.bundle.import" => {
                let r = match (inv.str_arg("path"), inv.str_arg("url")) {
                    (_, Some(u)) => crate::import::begin_link(&a, u).await,
                    (Some(p), None) => crate::import::begin_bundle(&a, std::path::Path::new(p)).await,
                    // 끌어다 놓을 창을 연다.
                    (None, None) => crate::import::begin(&a, None, None).await,
                };
                r.map_err(|reason| CommandError::Failed { reason })?;
                crate::import::show(&a);
                Ok(Done::ok())
            }
            "settings.bundle.export" => {
                let files = match inv.args.get("files") {
                    Some(ArgValue::List(l)) => {
                        Some(l.iter().filter_map(|v| v.as_str().map(String::from)).collect::<Vec<_>>())
                    }
                    _ => None,
                };
                if files.is_none() && inv.str_arg("path").is_none() {
                    crate::data::show_export(&a);
                    return Ok(Done::ok());
                }
                crate::data::export(&a, inv.str_arg("path").map(Into::into), files)
            }
            "settings.backup.restore" => match inv.str_arg("id") {
                Some(id) => crate::data::restore(&a, id, inv.str_arg("file")).await,
                None => {
                    crate::data::show_backups(&a);
                    Ok(Done::ok())
                }
            },
            "settings.backup.conflicts" => {
                crate::data::show_copy(&a, None);
                Ok(Done::ok())
            }
            "settings.data.clear" => crate::data::clear(&a, inv.str_arg("kind").unwrap_or_default()).await,
            "settings.app.uninstall" => {
                crate::data::show_uninstall(&a);
                Ok(Done::ok())
            }
            "settings.permissions.check" => {
                a.check_permissions();
                Ok(Done::ok())
            }
            "settings.license.activate" => crate::cloud::activate(&a, inv.str_arg("key").unwrap_or_default()).await,
            "settings.license.deactivate" => crate::cloud::deactivate(&a, None).await,
            "settings.update.check" => crate::cloud::check_update(&a, true).await,
            "settings.update.install" => match inv.args.get("later").and_then(|v| v.as_bool()) {
                Some(later) => crate::cloud::install_update(&a, later, &inv.context.progress).await,
                // 바뀐 점을 먼저 보여 주고 언제 다시 시작할지 고르게 한다.
                None => {
                    crate::cloud::show_update(&a);
                    Ok(Done::ok())
                }
            },
            "settings.update.rollback" => crate::cloud::roll_back(&a),
            "settings.sync.now" => crate::cloud::sync_now(&a).await,
            "settings.sync.pause" => crate::cloud::pause_sync(&a, inv.i64_arg("duration")),
            "settings.permissions.show" => {
                let perm = inv.str_arg("permission").unwrap_or("").to_string();
                if let Some(p) = &a.permissions {
                    // 인자가 없으면 아직 허용되지 않은 권한을 모두 요청한다 (창: 손쉬운 사용, 입력: 입력 모니터링).
                    let wanted: Vec<x_pal::Permission> = match perm.as_str() {
                        "input-monitoring" => vec![x_pal::Permission::InputMonitoring],
                        "screen-recording" => vec![x_pal::Permission::ScreenRecording],
                        "accessibility" => vec![x_pal::Permission::Accessibility],
                        "" => vec![x_pal::Permission::Accessibility, x_pal::Permission::InputMonitoring],
                        "full-disk-access" => vec![x_pal::Permission::FullDiskAccess],
                        "automation" => vec![x_pal::Permission::Automation],
                        "notifications" => vec![x_pal::Permission::Notifications],
                        "location" => vec![x_pal::Permission::Location],
                        _ => return Err(CommandError::invalid("permission", "error.arg.type")),
                    };
                    let only = wanted[0];
                    let missing: Vec<_> =
                        wanted.into_iter().filter(|w| p.status(*w) != x_pal::PermissionState::Granted).collect();
                    if let (true, Some(p)) = (missing.is_empty(), a.permissions.as_ref().filter(|_| !perm.is_empty())) {
                        // 이미 허용했어도 살펴보거나 끌 수 있게 그 화면을 연다 (FR-SET-033).
                        p.open_settings(only);
                    }
                    // 물을 것이 없으면 상태를 보여 준다.
                    if missing.is_empty() && perm.is_empty() {
                        a.settings.open(&a, Some("permissions"));
                    }
                    // OS의 요청 창은 한 번에 하나만 띄운다 (FR-SET-031).
                    if let Some(first) = missing.first() {
                        p.request(*first);
                        p.open_settings(*first);
                    }
                    // 권한이 바뀌었을 수 있으니 훅을 다시 시도한다.
                    a.apply_keymap();
                    a.check_permissions();
                } else {
                    a.shell.request(ShellRequest::OpenPermissionSettings { permission: perm });
                }
                Ok(Done::ok())
            }
            "settings.module.enable" | "settings.module.disable" => {
                let m = inv.str_arg("module").unwrap_or_default().to_string();
                let on = inv.command.as_str() == "settings.module.enable";
                let was = a.manager.is_enabled(&m);
                // 사람이 부른 것은 설정 창의 스위치처럼 먼저 알린다. 규칙과 명령줄에는 물을 화면이 없다.
                let asks = inv.origin.is_user_surface() || matches!(inv.origin, Origin::Url(_));
                if asks && was != on && crate::conflicts::ask_switch(&a, &[&m], on) {
                    return Ok(Done::ok());
                }
                crate::settings_ui::set_module_enabled(&a, &m, on).await;
                let mut done = Done::ok();
                if was != on {
                    let (me, m) = (self.0.clone(), m.clone());
                    done = done.undo(Undo::new(LocalizedText::new(format!("cmd.{}.title", inv.command)), move || {
                        let (me, m) = (me.clone(), m.clone());
                        async move {
                            crate::settings_ui::set_module_enabled(&agent(&me)?, &m, was).await;
                            Ok(())
                        }
                    }));
                }
                Ok(done.feedback(Feedback::success(
                    "icon.settings",
                    LocalizedText::new(if on { "settings.module.enabled" } else { "settings.module.disabled" })
                        .arg("module", a.localizer.text(&format!("module.{m}.title"))),
                )))
            }
            "settings.capability.fix" => {
                crate::settings_ui::fix_capability(&a, inv.str_arg("name").unwrap_or_default())
            }
            "settings.config.edit" => {
                use x_config::ConfigFile;
                let key = inv.str_arg("key").unwrap_or_default();
                let file = if key.starts_with("keymap") { ConfigFile::Keymap } else { ConfigFile::Config };
                let at = a.config.get_explain(key).and_then(|e| {
                    let l = e.layers.into_iter().rev().find(|l| l.file.is_some() && l.line.is_some())?;
                    Some((l.file?, l.line?))
                });
                // 오류 줄의 버튼이면 그 오류의 자리로 간다 (FR-SET-066).
                let issue = inv.args.get("issue").and_then(|v| v.as_i64());
                let issue =
                    issue.and_then(|n| a.config.issues().into_iter().find(|i| crate::settings_ui::issue_id(i) == n));
                let at = issue.and_then(|i| Some((i.file?, i.line.unwrap_or(1)))).or(at);
                let (path, line) = at.map_or_else(|| (a.config.file_path(file), None), |(p, l)| (p, Some(l as u32)));
                if !path.exists() {
                    let _ = x_config::atomic_write(&path, b"schema = 1\n");
                }
                if let Some(l) = line {
                    let (p, f) = (a.manager.env().platform.clone(), path.display().to_string());
                    if tokio::task::spawn_blocking(move || p.files.edit_at(&f, l)).await.is_ok_and(|r| r.is_ok()) {
                        return Ok(Done::ok());
                    }
                }
                a.shell.request(ShellRequest::EditFile { path: path.display().to_string(), line });
                Ok(Done::ok())
            }
            "settings.extensions.reload" => {
                crate::extensions::reload(&a);
                Ok(Done::ok().feedback(Feedback::success("icon.app", "ext.page.reloaded")))
            }
            "settings.extensions.reveal" => {
                let dir = a.extension_dir();
                std::fs::create_dir_all(&dir).map_err(|_| CommandError::failed("ext.error.folder"))?;
                a.shell.request(ShellRequest::RevealFile { path: dir.display().to_string() });
                Ok(Done::ok())
            }
            "settings.config.reveal" => {
                a.shell.request(ShellRequest::RevealFile {
                    path: a.config.file_path(x_config::ConfigFile::Config).display().to_string(),
                });
                Ok(Done::ok())
            }
            "settings.config.set" => {
                // 바깥(CLI·URL·확장)에서는 부를 수 없다. CLI에는 자기 설정 명령이 있다.
                // 다른 프로그램이 청한 것은 값을 보여 준 HUD에서 확인한 것만 받는다.
                let confirmed = inv.origin == Origin::Hud && inv.context.confirmed;
                if inv.origin != Origin::Internal && !confirmed {
                    return Err(CommandError::Denied { reason: "error.command.internal_only".into() });
                }
                let key = inv.str_arg("key").unwrap_or_default();
                let local = inv.str_arg("target") == Some("local");
                let target = if local { x_config::Target::Local } else { x_config::Target::Config };
                let change = a
                    .config
                    .set(key, inv.str_arg("value").unwrap_or_default(), target)
                    .map_err(|e| CommandError::Failed { reason: e.message() })?;
                a.on_config_change(change).await;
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
                let undo = a.config.snapshot("reset").map_err(|e| CommandError::Failed { reason: e.message() })?;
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
                Ok(Done::ok()
                    .feedback(Feedback::success("icon.settings", "settings.config.reset_done"))
                    .undo(crate::import::undo_to(&a, undo, "cmd.settings.config.reset.title")))
            }
            "settings.terms.show" => {
                crate::terms::show(&a);
                Ok(Done::ok())
            }
            "settings.notices.show" => {
                let path = std::env::current_exe().ok().and_then(|exe| notices_near(&exe));
                let path = path.ok_or_else(|| CommandError::failed("settings.notices.missing"))?;
                a.shell.request(ShellRequest::EditFile { path: path.display().to_string(), line: None });
                Ok(Done::ok())
            }
            "settings.diagnostics.export" => {
                let Some(path) = inv.str_arg("path") else {
                    crate::data::show_diagnostics(&a);
                    return Ok(Done::ok());
                };
                crate::data::save_diagnostics(&a, Some(path.into()), &crate::data::collect(&a))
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

/// 배포물에 든 오픈소스 고지 (14 §4.3). macOS는 번들의 `Resources`, 다른 OS는 실행 파일 옆에 있다.
fn notices_near(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    let dir = exe.parent()?;
    [dir.join("../Resources"), dir.to_path_buf()]
        .iter()
        .map(|d| d.join("THIRD-PARTY-NOTICES.txt"))
        .find(|p| p.is_file())
        .and_then(|p| p.canonicalize().ok())
}

#[cfg(test)]
mod notices_tests {
    #[test]
    fn notices_are_found_in_a_bundle_and_beside_the_binary() {
        let root = std::env::temp_dir().join(format!("x-notices-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let exe = root.join("X.app/Contents/MacOS/X");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::create_dir_all(root.join("X.app/Contents/Resources")).unwrap();
        assert_eq!(super::notices_near(&exe), None);
        for at in ["Resources", "MacOS"] {
            let f = root.join("X.app/Contents").join(at).join("THIRD-PARTY-NOTICES.txt");
            std::fs::write(&f, "x").unwrap();
            assert_eq!(super::notices_near(&exe), Some(f.canonicalize().unwrap()));
            std::fs::remove_file(&f).unwrap();
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
