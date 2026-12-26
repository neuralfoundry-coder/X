//! 코어가 직접 띄우는 화면: 치트시트(FR-CMD-026), 방사형 메뉴(FR-CMD-016), 시트.
//! 시트는 온보딩·가져오기·스크립트 신뢰처럼 "글 + 줄 + 버튼"인 화면이 함께 쓴다.

use std::sync::Arc;

use parking_lot::Mutex;
use x_core::{ArgValues, CommandId, Feedback, Invocation, Origin};
use x_i18n::LocalizedText;
use x_viewmodel::*;

use crate::Agent;

/// 중심에서 이만큼(pt) 벗어나야 방향으로 본다.
const RADIAL_DEAD_ZONE: i32 = 24;
/// [`x_command::DIRECTIONS`]에서 오른쪽의 번호.
const RIGHT: usize = 2;

#[derive(Default)]
pub struct CoreViews {
    cheat: Mutex<Option<String>>,
    radial: Mutex<OpenRadial>,
    /// 지금 떠 있는 시트.
    sheet: Mutex<Option<String>>,
}

#[derive(Default)]
struct OpenRadial {
    generation: u64,
    menu: Option<x_command::RadialMenu>,
    hold: bool,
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
        let before = std::mem::replace(&mut *self.sheet.lock(), vm.visible.then(|| vm.id.clone()));
        a.shell.view(VIEW_SHEET, to_json(&vm));
        if let Some(b) = before.filter(|b| *b != vm.id) {
            a.extensions.sheet_covered(&b);
        }
    }

    pub fn sheet_open(&self) -> bool {
        self.sheet.lock().is_some()
    }

    pub fn close_sheet(&self, a: &Agent, id: &str) {
        let mut s = self.sheet.lock();
        // 그사이 다른 시트가 떴으면 그것을 닫지 않는다.
        if s.as_deref() == Some(id) {
            *s = None;
            drop(s);
            a.shell.view(VIEW_SHEET, to_json(&SheetVm { id: id.into(), ..Default::default() }));
            a.extensions.sheet_closed();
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
            CoreViewIntent::PanelSearch { text } => a.status.search(a, text),
            CoreViewIntent::PanelRun { command } => {
                a.panel(false);
                // 필수 인자가 있으면 최소 팔레트로 받는다.
                if a.palette.ask_args(a, &command) {
                    return;
                }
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

    /// 방사형 메뉴를 연 단축키(또는 그것을 담은 프리셋)를 뗐다: 셸이 가리키던 것을 답하게 한다.
    pub fn on_released(&self, a: &Arc<Agent>, command: &str) {
        let ours = || a.dispatcher.targets(&CommandId::new(command)).iter().any(|(c, _)| c.as_str() == RADIAL_SHOW);
        if self.radial.lock().menu.is_some() && (command == RADIAL_SHOW || ours()) {
            self.push_radial(a, true);
        }
    }

    /// `hold`면 수식키나 단축키를 뗄 때 고른 것으로 본다. 다른 표면에서 열면 클릭으로 고른다.
    pub fn open_radial(&self, a: &Agent, name: Option<&str>, hold: bool) -> Result<(), LocalizedText> {
        let (menus, _) = x_command::parse_radial(a.config.get("command.radial").as_ref(), &a.dispatcher.registry());
        let menu = match name {
            Some(n) => menus.into_iter().find(|m| m.name == n),
            None => menus.into_iter().next(),
        }
        .filter(|m| !m.items.is_empty())
        .ok_or_else(|| LocalizedText::new("command.radial.none"))?;
        {
            let mut r = self.radial.lock();
            r.generation += 1;
            (r.menu, r.hold) = (Some(menu), hold);
        }
        self.push_radial(a, false);
        Ok(())
    }

    fn push_radial(&self, a: &Agent, commit: bool) {
        let r = self.radial.lock();
        let reg = a.dispatcher.registry();
        // 화면의 항목은 오른쪽에서 시계 방향이다.
        let slot = |n: usize| {
            let dir = (n + RIGHT) % x_command::DIRECTIONS.len();
            let i = r.menu.as_ref()?.items.iter().find(|i| i.direction == dir)?;
            let spec = &reg.get(&i.command)?.spec;
            Some(overlay::RadialItemVm {
                title: a.localizer.render(&spec.title),
                icon: spec.icon.clone(),
                preview: None,
                enabled: a.dispatcher.availability(&i.command).is_ok(),
            })
        };
        let empty =
            || overlay::RadialItemVm { title: String::new(), icon: String::new(), preview: None, enabled: false };
        let vm = overlay::RadialVm {
            visible: r.menu.is_some(),
            generation: r.generation,
            items: match r.menu {
                Some(_) => (0..x_command::DIRECTIONS.len()).map(|n| slot(n).unwrap_or_else(empty)).collect(),
                None => vec![],
            },
            dead_zone: RADIAL_DEAD_ZONE,
            hold: r.hold,
            commit,
            motion: "system".into(),
            cancel_label: a.localizer.text("window.radial.cancel"),
            choose_command: "command.radial.choose".into(),
            size_command: String::new(),
        };
        drop(r);
        a.shell.view(overlay::kind::RADIAL, to_json(&vm));
    }

    /// 셸이 고른 항목. 없으면 취소다. 지난 메뉴의 답은 버린다.
    pub fn choose_radial(&self, a: &Arc<Agent>, generation: Option<i64>, item: Option<i64>) {
        let menu = {
            let mut r = self.radial.lock();
            if generation != Some(r.generation as i64) {
                return;
            }
            r.menu.take()
        };
        let Some(menu) = menu else { return };
        self.push_radial(a, false);
        let n = x_command::DIRECTIONS.len();
        let dir = item.and_then(|i| usize::try_from(i).ok()).filter(|i| *i < n).map(|i| (i + RIGHT) % n);
        if let Some(i) = menu.items.into_iter().find(|i| Some(i.direction) == dir) {
            a.run_detached(i.command, i.args, Origin::Hotkey);
        }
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
            crate::terms::SHEET => crate::terms::press(self, button),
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
            id if id.starts_with(crate::extensions::SHEETS) => crate::extensions::sheet_button(self, id, button),
            crate::compat::SHEET => crate::compat::sheet_button(self, button).await,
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
            crate::terms::SHEET => crate::terms::set_value(self, key, toml_value),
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
