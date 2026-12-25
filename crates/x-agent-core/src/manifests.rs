//! 코어가 직접 맡는 시스템 모듈(`command`, `settings`)의 매니페스트.

use x_core::*;

pub fn command_manifest() -> ModuleManifest {
    let mut m = ModuleManifest::new("command", "icon.command");
    m.system = true;
    m.load = LoadPolicy::Eager;
    m.signals = vec!["command.last.id", "command.secure-input.active"];
    m.commands = vec![
        CommandSpec::new("command.history.undo", "icon.command.undo").keywords(&["undo", "되돌리기", "실행 취소"]),
        CommandSpec::new("command.history.repeat", "icon.command").keywords(&["repeat", "반복"]),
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
        CommandSpec::new("command.radial.show", "icon.command").arg(ArgSpec::new("menu", ArgKind::String)).planned(),
        CommandSpec::new("command.macro.run", "icon.command")
            .arg(ArgSpec::new("name", ArgKind::String).required())
            .tier(Tier::Pro),
        CommandSpec::new("command.script.reload", "icon.command").planned(),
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
            .planned(),
        CommandSpec::new("settings.permissions.show", "icon.settings")
            .arg(ArgSpec::new("permission", ArgKind::String))
            .keywords(&["permissions", "권한"]),
        CommandSpec::new("settings.module.enable", "icon.settings").arg(module()),
        CommandSpec::new("settings.module.disable", "icon.settings").arg(module()),
        CommandSpec::new("settings.config.reveal", "icon.settings").keywords(&["config file", "설정 파일"]),
        CommandSpec::new("settings.config.edit", "icon.settings").arg(ArgSpec::new("key", ArgKind::String)),
        CommandSpec::new("settings.config.reload", "icon.settings"),
        // 모듈이 화면에서 만든 값(구역 세트 등)을 설정 파일에 남길 때만 쓴다.
        CommandSpec::new("settings.config.set", "icon.settings")
            .hidden()
            .arg(ArgSpec::new("key", ArgKind::String).required())
            .arg(ArgSpec::new("value", ArgKind::String).required()),
        CommandSpec::new("settings.config.reset", "icon.settings")
            .arg(ArgSpec::new("section", ArgKind::String))
            .risk(Risk::Confirm),
        CommandSpec::new("settings.diagnostics.export", "icon.settings").arg(ArgSpec::new("path", ArgKind::Path)),
        CommandSpec::new("settings.safe-mode.enter", "icon.warning").risk(Risk::Confirm),
        CommandSpec::new("settings.safe-mode.exit", "icon.settings").risk(Risk::Confirm),
        CommandSpec::new("settings.app.restart", "icon.system.restart").keywords(&["restart x", "다시 시작"]),
        CommandSpec::new("settings.app.quit", "icon.system.shutdown").risk(Risk::Confirm).keywords(&["quit x", "종료"]),
        CommandSpec::new("settings.update.check", "icon.settings").planned(),
        CommandSpec::new("settings.license.activate", "icon.settings")
            .arg(ArgSpec::new("key", ArgKind::String).required().sensitive())
            .planned(),
    ];
    m
}
