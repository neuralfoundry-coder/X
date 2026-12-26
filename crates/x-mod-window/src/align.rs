//! 여러 창을 한 번에 정렬하고 그 사이를 오간다 (specs/02 §4.9). AutoAlignPanels에서 옮겨 온 기능이다.
//!
//! 앞의 앱이나 화면의 모든 앱을 격자·가로·세로·겹치기로 놓고, 놓은 순서를 번호로 기억한다.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;
use x_core::{CmdResult, CommandError, Done, Feedback, Invocation};
use x_i18n::LocalizedText;
use x_pal::{Display, Rect, WindowId, WindowInfo};
use x_viewmodel::sheet::{ACTIONS_KIND, ActionGroupVm, ActionsVm, IconActionVm};
use x_viewmodel::{TileState, TileUpdate};

use crate::geom::{Dir, Edge, Gaps, inner_area};
use crate::{Inner, MODULE_ID, WinMem, best_display, display_order, refusal};

/// 앱마다 마지막에 쓴 정렬.
const LAST_KEY: &str = "align_last";
const LAST_MAX: usize = 50;
/// 이보다 작은 칸은 쓸 수 없다. 그 전에 간격을 버린다.
const MIN_CELL: i32 = 50;
/// 이보다 작은 창은 정렬하지 않는다.
const MIN_WINDOW: i32 = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    Grid,
    Columns,
    Rows,
    /// 모두 화면 크기로 겹친다.
    Stack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// 앞의 앱.
    App,
    /// 화면의 모든 앱. 창마다 한 칸.
    All,
    /// 화면의 모든 앱. 앱마다 한 칸이고 같은 앱의 창은 겹친다.
    ByApp,
}

/// 커맨드가 가리키는 정렬. `last`는 앱마다 다르다.
pub(crate) fn kind(cmd: &str) -> Option<(Option<Mode>, Scope, bool)> {
    Some(match cmd.strip_prefix("window.align.")? {
        "grid" => (Some(Mode::Grid), Scope::App, false),
        "columns" => (Some(Mode::Columns), Scope::App, false),
        "rows" => (Some(Mode::Rows), Scope::App, false),
        "stack" => (Some(Mode::Stack), Scope::App, false),
        "last" => (None, Scope::App, false),
        "next-display" => (None, Scope::App, true),
        "all-grid" => (Some(Mode::Grid), Scope::All, false),
        "all-columns" => (Some(Mode::Columns), Scope::All, false),
        "all-rows" => (Some(Mode::Rows), Scope::All, false),
        "by-app" => (Some(Mode::Grid), Scope::ByApp, false),
        _ => return None,
    })
}

/// 정렬한 창 하나. `cell`은 (행, 열)이다.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Slot {
    pub window: WindowId,
    pub cell: (usize, usize),
}

#[derive(Debug, Default)]
pub(crate) struct AlignState {
    slots: Vec<Slot>,
    size: (usize, usize),
    /// 정렬하기 전의 자리. 복원하면 지금 자리와 맞바꾼다.
    before: Vec<(WindowId, Rect)>,
}

/// `n`개를 놓을 격자 `(행, 열)`과 칸. 왼쪽 위부터 채우고, 덜 찬 마지막 줄은 남은 창이 폭을 나눠 가진다.
pub fn cells(n: usize, work: Rect, gaps: Gaps, mode: Mode) -> ((usize, usize), Vec<Rect>) {
    if n == 0 {
        return ((0, 0), Vec::new());
    }
    let area = inner_area(work, gaps);
    if mode == Mode::Stack {
        return ((1, 1), vec![area; n]);
    }
    let cols = match mode {
        Mode::Rows => 1,
        Mode::Columns => n,
        _ => (1..).find(|c| c * c >= n).expect("끝이 있다"),
    };
    let rows = n.div_ceil(cols);
    let fits = |a: Rect, g: i32| {
        (a.w - g * (cols as i32 - 1)) / cols as i32 >= MIN_CELL
            && (a.h - g * (rows as i32 - 1)) / rows as i32 >= MIN_CELL
    };
    let (area, gap) = if fits(area, gaps.inner) { (area, gaps.inner) } else { (work, 0) };
    // 나머지 픽셀이 한쪽에 몰리거나 틈이 생기지 않게 경계를 반올림해 나눈다.
    let cut = |start: i32, len: i32, i: usize, of: usize| {
        let (len, of, i) = (i64::from(len + gap), of as i64, i as i64);
        let at = |k: i64| start + ((len * k * 2 + of) / (of * 2)) as i32;
        (at(i), (at(i + 1) - gap - at(i)).max(1))
    };
    let out = (0..n)
        .map(|i| {
            let (row, col) = (i / cols, i % cols);
            let in_row = if row == rows - 1 { n - row * cols } else { cols };
            let (x, w) = cut(area.x, area.w, col, in_row);
            let (y, h) = cut(area.y, area.h, row, rows);
            Rect { x, y, w, h }
        })
        .collect();
    ((rows, cols), out)
}

/// 앞에 있는 `limit`개를 고른 뒤 같은 앱끼리 모은다. 앱의 순서는 가장 앞의 창을 따른다. `pids`는 앞에서 뒤 순서다.
fn grouped(pids: &[i32], limit: usize) -> Vec<usize> {
    let n = if limit == 0 { pids.len() } else { pids.len().min(limit) };
    let mut apps: Vec<i32> = Vec::new();
    for p in &pids[..n] {
        if !apps.contains(p) {
            apps.push(*p);
        }
    }
    apps.iter().flat_map(|a| (0..n).filter(move |i| pids[*i] == *a)).collect()
}

fn center_in(d: &Display, r: Rect) -> bool {
    d.frame.contains_point(x_pal::Point { x: r.x + r.w / 2, y: r.y + r.h / 2 })
}

/// 창 가운데가 가장 많이 놓인 디스플레이. 같으면 첫 창의 디스플레이다.
fn working_display(displays: &[Display], frames: &[Rect]) -> Option<usize> {
    let count = |d: &Display| frames.iter().filter(|f| center_in(d, **f)).count();
    let most = displays.iter().map(count).max().filter(|c| *c > 0);
    let first = frames.first().and_then(|f| best_display(displays, *f)).map(|d| &d.id);
    let i = most.and_then(|m| {
        let ties: Vec<usize> = (0..displays.len()).filter(|i| count(&displays[*i]) == m).collect();
        ties.iter().copied().find(|i| Some(&displays[*i].id) == first).or(ties.first().copied())
    });
    i.or_else(|| displays.iter().position(|d| Some(&d.id) == first))
}

fn alignable(w: &WindowInfo) -> bool {
    refusal(w).is_none() && w.frame.w > MIN_WINDOW && w.frame.h > MIN_WINDOW
}

fn note(key: &str) -> LocalizedText {
    LocalizedText::new(format!("window.align.{key}"))
}

/// 패널의 "창 정렬" 카드. AutoAlignPanels의 메뉴가 하던 일이다.
pub(crate) const TILE: &str = "window.align";

impl Inner {
    pub(crate) fn publish_align(&self) {
        let l = &self.ctx.env.localizer;
        let item = |id: &str, icon: &str| IconActionVm {
            icon: format!("icon.window.align.{icon}"),
            label: l.text(&format!("cmd.window.align.{id}.title")),
            command: format!("window.align.{id}"),
        };
        let front =
            [("grid", "grid"), ("columns", "columns"), ("rows", "rows"), ("stack", "stack"), ("restore", "restore")];
        let all = [
            ("all-grid", "grid"),
            ("all-columns", "columns"),
            ("all-rows", "rows"),
            ("by-app", "by-app"),
            ("next-display", "next-display"),
        ];
        let group = |label: &str, v: [(&str, &str); 5]| ActionGroupVm {
            label: l.text(&format!("window.align.{label}")),
            items: v.map(|(id, icon)| item(id, icon)).to_vec(),
        };
        let vm = ActionsVm {
            target: TILE.into(),
            on_tile: true,
            items: Vec::new(),
            groups: vec![group("front", front), group("all", all)],
        };
        self.view(ACTIONS_KIND, &vm);
        self.ctx.env.bus.set("ui.tiles.window", json!([TileUpdate::new(TILE, String::new(), TileState::Off)]));
    }

    /// 활성 창. X의 패널에서 눌렀으면 X가 앞이므로 그 뒤의 앱을 봐야 한다.
    async fn front(&self) -> Option<WindowInfo> {
        let me = std::process::id() as i32;
        self.pal(|p| p.windows.focused()).await.ok().flatten().filter(|w| w.pid != me)
    }

    /// 지금 화면에 보이는 창을 앞에서 뒤 순서로.
    async fn visible_windows(&self) -> Result<Vec<WindowInfo>, CommandError> {
        self.pal(|p| {
            p.windows.capabilities().require()?;
            let me = std::process::id() as i32;
            let mut list = p.windows.list()?;
            list.retain(|w| w.pid != me);
            match p.windows.front_to_back()? {
                Some(order) => {
                    let at: HashMap<WindowId, usize> = order.into_iter().enumerate().map(|(i, w)| (w, i)).collect();
                    list.retain(|w| at.contains_key(&w.id));
                    list.sort_by_key(|w| at[&w.id]);
                }
                None => list.retain(|w| p.windows.is_visible(w.id).unwrap_or(false)),
            }
            Ok(list)
        })
        .await
    }

    fn last_modes(&self) -> BTreeMap<String, Mode> {
        let v = self.ctx.env.state.get(MODULE_ID, LAST_KEY);
        v.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    }

    fn remember_mode(&self, app: &str, mode: Mode) {
        let mut m = self.last_modes();
        if m.len() >= LAST_MAX && !m.contains_key(app) {
            m.pop_first();
        }
        if m.insert(app.to_string(), mode) != Some(mode) {
            self.ctx.env.state.set(MODULE_ID, LAST_KEY, json!(m));
        }
    }

    pub(crate) async fn align_cmd(
        self: &Arc<Self>,
        (mode, scope, next_display): (Option<Mode>, Scope, bool),
    ) -> CmdResult {
        let _g = self.place_lock.lock().await;
        let all = self.visible_windows().await?;
        let focused = self.front().await;
        let mut displays = self.displays().await?;
        let limit = self.cfg.read().align_max;

        let (mut windows, app) = match scope {
            Scope::App => {
                let front = focused.as_ref().or(all.first()).ok_or_else(|| CommandError::failed("window.no_window"))?;
                let (pid, app) = (front.pid, front.app_id.clone());
                if self.is_ignored(&app) {
                    return Err(crate::fail_with("window.ignored", &app));
                }
                (all.into_iter().filter(|w| w.pid == pid && alignable(w)).collect::<Vec<_>>(), Some(app))
            }
            Scope::All | Scope::ByApp => {
                let v: Vec<_> = all.into_iter().filter(|w| alignable(w) && !self.is_ignored(&w.app_id)).collect();
                // 앞에 있는 창의 디스플레이에 있는 것만 다룬다.
                let front = focused.as_ref().filter(|f| v.iter().any(|w| w.id == f.id)).or(v.first());
                let here = front.and_then(|f| best_display(&displays, f.frame)).cloned();
                (v.into_iter().filter(|w| here.as_ref().is_some_and(|d| center_in(d, w.frame))).collect(), None)
            }
        };
        if windows.is_empty() {
            return Err(CommandError::failed("window.align.none"));
        }
        let total = windows.len();
        // 배치할 디스플레이는 창이 가장 많은 곳이다.
        if next_display {
            displays = display_order(&displays);
            if displays.len() < 2 {
                return Err(CommandError::failed("window.display.only_one"));
            }
        }
        let frames: Vec<Rect> = windows.iter().map(|w| w.frame).collect();
        let at = working_display(&displays, &frames).ok_or_else(|| CommandError::failed("window.display.none"))?;
        let display = displays[if next_display { (at + 1) % displays.len() } else { at }].clone();

        let mode = mode.or_else(|| self.last_modes().get(app.as_deref()?).copied()).unwrap_or(Mode::Grid);
        let gaps = self.cfg.read().gaps;
        let pids: Vec<i32> = windows.iter().map(|w| w.pid).collect();
        // 창마다 놓일 칸. `ByApp`은 앱의 수를 제한하고 나머지는 창의 수를 제한한다.
        let (order, spots): (Vec<usize>, Vec<usize>) = match scope {
            Scope::ByApp => {
                let order = grouped(&pids, 0);
                let mut apps: Vec<i32> = Vec::new();
                let mut spots = Vec::new();
                for i in &order {
                    if !apps.contains(&pids[*i]) {
                        apps.push(pids[*i]);
                    }
                    spots.push(apps.len() - 1);
                }
                let keep = spots.iter().take_while(|s| limit == 0 || **s < limit).count();
                (order[..keep].to_vec(), spots[..keep].to_vec())
            }
            _ => {
                let order = grouped(&pids, limit);
                let n = order.len();
                (order, (0..n).collect())
            }
        };
        let count = spots.iter().max().map_or(0, |m| m + 1);
        let (size, rects) = cells(count, display.work_area, gaps, mode);
        let by: HashMap<usize, WindowInfo> = windows.drain(..).enumerate().collect();

        let area = inner_area(display.work_area, gaps);
        let mut moved = Vec::new();
        let mut slots = Vec::new();
        let mut failures: HashMap<i32, u32> = HashMap::new();
        let (mut partial, mut failed, mut why) = (0, 0, None);
        for (i, spot) in order.iter().zip(&spots) {
            let w = &by[i];
            // 응답 없는 앱 하나가 나머지를 붙잡지 않게 두 번 실패하면 그 앱은 그만둔다.
            if failures.get(&w.pid).is_some_and(|n| *n >= 2) {
                failed += 1;
                continue;
            }
            let prev = self.mem(w.id);
            match self.execute(w, rects[*spot], (Edge::Start, Edge::Start), area, self.quirk(&w.app_id)).await {
                Ok(a) => {
                    failures.remove(&w.pid);
                    partial += usize::from(a.partial);
                    let mem = WinMem {
                        free: prev.free.filter(|_| prev.last.is_some()).or(Some(w.frame)),
                        last: None,
                        moved: Some(a.actual),
                    };
                    self.state.lock().mem.insert(w.id, mem);
                    moved.push((w.id, w.frame, prev));
                    let cell = if mode == Mode::Stack { (0, 0) } else { (spot / size.1, spot % size.1) };
                    slots.push(Slot { window: w.id, cell });
                }
                Err(e) => {
                    *failures.entry(w.pid).or_default() += 1;
                    failed += 1;
                    why = Some(e);
                }
            }
        }
        if moved.is_empty() {
            return Err(why.unwrap_or_else(|| CommandError::failed("window.align.none")));
        }
        *self.align.lock() =
            AlignState { slots, size, before: moved.iter().map(|(id, before, _)| (*id, *before)).collect() };
        if let Some(app) = &app {
            self.remember_mode(app, mode);
        }
        let done = moved.len();
        let left = total - done;
        let text = match mode {
            Mode::Stack => note("done_stack").arg("n", done),
            _ if scope == Scope::ByApp => note("done_apps").arg("n", done).arg("apps", count),
            _ => note("done").arg("n", done).arg("cols", size.1).arg("rows", size.0),
        };
        let feedback = if left > 0 {
            Feedback::warning("icon.window.align", note("some").arg("n", done).arg("left", left))
        } else {
            Feedback::success("icon.window.align", text)
        };
        let result = json!({
            "aligned": done, "partial": partial, "failed": failed, "total": total,
            "rows": size.0, "cols": size.1, "mode": mode,
        });
        Ok(Done::ok().result(result).feedback(feedback).undo(self.undo_all(moved)))
    }

    /// 마지막 정렬 전의 자리로. 다시 부르면 정렬한 자리로 돌아온다.
    pub(crate) async fn align_restore(self: &Arc<Self>) -> CmdResult {
        let _g = self.place_lock.lock().await;
        let before = self.align.lock().before.clone();
        if before.is_empty() {
            return Err(CommandError::failed("window.align.nothing"));
        }
        let displays = self.displays().await?;
        let mut moved = Vec::new();
        for (id, to) in before {
            let Ok(w) = self.pal(move |p| p.windows.get(id)).await else { continue };
            let area = best_display(&displays, to).map_or(to, |d| d.work_area);
            let prev = self.mem(id);
            if self.execute(&w, to, (Edge::Start, Edge::Start), area, self.quirk(&w.app_id)).await.is_ok() {
                moved.push((id, w.frame, prev));
            }
        }
        if moved.is_empty() {
            self.align.lock().before.clear();
            return Err(CommandError::failed("window.align.restore_failed"));
        }
        self.align.lock().before = moved.iter().map(|(id, f, _)| (*id, *f)).collect();
        let text = note("restored").arg("n", moved.len());
        Ok(Done::ok()
            .result(json!({ "restored": moved.len() }))
            .feedback(Feedback::info("icon.window.restore", text))
            .undo(self.undo_all(moved)))
    }

    async fn raise(&self, id: WindowId) -> CmdResult {
        self.pal(move |p| p.windows.focus(id)).await?;
        Ok(Done::ok().result(json!({ "window": id.0 })))
    }

    /// 정렬한 순서의 `n`번째 칸으로 간다. 겹쳐 놓은 칸이면 부를 때마다 다음 창으로 넘어간다.
    pub(crate) async fn focus_slot(&self, n: usize) -> CmdResult {
        let slots = self.align.lock().slots.clone();
        if slots.is_empty() {
            return Err(CommandError::failed("window.align.not_aligned"));
        }
        let stacked = slots.iter().all(|s| s.cell == slots[0].cell);
        let mut spots: Vec<(usize, usize)> = Vec::new();
        for s in &slots {
            if !spots.contains(&s.cell) {
                spots.push(s.cell);
            }
        }
        // 모두 겹쳤으면 번호가 곧 창이다.
        let here: Vec<WindowId> = if stacked {
            slots.get(n - 1).map(|s| s.window).into_iter().collect()
        } else {
            let cell = spots.get(n - 1);
            slots.iter().filter(|s| Some(&s.cell) == cell).map(|s| s.window).collect()
        };
        let now = self.pal(|p| p.windows.focused()).await.ok().flatten().map(|w| w.id);
        let next = now.and_then(|f| here.iter().position(|w| *w == f)).map_or(0, |i| (i + 1) % here.len().max(1));
        let id = *here.get(next).ok_or_else(|| CommandError::Failed { reason: note("empty_slot").arg("n", n) })?;
        self.raise(id).await
    }

    /// 겹쳐 정렬한 창에서는 방향키가 앞뒤 창으로 넘어간다. 그 밖에는 `None`이고 화면 위치로 찾는다.
    pub(crate) async fn focus_in_stack(&self, dir: Dir) -> Option<CmdResult> {
        let id = {
            let st = self.align.lock();
            (st.slots.len() > 1 && st.slots.iter().all(|s| s.cell == st.slots[0].cell)).then(|| st.slots.clone())
        }?;
        let now = self.pal(|p| p.windows.focused()).await.ok().flatten()?.id;
        let at = id.iter().position(|s| s.window == now)?;
        let to = match dir {
            Dir::Right | Dir::Down => at.checked_add(1).filter(|i| *i < id.len()),
            Dir::Left | Dir::Up => at.checked_sub(1),
        };
        Some(match to {
            Some(i) => self.raise(id[i].window).await,
            None => Err(CommandError::failed("window.focus.none")),
        })
    }

    /// 앞의 앱이 연 창의 제목을 차례로 알린다. 제목은 화면과 낭독에만 쓰고 남기지 않는다 (§12).
    pub(crate) async fn read_windows(&self) -> CmdResult {
        let all = self.visible_windows().await?;
        let front = self.front().await;
        let pid = front.as_ref().or(all.first()).map(|w| w.pid);
        let titles: Vec<String> = all
            .iter()
            .filter(|w| Some(w.pid) == pid && !w.is_dialog)
            .enumerate()
            .map(|(i, w)| {
                let t = w.title.clone().filter(|t| !t.trim().is_empty());
                format!("{} {}", i + 1, t.unwrap_or_else(|| self.ctx.env.localizer.text("window.align.untitled")))
            })
            .collect();
        if titles.is_empty() {
            return Err(CommandError::failed("window.no_window"));
        }
        let text = note("windows").arg("n", titles.len()).arg("titles", titles.join(", "));
        Ok(Done::ok().feedback(Feedback::info("icon.window", text)))
    }

    /// 지금 창이 정렬의 어디에 있는지 알린다.
    pub(crate) async fn where_am_i(&self) -> CmdResult {
        let w = self.pal(|p| p.windows.focused()).await?.ok_or_else(|| CommandError::failed("window.no_window"))?;
        let title = w.title.clone().unwrap_or_else(|| self.ctx.env.localizer.text("window.align.untitled"));
        let text = {
            let st = self.align.lock();
            let i = st.slots.iter().position(|s| s.window == w.id);
            match i {
                None => note("not_in").arg("title", title),
                Some(i) if st.size == (1, 1) => {
                    note("at_stack").arg("title", title).arg("i", i + 1).arg("n", st.slots.len())
                }
                Some(i) => {
                    let (row, col) = st.slots[i].cell;
                    note("at").arg("title", title).arg("row", row + 1).arg("col", col + 1)
                }
            }
        };
        Ok(Done::ok().feedback(Feedback::info("icon.window", text)))
    }

    pub(crate) async fn window_word(self: &Arc<Self>, inv: &Invocation) -> Option<CmdResult> {
        let cmd = inv.command.as_str();
        if let Some(k) = kind(cmd) {
            return Some(self.align_cmd(k).await);
        }
        Some(match cmd {
            "window.align.restore" => self.align_restore().await,
            "window.focus.slot-1" => self.focus_slot(1).await,
            "window.focus.slot-2" => self.focus_slot(2).await,
            "window.focus.slot-3" => self.focus_slot(3).await,
            "window.focus.slot-4" => self.focus_slot(4).await,
            "window.focus.where" => self.where_am_i().await,
            "window.focus.read" => self.read_windows().await,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const WORK: Rect = Rect { x: 0, y: 25, w: 1200, h: 900 };

    #[test]
    fn fr_win_090_grid_shapes() {
        let g = |n, mode| cells(n, WORK, Gaps::default(), mode);
        assert_eq!(g(5, Mode::Grid).0, (2, 3));
        let c = g(5, Mode::Grid).1;
        assert_eq!(c[0], Rect { x: 0, y: 25, w: 400, h: 450 });
        assert_eq!(c[3], Rect { x: 0, y: 475, w: 600, h: 450 }, "마지막 줄은 둘이 폭을 나눈다");
        assert_eq!(g(3, Mode::Columns).0, (1, 3));
        assert_eq!(g(3, Mode::Rows).0, (3, 1));
        assert_eq!(g(3, Mode::Stack).1, vec![WORK; 3]);
        assert_eq!(g(0, Mode::Grid), ((0, 0), vec![]));
        // 칸이 너무 작아지면 간격을 버린다.
        let tight = cells(20, WORK, Gaps { inner: 60, outer: 40 }, Mode::Columns).1;
        assert_eq!((tight[0].x, tight[19].right()), (0, 1200));
    }

    #[test]
    fn fr_win_091_recent_windows_grouped_by_app() {
        assert_eq!(grouped(&[7, 8, 7, 9, 8], 0), [0, 2, 1, 4, 3]);
        assert_eq!(grouped(&[7, 8, 7, 9, 8], 3), [0, 2, 1], "앞의 것만 고른 뒤 모은다");
    }

    proptest! {
        /// 칸은 작업 영역 안에 있고, 서로 겹치지 않고, 간격이 같다.
        #[test]
        fn fr_win_090_cells_never_overlap(n in 1usize..40, gap in 0i32..30, w in 400i32..4000, h in 300i32..2500, m in 0..3) {
            let mode = [Mode::Grid, Mode::Columns, Mode::Rows][m as usize];
            let work = Rect { x: -500, y: 30, w, h };
            let (size, c) = cells(n, work, Gaps { inner: gap, outer: gap }, mode);
            prop_assert_eq!(c.len(), n);
            prop_assert!(size.0 * size.1 >= n);
            for (i, a) in c.iter().enumerate() {
                prop_assert!(a.w >= 1 && a.h >= 1 && a.x >= work.x && a.right() <= work.right() && a.y >= work.y && a.bottom() <= work.bottom());
                for b in &c[i + 1..] {
                    prop_assert!(!a.intersects(b), "{a:?} {b:?}");
                }
            }
        }
    }
}
