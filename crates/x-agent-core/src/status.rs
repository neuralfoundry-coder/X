//! 메뉴바 항목과 X 패널 합성 (07 §6 상태 항목 호스트). 모듈은 `ui.status.<모듈>`,
//! `ui.tiles.<모듈>` 신호로 자기 몫을 내보내고 여기서 합쳐 셸에 넘긴다.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::{Mutex, RwLock};
use x_core::{CommandCatalog, CommandEntry};
use x_viewmodel::{PanelVm, StatusItemVm, StatusItemsVm, TileState, TileVm};

use crate::Agent;

#[derive(Default)]
pub struct StatusComposer {
    panel_visible: AtomicBool,
    last_status: Mutex<Option<StatusItemsVm>>,
    last_panel: Mutex<Option<PanelVm>>,
    query: Mutex<String>,
    focus: Mutex<Option<String>>,
}

const TILES_KEY: &str = "command.panel.tiles";
const OPEN: &str = "settings.window.open";
const PANEL_RESULTS: usize = 8;

impl StatusComposer {
    pub fn publish(&self, a: &Arc<Agent>) {
        let bus = &a.manager.env().bus;
        let mut items: Vec<StatusItemVm> = Vec::new();
        for (k, v) in bus.list("ui.status.") {
            if !a.manager.is_available(k.trim_start_matches("ui.status.")) {
                continue;
            }
            if let Ok(mut list) = serde_json::from_value::<Vec<StatusItemVm>>(v) {
                items.append(&mut list);
            }
        }
        let awake =
            a.manager.is_available("power") && bus.get("power.awake.active").and_then(|v| v.as_bool()).unwrap_or(false);
        let bypassed = a.input.bypassed();
        let (main_icon, badge) = if bypassed {
            ("icon.warning".to_string(), a.localizer.text("input.bypass.badge"))
        } else if a.safe_mode.load(Ordering::SeqCst) {
            ("icon.warning".to_string(), a.localizer.text("safe_mode.badge"))
        } else if awake {
            ("icon.power.awake".to_string(), a.localizer.text("power.awake.badge"))
        } else if bus.get("command.secure-input.active").and_then(|v| v.as_bool()).unwrap_or(false) {
            ("icon.x".to_string(), a.localizer.text("command.secure_input.badge"))
        } else {
            ("icon.x".to_string(), String::new())
        };
        let own = crate::menubar_host::own(a);
        bus.set("menubar.own.collapsed", serde_json::Value::Bool(own.collapsed));
        // 아이콘을 감춰도 비상 해제와 안전 모드는 보여야 한다.
        let main_visible = own.icon || bypassed || a.safe_mode.load(Ordering::SeqCst);
        // 부하 애니메이션은 기본 아이콘이 보일 때만 그려진다 (FR-MNB-004, FR-MON-084).
        bus.set("ui.icon.idle", serde_json::Value::Bool(main_visible && main_icon == "icon.x"));
        let items = crate::menubar_host::arrange(&own, items);
        let labels = crate::settings_ui::shell_labels(a, &["palette", "settings", "resume_input", "quit"]);
        let vm = StatusItemsVm { items, main_icon, main_badge: badge, main_visible, labels };
        {
            let mut last = self.last_status.lock();
            if last.as_ref() == Some(&vm) {
                return self.publish_panel(a, false);
            }
            *last = Some(vm.clone());
        }
        a.shell.status_items(vm);
        self.publish_panel(a, false);
    }

    /// 상세를 펼친 채로 열 타일.
    pub fn focus_tile(&self, tile: Option<String>) {
        *self.focus.lock() = tile;
    }

    pub fn search(&self, a: &Arc<Agent>, text: String) {
        *self.query.lock() = text;
        self.publish_panel(a, true);
    }

    pub fn refresh_panel(&self, a: &Arc<Agent>) {
        self.publish_panel(a, false);
    }

    /// 지금 보이는 타일 목록을 고쳐 설정에 쓴다 (FR-CMD-062).
    pub async fn edit_tiles(&self, a: &Arc<Agent>, f: impl FnOnce(&mut Vec<String>)) {
        let (tiles, _) = self.arrange(a, self.all_tiles(a));
        let mut ids: Vec<String> = tiles.into_iter().map(|t| t.id).collect();
        // 꺼진 모듈의 타일은 보이지 않지만 구성에는 남긴다. 다시 켰을 때 돌아온다.
        for id in configured_tiles(a) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        f(&mut ids);
        let mut seen = std::collections::HashSet::new();
        ids.retain(|i| seen.insert(i.clone()));
        let v = toml::Value::Array(ids.into_iter().map(toml::Value::String).collect());
        match a.config.set_value(TILES_KEY, v, x_config::Target::Config) {
            Ok(c) => a.on_config_change(c).await,
            Err(e) => a.hud.show(&x_core::Feedback::warning("icon.warning", e.message())),
        }
    }

    pub fn set_panel(&self, a: &Arc<Agent>, visible: bool) {
        if visible {
            self.query.lock().clear();
        } else {
            self.focus.lock().take();
            if self.panel_visible() {
                a.seen_whats_new();
            }
        }
        self.panel_visible.store(visible, Ordering::SeqCst);
        // 패널이 열려 있는 동안 모니터 샘플링을 높인다 (FR-MON-022).
        a.manager.env().bus.set("ui.panel.visible", serde_json::Value::Bool(visible));
        self.publish_panel(a, true);
    }

    pub fn panel_visible(&self) -> bool {
        self.panel_visible.load(Ordering::SeqCst)
    }

    /// 켜진 모듈이 내놓은 타일 전부.
    fn all_tiles(&self, a: &Agent) -> Vec<TileVm> {
        let bus = &a.manager.env().bus;
        let mut tiles: Vec<TileVm> = Vec::new();
        for (k, v) in bus.list("ui.tiles.") {
            if !a.manager.is_available(k.trim_start_matches("ui.tiles.")) {
                continue;
            }
            if let Ok(mut list) = serde_json::from_value::<Vec<TileVm>>(v) {
                tiles.append(&mut list);
            }
        }
        // 입력 변환 타일은 코어가 만든다 (비상 해제는 입력 모듈이 꺼져 있어도 표시해야 한다).
        let bypassed = a.input.bypassed();
        tiles.push(TileVm {
            id: "input.transform".into(),
            title: a.localizer.text("input.tile.title"),
            subtitle: if bypassed { a.localizer.text("input.bypass.badge") } else { String::new() },
            icon: "icon.input".into(),
            state: if bypassed { TileState::Attention } else { TileState::On },
            command: if bypassed { "input.transform.resume".into() } else { "settings.window.open".into() },
            args_json: String::new(),
            cols: 1,
            rows: 1,
        });
        let notice = |id: &str, title: String, subtitle: String, command: &str, args: serde_json::Value| TileVm {
            id: id.into(),
            title,
            subtitle,
            icon: "icon.settings".into(),
            state: TileState::Attention,
            command: command.into(),
            args_json: args.to_string(),
            cols: 1,
            rows: 1,
        };
        let t = |k: &str| a.localizer.text(k);
        // 풀린 권한 (FR-SET-036), 업데이트 뒤 첫 실행 (FR-SET-091), 멈춘 모듈 (FR-SET-105).
        let missing = crate::perms::missing(a);
        if !missing.is_empty() {
            let names: Vec<_> = missing.iter().map(|p| t(&format!("settings.permission.{}", p.id()))).collect();
            let open = serde_json::json!({ "path": "permissions" });
            tiles.push(notice("notice.permissions", t("settings.permissions.tile"), names.join(", "), OPEN, open));
        }
        if let Some(n) = a.whats_new() {
            let title = x_i18n::LocalizedText::new("update.updated").arg("version", &n.version);
            let open = serde_json::json!({ "path": "updates" });
            let first = n.notes.lines().next().unwrap_or_default().to_string();
            tiles.push(notice("notice.update", a.localizer.render(&title), first, OPEN, open));
        }
        for m in a.manager.manifests() {
            if a.manager.state(m.id) == Some(x_core::manager::ModuleState::Faulted) {
                let args = serde_json::json!({ "module": m.id });
                let id = format!("notice.fault.{}", m.id);
                let cmd = "settings.module.enable";
                tiles.push(notice(&id, a.localizer.render(&m.title), t("settings.fault.retry"), cmd, args));
            }
        }
        tiles.push(TileVm {
            id: "settings".into(),
            title: a.localizer.text("module.settings.title"),
            subtitle: String::new(),
            icon: "icon.settings".into(),
            state: TileState::Off,
            command: "settings.window.open".into(),
            args_json: String::new(),
            cols: 1,
            rows: 1,
        });
        tiles
    }

    /// (보일 타일, 더할 수 있는 타일). 사용자가 구성을 바꾸기 전에는 목록에 없는 타일도 뒤에 보인다.
    fn arrange(&self, a: &Agent, tiles: Vec<TileVm>) -> (Vec<TileVm>, Vec<TileVm>) {
        let order = configured_tiles(a);
        let custom = a.config.get_explain(TILES_KEY).is_some_and(|e| e.source != x_config::Source::Default);
        let at = |t: &TileVm| order.iter().position(|o| *o == t.id);
        let (mut shown, rest): (Vec<_>, Vec<_>) =
            tiles.into_iter().partition(|t| !custom || at(t).is_some() || t.id.starts_with("notice."));
        // 알림은 맨 앞에 둔다.
        shown.sort_by_key(|t| if t.id.starts_with("notice.") { 0 } else { at(t).map_or(usize::MAX, |n| n + 1) });
        (shown, rest)
    }

    fn publish_panel(&self, a: &Arc<Agent>, force: bool) {
        // 보이지 않는 동안에는 만들지도 않는다 (FR-CMD-064).
        if !force && !self.panel_visible() {
            return;
        }
        let (tiles, rest) = self.arrange(a, self.all_tiles(a));
        use x_store::ActivityLog;
        let recent: Vec<String> =
            a.db.recent(3)
                .into_iter()
                .map(|r| {
                    a.dispatcher
                        .registry()
                        .get(&x_core::CommandId::new(&r.command))
                        .map(|e| a.localizer.render(&e.spec.title))
                        .unwrap_or(r.command)
                })
                .collect();
        let query = self.query.lock().clone();
        let results =
            if query.trim().is_empty() { vec![] } else { crate::palette::find_commands(a, &query, PANEL_RESULTS) };
        let vm = PanelVm {
            visible: self.panel_visible(),
            tiles,
            recent,
            automation: automation_line(a),
            placeholder: a.localizer.text("palette.placeholder.commands"),
            empty: (results.is_empty() && !query.trim().is_empty()).then(|| a.localizer.text("palette.empty")),
            query,
            results,
            available: rest.into_iter().map(|t| (t.id, t.title)).collect(),
            as_window: a.manager.env().bus.get("ui.menubar.icon-hidden") == Some(true.into()),
            focus_tile: self.focus.lock().clone(),
            labels: crate::settings_ui::shell_labels(a, &["edit_tiles", "done", "add_tile", "remove_tile", "settings"]),
        };
        {
            let mut last = self.last_panel.lock();
            if !force && last.as_ref() == Some(&vm) {
                return;
            }
            *last = Some(vm.clone());
        }
        if force || vm.visible {
            a.shell.panel(vm);
        }
    }
}

fn configured_tiles(a: &Agent) -> Vec<String> {
    let v = a.config.get(TILES_KEY).and_then(|v| v.as_array().cloned()).unwrap_or_default();
    v.into_iter().filter_map(|v| v.as_str().map(String::from)).collect()
}

/// 가장 최근에 규칙이 실행한 커맨드 한 줄 (FR-CMD-065).
fn automation_line(a: &Agent) -> String {
    use x_store::ActivityLog;
    let Some(r) = a.db.recent(200).into_iter().find(|r| r.origin == "rule") else { return String::new() };
    let title = a.dispatcher.registry().get(&x_core::CommandId::new(&r.command)).map(|e| e.spec.title.clone());
    let title = title.map(|t| a.localizer.render(&t)).unwrap_or(r.command);
    let min = ((x_core::unix_now() - r.ts) / 60).max(0);
    let (key, n) = match min {
        0 => ("command.panel.automation_now", 0),
        1..60 => ("command.panel.automation_minutes", min),
        60..1440 => ("command.panel.automation_hours", min / 60),
        _ => ("command.panel.automation_days", min / 1440),
    };
    a.localizer.render(&x_i18n::LocalizedText::new(key).arg("command", title).arg("n", n))
}

/// 런처가 쓰는 커맨드 목록. 에이전트가 만들어진 뒤에 묶인다.
#[derive(Default)]
pub struct LateCatalog {
    agent: RwLock<Option<Weak<Agent>>>,
}

impl LateCatalog {
    pub fn bind(&self, a: &Arc<Agent>) {
        *self.agent.write() = Some(Arc::downgrade(a));
    }
}

impl CommandCatalog for LateCatalog {
    fn entries(&self) -> Vec<CommandEntry> {
        let Some(a) = self.agent.read().as_ref().and_then(|w| w.upgrade()) else { return Vec::new() };
        let os = a.manager.env().platform.os;
        let km = a.keymap.read();
        let reg = a.dispatcher.registry();
        reg.visible(os)
            .map(|e| {
                let disabled_reason = match a.dispatcher.availability(&e.spec.id) {
                    Ok(()) => None,
                    Err(err) => Some(err.message()),
                };
                CommandEntry {
                    spec: e.spec.clone(),
                    disabled_reason,
                    shortcut: km.display_for(&e.spec.id, os),
                    aliases: km.aliases.iter().filter(|(_, c)| **c == e.spec.id).map(|(a, _)| a.clone()).collect(),
                }
            })
            .collect()
    }
}
