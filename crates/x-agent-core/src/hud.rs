//! 결과 피드백 → HUD (specs/10 §7.2).

use std::sync::{Arc, Weak};

use x_command::{Dispatcher, FeedbackSink};
use x_core::ProgressUpdate;
use x_core::{CommandError, Feedback, FeedbackKind, Invocation, Localizer, Origin, Risk};
use x_i18n::LocalizedText;
use x_viewmodel::{ActionVm, HudKind, HudVm, ShellSink};

pub struct HudRouter {
    pub shell: Arc<dyn ShellSink>,
    pub localizer: Arc<Localizer>,
    pub dispatcher: Weak<Dispatcher>,
}

/// 출처를 알 수 없는 URL. 누구나 될 수 있으므로 "항상 허용"을 권하지 않는다.
pub const UNKNOWN_SOURCE: &str = "unknown";

/// 이 표면에서 HUD를 띄우는가. 규칙·CLI·내부 호출은 활동 기록에만 남긴다.
fn shows_hud(o: &Origin) -> bool {
    matches!(o, Origin::Hotkey | Origin::Palette | Origin::Panel | Origin::Hud | Origin::Url(_))
}

impl HudRouter {
    fn title(&self, inv: &Invocation) -> String {
        self.dispatcher
            .upgrade()
            .and_then(|d| d.registry().get(&inv.command).map(|e| self.localizer.render(&e.spec.title)))
            .unwrap_or_else(|| inv.command.to_string())
    }

    /// 같은 호출을 다시 부르는 버튼. `extra`는 확인·허용 표식으로, 에이전트가 HUD에서 온 것만 인정한다.
    fn again(&self, inv: &Invocation, label: &str, extra: &[(&str, serde_json::Value)]) -> ActionVm {
        let mut args: serde_json::Map<_, _> = inv.args.iter().map(|(k, v)| (k.clone(), v.to_json())).collect();
        args.extend(extra.iter().map(|(k, v)| (k.to_string(), v.clone())));
        ActionVm {
            label: self.localizer.text(label),
            command: inv.command.to_string(),
            args_json: serde_json::Value::Object(args).to_string(),
        }
    }

    pub fn show(&self, f: &Feedback) {
        self.shell.hud(self.vm(f));
    }

    pub fn vm(&self, f: &Feedback) -> HudVm {
        HudVm {
            kind: match f.kind {
                FeedbackKind::Info => HudKind::Info,
                FeedbackKind::Success => HudKind::Success,
                FeedbackKind::Warning => HudKind::Warning,
                FeedbackKind::Error => HudKind::Error,
            },
            icon: f.icon.clone(),
            text: self.localizer.render(&f.text),
            action: f.action.as_ref().map(|(label, cmd)| ActionVm {
                label: self.localizer.render(label),
                command: cmd.to_string(),
                args_json: "{}".into(),
            }),
            secondary: None,
            duration_ms: if f.action.is_some() { 5000 } else { 1500 },
            progress: None,
        }
    }
}

impl HudRouter {
    /// 확인하고 실행하는 HUD로 바꾼다. 안전한 커맨드이고 출처를 알면 "항상 허용"도 준다 (§4.5 표).
    fn ask(&self, vm: &mut HudVm, inv: &Invocation, text: &str, kind: &str, source: &str) {
        vm.text =
            self.localizer.render(&LocalizedText::new(text).arg("source", source).arg("command", self.title(inv)));
        vm.duration_ms = 10_000;
        let safe =
            self.dispatcher.upgrade().is_some_and(|d| d.targets(&inv.command).iter().all(|(_, r)| *r == Risk::Safe));
        if safe && source != UNKNOWN_SOURCE {
            let trust = format!("{kind}:{source}");
            vm.secondary = Some(self.again(inv, "command.trust.always", &[("__trust", trust.into())]));
        }
    }
}

impl FeedbackSink for HudRouter {
    fn progress(&self, run: u64, inv: &Invocation, u: &ProgressUpdate) {
        if !shows_hud(&inv.origin) && inv.origin != Origin::Settings {
            return;
        }
        let text = u.text.as_ref().map(|t| self.localizer.render(t)).unwrap_or_else(|| self.title(inv));
        self.shell.hud(HudVm {
            kind: HudKind::Progress,
            icon: "icon.command".into(),
            text,
            action: Some(ActionVm {
                label: self.localizer.text("command.run.cancel"),
                command: "command.run.cancel".into(),
                args_json: serde_json::json!({ "run": run }).to_string(),
            }),
            secondary: None,
            // 다음 보고가 없으면 스스로 사라진다.
            duration_ms: 4000,
            progress: u.fraction,
        });
    }

    fn done(&self, inv: &Invocation, feedback: Option<&Feedback>, undoable: bool) {
        // 설정 창의 조작은 화면에 바로 보이므로, 되돌릴 수 있는 것만 알린다.
        if !shows_hud(&inv.origin) && !(inv.origin == Origin::Settings && undoable) {
            return;
        }
        if let Some(f) = feedback {
            let mut f = f.clone();
            if undoable && f.action.is_none() && inv.origin != Origin::Hud {
                f.action = Some((LocalizedText::new("command.history.undo_action"), "command.history.undo".into()));
                let mut vm = self.vm(&f);
                vm.duration_ms = 2500;
                self.shell.hud(vm);
                return;
            }
            let mut vm = self.vm(&f);
            if undoable && inv.origin != Origin::Hud {
                // 결과를 보는 버튼이 이미 있으면 되돌리기는 둘째 버튼이다 (FR-ARC-066).
                vm.secondary = Some(ActionVm {
                    label: self.localizer.text("command.history.undo_action"),
                    command: "command.history.undo".into(),
                    args_json: "{}".into(),
                });
            }
            self.shell.hud(vm);
        }
    }

    fn failed(&self, inv: &Invocation, error: &CommandError) {
        // 명령줄 호출은 조용히 거부하지 않고, 사용자가 화면에서 허용할 수 있게 한다.
        let cli_denied =
            inv.origin == Origin::Cli && matches!(error, CommandError::Denied { .. } | CommandError::NeedsConfirmation);
        if !shows_hud(&inv.origin) && inv.origin != Origin::Settings && !cli_denied {
            return;
        }
        if matches!(error, CommandError::Ignored) {
            return;
        }
        let mut vm = HudVm {
            kind: HudKind::Error,
            icon: "icon.error".into(),
            text: self.localizer.render(&error.message()),
            action: None,
            secondary: None,
            duration_ms: 3000,
            progress: None,
        };
        match error {
            CommandError::NeedsConfirmation => {
                vm.kind = HudKind::Warning;
                vm.icon = "icon.warning".into();
                // 커맨드가 자기 문구를 두었으면 무엇을 하려는지 인자와 함께 보인다.
                let key = format!("cmd.{}.confirm", inv.command);
                let show = |v: &x_core::ArgValue| v.as_str().map_or_else(|| v.to_json().to_string(), String::from);
                let own = inv.args.iter().fold(LocalizedText::new(&key), |t, (k, v)| t.arg(k, show(v)));
                let text = self.localizer.render(&own);
                if text != key {
                    vm.text = text;
                }
                vm.action = Some(self.again(inv, "command.confirm.action", &[("__confirmed", true.into())]));
                vm.duration_ms = 6000;
                match (&inv.origin, &inv.context.client) {
                    (Origin::Url(source), _) => self.ask(&mut vm, inv, "command.confirm.url", "url", source),
                    (Origin::Cli, Some(c)) => self.ask(&mut vm, inv, "command.confirm.client", "client", c),
                    _ => {}
                }
            }
            // 허용 단추가 도움이 되는 것은 "먼저 허용해야 한다"는 거부뿐이다.
            CommandError::Denied { reason } if cli_denied && reason.key == "error.command.cli_not_allowed" => {
                vm.kind = HudKind::Warning;
                vm.icon = "icon.warning".into();
                vm.text =
                    self.localizer.render(&LocalizedText::new("command.trust.cli").arg("command", self.title(inv)));
                vm.action = Some(self.again(inv, "command.trust.allow", &[("__trust", "cli:".into())]));
                vm.duration_ms = 10_000;
            }
            CommandError::Unavailable {
                capability: x_pal::Capability::Blocked { remedy: x_pal::Remedy::GrantPermission(p), .. },
                ..
            } => {
                vm.kind = HudKind::Warning;
                vm.action = Some(ActionVm {
                    label: self.localizer.text("settings.permissions.open"),
                    command: "settings.permissions.show".into(),
                    args_json: serde_json::json!({ "permission": p.id() }).to_string(),
                });
                vm.duration_ms = 6000;
            }
            CommandError::ModuleDisabled { module } => {
                vm.kind = HudKind::Warning;
                vm.action = Some(ActionVm {
                    label: self.localizer.text("settings.module.enable_action"),
                    command: "settings.module.enable".into(),
                    args_json: serde_json::json!({ "module": module }).to_string(),
                });
                vm.duration_ms = 5000;
            }
            _ => {}
        }
        self.shell.hud(vm);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Weak;
    use x_i18n::{Catalog, Lang};
    use x_viewmodel::*;

    #[derive(Default)]
    struct Huds(parking_lot::Mutex<Vec<HudVm>>);

    impl ShellSink for Huds {
        fn palette(&self, _: PaletteVm) {}
        fn hud(&self, vm: HudVm) {
            self.0.lock().push(vm);
        }
        fn status_items(&self, _: StatusItemsVm) {}
        fn panel(&self, _: PanelVm) {}
        fn settings(&self, _: SettingsVm) {}
        fn safe_mode(&self, _: SafeModeVm) {}
        fn request(&self, _: ShellRequest) {}
    }

    #[test]
    fn fr_arc_066_result_button_and_undo_are_both_offered() {
        let shell = Arc::new(Huds::default());
        let hud = HudRouter {
            shell: shell.clone(),
            localizer: Arc::new(Localizer::new(Catalog::builtin(), Lang::Ko)),
            dispatcher: Weak::new(),
        };
        let inv = |o| Invocation::new("archive.extract.smart", o);
        let plain = Feedback::success("icon.archive", "a");
        let with = plain.clone().with_action("archive.hud.reveal", "archive.job.reveal");
        hud.done(&inv(Origin::Panel), Some(&with), true);
        hud.done(&inv(Origin::Panel), Some(&with), false);
        hud.done(&inv(Origin::Panel), Some(&plain), true);
        hud.done(&inv(Origin::Cli), Some(&with), true);
        let v = shell.0.lock();
        let cmds = |h: &HudVm| [&h.action, &h.secondary].map(|a| a.as_ref().map(|a| a.command.clone()));
        let (reveal, undo) = (Some("archive.job.reveal".to_string()), Some("command.history.undo".to_string()));
        assert_eq!(
            v.iter().map(cmds).collect::<Vec<_>>(),
            [[reveal.clone(), undo.clone()], [reveal, None], [undo, None]]
        );
    }
}
