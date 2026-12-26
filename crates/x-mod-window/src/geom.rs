//! 스냅 기하 (specs/02 §8.3). OS를 모르는 순수 함수다. 입력이 같으면 결과가 같고 부작용이 없다.

use serde::{Deserialize, Serialize};
use x_pal::Rect;

/// 창 사이 간격과 화면 가장자리 간격 (FR-WIN-010).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gaps {
    /// 창 사이 간격 (`window.gap`).
    pub inner: i32,
    /// 작업 영역 가장자리 간격 (`window.gap_outer`).
    pub outer: i32,
}

/// 격자 위의 칸 묶음. `(열 수, 행 수, 시작 칸, 걸친 칸 수)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GridSpan {
    pub cols: u8,
    pub rows: u8,
    pub col: u8,
    pub row: u8,
    pub col_span: u8,
    pub row_span: u8,
}

impl GridSpan {
    pub const fn new(cols: u8, rows: u8, col: u8, row: u8, col_span: u8, row_span: u8) -> Self {
        Self { cols, rows, col, row, col_span, row_span }
    }

    /// 격자 안에 들어가는 올바른 칸 묶음인가.
    pub fn is_valid(&self) -> bool {
        self.cols >= 1
            && self.rows >= 1
            && self.col_span >= 1
            && self.row_span >= 1
            && self.col as u16 + self.col_span as u16 <= self.cols as u16
            && self.row as u16 + self.row_span as u16 <= self.rows as u16
    }
}

/// 스냅 위치.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Position {
    Grid(GridSpan),
    /// 가운데 정렬, 작업 영역의 `ratio` 비율 (거의 최대화).
    Centered {
        ratio: f32,
    },
    /// 크기를 유지한 채 가운데로.
    CenterKeepSize,
}

/// 한 축의 기준 변. 부분 적용 시 이 변을 맞춘다 (FR-WIN-013).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Edge {
    Start,
    Center,
    End,
}

/// 위치의 기준 변 (가로, 세로).
pub fn anchor(pos: &Position) -> (Edge, Edge) {
    match pos {
        Position::Grid(g) => {
            let axis = |start: u8, span: u8, n: u8| {
                let at_start = start == 0;
                let at_end = start as u16 + span as u16 == n as u16;
                match (at_start, at_end) {
                    (true, true) | (true, false) => Edge::Start,
                    (false, true) => Edge::End,
                    (false, false) => Edge::Center,
                }
            };
            (axis(g.col, g.col_span, g.cols), axis(g.row, g.row_span, g.rows))
        }
        Position::Centered { .. } | Position::CenterKeepSize => (Edge::Center, Edge::Center),
    }
}

/// 작업 영역에서 바깥 간격을 뺀 사각형.
pub fn inner_area(work: Rect, gaps: Gaps) -> Rect {
    let o = gaps.outer.max(0);
    Rect::new(work.x + o, work.y + o, (work.w - 2 * o).max(1), (work.h - 2 * o).max(1))
}

/// 한 축을 `n` 칸으로 나눈다. (시작 좌표 오프셋, 길이) 목록.
/// 칸 길이는 내림, 남는 픽셀은 앞 칸부터 1 px씩 (§8.3).
pub fn cells(len: i32, n: u8, gap: i32) -> Vec<(i32, i32)> {
    let n = n.max(1) as i32;
    let avail = len - (n - 1) * gap;
    let base = avail.div_euclid(n);
    let extra = avail - base * n;
    let mut out = Vec::with_capacity(n as usize);
    let mut off = 0;
    for i in 0..n {
        let w = base + i32::from(i < extra);
        out.push((off, w));
        off += w + gap;
    }
    out
}

fn span(cells: &[(i32, i32)], start: u8, count: u8, gap: i32) -> (i32, i32) {
    let s = start as usize;
    let e = (s + count.max(1) as usize).min(cells.len());
    let off = cells[s].0;
    let len: i32 = cells[s..e].iter().map(|c| c.1).sum::<i32>() + (e - s - 1) as i32 * gap;
    (off, len)
}

/// 스냅 사각형 계산.
pub fn snap_rect(work: Rect, gaps: Gaps, pos: Position, current: Rect) -> Rect {
    let area = inner_area(work, gaps);
    let gap = gaps.inner.max(0);
    match pos {
        Position::Grid(g) => {
            let g = if g.is_valid() { g } else { GridSpan::new(1, 1, 0, 0, 1, 1) };
            let xs = cells(area.w, g.cols, gap);
            let ys = cells(area.h, g.rows, gap);
            let (x, w) = span(&xs, g.col, g.col_span, gap);
            let (y, h) = span(&ys, g.row, g.row_span, gap);
            Rect::new(area.x + x, area.y + y, w.max(1), h.max(1))
        }
        Position::Centered { ratio } => {
            let r = if ratio.is_finite() { ratio.clamp(0.01, 1.0) } else { 1.0 };
            let w = ((area.w as f64 * r as f64).round() as i32).clamp(1, area.w);
            let h = ((area.h as f64 * r as f64).round() as i32).clamp(1, area.h);
            Rect::new(area.x + (area.w - w) / 2, area.y + (area.h - h) / 2, w, h)
        }
        Position::CenterKeepSize => {
            let w = current.w.clamp(1, area.w);
            let h = current.h.clamp(1, area.h);
            Rect::new(area.x + (area.w - w) / 2, area.y + (area.h - h) / 2, w, h)
        }
    }
}

/// 직전 배치 기록 (순환 판정용).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    /// 배치한 커맨드 ID.
    pub command: String,
    pub position: Position,
    /// 실제로 읽은 결과 프레임.
    pub result: Rect,
    /// 순환 순서 번호.
    pub cycle: usize,
}

/// 다음 순환 번호. `current`가 직전 결과와 `tol` 안에서 같을 때만 다음 번호, 아니면 0 (FR-WIN-008).
/// 호출 쪽은 같은 커맨드·같은 창일 때만 `last`를 넘긴다.
pub fn cycle_index(sizes: usize, last: Option<&Placement>, current: Rect, tol: i32) -> usize {
    if sizes == 0 {
        return 0;
    }
    match last {
        Some(p) if p.result.approx_eq(&current, tol) => (p.cycle + 1) % sizes,
        _ => 0,
    }
}

fn scale(v: i32, to: i32, from: i32) -> i32 {
    if from <= 0 {
        return v;
    }
    ((v as i64 * to as i64) / from as i64) as i32
}

/// 디스플레이 간 이동. 원래 작업 영역에 대한 위치·크기 비율을 유지하고 대상 안으로 넣는다 (FR-WIN-021).
pub fn transfer(frame: Rect, from_work: Rect, to_work: Rect) -> Rect {
    let w = scale(frame.w, to_work.w, from_work.w).clamp(1, to_work.w.max(1));
    let h = scale(frame.h, to_work.h, from_work.h).clamp(1, to_work.h.max(1));
    let x = to_work.x + scale(frame.x - from_work.x, to_work.w, from_work.w);
    let y = to_work.y + scale(frame.y - from_work.y, to_work.h, from_work.h);
    let x = x.clamp(to_work.x, to_work.right() - w);
    let y = y.clamp(to_work.y, to_work.bottom() - h);
    Rect::new(x, y, w, h)
}

/// 화면 위의 방향.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

/// `from`에서 `dir` 쪽으로 가장 가까운 사각형의 번호. 수직 축이 겹치는 것을 먼저 고른다.
/// `overlap`이면 겹치지 않는 것은 후보가 아니다.
pub fn nearest(from: Rect, rects: &[Rect], dir: Dir, overlap: bool) -> Option<usize> {
    let c = from.center();
    let score = |r: &Rect| -> Option<(bool, i64)> {
        let o = r.center();
        let (dx, dy) = ((o.x - c.x) as i64, (o.y - c.y) as i64);
        let (ahead, side, crosses) = match dir {
            Dir::Left => (-dx, dy.abs(), r.y < from.bottom() && from.y < r.bottom()),
            Dir::Right => (dx, dy.abs(), r.y < from.bottom() && from.y < r.bottom()),
            Dir::Up => (-dy, dx.abs(), r.x < from.right() && from.x < r.right()),
            Dir::Down => (dy, dx.abs(), r.x < from.right() && from.x < r.right()),
        };
        (ahead > 0 && (crosses || !overlap)).then_some((!crosses, ahead + 2 * side))
    };
    rects.iter().enumerate().filter_map(|(i, r)| Some((score(r)?, i))).min().map(|(_, i)| i)
}

/// 스냅된 창을 끌어낼 때의 프레임 (FR-WIN-036). 크기는 `free`, 포인터의 가로 비율은 그대로.
pub fn detach(frame: Rect, free: Rect, p: x_pal::Point) -> Rect {
    let rel = (p.x - frame.x).clamp(0, frame.w.max(1)) as i64;
    let x = p.x - (rel * free.w as i64 / frame.w.max(1) as i64) as i32;
    // 새 높이로도 포인터가 창 안에 남아야 한다.
    let y = if p.y < frame.y + free.h { frame.y } else { p.y - free.h / 2 };
    Rect::new(x, y, free.w, free.h)
}

/// 포인터에서 가장 가까운 모서리 (오른쪽인가, 아래인가) (FR-WIN-056).
pub fn nearest_corner(frame: Rect, p: x_pal::Point) -> (bool, bool) {
    let c = frame.center();
    (p.x >= c.x, p.y >= c.y)
}

/// 모서리를 끈 만큼 크기를 바꾼다. 반대쪽 모서리는 움직이지 않는다.
pub fn resize_corner(f: Rect, (right, bottom): (bool, bool), dx: i32, dy: i32, min: i32) -> Rect {
    let w = (if right { f.w + dx } else { f.w - dx }).max(min);
    let h = (if bottom { f.h + dy } else { f.h - dy }).max(min);
    Rect::new(if right { f.x } else { f.right() - w }, if bottom { f.y } else { f.bottom() - h }, w, h)
}

/// 두 프레임 사이. `t`는 0–1.
pub fn lerp(a: Rect, b: Rect, t: f32) -> Rect {
    // 끝에서 느려지는 곡선 (ease-out cubic).
    let t = t.clamp(0.0, 1.0);
    let e = 1.0 - (1.0 - t).powi(3);
    let m = |x: i32, y: i32| x + ((y - x) as f32 * e).round() as i32;
    Rect::new(m(a.x, b.x), m(a.y, b.y), m(a.w, b.w), m(a.h, b.h))
}

/// 사각형을 영역 안으로 민다 (크기는 영역보다 크면 그대로 두고 왼쪽 위를 맞춘다).
pub fn push_inside(r: Rect, area: Rect) -> Rect {
    let x = if r.w >= area.w { area.x } else { r.x.clamp(area.x, area.right() - r.w) };
    let y = if r.h >= area.h { area.y } else { r.y.clamp(area.y, area.bottom() - r.h) };
    Rect::new(x, y, r.w, r.h)
}

/// 크기가 `size`로 바뀐 사각형을 기준 변에 맞춰 놓는다.
pub fn align(target: Rect, w: i32, h: i32, anchor: (Edge, Edge)) -> Rect {
    let x = match anchor.0 {
        Edge::Start => target.x,
        Edge::End => target.right() - w,
        Edge::Center => target.x + (target.w - w) / 2,
    };
    let y = match anchor.1 {
        Edge::Start => target.y,
        Edge::End => target.bottom() - h,
        Edge::Center => target.y + (target.h - h) / 2,
    };
    Rect::new(x, y, w, h)
}

/// `"2/3"` 형태의 분수를 읽는다. 1/4–3/4 범위만 받는다 (§6).
pub fn parse_fraction(s: &str) -> Option<(u8, u8)> {
    let (a, b) = s.trim().split_once('/')?;
    let a: u8 = a.trim().parse().ok()?;
    let b: u8 = b.trim().parse().ok()?;
    if a == 0 || b == 0 || b > 24 || a >= b {
        return None;
    }
    // 1/4 ≤ a/b ≤ 3/4
    if 4 * a < b || 4 * a > 3 * b {
        return None;
    }
    Some((a, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const W: Rect = Rect::new(0, 25, 1920, 1055);

    #[test]
    fn halves_split_exactly() {
        let g = Gaps { inner: 8, outer: 8 };
        let l = snap_rect(W, g, Position::Grid(GridSpan::new(2, 1, 0, 0, 1, 1)), W);
        let r = snap_rect(W, g, Position::Grid(GridSpan::new(2, 1, 1, 0, 1, 1)), W);
        assert_eq!(l.x, 8);
        assert_eq!(r.x - l.right(), 8);
        assert_eq!(r.right(), 1920 - 8);
        assert_eq!(l.y, 33);
        assert_eq!(l.h, 1055 - 16);
    }

    #[test]
    fn leftover_pixels_go_left_first() {
        let c = cells(10, 3, 0);
        assert_eq!(c, vec![(0, 4), (4, 3), (7, 3)]);
    }

    #[test]
    fn two_thirds_and_third_mesh() {
        let g = Gaps { inner: 7, outer: 3 };
        let a = snap_rect(W, g, Position::Grid(GridSpan::new(3, 1, 0, 0, 2, 1)), W);
        let b = snap_rect(W, g, Position::Grid(GridSpan::new(3, 1, 2, 0, 1, 1)), W);
        assert_eq!(b.x - a.right(), 7);
        assert_eq!(b.right(), W.right() - 3);
    }

    #[test]
    fn fractions() {
        assert_eq!(parse_fraction("2/3"), Some((2, 3)));
        assert_eq!(parse_fraction("1/4"), Some((1, 4)));
        assert_eq!(parse_fraction("3/4"), Some((3, 4)));
        assert_eq!(parse_fraction("1/5"), None);
        assert_eq!(parse_fraction("4/5"), None);
        assert_eq!(parse_fraction("x"), None);
    }

    fn work_strategy() -> impl Strategy<Value = Rect> {
        (-3000i32..3000, -2000i32..2000, 400i32..6000, 300i32..4000).prop_map(|(x, y, w, h)| Rect::new(x, y, w, h))
    }

    fn grid_strategy() -> impl Strategy<Value = (u8, u8)> {
        (1u8..=24, 1u8..=12)
    }

    /// 칸마다 1 px 이상이 남는 입력만 본다 (그보다 좁은 격자는 설정 검증이 막는다).
    fn fits(work: Rect, g: Gaps, cols: u8, rows: u8) -> bool {
        work.w - 2 * g.outer - (cols as i32 - 1) * g.inner >= cols as i32
            && work.h - 2 * g.outer - (rows as i32 - 1) * g.inner >= rows as i32
    }

    /// FR-WIN-036, 056: 끌어내기와 모서리 크기 조절의 기하.
    #[test]
    fn detach_and_corner_resize() {
        let p = x_pal::Point { x: 480, y: 30 };
        let r = detach(Rect::new(0, 25, 1920, 1055), Rect::new(200, 200, 800, 600), p);
        assert_eq!((r.w, r.h, r.y), (800, 600, 25));
        assert_eq!(p.x - r.x, 200, "가로 1/4 지점을 잡은 채다");
        let f = Rect::new(100, 100, 400, 300);
        assert_eq!(nearest_corner(f, x_pal::Point { x: 110, y: 390 }), (false, true));
        assert_eq!(resize_corner(f, (false, true), -50, 20, 80), Rect::new(50, 100, 450, 320));
        assert_eq!(resize_corner(f, (false, false), 1000, 1000, 80), Rect::new(420, 320, 80, 80));
    }

    #[test]
    fn nearest_prefers_overlap() {
        let from = Rect::new(1000, 0, 500, 500);
        let r = [Rect::new(700, 900, 200, 200), Rect::new(0, 0, 500, 500), Rect::new(1600, 0, 100, 100)];
        assert_eq!(nearest(from, &r, Dir::Left, false), Some(1));
        assert_eq!(nearest(from, &r, Dir::Right, true), Some(2));
        assert_eq!(nearest(from, &r[..1], Dir::Left, true), None);
        assert_eq!(nearest(from, &r[..2], Dir::Up, false), None);
    }

    proptest! {
        /// 끌어낸 창 안에 포인터가 남고, 크기 조절은 반대쪽 모서리를 지킨다.
        #[test]
        fn detach_keeps_pointer_inside(fx in -500i32..500, fy in -500i32..500, fw in 100i32..3000, fh in 100i32..2000,
            w in 100i32..3000, h in 100i32..2000, rx in 0.0f32..1.0, ry in 0.0f32..1.0,
            dx in -4000i32..4000, dy in -4000i32..4000, corner in any::<(bool, bool)>()) {
            let f = Rect::new(fx, fy, fw, fh);
            let p = x_pal::Point { x: fx + (rx * (fw - 1) as f32) as i32, y: fy + (ry * (fh - 1) as f32) as i32 };
            let r = detach(f, Rect::new(0, 0, w, h), p);
            prop_assert!(r.contains_point(p), "{:?} {:?}", r, p);
            let s = resize_corner(f, corner, dx, dy, 80);
            prop_assert!(s.w >= 80 && s.h >= 80);
            prop_assert_eq!(if corner.0 { s.x } else { s.right() }, if corner.0 { f.x } else { f.right() });
            prop_assert_eq!(if corner.1 { s.y } else { s.bottom() }, if corner.1 { f.y } else { f.bottom() });
            prop_assert_eq!(lerp(f, s, 1.0), s);
            prop_assert_eq!(lerp(f, s, 0.0), f);
        }

        /// §8.3 성질 1: 결과는 작업 영역에서 gap_outer만큼 안쪽에 있다.
        /// §8.3 성질 4: 좌표는 정수이고 폭·높이는 1 이상.
        #[test]
        fn prop1_4_inside_outer_gap_and_positive(work in work_strategy(), inner in 0i32..=64, outer in 0i32..=64,
            (cols, rows) in grid_strategy(), seed in any::<(u8, u8, u8, u8)>()) {
            let col = seed.0 % cols;
            let row = seed.1 % rows;
            let cs = 1 + seed.2 % (cols - col);
            let rs = 1 + seed.3 % (rows - row);
            let g = Gaps { inner, outer };
            prop_assume!(fits(work, g, cols, rows));
            let r = snap_rect(work, g, Position::Grid(GridSpan::new(cols, rows, col, row, cs, rs)), work);
            prop_assert!(r.w >= 1 && r.h >= 1);
            prop_assert!(r.x >= work.x + outer && r.y >= work.y + outer);
            prop_assert!(r.right() <= work.right() - outer && r.bottom() <= work.bottom() - outer);
        }

        /// §8.3 성질 2: 같은 격자의 다른 칸은 겹치지 않고 이웃한 칸 사이 거리는 정확히 gap.
        #[test]
        fn prop2_cells_disjoint_with_exact_gap(work in work_strategy(), inner in 0i32..=64, outer in 0i32..=64,
            (cols, rows) in grid_strategy()) {
            let g = Gaps { inner, outer };
            prop_assume!(fits(work, g, cols, rows));
            let cell = |c: u8, r: u8| snap_rect(work, g, Position::Grid(GridSpan::new(cols, rows, c, r, 1, 1)), work);
            for r in 0..rows {
                for c in 0..cols {
                    let a = cell(c, r);
                    if c + 1 < cols {
                        let b = cell(c + 1, r);
                        prop_assert_eq!(b.x - a.right(), inner);
                        prop_assert!(!a.intersects(&b));
                    }
                    if r + 1 < rows {
                        let b = cell(c, r + 1);
                        prop_assert_eq!(b.y - a.bottom(), inner);
                        prop_assert!(!a.intersects(&b));
                    }
                }
            }
        }

        /// §8.3 성질 3: 한 행의 칸 폭 합 + 간격 합 = 작업 영역 폭 − 2 × gap_outer.
        #[test]
        fn prop3_row_sums_exact(work in work_strategy(), inner in 0i32..=64, outer in 0i32..=64,
            (cols, rows) in grid_strategy()) {
            let g = Gaps { inner, outer };
            prop_assume!(fits(work, g, cols, rows));
            let widths: i32 = (0..cols)
                .map(|c| snap_rect(work, g, Position::Grid(GridSpan::new(cols, rows, c, 0, 1, 1)), work).w)
                .sum();
            prop_assert_eq!(widths + (cols as i32 - 1) * inner, work.w - 2 * outer);
            let heights: i32 = (0..rows)
                .map(|r| snap_rect(work, g, Position::Grid(GridSpan::new(cols, rows, 0, r, 1, 1)), work).h)
                .sum();
            prop_assert_eq!(heights + (rows as i32 - 1) * inner, work.h - 2 * outer);
            // 여러 칸 폭 = 칸 폭 합 + (span − 1) × gap
            let full = snap_rect(work, g, Position::Grid(GridSpan::new(cols, rows, 0, 0, cols, 1)), work);
            prop_assert_eq!(full.w, work.w - 2 * outer);
        }

        /// §8.3 성질 5: transfer는 같은 작업 영역이면 항등이고, 결과는 항상 대상 작업 영역 안이다.
        #[test]
        fn prop5_transfer(from in work_strategy(), to in work_strategy(), fx in 0.0f64..1.0, fy in 0.0f64..1.0,
            fw in 0.0f64..1.0, fh in 0.0f64..1.0, any_frame in (-9000i32..9000, -9000i32..9000, 1i32..9000, 1i32..9000)) {
            let w = ((from.w as f64 * fw) as i32).max(1);
            let h = ((from.h as f64 * fh) as i32).max(1);
            let x = from.x + ((from.w - w) as f64 * fx) as i32;
            let y = from.y + ((from.h - h) as f64 * fy) as i32;
            let frame = Rect::new(x, y, w, h);
            prop_assert_eq!(transfer(frame, from, from), frame);
            let t = transfer(frame, from, to);
            prop_assert!(to.contains(&t), "{t:?} not in {to:?}");
            let wild = Rect::new(any_frame.0, any_frame.1, any_frame.2, any_frame.3);
            let t2 = transfer(wild, from, to);
            prop_assert!(to.contains(&t2), "{t2:?} not in {to:?}");
            prop_assert!(t2.w >= 1 && t2.h >= 1);
        }

        /// §8.3 성질 6: cycle_index는 current가 직전 결과와 tol 안에서 같을 때만 다음 번호를 준다.
        #[test]
        fn prop6_cycle_index(sizes in 1usize..=5, cycle in 0usize..5, res in (-500i32..500, -500i32..500, 1i32..900, 1i32..900),
            d in (-6i32..=6, -6i32..=6, -6i32..=6, -6i32..=6), tol in 0i32..=3) {
            let cycle = cycle % sizes;
            let result = Rect::new(res.0, res.1, res.2, res.3);
            let current = Rect::new(res.0 + d.0, res.1 + d.1, res.2 + d.2, res.3 + d.3);
            let p = Placement { command: "window.snap.left-half".into(), position: Position::CenterKeepSize, result, cycle };
            let got = cycle_index(sizes, Some(&p), current, tol);
            if result.approx_eq(&current, tol) {
                prop_assert_eq!(got, (cycle + 1) % sizes);
            } else {
                prop_assert_eq!(got, 0);
            }
            prop_assert_eq!(cycle_index(sizes, None, current, tol), 0);
        }
    }
}
