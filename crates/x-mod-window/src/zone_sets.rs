//! 구역 세트: 활성화, 번호로 배치, 격자 편집기 (specs/02 §4.6).

use std::collections::HashMap;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::json;
use x_core::{CmdResult, CommandError, Done, Feedback, Invocation, Undo};
use x_i18n::LocalizedText;
use x_pal::{Display, DisplayId};
use x_viewmodel::overlay::{GridEditorVm, GridLabelsVm, kind};

use crate::config::{WindowConfig, ZoneSet};
use crate::drag::rect_vm;
use crate::geom::Position;
use crate::rules::display_by_name;
use crate::{Inner, MODULE_ID, best_display};

/// 디스플레이별 활성 세트를 두는 상태 키.
pub(crate) const ACTIVE_KEY: &str = "active_zone_sets";
const MAX_GAP: i32 = 64;

/// 편집기가 돌려주는 정의.
#[derive(Debug, Deserialize)]
struct Definition {
    #[serde(flatten)]
    set: ZoneSet,
    #[serde(default)]
    gap: Option<i64>,
    #[serde(default)]
    gap_outer: Option<i64>,
}

fn to_value(sets: &[ZoneSet]) -> toml::Value {
    let int = |v: u8| toml::Value::Integer(v.into());
    toml::Value::Array(
        sets.iter()
            .map(|s| {
                let zones = s.zones.iter().map(|z| toml::Value::Array(z.iter().map(|v| int(*v)).collect())).collect();
                toml::Value::Table(toml::Table::from_iter([
                    ("name".to_string(), toml::Value::String(s.name.clone())),
                    ("columns".to_string(), int(s.columns)),
                    ("rows".to_string(), int(s.rows)),
                    ("zones".to_string(), toml::Value::Array(zones)),
                ]))
            })
            .collect(),
    )
}

impl Inner {
    /// 디스플레이의 활성 세트. 고른 적이 없고 세트가 하나뿐이면 그것.
    pub(crate) fn zone_set_for<'a>(&self, cfg: &'a WindowConfig, d: &Display) -> Option<&'a ZoneSet> {
        let active = self.state.lock().active_sets.get(&d.id).cloned();
        match active.and_then(|n| cfg.zone_set(&n)) {
            Some(s) => Some(s),
            None if cfg.zone_sets.len() == 1 => cfg.zone_sets.first(),
            None => None,
        }
    }

    pub(crate) async fn zone_snap(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let _g = self.place_lock.lock().await;
        let win = self.target_window(inv).await?;
        let displays = self.displays().await?;
        let d = best_display(&displays, win.frame).ok_or_else(|| CommandError::failed("window.display.none"))?;
        let cfg = self.cfg.read().clone();
        let set = match inv.str_arg("set") {
            Some(n) => cfg.zone_set(n).ok_or_else(|| CommandError::invalid("set", "window.zone.unknown_set"))?,
            None => self.zone_set_for(&cfg, d).ok_or_else(|| CommandError::failed("window.zone.no_active"))?,
        };
        let index = inv.i64_arg("index").unwrap_or(0);
        let span = usize::try_from(index - 1)
            .ok()
            .and_then(|i| set.span(i))
            .ok_or_else(|| CommandError::invalid("index", "window.zone.no_index"))?;
        let prev = self.mem(win.id);
        let applied =
            self.place(&win, win.frame, &prev, d.work_area, "window.zone.snap", Position::Grid(span), 0).await?;
        Ok(self.done(&win, prev, applied))
    }

    /// `display` 인자, 없으면 활성 창이 있는 디스플레이, 그것도 없으면 주 디스플레이.
    async fn display_arg(&self, inv: &Invocation) -> Result<Display, CommandError> {
        let displays = self.displays().await?;
        if let Some(n) = inv.str_arg("display") {
            return display_by_name(&displays, n)
                .cloned()
                .ok_or_else(|| CommandError::invalid("display", "window.display.unknown"));
        }
        let frame = self.pal(|p| p.windows.focused()).await.ok().flatten().map(|w| w.frame).unwrap_or_default();
        best_display(&displays, frame).cloned().ok_or_else(|| CommandError::failed("window.display.none"))
    }

    async fn set_active_sets(self: &Arc<Self>, sets: HashMap<DisplayId, String>) {
        self.ctx.env.state.set(MODULE_ID, ACTIVE_KEY, json!(sets));
        self.state.lock().active_sets = sets;
        self.refresh_drag(true).await;
    }

    pub(crate) async fn zone_activate(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let name = inv.str_arg("set").unwrap_or_default().to_string();
        // 빈 이름은 끄기다.
        if !name.is_empty() && self.cfg.read().zone_set(&name).is_none() {
            return Err(CommandError::invalid("set", "window.zone.unknown_set"));
        }
        let d = self.display_arg(inv).await?;
        let before = self.state.lock().active_sets.clone();
        let mut now = before.clone();
        if name.is_empty() {
            now.remove(&d.id);
        } else {
            now.insert(d.id.clone(), name.clone());
        }
        self.set_active_sets(now).await;
        let me = self.clone();
        let text = if name.is_empty() {
            LocalizedText::new("window.zone.deactivated")
        } else {
            LocalizedText::new("window.zone.activated").arg("set", &name)
        };
        Ok(Done::ok()
            .result(json!({ "display": d.id, "set": name }))
            .feedback(Feedback::success("icon.window.zone", text))
            .undo(Undo::new("window.zone.undo", move || async move {
                me.set_active_sets(before).await;
                Ok(())
            })))
    }

    /// 격자 편집기를 연다. 이름이 새것이면 3열 1행 격자로 시작한다 (FR-WIN-061).
    pub(crate) async fn zone_edit(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let d = self.display_arg(inv).await?;
        let cfg = self.cfg.read().clone();
        let l = &self.ctx.env.localizer;
        let set = match inv.str_arg("set") {
            Some(n) => cfg.zone_set(n).cloned().unwrap_or_else(|| new_set(n.into())),
            None => self.zone_set_for(&cfg, &d).cloned().unwrap_or_else(|| {
                let base = l.text("window.zone.new_name");
                let free = (1..).map(|i| format!("{base} {i}")).find(|n| cfg.zone_set(n).is_none());
                new_set(free.unwrap_or(base))
            }),
        };
        let t = |k: &str| l.text(&format!("window.zone.editor.{k}"));
        self.view(
            kind::GRID,
            &GridEditorVm {
                visible: true,
                name: set.name.clone(),
                display: d.id.0.clone(),
                area: rect_vm(d.work_area),
                columns: set.columns,
                rows: set.rows,
                max_columns: ZoneSet::MAX_COLUMNS,
                max_rows: ZoneSet::MAX_ROWS,
                gap: cfg.gaps.inner,
                gap_outer: cfg.gaps.outer,
                max_gap: MAX_GAP,
                zones: set.zones,
                labels: GridLabelsVm {
                    title: t("title"),
                    hint: t("hint"),
                    name: t("name"),
                    columns: t("columns"),
                    rows: t("rows"),
                    gap: t("gap"),
                    gap_outer: t("gap_outer"),
                    delete: t("delete"),
                    save: t("save"),
                    cancel: t("cancel"),
                },
                save_command: "window.zone.save".into(),
            },
        );
        Ok(Done::ok().result(json!({ "set": set.name, "display": d.id })))
    }

    /// 편집기가 저장한 세트를 검증해 설정에 쓰고 그 디스플레이에 켠다.
    pub(crate) async fn zone_save(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let invalid = || CommandError::invalid("definition", "window.zone.invalid");
        let mut def: Definition =
            serde_json::from_str(inv.str_arg("definition").unwrap_or_default()).map_err(|_| invalid())?;
        def.set.name = def.set.name.trim().to_string();
        if !def.set.is_valid() {
            return Err(invalid());
        }
        let d = self.display_arg(inv).await?;
        let mut sets = self.cfg.read().zone_sets.clone();
        match sets.iter_mut().find(|s| s.name == def.set.name) {
            Some(s) => *s = def.set.clone(),
            None => sets.push(def.set.clone()),
        }
        self.write_config("window.zone_set", to_value(&sets)).await?;
        self.cfg.write().zone_sets = sets;
        let gaps = self.cfg.read().gaps;
        for (key, v, now) in [("window.gap", def.gap, gaps.inner), ("window.gap_outer", def.gap_outer, gaps.outer)] {
            if let Some(v) = v.map(|v| v.clamp(0, MAX_GAP.into())).filter(|v| *v != i64::from(now)) {
                self.write_config(key, toml::Value::Integer(v)).await?;
            }
        }
        let mut active = self.state.lock().active_sets.clone();
        active.insert(d.id, def.set.name.clone());
        self.set_active_sets(active).await;
        Ok(Done::ok().result(json!({ "set": def.set.name })).feedback(Feedback::success(
            "icon.window.zone",
            LocalizedText::new("window.zone.saved").arg("set", &def.set.name),
        )))
    }
}

fn new_set(name: String) -> ZoneSet {
    ZoneSet { name, columns: 3, rows: 1, zones: vec![[0, 0, 1, 1], [1, 0, 1, 1], [2, 0, 1, 1]] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_value_roundtrips() {
        let sets = vec![new_set("집 \"모니터\"".into()), new_set("b".into())];
        let doc = format!("zone_set = {}", to_value(&sets));
        assert_eq!(WindowConfig::from_toml(&toml::from_str(&doc).unwrap()).zone_sets, sets);
    }
}
