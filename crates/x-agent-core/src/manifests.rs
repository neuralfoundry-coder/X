//! 코어가 직접 맡는 시스템 모듈(`command`, `settings`)의 매니페스트.

use x_core::*;

/// 규칙과 매크로가 부를 수 없는 커맨드. 사람이 화면에서만 한다 (specs/11 §5).
pub const BY_HAND: [&str; 2] = ["settings.license.deactivate", "settings.app.uninstall"];

/// 다른 커맨드를 대신 부르는 것. 바깥에서는 허용을 받아야 한다.
fn relays(mut c: CommandSpec) -> CommandSpec {
    c.uses_os_grants = true;
    c
}

pub fn command_manifest() -> ModuleManifest {
    let mut m = ModuleManifest::new("command", "icon.command");
    m.system = true;
    m.load = LoadPolicy::Eager;
    m.signals = vec!["command.last.id", "command.secure-input.active"];
    m.commands = vec![
        relays(CommandSpec::new("command.history.undo", "icon.command.undo").keywords(&[
            "undo",
            "되돌리기",
            "실행 취소",
        ])),
        relays(CommandSpec::new("command.history.repeat", "icon.command").keywords(&["repeat", "반복"])),
        CommandSpec::new("command.history.show", "icon.command").keywords(&["activity", "기록"]),
        CommandSpec::new("command.keymap.show", "icon.command").keywords(&["shortcuts", "cheatsheet", "단축키"]),
        CommandSpec::new("command.keymap.edit", "icon.command")
            .arg(ArgSpec::new("command", ArgKind::String))
            .keywords(&["shortcuts", "단축키 설정"]),
        CommandSpec::new("command.hotkeys.pause", "icon.command")
            .arg(ArgSpec::new("duration", ArgKind::Duration))
            .keywords(&["pause", "일시 정지"]),
        CommandSpec::new("command.palette.toggle", "icon.launcher").concurrency(Concurrency::Ignore),
        CommandSpec::new("command.panel.toggle", "icon.x")
            .arg(ArgSpec::new("tile", ArgKind::String))
            .concurrency(Concurrency::Ignore),
        CommandSpec::new("command.radial.show", "icon.command").arg(ArgSpec::new("menu", ArgKind::String)),
        CommandSpec::new("command.radial.choose", "icon.command")
            .hidden()
            .arg(ArgSpec::new("generation", ArgKind::Int { min: Some(0), max: None }).required())
            .arg(ArgSpec::new("item", ArgKind::Int { min: Some(0), max: Some(7) })),
        CommandSpec::new("command.macro.run", "icon.command")
            .arg(ArgSpec::new("name", ArgKind::String).required())
            .tier(Tier::Pro),
        CommandSpec::new("command.script.reload", "icon.command"),
        CommandSpec {
            hidden: true,
            ..CommandSpec::new("command.run.cancel", "icon.command")
                .arg(ArgSpec::new("run", ArgKind::Int { min: Some(1), max: None }).required())
        },
    ];
    m
}

pub fn settings_manifest() -> ModuleManifest {
    let mut m = ModuleManifest::new("settings", "icon.settings");
    m.system = true;
    m.load = LoadPolicy::Eager;
    let module = || {
        ArgSpec::new(
            "module",
            ArgKind::Enum {
                values: ["launcher", "window", "power", "input", "monitor", "menubar", "capture", "archive"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            },
        )
        .required()
    };
    m.signals = vec![
        "settings.safe-mode.active",
        "settings.update.available",
        "settings.sync.state",
        "settings.permissions.blocked",
        "core.license.pro",
    ];
    let hidden = |id: &str| CommandSpec { hidden: true, ..CommandSpec::new(id, "icon.settings") };
    // 모듈이 설정 파일과 프리셋을 쓰는 통로. 코어 내부 호출만 받는다.
    let internal = |id: &str, args: &[&str]| {
        let mut c = CommandSpec::new(id, "icon.settings");
        c.args = args.iter().map(|a| ArgSpec::new(a, ArgKind::String)).collect();
        c.hidden = true;
        c
    };
    m.commands = vec![
        internal("settings.preset.bind", &["name", "title", "command", "args", "chord"]),
        CommandSpec::new("settings.window.open", "icon.settings")
            .arg(ArgSpec::new("path", ArgKind::String))
            .keywords(&["settings", "preferences", "설정", "환경설정"]),
        CommandSpec::new("settings.onboarding.start", "icon.settings")
            .arg(ArgSpec::new("step", ArgKind::String))
            .keywords(&["onboarding", "setup", "처음 설정"]),
        CommandSpec::new("settings.import.start", "icon.settings")
            .arg(ArgSpec::new("app", ArgKind::String))
            .arg(ArgSpec::new("file", ArgKind::Path))
            .keywords(&["import", "migrate", "가져오기", "옮기기"]),
        hidden("settings.import.apply").undoable(),
        CommandSpec::new("settings.backup.restore", "icon.settings")
            .arg(ArgSpec::new("id", ArgKind::String))
            .arg(ArgSpec::new("file", ArgKind::String))
            .risk_when("id", RiskWhen::Given, Risk::Confirm)
            .undoable()
            .keywords(&["backup", "restore", "백업", "복원"]),
        hidden("settings.backup.conflicts"),
        CommandSpec::new("settings.bundle.export", "icon.settings")
            .arg(ArgSpec::new("path", ArgKind::Path))
            .arg(ArgSpec::new("files", ArgKind::List { item: Box::new(ArgKind::String) }))
            .keywords(&["export", "내보내기"]),
        // 언제나 미리보기를 먼저 연다. 적용은 그 화면에서만 한다.
        CommandSpec::new("settings.bundle.import", "icon.settings")
            .arg(ArgSpec::new("path", ArgKind::Path))
            .arg(ArgSpec::new("url", ArgKind::String))
            .keywords(&["import", "가져오기"]),
        CommandSpec::new("settings.sync.now", "icon.settings").tier(Tier::Pro).keywords(&["sync", "동기화"]),
        CommandSpec::new("settings.sync.pause", "icon.settings")
            .arg(ArgSpec::new("duration", ArgKind::Duration))
            .tier(Tier::Pro)
            .keywords(&["sync", "동기화"]),
        CommandSpec::new("settings.data.clear", "icon.settings")
            .arg(
                ArgSpec::new("kind", ArgKind::Enum { values: crate::data::KINDS.map(String::from).to_vec() })
                    .required(),
            )
            .risk(Risk::Confirm)
            .keywords(&["clear", "지우기"]),
        // 되돌릴 것과 지울 것의 목록이 곧 확인 화면이라, 커맨드만으로는 아무것도 지우지 않는다.
        CommandSpec::new("settings.app.uninstall", "icon.warning").keywords(&["uninstall", "remove", "제거"]),
        hidden("settings.permissions.check"),
        hidden("settings.update.rollback").risk(Risk::Confirm),
        CommandSpec::new("settings.update.install", "icon.settings").arg(ArgSpec::new("later", ArgKind::Bool)),
        CommandSpec::new("settings.license.deactivate", "icon.settings").hidden().risk(Risk::Confirm),
        CommandSpec::new("settings.permissions.show", "icon.settings")
            .arg(ArgSpec::new("permission", ArgKind::String))
            .keywords(&["permissions", "권한"]),
        CommandSpec::new("settings.module.enable", "icon.settings").arg(module()).undoable(),
        CommandSpec::new("settings.module.disable", "icon.settings").arg(module()).undoable(),
        CommandSpec::new("settings.config.reveal", "icon.settings").keywords(&["config file", "설정 파일"]),
        CommandSpec::new("settings.config.edit", "icon.settings")
            .arg(ArgSpec::new("key", ArgKind::String))
            .arg(ArgSpec::new("issue", ArgKind::Int { min: Some(0), max: Some(u32::MAX as i64) })),
        CommandSpec::new("settings.config.reload", "icon.settings"),
        CommandSpec::new("settings.extensions.reload", "icon.app").keywords(&["extension", "확장"]),
        CommandSpec::new("settings.extensions.reveal", "icon.app").keywords(&["extension", "확장"]),
        // 막힌 능력을 푸는 곳을 연다. 화면의 해결 버튼이 부른다 (FR-SET-055).
        CommandSpec::new("settings.capability.fix", "icon.settings")
            .hidden()
            .arg(ArgSpec::new("name", ArgKind::String).required()),
        // 모듈이 화면에서 만든 값(구역 세트 등)과, 다른 프로그램이 청해 사용자가 확인한 값을 쓴다.
        CommandSpec::new("settings.config.set", "icon.settings")
            .hidden()
            .arg(ArgSpec::new("key", ArgKind::String).required())
            .arg(ArgSpec::new("value", ArgKind::String).required())
            .arg(ArgSpec::new("target", ArgKind::String)),
        CommandSpec::new("settings.config.reset", "icon.settings")
            .arg(ArgSpec::new("section", ArgKind::String))
            .risk(Risk::Confirm)
            .undoable(),
        CommandSpec::new("settings.terms.show", "icon.settings").keywords(&["terms", "agreement", "이용약관", "책임"]),
        CommandSpec::new("settings.notices.show", "icon.settings").keywords(&["license", "open source", "라이선스"]),
        CommandSpec::new("settings.diagnostics.export", "icon.settings").arg(ArgSpec::new("path", ArgKind::Path)),
        CommandSpec::new("settings.safe-mode.enter", "icon.warning").risk(Risk::Confirm),
        CommandSpec::new("settings.safe-mode.exit", "icon.settings").risk(Risk::Confirm),
        CommandSpec::new("settings.app.restart", "icon.system.restart").keywords(&["restart x", "다시 시작"]),
        CommandSpec::new("settings.app.quit", "icon.system.shutdown").risk(Risk::Confirm).keywords(&["quit x", "종료"]),
        CommandSpec::new("settings.update.check", "icon.settings").keywords(&["update", "업데이트"]),
        CommandSpec::new("settings.license.activate", "icon.settings")
            .hidden()
            .arg(ArgSpec::new("key", ArgKind::String).required().sensitive())
            .keywords(&["license", "pro", "라이선스"]),
    ];
    m
}
