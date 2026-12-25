//! 메뉴바 모듈 (specs/03).
//!
//! 안정 코어다. 어떤 OS에서 도는지 모르고 PAL `MenuBarItems`가 보고하는 능력만 본다 (§8.1).
//! - [`model`]: 구역 배정, 임시 덮어쓰기, 드러냄 → 적용할 모습 (순수 계산)
//! - [`guard`]: 복구 장부, 적용 후 검증, 되돌리기. 모듈이 로드되지 않아도 돈다.
//! - [`compat`]: 검증한 OS 빌드의 표
//! - [`appearance`]: 꾸미기 레이어 계산
//! - `instance`: 커맨드, 드러내기 정책, 화면
//!
//! 항목 제목에는 개인 정보가 들어갈 수 있다. 로그에는 항목 수만 남긴다 (§12).
#![forbid(unsafe_code)]

pub mod appearance;
pub mod compat;
pub mod config;
pub mod guard;
mod instance;
pub mod model;

use std::sync::Arc;

use async_trait::async_trait;
use x_core::{
    ArgKind, ArgSpec, Availability, CommandSpec, Concurrency, Grade, LoadPolicy, ModuleContext, ModuleError,
    ModuleFactory, ModuleInstance, ModuleManifest, RecoveryContext, RecoveryReason, Tier, TileSpec,
};
use x_pal::MenuBarItems;

pub const MODULE_ID: &str = "menubar";

/// 최소 팔레트와 런처가 읽는 항목 후보: `[{value, label, detail}]` (FR-MNB-050).
pub const CANDIDATES_SIGNAL: &str = "ui.args.menubar.item";
/// 설정 화면이 읽는 상태 문구: `{label, detail}`.
pub const STATE_SIGNAL: &str = "ui.menubar.state";

#[derive(Debug, Default, Clone, Copy)]
pub struct MenubarModule;

const fn grade(macos: Grade, windows: Grade, linux: Grade) -> Availability {
    Availability { macos, windows, linux }
}
const MAC: Availability = grade(Grade::C, Grade::X, Grade::X);
const MAC_WIN: Availability = grade(Grade::C, Grade::C, Grade::X);
const EVERYWHERE: Availability = grade(Grade::A, Grade::A, Grade::B);

fn commands() -> Vec<CommandSpec> {
    let icon = "icon.menubar";
    let item = || ArgSpec::new("item", ArgKind::String).required();
    let duration = || ArgSpec::new("duration", ArgKind::Duration);
    let choice = |name: &str, v: &[&str]| {
        ArgSpec::new(name, ArgKind::Enum { values: v.iter().map(|s| s.to_string()).collect() })
    };
    let revealed: &[&str] = &["menubar.hidden.revealed"];
    let counts: &[&str] = &["menubar.items.hidden-count"];
    let rule_pro = |mut c: CommandSpec| {
        c.rule_tier = Some(Tier::Pro);
        c
    };
    let words: &[&str] = &["메뉴바", "menu bar", "숨기기", "hide"];
    vec![
        rule_pro(
            CommandSpec::new("menubar.hidden.toggle", icon).availability(MAC_WIN).signals(revealed).keywords(words),
        ),
        rule_pro(CommandSpec::new("menubar.hidden.show", icon).arg(duration()).availability(MAC_WIN).signals(revealed)),
        rule_pro(CommandSpec::new("menubar.hidden.hide", icon).availability(MAC_WIN).signals(revealed)),
        rule_pro(CommandSpec::new("menubar.always-hidden.toggle", icon).availability(MAC).signals(revealed)),
        CommandSpec::new("menubar.bar.toggle", icon).availability(MAC).signals(revealed).keywords(&["보조 바"]),
        CommandSpec::new("menubar.items.search", icon)
            .arg(ArgSpec::new("query", ArgKind::String))
            .availability(MAC)
            .concurrency(Concurrency::CancelPrevious)
            .keywords(&["메뉴바", "menu bar", "검색"]),
        CommandSpec::new("menubar.item.activate", icon)
            .arg(item())
            .arg(choice("button", &["left", "right", "alt-left"]))
            .availability(MAC),
        rule_pro(
            CommandSpec::new("menubar.item.set-section", icon)
                .arg(item())
                .arg(choice("section", &["shown", "hidden", "always-hidden"]).required())
                .availability(MAC_WIN)
                .undoable()
                .signals(counts),
        ),
        CommandSpec::new("menubar.item.show", icon)
            .arg(item())
            .arg(duration())
            .availability(MAC_WIN)
            .tier(Tier::Pro)
            .signals(counts),
        CommandSpec::new("menubar.item.hide", icon)
            .arg(item())
            .arg(duration())
            .availability(MAC_WIN)
            .tier(Tier::Pro)
            .signals(counts),
        CommandSpec::new("menubar.item.reset", icon)
            .arg(ArgSpec::new("item", ArgKind::String))
            .availability(MAC_WIN)
            .tier(Tier::Pro)
            .signals(counts),
        CommandSpec::new("menubar.items.show-all", icon)
            .availability(MAC_WIN)
            .signals(&["menubar.backend.state", "menubar.items.hidden-count"])
            .keywords(&["비상", "emergency", "복원", "restore"]),
        CommandSpec::new("menubar.items.apply", icon)
            .availability(MAC_WIN)
            .signals(&["menubar.backend.state", "menubar.items.hidden-count"]),
        CommandSpec::new("menubar.layout.edit", icon).availability(MAC_WIN).keywords(words),
        CommandSpec::new("menubar.appearance.toggle", icon).availability(MAC).keywords(&["꾸미기", "tint"]),
        CommandSpec::new("menubar.widgets.toggle", "icon.x")
            .availability(EVERYWHERE)
            .signals(&["menubar.own.collapsed"])
            .keywords(&["위젯", "widgets"]),
        CommandSpec::new("menubar.system.open-settings", "icon.settings").availability(EVERYWHERE).keywords(&[
            "메뉴바 허용",
            "tray",
            "트레이",
        ]),
    ]
}

/// 켜 둘 일이 있을 때만 시작 시 로드한다. 아니면 첫 호출 때 로드해 유휴 비용이 없다.
fn wants_eager(cfg: &toml::Value) -> bool {
    let c = config::Config::parse(cfg);
    c.manage_others || c.appearance.enabled || c.appearance.item_spacing.is_some()
}

#[async_trait]
impl ModuleFactory for MenubarModule {
    fn manifest(&self) -> ModuleManifest {
        let mut m = ModuleManifest::new(MODULE_ID, "icon.menubar");
        m.commands = commands();
        m.signals = vec![
            "menubar.backend.state",
            "menubar.hidden.revealed",
            "menubar.items.count",
            "menubar.items.hidden-count",
            "menubar.items.clipped",
            "menubar.own.collapsed",
        ];
        m.load = LoadPolicy::EagerIf(wants_eager);
        m.tiles = vec![
            TileSpec::new("menubar.state", "module.menubar.title", "icon.menubar", "menubar.layout.edit")
                .or_command("menubar.hidden.toggle")
                .or_command("menubar.items.apply"),
        ];
        m
    }

    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        Ok(instance::start(ctx).await)
    }

    async fn recover(&self, ctx: RecoveryContext, reason: RecoveryReason) -> Result<(), ModuleError> {
        tokio::task::spawn_blocking(move || guard::recover(&ctx, reason))
            .await
            .map_err(|e| ModuleError::Other(e.to_string()))?
            .map_err(|e| ModuleError::Other(e.to_string()))
    }
}

/// 규칙 편집기에 내놓는 템플릿 (FR-MNB-073). `{item}`과 `{app}`, `{percent}`만 채우면 된다.
pub fn rule_templates() -> serde_json::Value {
    let t = |id: &str, cond: &str, run: &str, args: serde_json::Value, params: &[&str]| {
        serde_json::json!({
            "id": id,
            "title": format!("menubar.template.{id}"),
            "tier": "pro",
            "params": params,
            "rule": { "kind": "state", "while": cond, "do": [{ "run": run, "args": args }] },
            // 조건이 끝나면 이 커맨드로 되돌린다.
            "exit": { "run": if run == "menubar.item.show" { "menubar.item.reset" } else { "menubar.hidden.hide" },
                      "args": if run == "menubar.item.show" { serde_json::json!({ "item": "{item}" }) } else { serde_json::json!({}) } },
        })
    };
    let item = || serde_json::json!({ "item": "{item}" });
    serde_json::json!([
        t(
            "battery-low",
            "env.power.source == 'battery' and env.battery.percent <= {percent}",
            "menubar.item.show",
            item(),
            &["item", "percent"]
        ),
        t("app-running", "env.app.running contains '{app}'", "menubar.item.show", item(), &["item", "app"]),
        t("external-display", "env.display.external >= 1", "menubar.hidden.show", serde_json::json!({}), &[]),
    ])
}

/// 모듈이 꺼져 있거나 안전 모드일 때 코어가 부르는 비상 복원 (FR-MNB-082).
pub fn show_all(
    p: &dyn MenuBarItems,
    ledger: &dyn x_core::store::Ledger,
    state: &dyn x_core::store::StateStore,
) -> Result<(), x_pal::PalError> {
    guard::show_all(p, ledger, state)
}
