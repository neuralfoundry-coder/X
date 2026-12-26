//! 메뉴바 항목과 X 패널 합성 (07 §6 상태 항목 호스트). 모듈은 `ui.status.<모듈>`,
//! `ui.tiles.<모듈>` 신호로 자기 몫을 내보내고 여기서 합쳐 셸에 넘긴다.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::{Mutex, RwLock};
use x_core::{CommandCatalog, CommandEntry, Invocation, Origin, ProviderHit, ProviderInfo};
use x_i18n::LocalizedText;
use x_viewmodel::{PanelVm, StatusItemVm, StatusItemsVm, TileState, TileUpdate, TileVm};

use crate::Agent;

#[derive(Default)]
pub struct StatusComposer {
    panel_visible: AtomicBool,
    last_status: Mutex<Option<StatusItemsVm>>,
    last_panel: Mutex<Option<PanelVm>>,
    query: Mutex<String>,
    focus: Mutex<Option<String>>,
    /// 눌렀지만 실패한 타일과 그 이유. 다시 눌러 성공하거나 패널을 닫으면 지운다.
    failed: Mutex<std::collections::HashMap<String, String>>,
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
        // 배터리, CPU처럼 값이 있는 정보를 차례로 보인다 (FR-MNB-007). 경고는 놓치면 안 되므로 그 자리에 머문다.
        let mut main_cycle = crate::menubar_host::cycle(a, &own);
        // 지표를 재려면 모니터가 떠 있어야 한다. 시작 순서와 상관없이 볼 때마다 확인한다.
        if own.wants_metrics() && a.manager.state("monitor") == Some(x_core::manager::ModuleState::Enabled) {
            let me = a.clone();
            a.handle.spawn(async move { me.manager.ensure_loaded("monitor").await.is_ok() });
        }
        let (mut main_cycle_ms, mut badge) = (own.cycle_ms.unwrap_or(0), badge);
        if main_icon == "icon.warning" || main_cycle.is_empty() {
            (main_cycle, main_cycle_ms) = (Vec::new(), 0);
        } else {
            let line = |c: &x_viewmodel::CycleVm| format!("{} {}", c.name, c.text).trim().to_string();
            let mut lines: Vec<String> = main_cycle.iter().map(line).collect();
            if !badge.is_empty() && !lines.iter().any(|l| l.starts_with(&badge)) {
                lines.push(badge);
            }
            badge = lines.join(" · ");
            // 하나뿐이면 X 그림과 번갈고, 부하 애니메이션이 켜져 있으면 그 차례를 둔다.
            let runner = a.config.get("monitor.runner.enabled").and_then(|v| v.as_bool()).unwrap_or(false);
            if main_cycle.len() == 1 || runner {
                main_cycle.insert(0, x_viewmodel::CycleVm { icon: "icon.x".into(), ..Default::default() });
            }
        }
        bus.set("menubar.own.collapsed", serde_json::Value::Bool(own.collapsed));
        // 아이콘을 감춰도 비상 해제와 안전 모드는 보여야 한다.
        let main_visible = own.icon || bypassed || a.safe_mode.load(Ordering::SeqCst);
        // 부하 애니메이션은 기본 아이콘이 보일 때만 그려진다 (FR-MNB-004, FR-MON-084).
        bus.set(
            "ui.icon.idle",
            serde_json::Value::Bool(main_visible && (main_icon == "icon.x" || !main_cycle.is_empty())),
        );
        let items = crate::menubar_host::arrange(&own, items);
        let labels = crate::settings_ui::shell_labels(a, &["palette", "settings", "resume_input", "quit"]);
        let vm = StatusItemsVm { items, main_icon, main_badge: badge, main_cycle, main_cycle_ms, main_visible, labels };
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
            self.failed.lock().clear();
            if self.panel_visible() {
                a.seen_whats_new();
            }
        }
        self.panel_visible.store(visible, Ordering::SeqCst);
        // 패널이 열려 있는 동안 모니터 샘플링을 높인다 (FR-MON-022).
        a.manager.env().bus.set("ui.panel.visible", serde_json::Value::Bool(visible));
        self.publish_panel(a, true);
    }

    /// 지금 패널에 보이는 타일 가운데 이 호출을 하는 것.
    pub fn tile_of(&self, command: &str, args: &x_core::ArgValues) -> Option<String> {
        if !self.panel_visible() {
            return None;
        }
        let given: serde_json::Map<_, _> = args.iter().map(|(k, v)| (k.clone(), v.to_json())).collect();
        let last = self.last_panel.lock();
        let same = |t: &&TileVm| {
            let own: serde_json::Map<_, _> = serde_json::from_str(&t.args_json).unwrap_or_default();
            t.command == command && own == given
        };
        last.as_ref()?.tiles.iter().find(same).map(|t| t.id.clone())
    }

    /// 타일을 누른 결과를 그 타일에 남긴다. HUD의 버튼으로 이어지는 오류는 HUD가 보인다.
    pub fn note_result(&self, a: &Arc<Agent>, tile: String, error: Option<&x_core::CommandError>) {
        match error.filter(|e| !e.needs_hud()) {
            Some(e) => self.failed.lock().insert(tile, a.localizer.render(&e.message())),
            None => self.failed.lock().remove(&tile),
        };
        self.publish_panel(a, false);
    }

    pub fn panel_visible(&self) -> bool {
        self.panel_visible.load(Ordering::SeqCst)
    }

    /// 켜진 모듈이 내놓은 타일 전부.
    fn all_tiles(&self, a: &Agent) -> Vec<TileVm> {
        let bus = &a.manager.env().bus;
        let mut tiles: Vec<TileVm> = Vec::new();
        for m in a.manager.manifests().iter().filter(|m| !m.tiles.is_empty() && a.manager.is_available(m.id)) {
            let Some(v) = bus.get(&format!("ui.tiles.{}", m.id)) else { continue };
            // 순서는 모듈이 정한다. 선언하지 않은 타일은 보이지 않는다.
            for u in serde_json::from_value::<Vec<TileUpdate>>(v).unwrap_or_default() {
                if let Some(spec) = m.tiles.iter().find(|t| t.id == u.id) {
                    tiles.push(spec.compose(u, &a.localizer));
                }
            }
        }
        // 켜진 프로필. 누르면 끈다 (FR-CTX-049).
        for p in a.context.engine().map(|e| e.active_profiles()).unwrap_or_default() {
            let key = match (&p.hidden_by, p.manual) {
                (Some(_), _) => "context.profile.state.hidden",
                (None, true) => "context.profile.state.manual",
                (None, false) => "context.profile.state.rule",
            };
            let state = x_i18n::LocalizedText::new(key).arg("rules", p.rules.join(", "));
            tiles.push(TileVm {
                id: format!("context.profile.{}", p.id),
                title: p.name,
                subtitle: a.localizer.render(&state),
                icon: "icon.context.profile".into(),
                state: if p.hidden_by.is_some() { TileState::Off } else { TileState::On },
                command: "context.profile.deactivate".into(),
                args_json: serde_json::json!({ "name": p.id }).to_string(),
                cols: 1,
                rows: 1,
                metric: None,
                jobs: vec![],
                detail: false,
            });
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
            metric: None,
            jobs: vec![],
            detail: false,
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
            metric: None,
            jobs: vec![],
            detail: false,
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
            if let Some(why) = crate::settings_ui::fault_of(a, m.id) {
                let args = serde_json::json!({ "module": m.id });
                let id = format!("notice.fault.{}", m.id);
                let why = format!("{} {}", why, t("settings.fault.tap"));
                tiles.push(notice(&id, a.localizer.render(&m.title), why, "settings.module.enable", args));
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
            metric: None,
            jobs: vec![],
            detail: false,
        });
        tiles
    }

    /// (보일 타일, 더할 수 있는 타일). 사용자가 구성을 바꾸기 전에는 목록에 없는 타일도 뒤에 보인다.
    fn arrange(&self, a: &Agent, tiles: Vec<TileVm>) -> (Vec<TileVm>, Vec<TileVm>) {
        let order = configured_tiles(a);
        let custom = a.config.get_explain(TILES_KEY).is_some_and(|e| e.source != x_config::Source::Default);
        let at = |t: &TileVm| order.iter().position(|o| *o == t.id);
        // 처음 구성에서는 같은 것을 두 번 보이지 않는다: 전원의 배터리가 더 자세하고, 설정은 위쪽 버튼이 있다.
        let battery = tiles.iter().any(|t| t.id == "power.battery");
        let twice = |t: &TileVm| t.id == "settings" || (t.id == "monitor.battery" && battery);
        // 대시보드에서 할 일이 없는 것은 일이 생겼을 때만 보인다: 압축은 작업 중에(평소에는 파일 관리자의 우클릭으로 한다),
        // 입력 변환은 비상 해제로 멈췄을 때. 편집 화면에서 더하면 늘 보인다.
        let idle = |t: &TileVm| match t.id.as_str() {
            "archive" => t.state != TileState::Busy,
            "input.transform" => t.state != TileState::Attention,
            _ => false,
        };
        let (mut shown, rest): (Vec<_>, Vec<_>) = tiles
            .into_iter()
            .partition(|t| if custom { at(t).is_some() || t.id.starts_with("notice.") } else { !twice(t) && !idle(t) });
        // 알림은 맨 앞에 둔다.
        let failed = self.failed.lock();
        for t in &mut shown {
            if let Some(why) = failed.get(&t.id) {
                (t.subtitle, t.state) = (why.clone(), TileState::Attention);
            }
        }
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
        // 패널과 팔레트를 여닫은 것은 사용자가 한 일이 아니다. 같은 커맨드는 한 번만 보인다.
        let mut seen =
            std::collections::BTreeSet::from(["command.panel.toggle", "launcher.palette.toggle"].map(String::from));
        let recent: Vec<String> =
            a.db.recent(50)
                .into_iter()
                .filter(|r| seen.insert(r.command.clone()))
                .take(3)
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
            labels: {
                let keys = ["edit_tiles", "done", "add_tile", "remove_tile", "settings"];
                let mut l = crate::settings_ui::shell_labels(a, &keys);
                l.insert("recent".into(), a.localizer.text("launcher.section.recent"));
                l
            },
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

/// 메뉴바 모듈이 신호로 내놓은 항목 (FR-LAU-046). 고르면 클릭을 대행하고, 보조 액션은 우클릭이다.
fn menubar_items(a: &Agent) -> impl Iterator<Item = ProviderHit> + use<> {
    let list = match a.manager.env().bus.get(x_mod_menubar::CANDIDATES_SIGNAL) {
        Some(serde_json::Value::Array(l)) => l,
        _ => Vec::new(),
    };
    let right = a.localizer.text("launcher.action.right_click");
    list.into_iter().filter_map(move |c| {
        let text = |k: &str| c[k].as_str().unwrap_or_default().to_string();
        let click = |button: Option<&str>| {
            let inv = Invocation::new("menubar.item.activate", Origin::Palette)
                .with_arg("item", x_core::ArgValue::Str(text("value")));
            match button {
                Some(b) => inv.with_arg("button", x_core::ArgValue::Str(b.into())),
                None => inv,
            }
        };
        (!text("value").is_empty()).then(|| ProviderHit {
            id: text("value"),
            title: text("label"),
            subtitle: text("detail"),
            icon: "icon.menubar".into(),
            keywords: vec![text("detail")],
            command: click(None),
            actions: vec![(right.clone(), click(Some("right")))],
        })
    })
}

impl LateCatalog {
    pub fn bind(&self, a: &Arc<Agent>) {
        *self.agent.write() = Some(Arc::downgrade(a));
    }
}

/// 설정 항목 검색 제공자의 ID (FR-LAU-049).
const SETTINGS_PROVIDER: &str = "settings";

impl LateCatalog {
    fn agent(&self) -> Option<Arc<Agent>> {
        self.agent.read().as_ref().and_then(|w| w.upgrade())
    }
}

#[async_trait::async_trait]
impl CommandCatalog for LateCatalog {
    fn providers(&self) -> Vec<ProviderInfo> {
        let Some(a) = self.agent() else { return Vec::new() };
        let title = |id: &str| LocalizedText::new(format!("module.{id}.title"));
        let mut out = vec![ProviderInfo { id: SETTINGS_PROVIDER.into(), title: title(SETTINGS_PROVIDER) }];
        if a.manager.is_available(x_mod_menubar::MODULE_ID) && menubar_items(&a).next().is_some() {
            out.push(ProviderInfo { id: x_mod_menubar::MODULE_ID.into(), title: title(x_mod_menubar::MODULE_ID) });
        }
        // 꺼지거나 멈춘 모듈에는 묻지 않는다. 물어보느라 모듈을 올리지도 않는다.
        out.extend(
            a.manager
                .manifests()
                .iter()
                .filter(|m| m.search_provider && a.manager.is_available(m.id) && a.manager.loaded(m.id).is_some())
                .map(|m| ProviderInfo { id: m.id.into(), title: title(m.id) }),
        );
        // 확장 이름은 사전에 없으므로 그대로 보인다 (FR-LAU-048).
        out.extend(
            a.extensions
                .providers()
                .into_iter()
                .map(|(id, name)| ProviderInfo { id: format!("ext.{id}"), title: LocalizedText::new(name) }),
        );
        out
    }

    async fn search(&self, provider: &str, query: &str, limit: usize) -> Vec<ProviderHit> {
        let Some(a) = self.agent() else { return Vec::new() };
        if provider == SETTINGS_PROVIDER {
            return if query.is_empty() { Vec::new() } else { crate::settings_ui::provider_hits(&a, query) };
        }
        if provider == x_mod_menubar::MODULE_ID {
            // 빈 질의의 "제안"에는 넣지 않는다.
            return if query.is_empty() { Vec::new() } else { menubar_items(&a).collect() };
        }
        if let Some(ext) = provider.strip_prefix("ext.") {
            return crate::extensions::search(&a, ext, query, limit).await;
        }
        match a.manager.loaded(provider) {
            Some(m) => m.search(query, limit).await,
            None => Vec::new(),
        }
    }

    fn pro(&self) -> bool {
        self.agent().is_some_and(|a| a.dispatcher.is_pro())
    }

    fn config_dir(&self) -> Option<std::path::PathBuf> {
        self.agent().map(|a| a.config.dirs().config.clone())
    }

    fn entries(&self) -> Vec<CommandEntry> {
        let Some(a) = self.agent() else { return Vec::new() };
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
