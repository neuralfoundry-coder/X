//! 입력 모듈 (specs/07). 스크롤 방향·부드러운 스크롤·포인터 속도와 가속을 스킴으로 정한다.
//!
//! 훅 콜백 안의 판정(비상 해제, 정지 감지 통과 포함)은 `x_pal::input::HookCore`에 있다.
//! 이 모듈은 설정을 판정 테이블로 컴파일해 `InputService::set_transform`로 넘기고,
//! 훅이 보낸 메시지(부드러운 스크롤, 비상 해제, 훅 재설치)를 처리한다.
#![forbid(unsafe_code)]
// `CmdResult`(x-core 계약 타입)의 오류가 크다. 모듈 쪽에서 줄일 수 없다.
#![allow(clippy::result_large_err)]

pub mod action;
pub mod config;
pub mod import;
mod instance;
mod pointer;
pub mod scheme;
pub mod smooth;
pub mod synth;
mod write;

use std::sync::Arc;

use async_trait::async_trait;
use x_core::{
    ArgKind, ArgSpec, CommandSpec, LoadPolicy, ModuleContext, ModuleError, ModuleFactory, ModuleInstance,
    ModuleManifest, RecoveryContext, RecoveryReason,
};
use x_i18n::LocalizedText;
use x_pal::Permission;

pub use instance::SafetyState;
pub use pointer::restore_pointer;

pub const MODULE_ID: &str = "input";
pub const SIGNAL_STATE: &str = "input.transform.state";
pub const SIGNAL_MOUSE: &str = "input.mouse.connected";
/// 스크롤이나 포인터를 실제로 바꾸는 중인가. X 아이콘의 상태 표시가 쓴다 (FR-MNB-007).
pub const SIGNAL_TRANSFORMING: &str = "ui.input.transforming";
/// 상태 저장소 키: 비상 해제·자동 차단 상태 (재시작을 넘어 유지, FR-INP-063).
pub const STATE_SAFETY: &str = "safety";
/// 상태 저장소 키: 예전 판이 커맨드로 바꾼 설정을 두던 곳. 시작할 때 설정 파일로 옮긴다.
pub const STATE_OVERLAY: &str = "overlay";
/// 복구 장부 종류: OS 포인터 설정의 원래 값 (FR-INP-045).
pub const LEDGER_POINTER: &str = "pointer";

/// 입력 모듈 팩토리.
#[derive(Debug, Default)]
pub struct InputModule;

fn arg(name: &str, kind: ArgKind) -> ArgSpec {
    let mut a = ArgSpec::new(name, kind);
    a.label = LocalizedText::new(format!("input.arg.{name}"));
    a
}

fn enum_kind(values: &[&str]) -> ArgKind {
    ArgKind::Enum { values: values.iter().map(|s| s.to_string()).collect() }
}

pub fn commands() -> Vec<CommandSpec> {
    let scheme = || arg("scheme", ArgKind::String);
    vec![
        CommandSpec::new("input.transform.toggle", "icon.input.transform")
            .arg(arg("on", ArgKind::Bool))
            .undoable()
            .signals(&[SIGNAL_STATE]),
        CommandSpec::new("input.transform.resume", "icon.input.resume").signals(&[SIGNAL_STATE]),
        CommandSpec::new("input.smooth.toggle", "icon.input.smooth")
            .arg(arg("on", ArgKind::Bool))
            .arg(scheme())
            .undoable(),
        CommandSpec::new("input.direction.set", "icon.input.direction")
            .arg(arg("direction", enum_kind(&["system", "natural", "standard"])).required())
            .arg(scheme())
            .undoable(),
        CommandSpec::new("input.pointer.set", "icon.input.pointer")
            .arg(arg("speed", ArgKind::Float { min: Some(0.0), max: Some(1.0) }))
            .arg(arg("acceleration", ArgKind::Bool))
            .arg(scheme())
            .undoable(),
        CommandSpec::new("input.scheme.toggle", "icon.input.scheme")
            .arg(arg("name", ArgKind::String).required())
            .arg(arg("on", ArgKind::Bool))
            .undoable(),
        CommandSpec::new("input.scheme.show", "icon.input.scheme"),
        CommandSpec::new("input.exception.toggle", "icon.input.exception").arg(arg("app", ArgKind::String)).undoable(),
        // 버튼에 다른 커맨드를 맡길 수 있다. 그러면 나중에 사용자가 누른 것으로 실행된다.
        CommandSpec::new("input.button.set", "icon.input")
            .guarded()
            .arg(arg("button", ArgKind::String).required())
            .arg(arg("action", ArgKind::String).required())
            .arg(scheme())
            .undoable(),
        CommandSpec::new("input.device.list", "icon.input.device"),
        CommandSpec::new("input.device.alias", "icon.input.device")
            .arg(arg("device", ArgKind::String).required())
            .arg(arg("alias", ArgKind::String))
            .undoable(),
        CommandSpec::new("input.device.forget", "icon.input.device").arg(arg("device", ArgKind::String).required()),
    ]
}

#[async_trait]
impl ModuleFactory for InputModule {
    fn manifest(&self) -> ModuleManifest {
        let mut m = ModuleManifest::new(MODULE_ID, "icon.input");
        m.commands = commands();
        m.permissions = vec![Permission::InputMonitoring, Permission::Accessibility];
        m.signals = vec![SIGNAL_STATE, SIGNAL_MOUSE];
        m.load = LoadPolicy::Eager;
        m
    }

    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        instance::InputInstance::start(ctx).await
    }

    /// 장부만으로 OS 포인터 설정을 되돌린다 (FR-INP-045).
    async fn recover(&self, ctx: RecoveryContext, _reason: RecoveryReason) -> Result<(), ModuleError> {
        let platform = ctx.platform.clone();
        let ledger = ctx.ledger.clone();
        tokio::task::spawn_blocking(move || restore_pointer(&platform, ledger.as_ref()))
            .await
            .map_err(|e| ModuleError::Other(e.to_string()))?
            .map_err(|e| ModuleError::Other(e.to_string()))
    }
}
