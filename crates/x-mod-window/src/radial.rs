//! 창 동작용 방사형 메뉴 (specs/02 §4.4). 방향 판정은 셸이 받은 항목 표로 한다.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::time::Instant;
use x_core::{ArgValue, CmdResult, CommandError, Done, Invocation, Origin};
use x_pal::{Rect, WindowInfo};
use x_viewmodel::overlay::{RadialItemVm, RadialVm, kind};

use crate::commands::{SnapKind, snap_kind};
use crate::config::{DIRECTIONS, WindowConfig};
use crate::drag::rect_vm;
use crate::geom::{Position, push_inside, snap_rect};
use crate::zones::first_position;
use crate::{Inner, best_display};

/// 셸의 답이 끝내 오지 않은 메뉴는 이만큼 지나면 닫힌 것으로 본다.
const STALE: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
pub(crate) struct RadialState {
    generation: u64,
    open: Option<Open>,
}

#[derive(Clone, Debug)]
struct Open {
    win: WindowInfo,
    work: Rect,
    hold: bool,
    /// 크기 순환 번호 (FR-WIN-050).
    size: usize,
    at: Instant,
}

/// 뗀 것을 수식키로 알 수 있는 단축키인가. 모르면 그렇다고 본다. 연속 단축키는 마지막 조합을 본다.
fn holdable(shortcut: Option<&str>) -> bool {
    let last = shortcut.and_then(|s| s.split_whitespace().last());
    last.is_none_or(|c| c.contains(['⌃', '⌥', '⇧', '⌘']) || c.contains('+'))
}

/// 순환 크기를 반영한 위치.
fn sized(kind: SnapKind, size: usize, work: Rect, cfg: &WindowConfig) -> Option<Position> {
    match kind {
        SnapKind::Cycled(c) if size > 0 && !cfg.cycle.is_empty() => Some(c.position(cfg.cycle[size % cfg.cycle.len()])),
        k => first_position(k, work, cfg),
    }
}

impl Inner {
    fn publish_radial(&self, generation: u64, open: Option<&Open>, commit: bool) {
        let cfg = self.cfg.read().clone();
        let l = &self.ctx.env.localizer;
        let entries = if open.is_some() { self.ctx.env.commands.entries() } else { Vec::new() };
        let items = open.map_or_else(Vec::new, |o| {
            let free = self.mem(o.win.id).free;
            let item = |cmd: &String| {
                let entry = entries.iter().find(|e| e.spec.id.as_str() == cmd);
                let preview = snap_kind(cmd).and_then(|k| match k {
                    SnapKind::Restore => free.map(|f| push_inside(f, o.work)),
                    k => sized(k, o.size, o.work, &cfg).map(|p| snap_rect(o.work, cfg.gaps, p, o.win.frame)),
                });
                RadialItemVm {
                    title: match entry {
                        Some(e) => l.render(&e.spec.title),
                        None if cmd.is_empty() => String::new(),
                        None => l.text(&format!("cmd.{cmd}.title")),
                    },
                    icon: entry.map(|e| e.spec.icon.clone()).unwrap_or_else(|| {
                        cmd.strip_prefix("window.snap.").map(|n| format!("icon.window.{n}")).unwrap_or_default()
                    }),
                    preview: preview.map(rect_vm),
                    enabled: !cmd.is_empty() && entry.is_none_or(|e| e.disabled_reason.is_none()),
                }
            };
            cfg.radial_items.iter().map(item).collect()
        });
        self.view(
            kind::RADIAL,
            &RadialVm {
                visible: open.is_some(),
                generation,
                items,
                dead_zone: cfg.radial_dead_zone,
                hold: open.is_some_and(|o| o.hold),
                commit,
                motion: cfg.motion.as_str().into(),
                cancel_label: l.text("window.radial.cancel"),
                choose_command: "window.radial.choose".into(),
                size_command: "window.radial.size".into(),
            },
        );
    }

    /// 열거나, 이미 열려 있으면 크기를 다음으로 바꾼다 (FR-WIN-045, 050).
    pub(crate) async fn radial_show(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        if inv.context.repeat {
            return Ok(Done::ok().result(json!({ "ignored": "repeat" })));
        }
        let shown = {
            let r = self.radial.lock();
            r.open.clone().filter(|o| o.at.elapsed() < STALE).map(|o| (r.generation, o))
        };
        match shown {
            Some((_, o)) if o.hold => return self.resize_radial(1),
            // 클릭 방식에서 다시 누르면 적용이다. 무엇을 가리키는지는 셸이 안다 (FR-WIN-049).
            Some((generation, o)) => {
                self.publish_radial(generation, Some(&o), true);
                return Ok(Done::ok().result(json!({ "generation": generation })));
            }
            None => {}
        }
        // 대상은 여는 순간의 활성 창이고 메뉴가 떠 있는 동안 바뀌지 않는다.
        let win = self.target_window(inv).await?;
        let displays = self.displays().await?;
        let work = best_display(&displays, win.frame)
            .map(|d| d.work_area)
            .ok_or_else(|| CommandError::failed("window.display.none"))?;
        // 수식키가 있는 단축키로 열었을 때만 "떼면 적용"이 있다. 나머지는 클릭으로 고른다 (FR-WIN-049).
        let hold = inv.origin == Origin::Hotkey && {
            let all = self.ctx.env.commands.entries();
            holdable(all.iter().find(|e| e.spec.id == inv.command).and_then(|e| e.shortcut.as_deref()))
        };
        let open = Open { win, work, hold, size: 0, at: Instant::now() };
        let generation = {
            let mut r = self.radial.lock();
            r.generation += 1;
            r.open = Some(open.clone());
            r.generation
        };
        self.publish_radial(generation, Some(&open), false);
        Ok(Done::ok().result(json!({ "generation": generation })))
    }

    fn resize_radial(&self, delta: i64) -> CmdResult {
        let n = self.cfg.read().cycle.len().max(1) as i64;
        let (generation, open) = {
            let mut r = self.radial.lock();
            let g = r.generation;
            let Some(o) = r.open.as_mut() else { return Ok(Done::ok()) };
            o.size = (o.size as i64 + delta).rem_euclid(n) as usize;
            (g, o.clone())
        };
        self.publish_radial(generation, Some(&open), false);
        Ok(Done::ok().result(json!({ "size": open.size })))
    }

    pub(crate) fn radial_size(&self, inv: &Invocation) -> CmdResult {
        if inv.i64_arg("generation") != Some(self.radial.lock().generation as i64) {
            return Ok(Done::ok().result(json!({ "ignored": "generation" })));
        }
        self.resize_radial(inv.i64_arg("delta").unwrap_or(1))
    }

    /// 고른 방향을 적용한다. `item`이 없으면 취소다 (FR-WIN-046).
    pub(crate) async fn radial_choose(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let (generation, open) = {
            let mut r = self.radial.lock();
            if inv.i64_arg("generation") != Some(r.generation as i64) {
                return Ok(Done::ok().result(json!({ "ignored": "generation" })));
            }
            (r.generation, r.open.take())
        };
        let Some(open) = open else { return Ok(Done::ok().result(json!({ "ignored": "closed" }))) };
        self.publish_radial(generation, None, false);
        let cfg = self.cfg.read().clone();
        let cmd = inv
            .i64_arg("item")
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| *i < DIRECTIONS.len())
            .map(|i| cfg.radial_items[i].clone())
            .filter(|c| !c.is_empty());
        let Some(cmd) = cmd else { return Ok(Done::ok().result(json!({ "cancelled": true }))) };
        let id = open.win.id;
        match snap_kind(&cmd) {
            Some(k) if k != SnapKind::Restore => {
                let _g = self.place_lock.lock().await;
                let target = Invocation::new(cmd.as_str(), inv.origin.clone())
                    .with_arg("window", ArgValue::Str(id.0.to_string()));
                let win = self.target_window(&target).await?;
                let pos = sized(k, open.size, open.work, &cfg).expect("복원은 위에서 걸렀다");
                let prev = self.mem(id);
                let applied = self.place(&win, win.frame, &prev, open.work, &cmd, pos, open.size).await?;
                Ok(self.done(&win, prev, applied))
            }
            // 나머지는 디스패처를 거친다. 권한·티어·되돌리기를 그쪽이 맡는다.
            _ => {
                let mut call = Invocation::new(cmd.as_str(), Origin::Hud);
                if ["window.snap.", "window.display.", "window.zone.snap"].iter().any(|p| cmd.starts_with(p)) {
                    call = call.with_arg("window", ArgValue::Str(id.0.to_string()));
                }
                let out = self.ctx.env.invoker.invoke(call).await?;
                Ok(Done { result: out.result, ..Done::ok() })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::holdable;

    #[test]
    fn fr_win_049_shortcut_without_modifiers_is_click_to_choose() {
        for s in [None, Some("⌃⌥Space"), Some("⌃K ⌥W"), Some("Ctrl+Alt+W")] {
            assert!(holdable(s), "{s:?}");
        }
        for s in [Some("F13"), Some("⌃K W")] {
            assert!(!holdable(s), "{s:?}");
        }
    }
}
