//! 앱별 규칙 (FR-WIN-065, 066).

use std::sync::Arc;

use serde_json::json;
use x_core::{ArgValue, CmdResult, CommandError, Done, Feedback, Invocation, Origin};
use x_i18n::LocalizedText;
use x_pal::{Display, Rect, WindowId, WindowInfo};

use crate::commands::snap_kind;
use crate::config::{Rule, WindowConfig, title_matches};
use crate::geom::Position;
use crate::zones::first_position;
use crate::{Inner, best_display, refusal};

/// 창에 맞는 첫 규칙. 제목 패턴이 있는 규칙이 먼저다.
fn matching<'a>(rules: &'a [Rule], w: &WindowInfo) -> Option<&'a Rule> {
    let hit = |r: &&Rule| {
        r.app.eq_ignore_ascii_case(&w.app_id)
            && r.title.as_deref().is_none_or(|p| w.title.as_deref().is_some_and(|t| title_matches(p, t)))
    };
    rules.iter().filter(|r| r.title.is_some()).find(hit).or_else(|| rules.iter().find(hit))
}

/// `primary`, `builtin`, 식별자. 없는 디스플레이면 `None`.
pub(crate) fn display_by_name<'a>(displays: &'a [Display], name: &str) -> Option<&'a Display> {
    displays.iter().find(|d| match name {
        "primary" => d.primary,
        "builtin" => d.builtin,
        id => d.id.0 == id,
    })
}

impl Inner {
    fn rule_place(&self, cfg: &WindowConfig, rule: &Rule, d: &Display) -> Option<(Rect, Position)> {
        let work = d.work_area;
        let pos = match rule.place.strip_prefix("zone:") {
            Some(n) => {
                let index = n.trim().parse::<usize>().ok()?.checked_sub(1)?;
                Position::Grid(self.zone_set_for(cfg, d)?.span(index)?)
            }
            None => first_position(snap_kind(&format!("window.snap.{}", rule.place))?, work, cfg)?,
        };
        Some((work, pos))
    }

    /// 새 창. 티어와 활동 기록을 위해 커맨드로 부른다.
    pub(crate) async fn apply_rule_to_new(&self, id: WindowId) {
        let Ok(win) = self.pal(move |p| p.windows.get(id)).await else { return };
        let hit = matching(&self.cfg.read().rules, &win).is_some();
        if !hit || refusal(&win).is_some() || self.is_ignored(&win.app_id) {
            return;
        }
        let inv = Invocation::new("window.rule.apply", Origin::Rule("window.rule".into()))
            .with_arg("window", ArgValue::Str(id.0.to_string()));
        if let Err(e) = self.ctx.env.invoker.invoke(inv).await {
            tracing::debug!(error = %e, "앱별 규칙을 적용하지 못함");
        }
    }

    /// `window`나 `app`으로 좁힌 열린 창에 규칙을 적용한다.
    pub(crate) async fn rule_apply(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let cfg = self.cfg.read().clone();
        if cfg.rules.is_empty() {
            return Err(CommandError::failed("window.rule.none"));
        }
        let only = inv.str_arg("window").and_then(|s| s.parse::<u64>().ok()).map(WindowId);
        let app = inv.str_arg("app").map(str::to_string);
        let _g = self.place_lock.lock().await;
        let windows = self
            .pal(move |p| {
                p.windows.capabilities().require()?;
                match only {
                    Some(id) => Ok(vec![p.windows.get(id)?]),
                    None => p.windows.list(),
                }
            })
            .await?;
        let displays = self.displays().await?;
        let mut moved = Vec::new();
        let mut failed = 0;
        for w in &windows {
            if app.as_deref().is_some_and(|a| !a.eq_ignore_ascii_case(&w.app_id))
                || refusal(w).is_some()
                || self.is_ignored(&w.app_id)
            {
                continue;
            }
            let Some(rule) = matching(&cfg.rules, w) else { continue };
            let named = rule.display.as_deref().and_then(|n| display_by_name(&displays, n));
            let Some(d) = named.or_else(|| best_display(&displays, w.frame)) else { continue };
            let Some((work, pos)) = self.rule_place(&cfg, rule, d) else {
                failed += 1;
                continue;
            };
            let prev = self.mem(w.id);
            match self.place(w, w.frame, &prev, work, "window.rule.apply", pos, 0).await {
                Ok(_) => moved.push((w.id, w.frame, prev)),
                Err(e @ CommandError::Unavailable { .. }) if moved.is_empty() => return Err(e),
                Err(_) => failed += 1,
            }
        }
        let n = moved.len();
        let mut done = Done::ok().result(json!({ "moved": n, "failed": failed }));
        if inv.origin.is_user_surface() || failed > 0 {
            let text = LocalizedText::new("window.rule.done").arg("moved", n).arg("failed", failed);
            done = done.feedback(if failed > 0 {
                Feedback::warning("icon.window.rule", text)
            } else {
                Feedback::success("icon.window.rule", text)
            });
        }
        Ok(if n > 0 { done.undo(self.undo_all(moved)) } else { done })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_rules_win_over_app_rules() {
        let r = |title: Option<&str>, place: &str| Rule {
            app: "com.A".into(),
            title: title.map(String::from),
            place: place.into(),
            display: None,
        };
        let rules = [r(None, "maximize"), r(Some("Log*"), "left-half")];
        let mut w = WindowInfo {
            id: WindowId(1),
            app_id: "com.a".into(),
            pid: 1,
            frame: Rect::new(0, 0, 1, 1),
            fullscreen: false,
            movable: true,
            resizable: true,
            is_dialog: false,
            title: Some("log 1".into()),
        };
        assert_eq!(matching(&rules, &w).unwrap().place, "left-half");
        w.title = None;
        assert_eq!(matching(&rules, &w).unwrap().place, "maximize");
        w.app_id = "other".into();
        assert!(matching(&rules, &w).is_none());
    }
}
