//! 물리 좌표 ↔ 논리 좌표 (`x_pal::geom`의 규약: 논리 픽셀, 전역, 왼쪽 위 원점).
//!
//! Windows의 전역 좌표는 물리 픽셀이고 모니터마다 배율이 다르다. 전역 논리 좌표라는 것이 없으므로 여기서 만든다:
//! 주 모니터를 원점에 두고, 물리적으로 맞닿은 모니터를 논리 크기로 이어 붙인다. 이어 붙인 결과가 겹치거나
//! 떨어진 모니터가 있으면 모든 모니터에 주 모니터의 배율을 쓴다(겹치지 않는 것이 배율의 정확함보다 중요하다).

use std::collections::VecDeque;

use x_pal::{Point, Rect};

/// OS가 알려 준 모니터 하나.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    pub phys: Rect,
    pub scale: f32,
    pub primary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mapped {
    pub phys: Rect,
    pub logical: Rect,
}

impl Mapped {
    fn sx(&self) -> f64 {
        self.phys.w as f64 / self.logical.w.max(1) as f64
    }
    fn sy(&self) -> f64 {
        self.phys.h as f64 / self.logical.h.max(1) as f64
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayMap {
    pub monitors: Vec<Mapped>,
}

fn div(v: i32, s: f32) -> i32 {
    (v as f64 / s as f64).round() as i32
}

fn overlap(a0: i32, a1: i32, b0: i32, b1: i32) -> bool {
    a0 < b1 && b0 < a1
}

/// 맞닿은 변을 따라 어긋난 만큼. 겹치는 구간의 시작이 어느 모니터의 배율로 재어지는지에 맞춘다.
fn along(placed: i32, placed_l: i32, placed_s: f32, m: i32, m_s: f32) -> i32 {
    if m >= placed { placed_l + div(m - placed, placed_s) } else { placed_l - div(placed - m, m_s) }
}

fn attach(p: &Monitor, pl: &Rect, m: &Monitor) -> Option<Rect> {
    let (w, h) = (div(m.phys.w, m.scale).max(1), div(m.phys.h, m.scale).max(1));
    let (a, b) = (&p.phys, &m.phys);
    let y = along(a.y, pl.y, p.scale, b.y, m.scale);
    let x = along(a.x, pl.x, p.scale, b.x, m.scale);
    if overlap(a.y, a.bottom(), b.y, b.bottom()) {
        if b.x == a.right() {
            return Some(Rect::new(pl.right(), y, w, h));
        }
        if b.right() == a.x {
            return Some(Rect::new(pl.x - w, y, w, h));
        }
    }
    if overlap(a.x, a.right(), b.x, b.right()) {
        if b.y == a.bottom() {
            return Some(Rect::new(x, pl.bottom(), w, h));
        }
        if b.bottom() == a.y {
            return Some(Rect::new(x, pl.y - h, w, h));
        }
    }
    None
}

impl DisplayMap {
    pub fn build(monitors: &[Monitor]) -> Self {
        let Some(root) = monitors.iter().position(|m| m.primary).or((!monitors.is_empty()).then_some(0)) else {
            return Self::default();
        };
        let logical = Self::adjacent(monitors, root).unwrap_or_else(|| Self::uniform(monitors, monitors[root].scale));
        Self { monitors: monitors.iter().zip(logical).map(|(m, logical)| Mapped { phys: m.phys, logical }).collect() }
    }

    fn adjacent(ms: &[Monitor], root: usize) -> Option<Vec<Rect>> {
        let r = &ms[root];
        let mut out: Vec<Option<Rect>> = vec![None; ms.len()];
        out[root] = Some(Rect::new(
            div(r.phys.x, r.scale),
            div(r.phys.y, r.scale),
            div(r.phys.w, r.scale).max(1),
            div(r.phys.h, r.scale).max(1),
        ));
        let mut queue = VecDeque::from([root]);
        while let Some(i) = queue.pop_front() {
            let pl = out[i]?;
            for j in 0..ms.len() {
                if out[j].is_none()
                    && let Some(l) = attach(&ms[i], &pl, &ms[j])
                {
                    out[j] = Some(l);
                    queue.push_back(j);
                }
            }
        }
        let out: Vec<Rect> = out.into_iter().collect::<Option<_>>()?;
        let clash = (0..out.len()).any(|i| (i + 1..out.len()).any(|j| out[i].intersects(&out[j])));
        (!clash).then_some(out)
    }

    /// 변마다 나누므로 맞닿은 모니터는 맞닿은 채로 남고 겹치지 않는다.
    fn uniform(ms: &[Monitor], s: f32) -> Vec<Rect> {
        ms.iter()
            .map(|m| {
                let (x, y) = (div(m.phys.x, s), div(m.phys.y, s));
                Rect::new(x, y, (div(m.phys.right(), s) - x).max(1), (div(m.phys.bottom(), s) - y).max(1))
            })
            .collect()
    }

    fn at(&self, p: Point, side: impl Fn(&Mapped) -> &Rect) -> Option<&Mapped> {
        let far = |r: &Rect| {
            let dx = (r.x - p.x).max(p.x - r.right() + 1).max(0) as i64;
            let dy = (r.y - p.y).max(p.y - r.bottom() + 1).max(0) as i64;
            dx * dx + dy * dy
        };
        self.monitors.iter().min_by_key(|m| far(side(m)))
    }

    /// 가장 많이 걸친 모니터. 어디에도 걸치지 않으면 가운데에서 가장 가까운 모니터.
    fn for_rect(&self, r: &Rect, side: impl Fn(&Mapped) -> &Rect) -> Option<&Mapped> {
        let best = self.monitors.iter().max_by_key(|m| side(m).intersection_area(r))?;
        if side(best).intersects(r) { Some(best) } else { self.at(r.center(), side) }
    }

    /// 포인터 좌표. 할당이 없어 훅 콜백에서 쓸 수 있다.
    pub fn point_to_logical(&self, p: Point) -> Point {
        let Some(m) = self.at(p, |m| &m.phys) else { return p };
        Point {
            x: m.logical.x + ((p.x - m.phys.x) as f64 / m.sx()).floor() as i32,
            y: m.logical.y + ((p.y - m.phys.y) as f64 / m.sy()).floor() as i32,
        }
    }

    pub fn point_to_physical(&self, p: Point) -> Point {
        let Some(m) = self.at(p, |m| &m.logical) else { return p };
        Point {
            x: m.phys.x + ((p.x - m.logical.x) as f64 * m.sx()).round() as i32,
            y: m.phys.y + ((p.y - m.logical.y) as f64 * m.sy()).round() as i32,
        }
    }

    pub fn rect_to_logical(&self, r: Rect) -> Rect {
        let Some(m) = self.for_rect(&r, |m| &m.phys) else { return r };
        let fx = |v: i32| m.logical.x + ((v - m.phys.x) as f64 / m.sx()).round() as i32;
        let fy = |v: i32| m.logical.y + ((v - m.phys.y) as f64 / m.sy()).round() as i32;
        edges(r, fx, fy)
    }

    pub fn rect_to_physical(&self, r: Rect) -> Rect {
        let Some(m) = self.for_rect(&r, |m| &m.logical) else { return r };
        let fx = |v: i32| m.phys.x + ((v - m.logical.x) as f64 * m.sx()).round() as i32;
        let fy = |v: i32| m.phys.y + ((v - m.logical.y) as f64 * m.sy()).round() as i32;
        edges(r, fx, fy)
    }
}

/// 변을 옮긴다. 폭을 따로 반올림하면 이웃한 창 사이의 틈이 1 픽셀씩 어긋난다.
fn edges(r: Rect, fx: impl Fn(i32) -> i32, fy: impl Fn(i32) -> i32) -> Rect {
    let (x, y) = (fx(r.x), fy(r.y));
    Rect::new(x, y, fx(r.right()) - x, fy(r.bottom()) - y)
}

/// 창 테두리로 보기에 너무 큰 차이는 믿지 않는다 (최소화된 창 등).
const MAX_BORDER: i32 = 64;

/// 보이는 프레임(DWM 확장 프레임)이 `target`이 되게 하는 바깥 사각형 (`SetWindowPos`의 값).
/// `outer`는 지금의 `GetWindowRect`, `visible`은 지금의 확장 프레임 경계다. 모두 물리 픽셀.
pub fn outer_for_visible(target: Rect, outer: Rect, visible: Rect) -> Rect {
    let m =
        [visible.x - outer.x, visible.y - outer.y, outer.right() - visible.right(), outer.bottom() - visible.bottom()];
    if m.iter().any(|v| v.abs() > MAX_BORDER) {
        return target;
    }
    Rect::new(target.x - m[0], target.y - m[1], target.w + m[0] + m[2], target.h + m[1] + m[3])
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn mon(x: i32, y: i32, w: i32, h: i32, scale: f32, primary: bool) -> Monitor {
        Monitor { phys: Rect::new(x, y, w, h), scale, primary }
    }

    #[test]
    fn single_monitor_divides_by_scale() {
        let m = DisplayMap::build(&[mon(0, 0, 3840, 2160, 1.5, true)]);
        assert_eq!(m.monitors[0].logical, Rect::new(0, 0, 2560, 1440));
        assert_eq!(m.point_to_logical(Point { x: 3839, y: 2159 }), Point { x: 2559, y: 1439 });
        assert_eq!(m.rect_to_physical(Rect::new(0, 0, 1280, 1440)), Rect::new(0, 0, 1920, 2160));
    }

    /// 배율이 다른 모니터 둘이 논리 좌표에서도 맞닿고 겹치지 않는다.
    #[test]
    fn fr_win_021_mixed_dpi_displays_stay_adjacent() {
        let m = DisplayMap::build(&[mon(0, 0, 3840, 2160, 2.0, true), mon(3840, 300, 1920, 1080, 1.0, false)]);
        assert_eq!(m.monitors[0].logical, Rect::new(0, 0, 1920, 1080));
        assert_eq!(m.monitors[1].logical, Rect::new(1920, 150, 1920, 1080));
        let left = DisplayMap::build(&[mon(0, 0, 1920, 1080, 1.0, true), mon(-3840, -540, 3840, 2160, 2.0, false)]);
        assert_eq!(left.monitors[1].logical, Rect::new(-1920, -270, 1920, 1080));
        assert_eq!(left.point_to_logical(Point { x: -1, y: 0 }), Point { x: -1, y: 0 });
    }

    #[test]
    fn detached_monitors_fall_back_to_one_scale() {
        let m = DisplayMap::build(&[mon(0, 0, 2000, 1000, 2.0, true), mon(3000, 0, 1000, 1000, 1.0, false)]);
        assert_eq!(m.monitors[1].logical, Rect::new(1500, 0, 500, 500));
    }

    #[test]
    fn no_monitors_is_identity() {
        let m = DisplayMap::build(&[]);
        assert_eq!(m.rect_to_logical(Rect::new(1, 2, 3, 4)), Rect::new(1, 2, 3, 4));
        assert_eq!(m.point_to_physical(Point { x: 5, y: 6 }), Point { x: 5, y: 6 });
    }

    /// 두 절반을 놓으면 보이는 틈이 요청한 간격과 같다 (specs/02 §13).
    #[test]
    fn fr_win_010_invisible_border_is_compensated() {
        let (outer, visible) = (Rect::new(100, 100, 814, 607), Rect::new(107, 100, 800, 600));
        let left = outer_for_visible(Rect::new(0, 0, 956, 1040), outer, visible);
        let right = outer_for_visible(Rect::new(964, 0, 956, 1040), outer, visible);
        assert_eq!(left, Rect::new(-7, 0, 970, 1047));
        assert_eq!((right.x + 7) - (left.right() - 7), 8);
    }

    #[test]
    fn absurd_border_is_ignored() {
        let t = Rect::new(0, 0, 500, 500);
        assert_eq!(outer_for_visible(t, Rect::new(-32000, -32000, 160, 28), Rect::new(0, 0, 800, 600)), t);
    }

    proptest! {
        /// 논리 → 물리 → 논리는 항등이다.
        #[test]
        fn round_trips_inside_a_monitor(
            s in prop::sample::select(vec![1.0f32, 1.25, 1.5, 1.75, 2.0, 2.25, 3.0]),
            s2 in prop::sample::select(vec![1.0f32, 1.25, 1.5, 2.0]),
            dy in -1000i32..1000,
            second in any::<bool>(),
            fx in 0.0f64..0.8, fy in 0.0f64..0.8, fw in 0.05f64..0.2, fh in 0.05f64..0.2,
        ) {
            let m = DisplayMap::build(&[mon(0, 0, 3840, 2160, s, true), mon(3840, dy, 2560, 1440, s2, false)]);
            prop_assert!(!m.monitors[0].logical.intersects(&m.monitors[1].logical));
            let l = m.monitors[second as usize].logical;
            let r = Rect::new(
                l.x + (l.w as f64 * fx) as i32, l.y + (l.h as f64 * fy) as i32,
                (l.w as f64 * fw) as i32, (l.h as f64 * fh) as i32,
            );
            prop_assert_eq!(m.rect_to_logical(m.rect_to_physical(r)), r);
        }

        /// 어떤 배치에서도 논리 사각형은 겹치지 않는다.
        #[test]
        fn never_overlaps(
            w in prop::collection::vec((800i32..4000, 600i32..2400, 0usize..4, -500i32..500), 1..5)
        ) {
            let scales = [1.0f32, 1.25, 1.5, 2.0];
            let (mut x, mut ms) = (0, Vec::new());
            for (i, (w, h, s, y)) in w.into_iter().enumerate() {
                ms.push(mon(x, if i == 0 { 0 } else { y }, w, h, scales[s], i == 0));
                x += w;
            }
            let m = DisplayMap::build(&ms).monitors;
            for i in 0..m.len() {
                for j in i + 1..m.len() {
                    prop_assert!(!m[i].logical.intersects(&m[j].logical));
                }
            }
        }

        /// 포인터는 논리 좌표에서도 같은 모니터 안에 있다.
        #[test]
        fn pointer_stays_on_its_monitor(px in 0i32..6400, py in 0i32..1440) {
            let m = DisplayMap::build(&[mon(0, 0, 3840, 2160, 1.75, true), mon(3840, 0, 2560, 1440, 1.25, false)]);
            let i = usize::from(px >= 3840);
            let at = m.point_to_logical(Point { x: px, y: py });
            prop_assert!(m.monitors[i].logical.contains_point(at));
        }
    }
}
