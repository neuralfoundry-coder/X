//! 코어가 직접 띄우는 화면: 치트시트(FR-CMD-026), 방사형 메뉴(FR-CMD-016), 시트.
//! 시트는 온보딩·가져오기·스크립트 신뢰처럼 "글 + 줄 + 버튼"인 화면이 함께 쓴다.

use std::sync::Arc;

use parking_lot::Mutex;
use x_core::{ArgValues, CommandId, Feedback, Invocation, Origin};
use x_i18n::LocalizedText;
use x_viewmodel::*;

use crate::Agent;

/// 중심에서 이만큼(pt) 벗어나야 방향으로 본다.
const RADIAL_DEAD_ZONE: f64 = 24.0;

#[derive(Default)]
pub struct CoreViews {
    cheat: Mutex<Option<String>>,
    radial: Mutex<Option<OpenRadial>>,
    /// 지금 떠 있는 시트.
    sheet: Mutex<Option<String>>,
}

struct OpenRadial {
    menu: x_command::RadialMenu,
    selected: Option<usize>,
}

fn to_json(v: &impl serde::Serialize) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or_default()
}

/// `(이름, 스타일)`로 버튼을 만든다. 글자는 `sheet.button.<이름>`.
pub fn button(a: &Agent, id: &str, style: ButtonStyle) -> SheetButtonVm {
    SheetButtonVm { id: id.into(), label: a.localizer.text(&format!("sheet.button.{id}")), style, enabled: true }
}

const RADIAL_SHOW: &str = "command.radial.show";

impl CoreViews {
    // ───────────────────────────── 시트 ─────────────────────────────

    pub fn show_sheet(&self, a: &Agent, vm: SheetVm) {
        *self.sheet.lock() = vm.visible.then(|| vm.id.clone());
        a.shell.view(VIEW_SHEET, to_json(&vm));
    }

    pub fn close_sheet(&self, a: &Agent, id: &str) {
        let mut s = self.sheet.lock();
        // 그사이 다른 시트가 떴으면 그것을 닫지 않는다.
        if s.as_deref() == Some(id) {
            *s = None;
            drop(s);
            a.shell.view(VIEW_SHEET, to_json(&SheetVm { id: id.into(), ..Default::default() }));
        }
    }

    // ───────────────────────────── 의도 ─────────────────────────────

    pub async fn intent(&self, a: &Arc<Agent>, i: CoreViewIntent) {
        match i {
            CoreViewIntent::SheetButton { id, button } => a.sheet_button(&id, &button).await,
            CoreViewIntent::SheetValue { id, key, toml_value } => a.sheet_value(&id, &key, &toml_value).await,
            CoreViewIntent::CheatsheetSearch { text } => {
                if let Some(q) = self.cheat.lock().as_mut() {
                    *q = text;
                }
                self.push_cheatsheet(a);
            }
            CoreViewIntent::CheatsheetRun { command } => {
                self.close_cheatsheet(a);
                a.invoke(&command, serde_json::json!({}), Origin::Palette, false);
            }
            CoreViewIntent::CheatsheetClose => self.close_cheatsheet(a),
            CoreViewIntent::RadialMove { dx, dy } => self.radial_move(a, dx, dy),
            CoreViewIntent::RadialRelease => self.radial_release(a),
            CoreViewIntent::RadialClose => {
                self.radial.lock().take();
                self.hide_radial(a);
            }
            CoreViewIntent::PanelSearch { text } => a.status.search(a, text),
            CoreViewIntent::PanelRun { command } => {
                a.panel(false);
                a.invoke(&command, serde_json::json!({}), Origin::Panel, false);
            }
            CoreViewIntent::PanelTileAdd { id } => a.status.edit_tiles(a, |t| t.push(id)).await,
            CoreViewIntent::PanelTileRemove { id } => a.status.edit_tiles(a, |t| t.retain(|x| *x != id)).await,
            CoreViewIntent::PanelTileMove { id, before } => {
                a.status
                    .edit_tiles(a, |t| {
                        t.retain(|x| *x != id);
                        let at = before.and_then(|b| t.iter().position(|x| *x == b)).unwrap_or(t.len());
                        t.insert(at, id);
                    })
                    .await
            }
            CoreViewIntent::IconVisibility { visible } => a.status.set_icon_visible(visible),
            CoreViewIntent::KeyLayoutChanged => a.apply_keymap(),
        }
    }

    // ───────────────────────────── 치트시트 ─────────────────────────────

    pub fn toggle_cheatsheet(&self, a: &Agent) {
        if self.cheat.lock().take().is_some() {
            return self.hide_cheatsheet(a);
        }
        *self.cheat.lock() = Some(String::new());
        self.push_cheatsheet(a);
    }

    fn close_cheatsheet(&self, a: &Agent) {
        self.cheat.lock().take();
        self.hide_cheatsheet(a);
    }

    fn hide_cheatsheet(&self, a: &Agent) {
        let vm = CheatSheetVm {
            visible: false,
            title: String::new(),
            query: String::new(),
            placeholder: String::new(),
            groups: vec![],
            empty: None,
        };
        a.shell.view(VIEW_CHEATSHEET, to_json(&vm));
    }

    fn push_cheatsheet(&self, a: &Agent) {
        let Some(query) = self.cheat.lock().clone() else { return };
        a.shell.view(VIEW_CHEATSHEET, to_json(&cheatsheet(a, &query)));
    }

    // ───────────────────────────── 방사형 메뉴 ─────────────────────────────

    /// 방사형 메뉴를 연 단축키(또는 그것을 담은 프리셋)를 뗐다: 가리키던 것을 실행하고 닫는다.
    pub fn on_released(&self, a: &Arc<Agent>, command: &str) {
        let ours = || a.dispatcher.targets(&CommandId::new(command)).iter().any(|(c, _)| c.as_str() == RADIAL_SHOW);
        if self.radial.lock().is_some() && (command == RADIAL_SHOW || ours()) {
            self.radial_release(a);
        }
    }

    pub fn open_radial(&self, a: &Agent, name: Option<&str>) -> Result<(), LocalizedText> {
        let (menus, _) = x_command::parse_radial(a.config.get("command.radial").as_ref(), &a.dispatcher.registry());
        let menu = match name {
            Some(n) => menus.into_iter().find(|m| m.name == n),
            None => menus.into_iter().next(),
        }
        .filter(|m| !m.items.is_empty())
        .ok_or_else(|| LocalizedText::new("command.radial.none"))?;
        *self.radial.lock() = Some(OpenRadial { menu, selected: None });
        self.push_radial(a);
        Ok(())
    }

    fn push_radial(&self, a: &Agent) {
        let g = self.radial.lock();
        let Some(r) = g.as_ref() else { return };
        let reg = a.dispatcher.registry();
        let items = r
            .menu
            .items
            .iter()
            .filter_map(|i| {
                let spec = &reg.get(&i.command)?.spec;
                Some(RadialItemVm {
                    direction: i.direction as u8,
                    title: a.localizer.render(&spec.title),
                    icon: spec.icon.clone(),
                    disabled_reason: a
                        .dispatcher
                        .availability(&i.command)
                        .err()
                        .map(|e| a.localizer.render(&e.message())),
                })
            })
            .collect();
        let vm = RadialVm { visible: true, menu: r.menu.name.clone(), items, selected: r.selected.map(|s| s as u8) };
        drop(g);
        a.shell.view(VIEW_RADIAL, to_json(&vm));
    }

    fn hide_radial(&self, a: &Agent) {
        let vm = RadialVm { visible: false, menu: String::new(), items: vec![], selected: None };
        a.shell.view(VIEW_RADIAL, to_json(&vm));
    }

    fn radial_move(&self, a: &Agent, dx: f64, dy: f64) {
        {
            let mut g = self.radial.lock();
            let Some(r) = g.as_mut() else { return };
            let dir = x_command::direction_at(dx, dy, RADIAL_DEAD_ZONE)
                .filter(|d| r.menu.items.iter().any(|i| i.direction == *d));
            if dir == r.selected {
                return;
            }
            r.selected = dir;
        }
        self.push_radial(a);
    }

    fn radial_release(&self, a: &Arc<Agent>) {
        let Some(r) = self.radial.lock().take() else { return };
        self.hide_radial(a);
        // 가운데에서 떼면 취소다.
        let Some(i) = r.selected.and_then(|d| r.menu.items.into_iter().find(|i| i.direction == d)) else { return };
        a.run_detached(i.command, i.args, Origin::Hotkey);
    }
}

/// 지금 유효한 단축키 전체. 꺼진 모듈의 것은 동작하지 않으므로 뺀다.
fn cheatsheet(a: &Agent, query: &str) -> CheatSheetVm {
    let os = a.manager.env().platform.os;
    let km = a.keymap.read();
    let reg = a.dispatcher.registry();
    let forms = x_hangul::query_forms(query, true, true);
    let (map, slots) = km.hook_map();
    let active: std::collections::HashSet<&CommandId> = map.values().map(|s| &slots[*s as usize]).collect();
    let mut groups: Vec<CheatGroupVm> = Vec::new();
    let mut add = |id: &CommandId, keys: String| {
        let Some(e) = reg.get(id) else { return };
        if a.dispatcher.availability(id).is_err() {
            return;
        }
        let title = a.localizer.render(&e.spec.title);
        if !forms.is_empty() && !crate::palette::matches(&forms, &title) && !crate::palette::matches(&forms, &keys) {
            return;
        }
        let g = a.localizer.render(&LocalizedText::new(format!("module.{}.title", e.module)));
        let row = CheatRowVm { keys, title, command: id.to_string() };
        match groups.iter_mut().find(|x| x.title == g) {
            Some(x) => x.rows.push(row),
            None => groups.push(CheatGroupVm { title: g, rows: vec![row] }),
        }
    };
    for (id, chords) in &km.bindings {
        if active.contains(id) {
            let keys: Vec<_> = chords.iter().map(|c| x_command::format_chord_display(c, os)).collect();
            add(id, keys.join(" · "));
        }
    }
    for (first, nexts) in &km.sequences {
        for (k, id) in nexts {
            add(id, format!("{} {}", x_command::format_chord_display(first, os), k.name()));
        }
    }
    CheatSheetVm {
        visible: true,
        title: a.localizer.text("module.keymap.title"),
        query: query.to_string(),
        placeholder: a.localizer.text("command.cheatsheet.search"),
        empty: groups.is_empty().then(|| a.localizer.text("palette.empty")),
        groups,
    }
}

impl Agent {
    /// 기다리지 않고 실행한다.
    pub(crate) fn run_detached(self: &Arc<Self>, command: CommandId, args: ArgValues, origin: Origin) {
        let d = self.dispatcher.clone();
        self.handle.spawn(async move {
            let mut inv = Invocation::new(command, origin);
            inv.args = args;
            let _ = d.run(inv).await;
        });
    }

    async fn sheet_button(self: &Arc<Self>, id: &str, button: &str) {
        match id {
            "safe-mode" => crate::settings_ui::safe_mode_button(self, button).await,
            crate::scripts::TRUST_SHEET => crate::scripts::trust_button(self, button).await,
            // 결과만 보여 주는 시트.
            crate::scripts::OUTPUT_SHEET => {
                if button == "copy" {
                    crate::scripts::copy_last_output(self);
                    self.hud.show(&Feedback::success("icon.command", "command.script.copied"));
                }
                self.views.close_sheet(self, id);
            }
            crate::setup::SHEET => crate::setup::sheet_button(self, button).await,
            crate::import::SHEET => crate::import::sheet_button(self, button).await,
            crate::conflicts::SHEET | crate::conflicts::ENABLE_SHEET | crate::conflicts::DISABLE_SHEET => {
                crate::conflicts::sheet_button(self, id, button).await
            }
            crate::cloud::UPDATE | crate::cloud::RECOVERY | crate::cloud::SYNC_WARN => {
                crate::cloud::sheet_button(self, id, button).await
            }
            crate::keymap_page::USER_SHEET | crate::keymap_page::RADIAL_SHEET => {
                crate::keymap_page::sheet_button(self, id, button).await
            }
            _ => crate::data::sheet_button(self, id, button).await,
        }
    }

    async fn sheet_value(self: &Arc<Self>, id: &str, key: &str, toml_value: &str) {
        match id {
            crate::setup::SHEET => crate::setup::set_value(self, key, toml_value).await,
            crate::import::SHEET => {
                crate::import::set_value(self, key, toml_value).await;
                crate::import::show(self);
            }
            crate::conflicts::SHEET | crate::conflicts::ENABLE_SHEET => {
                crate::conflicts::set_value(self, key, toml_value);
            }
            crate::cloud::RECOVERY => crate::cloud::sheet_value(self, id, key, toml_value),
            crate::keymap_page::USER_SHEET | crate::keymap_page::RADIAL_SHEET => {
                crate::keymap_page::sheet_value(self, id, key, toml_value)
            }
            _ => crate::data::set_value(self, id, key, toml_value),
        }
    }
}
