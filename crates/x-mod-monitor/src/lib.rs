//! 모니터 모듈 (specs/05). M1 범위: 핵심 지표(CPU, 메모리, 디스크, 네트워크, 배터리, 프로세스)와
//! 메뉴바 위젯, 대시보드 타일. 기록·알림·애니메이션·영수증은 다음 판에서 한다.
//!
//! 수요가 있는 그룹만 읽는다 (FR-MON-021). 위젯도 패널도 없으면 타이머가 없고 깨어나지 않는다.
#![forbid(unsafe_code)]
// `CmdResult`(x-core 계약 타입)의 오류가 크다. 모듈 쪽에서 줄일 수 없다.
#![allow(clippy::result_large_err)]

pub mod config;
mod instance;
pub mod metrics;
pub mod widgets;

use std::sync::Arc;

use async_trait::async_trait;
use x_core::{
    ArgKind, ArgSpec, CommandError, CommandSpec, LoadPolicy, ModuleContext, ModuleError,
    ModuleFactory, ModuleInstance, ModuleManifest, Risk, Tier,
};
use x_i18n::LocalizedText;
use x_pal::Capability;

pub use config::{Metric, MonitorConfig};
pub use instance::{BUS_DETAIL, BUS_STATUS, BUS_TILES, metric_json};

pub const MODULE_ID: &str = "monitor";
pub const STATE_OVERLAY: &str = "overlay";

/// 선언만 하고 이번 판에서는 `Unavailable`을 돌려주는 커맨드.
pub const LATER: &[&str] = &[
    "monitor.history.show",
    "monitor.history.export",
    "monitor.history.clear",
    "monitor.alert.edit",
    "monitor.alert.pause",
    "monitor.runner.toggle",
    "monitor.receipt.show",
];

pub fn not_in_this_version() -> CommandError {
    CommandError::Unavailable {
        reason: LocalizedText::new("monitor.not_in_this_version"),
        capability: Capability::unsupported("monitor.not_in_this_version"),
    }
}

/// 모니터 모듈 팩토리.
#[derive(Debug, Default)]
pub struct MonitorModule;

fn arg(name: &str, kind: ArgKind) -> ArgSpec {
    let mut a = ArgSpec::new(name, kind);
    a.label = LocalizedText::new(format!("monitor.arg.{name}"));
    a
}

fn enum_kind(values: &[&str]) -> ArgKind {
    ArgKind::Enum {
        values: values.iter().map(|s| s.to_string()).collect(),
    }
}

fn metric_kind() -> ArgKind {
    enum_kind(&Metric::ALL.map(|m| m.id()))
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("monitor.panel.toggle", "icon.monitor"),
        CommandSpec::new("monitor.detail.show", "icon.monitor")
            .arg(arg("metric", metric_kind()).required()),
        CommandSpec::new("monitor.widget.toggle", "icon.monitor")
            .arg(arg("metric", metric_kind()).required())
            .undoable(),
        CommandSpec::new("monitor.widget.set-style", "icon.monitor")
            .arg(arg("metric", metric_kind()).required())
            .arg(arg("style", enum_kind(&["text", "bar", "sparkline"])).required())
            .undoable(),
        CommandSpec::new("monitor.sampling.set-interval", "icon.monitor")
            .arg(arg("interval", ArgKind::Duration).required())
            .undoable(),
        CommandSpec::new("monitor.sampling.pause", "icon.monitor")
            .arg(arg("duration", ArgKind::Duration)),
        CommandSpec::new("monitor.snapshot.get", "icon.monitor").arg(arg(
            "metrics",
            ArgKind::List {
                item: Box::new(metric_kind()),
            },
        )),
        CommandSpec::new("monitor.process.show", "icon.monitor.process")
            .arg(arg("sort", enum_kind(&["cpu", "memory"]))),
        CommandSpec::new("monitor.process.quit", "icon.monitor.process")
            .arg(arg("process", ArgKind::String).required())
            .risk(Risk::Confirm),
        CommandSpec::new("monitor.process.force-quit", "icon.monitor.process")
            .arg(arg("process", ArgKind::String).required())
            .risk(Risk::Confirm),
        CommandSpec::new("monitor.history.show", "icon.monitor.history")
            .arg(arg("metric", metric_kind()))
            .arg(arg("range", enum_kind(&["1h", "24h", "30d"]))),
        CommandSpec::new("monitor.history.export", "icon.monitor.history")
            .arg(arg("format", enum_kind(&["csv", "json"])).required())
            .arg(arg("range", enum_kind(&["1h", "24h", "30d"])).required())
            .arg(arg(
                "metrics",
                ArgKind::List {
                    item: Box::new(metric_kind()),
                },
            ))
            .arg(arg("path", ArgKind::Path))
            .tier(Tier::Pro),
        CommandSpec::new("monitor.history.clear", "icon.monitor.history").risk(Risk::Confirm),
        CommandSpec::new("monitor.alert.edit", "icon.monitor.alert").tier(Tier::Pro),
        CommandSpec::new("monitor.alert.pause", "icon.monitor.alert")
            .arg(arg("duration", ArgKind::Duration))
            .tier(Tier::Pro),
        CommandSpec::new("monitor.runner.toggle", "icon.monitor.runner"),
        CommandSpec::new("monitor.receipt.show", "icon.monitor.receipt"),
    ]
}

/// 메뉴바 위젯을 표시 중이면 시작 시 즉시 로드 (specs/05 로드 방식).
fn eager_if(v: &toml::Value) -> bool {
    MonitorConfig::parse(v)
        .map(|c| c.any_widget_enabled())
        .unwrap_or(true)
}

#[async_trait]
impl ModuleFactory for MonitorModule {
    fn manifest(&self) -> ModuleManifest {
        let mut m = ModuleManifest::new(MODULE_ID, "icon.monitor");
        m.commands = commands();
        m.signals = vec![
            "monitor.cpu.percent",
            "monitor.memory.percent",
            "monitor.memory.pressure",
            "monitor.disk.free-percent",
            "monitor.network.down-rate",
            "monitor.network.up-rate",
        ];
        m.load = LoadPolicy::EagerIf(eager_if);
        m
    }

    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        instance::MonitorInstance::start(ctx).await
    }
}
