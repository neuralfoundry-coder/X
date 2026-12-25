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
    /// 되돌리기 단축키의 표시 글자. 단축키 표가 바뀔 때마다 고친다.
    pub undo_key: parking_lot::RwLock<Option<String>>,
}

/// 다른 프로그램이 민감한 신호와 규칙 기록을 읽어도 되는지 묻는 자리.
pub const READ_PRIVATE: &str = "context.signal.read";
/// "항상 허용"을 권하지 않는 커맨드 (specs/11 §5, specs/10 §8.8).
const ALWAYS_ASK: [&str; 3] = ["settings.app.uninstall", "settings.license.deactivate", "settings.config.set"];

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
    /// 이 호출이 받은 파일 경로. 프리셋처럼 감싼 것은 안쪽 커맨드의 것까지 본다.
    fn paths(&self, inv: &Invocation) -> Vec<String> {
        let Some(d) = self.dispatcher.upgrade() else { return vec![] };
        let targets = d.targets_with_args(&inv.command, &inv.args);
        let reg = d.registry();
        let of = |id: &x_core::CommandId, args: &x_core::ArgValues| {
            reg.get(id).map(|e| x_command::given_paths(&e.spec, args)).unwrap_or_default()
        };
        targets.iter().flat_map(|(id, args, _)| of(id, args)).collect()
    }

    /// 확인 문구에 적을 경로와 선택지. 목록이 길면 앞의 셋만 적고 몇 개가 더 있는지 밝힌다.
    /// 놓을 자리(`dest`)처럼 하나짜리 경로는 긴 목록에 묻히지 않게 줄을 나눈다.
    fn details(&self, inv: &Invocation) -> Vec<String> {
        use x_core::{ArgKind, ArgValue};
        const SHOWN: usize = 3;
        let Some(d) = self.dispatcher.upgrade() else { return vec![] };
        let targets = d.targets_with_args(&inv.command, &inv.args);
        let reg = d.registry();
        let mut out = Vec::new();
        for (id, args, _) in &targets {
            let Some(e) = reg.get(id) else { continue };
            for a in e.spec.args.iter().filter(|a| !a.sensitive) {
                let Some(v) = args.get(&a.name) else { continue };
                let one = x_core::CommandSpec { args: vec![a.clone()], ..e.spec.clone() };
                let paths = x_command::given_paths(&one, args);
                if !paths.is_empty() {
                    let mut t = paths.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
                    if paths.len() > SHOWN {
                        let more = LocalizedText::new("command.confirm.more").arg("n", paths.len() - SHOWN);
                        t = format!("{t} {}", self.localizer.render(&more));
                    }
                    out.push(self.localizer.render(&LocalizedText::new("command.confirm.paths").arg("paths", t)));
                    continue;
                }
                // 덮어쓰기나 원본 지우기처럼 결과를 바꾸는 선택도 보인다.
                let value = match (&a.kind, v) {
                    (ArgKind::Bool, ArgValue::Bool(true)) => None,
                    (ArgKind::Enum { .. }, ArgValue::Str(s)) => Some(s),
                    _ => continue,
                };
                let label = self.localizer.render(&a.label);
                out.push(value.map_or(label.clone(), |v| format!("{label}: {v}")));
            }
        }
        out
    }

    /// 확인하고 실행하는 HUD로 바꾼다. 안전한 커맨드이고 출처를 알면 "항상 허용"도 준다 (§4.5 표).
    /// `detail`은 커맨드가 스스로 적은 문구(무엇을 어떻게 바꾸는지)로, 누가 부르는지 뒤에 붙인다.
    fn ask(&self, vm: &mut HudVm, inv: &Invocation, detail: Option<String>, text: &str, kind: &str, source: &str) {
        let who = LocalizedText::new(text).arg("source", source).arg("command", self.title(inv));
        let mut lines = vec![self.localizer.render(&who)];
        lines.extend(detail);
        lines.extend(self.details(inv));
        vm.text = lines.join("\n");
        vm.duration_ms = 10_000;
        let safe =
            self.dispatcher.upgrade().is_some_and(|d| d.targets(&inv.command).iter().all(|(_, r)| *r == Risk::Safe));
        // 허용은 커맨드에 묶인다. 경로를 받는 호출은 다음에 어떤 경로가 올지 모르므로 권하지 않는다.
        let always = (safe && source != UNKNOWN_SOURCE && self.paths(inv).is_empty())
            .then(|| self.again(inv, "command.trust.always", &[("__trust", format!("{kind}:{source}").into())]))
            .filter(|_| !ALWAYS_ASK.contains(&inv.command.as_str()));
        if inv.command.as_str() == READ_PRIVATE {
            // 읽기는 이 자리에서 돌려줄 수 없다. 허용하고 다시 부르게 한다.
            (vm.action, vm.secondary) = (always, None);
        } else {
            vm.secondary = always;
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
                if let (Some(b), Some(k)) = (vm.action.as_mut(), self.undo_key.read().as_ref()) {
                    b.label = format!("{} {k}", b.label);
                }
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
        if matches!(error, CommandError::Ignored) || inv.context.shows_errors && !error.needs_hud() {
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
                let own = Some(self.localizer.render(&own)).filter(|t| *t != key);
                if let Some(t) = &own {
                    vm.text = t.clone();
                }
                vm.action = Some(self.again(inv, "command.confirm.action", &[("__confirmed", true.into())]));
                vm.duration_ms = 6000;
                match (&inv.origin, &inv.context.client) {
                    (Origin::Url(source), _) => self.ask(&mut vm, inv, own, "command.confirm.url", "url", source),
                    (Origin::Cli, Some(c)) => self.ask(&mut vm, inv, own, "command.confirm.client", "client", c),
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
            undo_key: Default::default(),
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
