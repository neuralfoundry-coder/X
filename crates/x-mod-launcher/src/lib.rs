//! 런처 모듈 (specs/01). M1 범위:
//!
//! - 팔레트 컨트롤러: 질의 세대, 루트·인자·하위 화면, 선택, 액션 패널 (FR-LAU-001–012, 060)
//! - 검색: 단계 점수 매처 + 프리컨시 + 학습, 한국어 검색 (FR-LAU-020–028, 030–036)
//! - 소스: 커맨드, 앱, 파일, 시스템 동작, 창 전환, 폴백 (FR-LAU-040–050)
//! - 클립보드 히스토리: 암호화 저장, 숨김·제외 앱 존중 (FR-LAU-070–081)
//! - 계산기: 산술, 단위, 날짜 (FR-LAU-100–103, 109)
//!
//! 스니펫·퀵링크 편집·범용 액션·환율은 M2다. 커맨드는 선언하되 `launcher.not_in_this_version`으로 답한다.
#![forbid(unsafe_code)]

pub mod calc;
pub mod clipboard;
pub mod config;
pub mod expand;
pub mod index;
mod instance;
pub mod matcher;
pub mod palette;
pub mod rates;
pub mod snippets;
pub mod usage;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use async_trait::async_trait;
use x_core::{
    ArgKind, ArgSpec, CommandSpec, LoadPolicy, ModuleContext, ModuleError, ModuleFactory, ModuleInstance,
    ModuleManifest, Risk,
};
use x_i18n::LocalizedText;
use x_pal::Permission;

pub use instance::LauncherInstance;

pub const MODULE_ID: &str = "launcher";

/// 선언만 하고 이번 판에서는 `Unavailable`을 돌려주는 커맨드.
pub const LATER: &[&str] = &[
    "launcher.snippets.show",
    "launcher.snippets.create",
    "launcher.snippets.pause",
    "launcher.selection.actions",
    "launcher.quicklink.open",
    "launcher.quicklink.create",
    "launcher.calculator.update-rates",
];

/// 런처 모듈 팩토리.
#[derive(Debug, Default)]
pub struct LauncherModule;

fn arg(name: &str, kind: ArgKind) -> ArgSpec {
    let mut a = ArgSpec::new(name, kind);
    a.label = LocalizedText::new(format!("launcher.arg.{name}"));
    a
}

fn query_arg() -> ArgSpec {
    arg("query", ArgKind::String)
}

fn enum_arg(name: &str, values: &[&str]) -> ArgSpec {
    arg(name, ArgKind::Enum { values: values.iter().map(|s| s.to_string()).collect() })
}

/// 커맨드 목록 (specs/01 §5).
pub fn commands() -> Vec<CommandSpec> {
    let c = CommandSpec::new;
    vec![
        c("launcher.palette.toggle", "icon.launcher.palette").keywords(&["launcher", "palette", "런처", "팔레트"]),
        c("launcher.palette.open", "icon.launcher.palette").arg(query_arg()),
        c("launcher.clipboard.show", "icon.launcher.clipboard")
            .arg(query_arg())
            .keywords(&["clipboard", "history", "클립보드", "복사"])
            .permission(Permission::Accessibility),
        c("launcher.clipboard.paste-plain", "icon.launcher.paste").permission(Permission::Accessibility),
        c("launcher.clipboard.pause", "icon.launcher.pause")
            .arg(arg("duration", ArgKind::Duration))
            .signals(&["launcher.clipboard.paused"]),
        c("launcher.clipboard.clear", "icon.launcher.trash")
            .arg(enum_arg("range", &["hour", "today", "all"]))
            .risk(Risk::Confirm),
        c("launcher.snippets.show", "icon.launcher.snippet").arg(query_arg()),
        c("launcher.snippets.create", "icon.launcher.snippet").arg(arg("text", ArgKind::String)),
        c("launcher.snippets.pause", "icon.launcher.pause")
            .arg(arg("duration", ArgKind::Duration))
            .signals(&["launcher.snippets.paused"]),
        c("launcher.files.search", "icon.launcher.file").arg(query_arg()).keywords(&["files", "find", "파일", "찾기"]),
        c("launcher.window.switch", "icon.launcher.window")
            .arg(query_arg())
            .keywords(&["windows", "switch", "창", "전환"]),
        c("launcher.selection.actions", "icon.launcher.actions").permission(Permission::Accessibility),
        c("launcher.quicklink.open", "icon.launcher.link")
            .arg(arg("name", ArgKind::String).required())
            .arg(query_arg()),
        c("launcher.quicklink.create", "icon.launcher.link").arg(arg("url", ArgKind::String)),
        c("launcher.calculator.update-rates", "icon.launcher.calc"),
        c("launcher.index.rebuild", "icon.launcher.refresh").arg(enum_arg("target", &["apps", "files", "all"])),
        c("launcher.history.clear", "icon.launcher.trash").risk(Risk::Confirm),
        c("launcher.system.lock", "icon.launcher.lock").keywords(&["lock", "잠금"]),
        c("launcher.system.sleep", "icon.launcher.sleep").keywords(&["sleep", "잠자기"]),
        c("launcher.system.mute", "icon.launcher.mute").keywords(&["mute", "음소거"]),
        c("launcher.system.restart", "icon.launcher.restart")
            .keywords(&["restart", "reboot", "재시동", "재부팅"])
            .risk(Risk::Confirm),
        c("launcher.system.shutdown", "icon.launcher.power")
            .keywords(&["shutdown", "power off", "종료"])
            .risk(Risk::Confirm),
        c("launcher.system.logout", "icon.launcher.logout")
            .keywords(&["logout", "log out", "로그아웃"])
            .risk(Risk::Confirm),
        c("launcher.system.empty-trash", "icon.launcher.trash").keywords(&["trash", "휴지통"]).risk(Risk::Confirm),
    ]
}

#[async_trait]
impl ModuleFactory for LauncherModule {
    fn manifest(&self) -> ModuleManifest {
        let mut m = ModuleManifest::new(MODULE_ID, "icon.launcher.palette");
        m.commands = commands();
        for c in &mut m.commands {
            c.planned = LATER.contains(&c.id.as_str());
        }
        m.permissions = vec![Permission::Accessibility];
        m.signals = vec!["launcher.palette.visible", "launcher.clipboard.paused", "launcher.snippets.paused"];
        m.load = LoadPolicy::EagerIf(config::eager_if);
        m
    }

    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        Ok(LauncherInstance::start(ctx).await)
    }
}
