//! 격자 편집기의 편집 규칙 (FR-WIN-061). 셸은 마우스 좌표를 넘기고 돌려받은 사각형을 그리기만 한다.
//!
//! 상태를 두지 않는 순수 함수다. 좌표는 편집 중인 작업 영역의 왼쪽 위가 원점이다.

use serde::{Deserialize, Serialize};
use x_pal::Rect;

use crate::config::ZoneSet;
use crate::geom::{Gaps, GridSpan, Position, snap_rect};

/// 칸 단위 영역: 열, 행, 너비, 높이.
type Cells = [u8; 4];

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sides {
    left: bool,
    right: bool,
    top: bool,
    bottom: bool,
}

/// 끌고 있는 것.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Drag {
    #[default]
    None,
    /// 새 영역. `made`가 거짓이면 아직 누르기만 했다.
    New { from: (u8, u8), at: (f64, f64), made: bool },
    /// 고른 영역의 경계.
    Edge { sides: Sides },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Editor {
    pub columns: u8,
    pub rows: u8,
    pub gap: i32,
    pub gap_outer: i32,
    pub width: i32,
    pub height: i32,
    /// 경계를 잡을 수 있는 거리와, 끌기로 보는 최소 거리.
    pub handle: f64,
    pub slop: f64,
    pub zones: Vec<Cells>,
    #[serde(default)]
    pub selected: Option<usize>,
    #[serde(default)]
    pub drag: Drag,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// 칸 수나 간격, 크기가 바뀌었다. 처음 그릴 때도 부른다.
    Layout,
    Press {
        x: f64,
        y: f64,
    },
    Drag {
        x: f64,
        y: f64,
    },
    Release,
    Remove,
}

/// 셸이 그릴 사각형 `[x, y, w, h]`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct View {
    pub editor: Editor,
    pub cells: Vec<[i32; 4]>,
    pub zones: Vec<[i32; 4]>,
}

impl Editor {
    fn rect(&self, z: &Cells) -> Rect {
        let span = GridSpan::new(self.columns, self.rows, z[0], z[1], z[2], z[3]);
        let work = Rect::new(0, 0, self.width, self.height);
        // 창을 실제로 놓는 계산과 같다. 편집기에 보이는 자리가 곧 창의 자리다.
        snap_rect(work, Gaps { inner: self.gap, outer: self.gap_outer }, Position::Grid(span), work)
    }

    fn cell(&self, x: f64, y: f64) -> (u8, u8) {
        let at = |p: f64, len: i32, n: u8| ((p / f64::from(len.max(1)) * f64::from(n)).max(0.0) as u8).min(n - 1);
        (at(x, self.width, self.columns), at(y, self.height, self.rows))
    }

    fn contains(&self, z: &Cells, x: f64, y: f64, slack: f64) -> bool {
        let r = self.rect(z);
        x >= f64::from(r.x) - slack
            && y >= f64::from(r.y) - slack
            && x < f64::from(r.right()) + slack
            && y < f64::from(r.bottom()) + slack
    }

    fn sides(&self, z: &Cells, x: f64, y: f64) -> Option<Sides> {
        if !self.contains(z, x, y, self.handle) {
            return None;
        }
        let r = self.rect(z);
        let near = |p: f64, edge: i32| (p - f64::from(edge)).abs() <= self.handle;
        let s = Sides { left: near(x, r.x), right: near(x, r.right()), top: near(y, r.y), bottom: near(y, r.bottom()) };
        (s != Sides::default()).then_some(s)
    }

    /// 격자 밖으로 나간 부분을 자르고, 통째로 나간 영역은 지운다.
    fn clip(&mut self) {
        self.columns = self.columns.clamp(1, ZoneSet::MAX_COLUMNS);
        self.rows = self.rows.clamp(1, ZoneSet::MAX_ROWS);
        let (c, r) = (self.columns, self.rows);
        let before = self.zones.len();
        self.zones.retain(|z| z[0] < c && z[1] < r);
        for z in &mut self.zones {
            z[2] = z[2].clamp(1, c - z[0]);
            z[3] = z[3].clamp(1, r - z[1]);
        }
        if self.zones.len() != before || self.selected.is_some_and(|s| s >= self.zones.len()) {
            self.selected = None;
            self.drag = Drag::None;
        }
    }

    fn press(&mut self, x: f64, y: f64) {
        // 위에 그려진(나중) 영역이 먼저다. 경계가 안쪽보다 먼저다.
        let edge = self.zones.iter().enumerate().rev().find_map(|(i, z)| Some((i, self.sides(z, x, y)?)));
        if let Some((i, sides)) = edge {
            self.selected = Some(i);
            self.drag = Drag::Edge { sides };
            return;
        }
        self.selected = self.zones.iter().rposition(|z| self.contains(z, x, y, 0.0));
        self.drag = Drag::New { from: self.cell(x, y), at: (x, y), made: false };
    }

    fn drag_to(&mut self, x: f64, y: f64) {
        let (c, r) = self.cell(x, y);
        match self.drag.clone() {
            Drag::None => {}
            Drag::New { from, at, made } => {
                // 누르기만 하면 고르기, 끌면 새 영역이다.
                if !made && (x - at.0).hypot(y - at.1) < self.slop {
                    return;
                }
                let z = [c.min(from.0), r.min(from.1), c.abs_diff(from.0) + 1, r.abs_diff(from.1) + 1];
                if !made {
                    if self.zones.len() >= ZoneSet::MAX_ZONES {
                        return;
                    }
                    self.zones.push(z);
                    self.selected = Some(self.zones.len() - 1);
                    self.drag = Drag::New { from, at, made: true };
                } else if let Some(last) = self.zones.last_mut() {
                    *last = z;
                }
            }
            Drag::Edge { sides } => {
                let Some(z) = self.selected.and_then(|i| self.zones.get_mut(i)) else { return };
                let axis = |start: u8, len: u8, to: u8, first: bool, last: bool| {
                    let end = start + len;
                    if first {
                        let s = to.min(end - 1);
                        (s, end - s)
                    } else if last {
                        (start, (to + 1).saturating_sub(start).max(1))
                    } else {
                        (start, len)
                    }
                };
                (z[0], z[2]) = axis(z[0], z[2], c, sides.left, sides.right);
                (z[1], z[3]) = axis(z[1], z[3], r, sides.top, sides.bottom);
            }
        }
    }

    pub fn apply(mut self, e: Event) -> View {
        self.clip();
        match e {
            Event::Layout => {}
            Event::Press { x, y } => self.press(x, y),
            Event::Drag { x, y } => self.drag_to(x, y),
            Event::Release => self.drag = Drag::None,
            Event::Remove => {
                if let Some(i) = self.selected.take().filter(|i| *i < self.zones.len()) {
                    self.zones.remove(i);
                }
                self.drag = Drag::None;
            }
        }
        let out = |r: Rect| [r.x, r.y, r.w, r.h];
        let cells = (0..self.rows)
            .flat_map(|r| (0..self.columns).map(move |c| [c, r, 1, 1]))
            .map(|z| out(self.rect(&z)))
            .collect();
        let zones = self.zones.iter().map(|z| out(self.rect(z))).collect();
        View { editor: self, cells, zones }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn editor() -> Editor {
        Editor {
            columns: 4,
            rows: 2,
            gap: 10,
            gap_outer: 10,
            width: 1000,
            height: 500,
            handle: 6.0,
            slop: 4.0,
            zones: Vec::new(),
            selected: None,
            drag: Drag::None,
        }
    }

    fn run(mut e: Editor, events: &[Event]) -> Editor {
        for ev in events {
            e = e.apply(*ev).editor;
        }
        e
    }

    #[test]
    fn fr_win_061_drag_makes_a_zone_and_click_selects() {
        let e = run(
            editor(),
            &[
                Event::Press { x: 600.0, y: 400.0 },
                Event::Drag { x: 601.0, y: 400.0 },
                Event::Drag { x: 120.0, y: 100.0 },
                Event::Release,
            ],
        );
        assert_eq!((e.zones.clone(), e.selected), (vec![[0, 0, 3, 2]], Some(0)), "거꾸로 끌어도 된다");
        // 이미 있는 영역 안에서 끌면 겹치는 새 영역이다.
        let e = run(e, &[Event::Press { x: 300.0, y: 300.0 }, Event::Drag { x: 400.0, y: 300.0 }, Event::Release]);
        assert_eq!(e.zones, [[0, 0, 3, 2], [1, 1, 1, 1]]);
        // 누르기만 하면 고른다. 빈 곳은 고르기를 푼다.
        let e = run(e, &[Event::Press { x: 100.0, y: 100.0 }, Event::Release]);
        assert_eq!((e.zones.len(), e.selected), (2, Some(0)));
        let e = run(e, &[Event::Press { x: 900.0, y: 100.0 }, Event::Release, Event::Remove]);
        assert_eq!((e.zones.len(), e.selected), (2, None));
        let e = run(e, &[Event::Press { x: 100.0, y: 100.0 }, Event::Remove]);
        assert_eq!(e.zones, [[1, 1, 1, 1]]);
    }

    #[test]
    fn fr_win_061_edges_resize() {
        let mut e = editor();
        e.zones = vec![[1, 0, 2, 1]];
        let r = e.rect(&[1, 0, 2, 1]);
        let y = f64::from(r.y + r.h / 2);
        let right = [
            Event::Press { x: f64::from(r.right()) - 2.0, y },
            Event::Drag { x: 990.0, y },
            Event::Drag { x: 0.0, y },
            Event::Release,
        ];
        assert_eq!(run(e.clone(), &right[..2]).zones, [[1, 0, 3, 1]]);
        assert_eq!(run(e.clone(), &right).zones, [[1, 0, 1, 1]], "한 칸보다 작아지지 않는다");
        let left = [Event::Press { x: f64::from(r.x) + 2.0, y }, Event::Drag { x: 0.0, y }, Event::Release];
        assert_eq!(run(e.clone(), &left).zones, [[0, 0, 3, 1]]);
        let corner =
            [Event::Press { x: f64::from(r.right()), y: f64::from(r.bottom()) }, Event::Drag { x: 990.0, y: 490.0 }];
        assert_eq!(run(e, &corner).zones, [[1, 0, 3, 2]]);
    }

    #[test]
    fn fr_win_061_shrinking_the_grid_clips_zones() {
        let mut e = editor();
        e.zones = vec![[0, 0, 4, 2], [3, 0, 1, 1]];
        e.selected = Some(1);
        e.columns = 2;
        let v = e.apply(Event::Layout);
        assert_eq!((v.editor.zones.clone(), v.editor.selected), (vec![[0, 0, 2, 2]], None));
        assert_eq!((v.cells.len(), v.zones[0]), (4, [10, 10, 980, 480]));
    }

    fn event() -> impl Strategy<Value = Event> {
        let p = || (-50.0..1100.0f64, -50.0..600.0f64);
        prop_oneof![
            1 => p().prop_map(|(x, y)| Event::Press { x, y }),
            4 => p().prop_map(|(x, y)| Event::Drag { x, y }),
            1 => Just(Event::Release),
            1 => Just(Event::Remove),
            1 => Just(Event::Layout),
        ]
    }

    proptest! {
        /// 무엇을 하든 저장할 수 있는 영역만 남는다.
        #[test]
        fn fr_win_061_edits_stay_valid(cols in 0u8..40, rows in 0u8..20, ev in prop::collection::vec(event(), 0..60)) {
            let mut e = editor();
            (e.columns, e.rows) = (cols, rows);
            for x in ev {
                let v = e.apply(x);
                prop_assert_eq!(v.cells.len(), v.editor.columns as usize * v.editor.rows as usize);
                e = v.editor;
                let set = ZoneSet { name: "t".into(), columns: e.columns, rows: e.rows, zones: e.zones.clone() };
                prop_assert!(e.zones.is_empty() || set.is_valid());
                prop_assert!(e.selected.is_none_or(|s| s < e.zones.len()));
            }
        }
    }
}
