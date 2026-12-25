//! 결과 피드백 → HUD (specs/10 §7.2).

use std::sync::{Arc, Weak};

use x_command::{Dispatcher, FeedbackSink};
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
        // 명령줄 호출은 조용히 거부하지 않고, 사용자가 화면에서 허용할 수 있게 한다.
        let cli_denied = inv.origin == Origin::Cli && matches!(error, CommandError::Denied { .. });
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
                if let Origin::Url(source) = &inv.origin {
                    vm.text = self.localizer.render(
                        &LocalizedText::new("command.confirm.url")
                            .arg("source", source)
                            .arg("command", self.title(inv)),
                    );
                    vm.duration_ms = 10_000;
                    // "항상 허용"은 안전한 커맨드에만 있다 (§4.5 표).
                    let safe = self
                        .dispatcher
                        .upgrade()
                        .is_some_and(|d| d.targets(&inv.command).iter().all(|(_, r)| *r == Risk::Safe));
                    if safe && source != UNKNOWN_SOURCE {
                        let trust = format!("url:{source}");
                        vm.secondary = Some(self.again(inv, "command.trust.always", &[("__trust", trust.into())]));
                    }
                }
            }
            CommandError::Denied { .. } if cli_denied => {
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
