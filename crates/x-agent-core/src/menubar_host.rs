//! 메뉴바 명세 중 코어가 맡는 부분 (specs/03 §4.1, §4.2): 위젯 순서와 접기, X 아이콘 표시,
//! 모듈이 꺼져 있거나 안전 모드여도 돌아야 하는 커맨드, 모듈이 설정과 프리셋을 쓰는 통로.

use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use x_command::CoreHandler;
use x_config::Target;
use x_core::*;
use x_i18n::LocalizedText;
use x_mod_menubar::{MODULE_ID, STATE_SIGNAL};
use x_viewmodel::{AvailabilityVm, ControlVm, CycleVm, SettingRowVm, SettingSectionVm, StatusItemVm};

use crate::{Agent, settings_ui};

/// 모듈이 꺼져 있어도 코어가 처리하는 커맨드.
pub const FALLBACKS: [&str; 3] = ["menubar.items.show-all", "menubar.widgets.toggle", "menubar.system.open-settings"];

/// X 아이콘이 가려진 상태가 이만큼 이어지면 알린다. 잠깐의 전체 화면 전환은 무시한다.
const HIDDEN_FOR: Duration = Duration::from_secs(5);
const TOLD_HIDDEN: &str = "told_icon_hidden";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Own {
    pub collapsed: bool,
    pub icon: bool,
    /// 켜진 상태를 차례로 보일 때 한 상태에 머무는 시간. 끄면 `None` (FR-MNB-007).
    pub cycle_ms: Option<u32>,
    pub cycle_items: Vec<String>,
    pub order: Vec<String>,
}

impl Own {
    /// 모니터가 재야 하는 것. 돌리지 않으면 없다.
    fn metrics(&self) -> Vec<&String> {
        let on = |i: &&String| self.cycle_ms.is_some() && !["awake", "states"].contains(&i.as_str());
        self.cycle_items.iter().filter(on).collect()
    }
    pub fn wants_metrics(&self) -> bool {
        !self.metrics().is_empty()
    }
}

pub fn own(a: &Agent) -> Own {
    let get = |k: &str| a.config.get(&format!("menubar.own.{k}"));
    let strings = |v: toml::Value| -> Vec<String> {
        v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
    };
    Own {
        collapsed: get("collapsed").and_then(|v| v.as_bool()).unwrap_or(false),
        icon: get("icon").and_then(|v| v.as_str().map(|s| s != "none")).unwrap_or(true),
        cycle_ms: get("cycle").and_then(|v| v.as_bool()).unwrap_or(true).then(|| {
            let s = get("cycle_seconds").and_then(|v| v.as_float().or(v.as_integer().map(|i| i as f64))).unwrap_or(0.5);
            (s.clamp(CYCLE_SECONDS.0, CYCLE_SECONDS.1) * 1000.0).round() as u32
        }),
        cycle_items: get("cycle_items").map(strings).unwrap_or_default(),
        order: get("order").map(strings).unwrap_or_default(),
    }
}

/// `menubar.own.cycle_seconds`의 범위. 더 빠르면 읽을 수 없고 깜빡임이 된다.
pub const CYCLE_SECONDS: (f64, f64) = (0.5, 30.0);
pub const HOTKEYS_PAUSED: &str = "ui.command.hotkeys-paused";

/// 값이 없어 아이콘으로만 보일 상태: 신호, 아이콘, 이름. 사용자가 멈춘 것과 지금 진행 중인 것만 둔다.
/// 켜져 있을 뿐인 설정은 알려 주는 것이 없어 넣지 않고, 녹화는 자기 상태 항목이 따로 있다 (FR-CAP-095).
const STATES: [(&str, &str, &str); 8] = [
    ("power.charge.top-up", "icon.power.charge-full", "context.signal.name.power_charge_top-up"),
    ("context.profile.active", "icon.context.profile", "context.signal.name.context_profile_active"),
    ("archive.job.active", "icon.archive", "context.signal.name.archive_job_active"),
    ("capture.pin.count", "icon.capture.pin", "context.signal.name.capture_pin_count"),
    (HOTKEYS_PAUSED, "icon.command", "menubar.cycle.hotkeys_paused"),
    ("launcher.clipboard.paused", "icon.launcher.clipboard", "context.signal.name.launcher_clipboard_paused"),
    ("launcher.snippets.paused", "icon.launcher.snippet", "context.signal.name.launcher_snippets_paused"),
    ("context.engine.paused", "icon.context", "context.signal.name.context_engine_paused"),
];

pub fn shows_state(signal: &str) -> bool {
    STATES.iter().any(|s| s.0 == signal)
}

/// X 아이콘이 차례로 보일 정보. `menubar.own.cycle_items`의 순서를 따른다 (FR-MNB-007).
pub fn cycle(a: &Agent, own: &Own) -> Vec<CycleVm> {
    let bus = &a.manager.env().bus;
    let from = |module: &str| -> Vec<CycleVm> {
        let v = bus.get(&format!("ui.cycle.{module}")).filter(|_| a.manager.is_available(module));
        v.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    };
    // 모니터에 필요한 지표를 알린다. 값은 잰 뒤에 온다.
    let wanted = serde_json::json!(own.metrics());
    if bus.get(x_mod_monitor::CYCLE_WANTED).as_ref() != Some(&wanted) {
        bus.set(x_mod_monitor::CYCLE_WANTED, wanted);
    }
    if own.cycle_ms.is_none() {
        return Vec::new();
    }
    let measured = from("monitor");
    let mut out = Vec::new();
    for i in &own.cycle_items {
        match i.as_str() {
            "awake" => out.extend(from("power")),
            "states" => out.extend(active_states(a)),
            m => {
                let battery = |c: &&CycleVm| m == "battery" && c.icon.starts_with("icon.power.battery");
                out.extend(measured.iter().find(|c| c.icon == format!("icon.monitor.{m}") || battery(c)).cloned());
            }
        }
    }
    out
}

/// 고를 수 있는 정보와 그 이름.
pub fn cycle_options(a: &Agent) -> Vec<(String, String)> {
    let metrics = ["battery", "cpu", "memory", "disk", "network", "gpu", "temperature", "fan", "power"];
    let metrics = metrics.map(|m| (m, format!("monitor.metric.{m}")));
    let own = [("awake", "power.tile.awake".to_string()), ("states", "menubar.cycle.states".to_string())];
    metrics.into_iter().chain(own).map(|(id, k)| (id.to_string(), a.localizer.text(&k))).collect()
}

/// 지금 켜져 있는 상태.
fn active_states(a: &Agent) -> Vec<CycleVm> {
    let bus = &a.manager.env().bus;
    let on = |v: serde_json::Value| match v {
        serde_json::Value::Bool(b) => b,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|n| n > 0.0),
        serde_json::Value::Array(l) => !l.is_empty(),
        serde_json::Value::String(s) => !s.is_empty(),
        _ => false,
    };
    STATES
        .iter()
        .filter(|(id, ..)| {
            // 꺼진 모듈이 남긴 값은 보지 않는다.
            let module = id.trim_start_matches("ui.").split('.').next().unwrap_or_default();
            let live = matches!(module, "command" | "context") || a.manager.is_available(module);
            live && bus.get(id).is_some_and(on)
        })
        .map(|(id, icon, name)| CycleVm {
            icon: icon.to_string(),
            text: String::new(),
            name: a.localizer.text(name),
            // 사용자가 멈춘 것은 잊지 않게 눈에 띄는 색, 진행 중인 것은 파랑.
            tone: if id.ends_with("paused") { "paused" } else { "blue" }.into(),
        })
        .collect()
}

/// 위젯을 정한 순서로 놓고, 접혀 있으면 모두 뺀다 (FR-MNB-002, 003).
pub fn arrange(own: &Own, mut items: Vec<StatusItemVm>) -> Vec<StatusItemVm> {
    if own.collapsed {
        return Vec::new();
    }
    let module = |id: &str| id.split('.').next().unwrap_or(id).to_string();
    items.sort_by_key(|i| {
        own.order
            .iter()
            .position(|o| *o == i.id)
            // 결합 위젯처럼 목록에 없는 항목은 같은 모듈의 첫 자리를 따른다.
            .or_else(|| own.order.iter().position(|o| module(o) == module(&i.id)))
            .unwrap_or(usize::MAX)
    });
    items
}

pub struct Fallback(pub Weak<Agent>);

#[async_trait]
impl CoreHandler for Fallback {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        let a = self.0.upgrade().ok_or_else(|| CommandError::failed("error.command.not_ready"))?;
        let platform = a.manager.env().platform.clone();
        let join = |_| CommandError::failed("error.pal.os");
        match inv.command.as_str() {
            "menubar.widgets.toggle" => {
                let on = !own(&a).collapsed;
                set_value(&a, "menubar.own.collapsed", &on.to_string()).await?;
                Ok(Done::ok().result(serde_json::json!({ "collapsed": on })))
            }
            "menubar.system.open-settings" => {
                tokio::task::spawn_blocking(move || platform.menubar.open_os_settings()).await.map_err(join)??;
                Ok(Done::ok())
            }
            _ => {
                let db = a.db.clone();
                tokio::task::spawn_blocking(move || {
                    x_mod_menubar::show_all(platform.menubar.as_ref(), db.as_ref(), db.as_ref())
                })
                .await
                .map_err(join)?
                .map_err(|_| CommandError::failed("menubar.hud.restore_failed"))?;
                Ok(Done::ok().feedback(Feedback::success("icon.menubar", "menubar.hud.shown_all")))
            }
        }
    }
}

async fn set_value(a: &Arc<Agent>, key: &str, toml_value: &str) -> Result<(), CommandError> {
    let change =
        a.config.set(key, toml_value, Target::Config).map_err(|e| CommandError::Failed { reason: e.message() })?;
    a.on_config_change(change).await;
    Ok(())
}

/// `settings.preset.bind`. 모듈만 부른다: 다른 표면에서 오면 거절한다.
pub async fn internal(a: &Arc<Agent>, inv: &Invocation) -> CmdResult {
    if inv.origin != Origin::Internal {
        return Err(CommandError::Denied { reason: "error.command.internal_only".into() });
    }
    let arg = |k: &str| inv.str_arg(k).unwrap_or_default();
    settings_ui::bind_preset(a, arg("name"), arg("title"), arg("command"), arg("args"), arg("chord"))?;
    Ok(Done::ok())
}

/// 숨김 단축키(`Mod+B`)는 드러낼 것이 있을 때만 가로챈다. 꺼져 있으면 앞 앱으로 보낸다.
pub fn hotkey_usable(a: &Agent, command: &str) -> bool {
    let reveals = ["menubar.hidden.", "menubar.always-hidden.", "menubar.bar."];
    !reveals.iter().any(|p| command.starts_with(p))
        || a.manager.env().bus.get(STATE_SIGNAL).and_then(|v| v["reveals"].as_bool()).unwrap_or(false)
}

/// 셸이 X 아이콘이 가려졌다고 알려 왔다 (FR-MNB-006).
pub fn on_icon_visibility(a: &Arc<Agent>, visible: bool) {
    let bus = a.manager.env().bus.clone();
    let already = bus.get("ui.menubar.icon-hidden") == Some(true.into());
    bus.set("ui.menubar.icon-hidden", serde_json::json!(!visible));
    // 이미 가려진 상태를 지켜보는 중이면 또 띄우지 않는다.
    if visible || already || !own(a).icon {
        return;
    }
    let me = Arc::downgrade(a);
    a.handle.spawn(async move {
        tokio::time::sleep(HIDDEN_FOR).await;
        let Some(a) = me.upgrade() else { return };
        let still = bus.get("ui.menubar.icon-hidden") == Some(true.into());
        let platform = a.manager.env().platform.clone();
        // 메뉴바 자체가 안 보이면(전체 화면, 자동 숨김) OS가 아이콘만 가린 것이 아니다.
        let bar = tokio::task::spawn_blocking(move || platform.menubar.areas())
            .await
            .is_ok_and(|r| r.map_or(true, |v| v.iter().any(|x| x.visible)));
        use x_core::store::StateStore;
        if still && bar && a.db.get(MODULE_ID, TOLD_HIDDEN).is_none() {
            a.db.set(MODULE_ID, TOLD_HIDDEN, true.into());
            a.hud.show(
                &Feedback::warning("icon.menubar", "menubar.own.icon_hidden")
                    .with_action("menubar.action.os_settings", "menubar.system.open-settings"),
            );
        }
    });
}

// ───────────── 설정 화면 ─────────────

fn info(a: &Agent, key: &str, desc: LocalizedText, value: String) -> SettingRowVm {
    SettingRowVm {
        key: key.into(),
        label: a.localizer.text(key),
        description: a.localizer.render(&desc),
        control: ControlVm::Info { value },
        modified: false,
        source: String::new(),
        show_key: false,
        disabled_reason: None,
        pro: false,
        ..Default::default()
    }
}

/// 상태와 OS 기본 기능 바로가기. 꺼져 있어도 이유와 갈 곳을 보인다 (FR-MNB-012).
pub fn availability(a: &Agent) -> Vec<AvailabilityVm> {
    let platform = &a.manager.env().platform;
    let backend = platform.menubar.backend();
    let sig = a.manager.env().bus.get(STATE_SIGNAL);
    let text = |k: &str| sig.as_ref().and_then(|v| v[k].as_str()).map(String::from);
    let state = a.manager.env().bus.get("menubar.backend.state");
    let state = state.as_ref().and_then(|v| v.as_str()).unwrap_or("off");
    let mut detail = text("detail")
        .filter(|_| a.manager.is_available(MODULE_ID))
        .unwrap_or_else(|| a.localizer.text("menubar.off.disabled"));
    // 켜도 할 수 없는 것이 있으면 켜기 전에 알 수 있어야 한다.
    if let x_pal::Capability::Unsupported { reason } | x_pal::Capability::Blocked { reason, .. } = &backend.caps.hide {
        detail = format!("{detail}\n{}", a.localizer.render(reason));
    }
    if backend.private_api {
        detail = format!("{detail}\n{}", a.localizer.text("menubar.consent.private_api"));
    }
    let (label, command) = match state {
        "paused" => ("menubar.action.resume", "menubar.items.apply"),
        _ if matches!(backend.caps.enumerate, x_pal::Capability::Blocked { .. }) => {
            ("settings.permissions.open", "settings.permissions.show")
        }
        _ => ("menubar.action.edit", "menubar.layout.edit"),
    };
    let running = matches!(state, "active" | "limited" | "paused");
    let mut out = vec![AvailabilityVm {
        status: text("label").unwrap_or_else(|| a.localizer.text("menubar.state.off")),
        reason: detail,
        remedy_label: (running || label != "menubar.action.edit").then(|| a.localizer.text(label)),
        remedy_command: (running || label != "menubar.action.edit").then(|| command.into()),
        ..Default::default()
    }];
    out.push(AvailabilityVm {
        status: a.localizer.text("menubar.os.title"),
        reason: a.localizer.text(&format!("menubar.os.{}", platform.os.config_key())),
        remedy_label: Some(a.localizer.text("menubar.action.os_settings")),
        remedy_command: Some("menubar.system.open-settings".into()),
        ..Default::default()
    });
    if backend.moves_pointer {
        out.push(AvailabilityVm {
            status: a.localizer.text("menubar.pointer.title"),
            reason: a.localizer.text("menubar.pointer.body"),
            remedy_label: None,
            remedy_command: None,
            ..Default::default()
        });
    }
    out
}

/// 모든 모듈의 위젯을 한 목록으로 (FR-MNB-002). `<모듈>.widgets.<이름>.enabled`를 모은다.
pub fn widget_keys(a: &Agent) -> Vec<String> {
    let mut keys = Vec::new();
    for (module, v) in a.config.effective_all() {
        for (name, w) in v.get("widgets").and_then(|w| w.as_table()).into_iter().flatten() {
            if w.get("enabled").is_some_and(|e| e.is_bool()) {
                keys.push(format!("{module}.widgets.{name}.enabled"));
            }
        }
    }
    keys
}

/// 이 모듈이 읽는 데이터 (FR-MNB-087, specs/03 §12와 같은 내용).
pub fn data_section(a: &Agent) -> SettingSectionVm {
    let rows = ["identity", "title", "image", "pointer"]
        .iter()
        .map(|k| {
            info(
                a,
                &format!("menubar.data.{k}.what"),
                LocalizedText::new(format!("menubar.data.{k}.why")),
                a.localizer.text(&format!("menubar.data.{k}.kept")),
            )
        })
        .collect();
    SettingSectionVm { title: a.localizer.text("menubar.data.heading"), rows }
}

#[cfg(test)]
mod tests {
    use x_viewmodel::{Level, WidgetStyle};

    use super::*;

    fn item(id: &str) -> StatusItemVm {
        StatusItemVm {
            id: id.into(),
            style: WidgetStyle::Icon,
            icon: String::new(),
            text: String::new(),
            text2: String::new(),
            fraction: None,
            series: vec![],
            level: Level::Normal,
            tooltip: String::new(),
            command: String::new(),
            args_json: String::new(),
        }
    }

    #[test]
    fn fr_mnb_002_order_and_unknown_items() {
        let own = Own {
            collapsed: false,
            icon: true,
            cycle_ms: None,
            cycle_items: vec![],
            order: vec!["power.battery".into(), "monitor.network".into()],
        };
        let out = arrange(&own, ["x.y", "monitor.combined", "monitor.network", "power.awake"].map(item).to_vec());
        let ids: Vec<_> = out.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["power.awake", "monitor.combined", "monitor.network", "x.y"]);
        assert!(arrange(&Own { collapsed: true, ..own }, vec![item("a.b")]).is_empty());
    }
}
