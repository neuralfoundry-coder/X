//! 결과 피드백 → HUD (specs/10 §7.2).

use std::sync::Arc;

use x_command::FeedbackSink;
use x_core::{CommandError, Feedback, FeedbackKind, Invocation, Localizer, Origin};
use x_i18n::LocalizedText;
use x_viewmodel::{ActionVm, HudKind, HudVm, ShellSink};

pub struct HudRouter {
    pub shell: Arc<dyn ShellSink>,
    pub localizer: Arc<Localizer>,
}

/// 이 표면에서 HUD를 띄우는가. 규칙·CLI·내부 호출은 활동 기록에만 남긴다.
fn shows_hud(o: &Origin) -> bool {
    matches!(o, Origin::Hotkey | Origin::Palette | Origin::Panel | Origin::Hud | Origin::Url(_))
}

impl HudRouter {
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
            duration_ms: if f.action.is_some() { 5000 } else { 1500 },
            progress: None,
        }
    }
}

impl FeedbackSink for HudRouter {
    fn done(&self, inv: &Invocation, feedback: Option<&Feedback>, undoable: bool) {
        if !shows_hud(&inv.origin) {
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
            self.show(&f);
        }
    }

    fn failed(&self, inv: &Invocation, error: &CommandError) {
        if !shows_hud(&inv.origin) && inv.origin != Origin::Settings {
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
            duration_ms: 3000,
            progress: None,
        };
        match error {
            CommandError::NeedsConfirmation => {
                vm.kind = HudKind::Warning;
                vm.icon = "icon.warning".into();
                let mut args = serde_json::Map::new();
                for (k, v) in &inv.args {
                    args.insert(k.clone(), v.to_json());
                }
                args.insert("__confirmed".into(), serde_json::Value::Bool(true));
                vm.action = Some(ActionVm {
                    label: self.localizer.text("command.confirm.action"),
                    command: inv.command.to_string(),
                    args_json: serde_json::Value::Object(args).to_string(),
                });
                vm.duration_ms = 6000;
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
