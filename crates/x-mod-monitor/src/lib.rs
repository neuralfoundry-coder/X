//! 모니터 모듈 (specs/05): 지표, 메뉴바 위젯, 상세 패널, 기록, 알림, 프로세스, 애니메이션 아이콘, 영수증.
//!
//! OS는 공유 샘플러(`x_core::sampler`)로만 읽는다. 수요가 있는 그룹만 읽는다 (FR-MON-021). 위젯도 패널도 없으면 타이머가 없고 깨어나지 않는다.
#![forbid(unsafe_code)]
// `CmdResult`(x-core 계약 타입)의 오류가 크다. 모듈 쪽에서 줄일 수 없다.
#![allow(clippy::result_large_err)]

mod actions;
pub mod alerts;
mod browse;
pub mod config;
pub mod files;
pub mod history;
mod instance;
pub mod metrics;
pub mod receipt;
pub mod runner;
pub mod sensors;
pub mod sheets;
pub mod widgets;

pub use instance::CYCLE_WANTED;
use std::sync::Arc;

use async_trait::async_trait;
use x_core::{
    ArgKind, ArgSpec, CommandSpec, LoadPolicy, ModuleContext, ModuleError, ModuleFactory, ModuleInstance,
    ModuleManifest, Risk, Tier,
};
use x_i18n::LocalizedText;

pub use config::{Metric, MonitorConfig};
pub use instance::{ARGS_PROCESS, BUS_STATUS, BUS_TILES, SIGNAL_ALERTS, metric_json};

pub const MODULE_ID: &str = "monitor";
pub const STATE_OVERLAY: &str = "overlay";

/// 내보내는 신호 (specs/05 §9).
pub const SIGNALS: [&str; 12] = [
    "monitor.cpu.percent",
    "monitor.memory.percent",
    "monitor.memory.pressure",
    "monitor.disk.free-percent",
    "monitor.network.down-rate",
    "monitor.network.up-rate",
    "monitor.gpu.percent",
    "monitor.temp.cpu",
    "monitor.temp.gpu",
    "monitor.fan.rpm",
    "monitor.power.watts",
    SIGNAL_ALERTS,
];

/// 모니터 모듈 팩토리.
#[derive(Debug, Default)]
pub struct MonitorModule;

fn arg(name: &str, kind: ArgKind) -> ArgSpec {
    let mut a = ArgSpec::new(name, kind);
    a.label = LocalizedText::new(format!("monitor.arg.{name}"));
    a
}

fn enum_kind(values: &[&str]) -> ArgKind {
    ArgKind::Enum { values: values.iter().map(|s| s.to_string()).collect() }
}

fn metric_kind() -> ArgKind {
    enum_kind(&Metric::ALL.map(|m| m.id()))
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("monitor.panel.toggle", "icon.monitor"),
        CommandSpec::new("monitor.detail.show", "icon.monitor").arg(arg("metric", metric_kind()).required()),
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
        CommandSpec::new("monitor.sampling.pause", "icon.monitor").arg(arg("duration", ArgKind::Duration)),
        CommandSpec::new("monitor.snapshot.get", "icon.monitor")
            .arg(arg("metrics", ArgKind::List { item: Box::new(metric_kind()) })),
        CommandSpec::new("monitor.process.show", "icon.monitor.process")
            .arg(arg("sort", enum_kind(&["cpu", "memory"]))),
        CommandSpec::new("monitor.process.quit", "icon.monitor.process")
            .arg(arg("process", ArgKind::String).required())
            .arg(arg("started", ArgKind::Int { min: None, max: None }))
            .risk(Risk::Confirm),
        CommandSpec::new("monitor.process.force-quit", "icon.monitor.process")
            .arg(arg("process", ArgKind::String).required())
            .arg(arg("started", ArgKind::Int { min: None, max: None }))
            .risk(Risk::Confirm),
        CommandSpec::new("monitor.history.show", "icon.monitor.history")
            .arg(arg("metric", metric_kind()))
            .arg(arg("range", enum_kind(&["5m", "1h", "24h", "30d"]))),
        CommandSpec::new("monitor.history.export", "icon.monitor.history")
            .guarded()
            .arg(arg("format", enum_kind(&["csv", "json"])).required())
            .arg(arg("range", enum_kind(&["1h", "24h", "30d"])).required())
            .arg(arg("metrics", ArgKind::List { item: Box::new(metric_kind()) }))
            .arg(arg("path", ArgKind::Path))
            .tier(Tier::Pro),
        CommandSpec::new("monitor.history.clear", "icon.monitor.history").risk(Risk::Confirm),
        CommandSpec::new("monitor.alert.edit", "icon.monitor.alert").tier(Tier::Pro),
        CommandSpec::new("monitor.alert.pause", "icon.monitor.alert")
            .arg(arg("duration", ArgKind::Duration))
            .tier(Tier::Pro),
        CommandSpec::new("monitor.runner.toggle", "icon.monitor.runner"),
        CommandSpec::new("monitor.receipt.show", "icon.monitor.receipt"),
        CommandSpec::new("monitor.files.find", "icon.monitor.files")
            .arg(arg("volume", ArgKind::String))
            .arg(arg("query", ArgKind::String))
            .arg(arg("kind", enum_kind(files::KindFilter::IDS)))
            .arg(arg("min-size", ArgKind::Int { min: Some(0), max: Some(1_000_000_000) }))
            .arg(arg("age", enum_kind(files::Age::IDS)))
            .arg(arg("sort", enum_kind(&files::Sort::ALL.map(|s| s.0))))
            .arg(arg("hidden", ArgKind::Bool))
            .arg(arg("limit", ArgKind::Int { min: Some(1), max: Some(1000) })),
        CommandSpec::new("monitor.files.trash", "icon.monitor.files")
            .guarded()
            .arg(arg("paths", ArgKind::List { item: Box::new(ArgKind::Path) }).required())
            .risk(Risk::Confirm),
        CommandSpec::new(browse::INTENT, "icon.monitor.files")
            .arg(arg("sheet", ArgKind::String))
            .arg(arg("id", ArgKind::String).required())
            .arg(arg("value", ArgKind::String).sensitive())
            .hidden(),
        CommandSpec::new(sheets::INTENT, "icon.monitor")
            .arg(arg("sheet", ArgKind::String))
            .arg(arg("id", ArgKind::String).required())
            .arg(arg("value", ArgKind::String).sensitive())
            .hidden(),
    ]
}

/// 위젯·활성 알림·"항상 기록"·애니메이션이 있으면 시작 시 즉시 로드 (specs/05 로드 방식).
fn eager_if(v: &toml::Value) -> bool {
    MonitorConfig::parse(v).map(|c| c.needs_eager()).unwrap_or(true)
}

#[async_trait]
impl ModuleFactory for MonitorModule {
    fn manifest(&self) -> ModuleManifest {
        let mut m = ModuleManifest::new(MODULE_ID, "icon.monitor");
        m.commands = commands();
        m.signals = SIGNALS.to_vec();
        m.load = LoadPolicy::EagerIf(eager_if);
        m.tiles = widgets::tile_specs();
        m
    }

    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        instance::MonitorInstance::start(ctx).await
    }
}
