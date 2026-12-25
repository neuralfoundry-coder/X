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
}

impl StatusComposer {
    pub fn publish(&self, a: &Agent) {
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
        let vm = StatusItemsVm { items, main_icon, main_badge: badge, main_visible };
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

    pub fn set_panel(&self, a: &Agent, visible: bool) {
        self.panel_visible.store(visible, Ordering::SeqCst);
        // 패널이 열려 있는 동안 모니터 샘플링을 높인다 (FR-MON-022).
        a.manager.env().bus.set("ui.panel.visible", serde_json::Value::Bool(visible));
        self.publish_panel(a, true);
    }

    pub fn panel_visible(&self) -> bool {
        self.panel_visible.load(Ordering::SeqCst)
    }

    fn publish_panel(&self, a: &Agent, force: bool) {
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
        });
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
        // 설정의 타일 순서
        let order: Vec<String> = a
            .config
            .get("command.panel.tiles")
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        tiles.sort_by_key(|t| order.iter().position(|o| t.id.starts_with(o.as_str())).unwrap_or(usize::MAX));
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
        let vm = PanelVm { visible: self.panel_visible(), tiles, recent };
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
