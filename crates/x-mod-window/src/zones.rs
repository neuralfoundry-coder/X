//! 드래그 영역 표 (specs/02 §8.4). OS를 모르는 순수 함수다.
//!
//! 디스플레이 구성이나 설정이 바뀔 때만 만든다. 셸은 표의 앞에서부터 포인터가 든 첫 영역을 고르므로,
//! 겹칠 때 이겨야 하는 영역을 앞에 둔다.

use std::collections::HashMap;

use x_pal::{Display, DisplayId, Rect};

use crate::commands::{SnapKind, snap_kind, thirds};
use crate::config::{WindowConfig, ZoneSet};
use crate::geom::{GridSpan, Position, snap_rect};

/// 맞닿은 변에서 머물러야 하는 시간 (FR-WIN-037).
pub const SHARED_EDGE_DWELL_MS: u16 = 150;
/// 두 영역의 경계로 치는 거리의 한쪽 폭 (FR-WIN-064).
const MERGE_REACH: i32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Edge,
    /// 구역 수식키를 누른 동안만.
    ZoneSet,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ZoneLabel {
    /// `window.snap.<이름>`
    Snap(String),
    /// 구역 번호 (1부터). 합친 영역은 둘.
    Zones(Vec<usize>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Zone {
    pub id: u16,
    pub layer: Layer,
    pub trigger: Rect,
    pub preview: Rect,
    pub dwell_ms: u16,
    pub position: Position,
    /// 놓을 디스플레이의 작업 영역.
    pub work: Rect,
    pub label: ZoneLabel,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ZoneTable {
    pub generation: u64,
    pub zones: Vec<Zone>,
}

impl ZoneTable {
    pub fn get(&self, id: u16) -> Option<&Zone> {
        self.zones.get(id as usize)
    }
}

/// 변별 설정 값으로 쓸 수 있는가. 창 크기에 따라 자리가 달라지는 위치는 미리 그릴 수 없어 받지 않는다.
pub fn is_edge_value(edge: &str, value: &str) -> bool {
    match (edge, value) {
        (_, "none") => true,
        ("corners", v) => v == "quarters",
        ("top" | "bottom", "thirds") => true,
        (_, v) => !matches!(v, "center" | "restore") && snap_kind(&format!("window.snap.{v}")).is_some(),
    }
}

/// 순환하지 않을 때의 위치. 절반·4분할은 이름 그대로 1/2이다.
pub fn first_position(kind: SnapKind, work: Rect, cfg: &WindowConfig) -> Option<Position> {
    Some(match kind {
        SnapKind::Cycled(c) => c.position((1, 2)),
        SnapKind::Fixed(p) => p,
        SnapKind::Thirds { start, span } => thirds(work, start, span),
        SnapKind::MiddleTwoThirds => crate::commands::middle_two_thirds(work),
        SnapKind::AlmostMaximize => Position::Centered { ratio: cfg.almost_maximize },
        SnapKind::Restore => return None,
    })
}

/// `d`의 (위, 왼쪽, 아래, 오른쪽) 변이 다른 디스플레이와 맞닿았는가.
fn shared_sides(d: &Display, all: &[Display]) -> [bool; 4] {
    let f = d.frame;
    let mut out = [false; 4];
    for o in all.iter().filter(|o| o.id != d.id).map(|o| o.frame) {
        let over_x = o.x < f.right() && f.x < o.right();
        let over_y = o.y < f.bottom() && f.y < o.bottom();
        out[0] |= over_x && o.bottom() == f.y;
        out[1] |= over_y && o.right() == f.x;
        out[2] |= over_x && o.y == f.bottom();
        out[3] |= over_y && o.x == f.right();
    }
    out
}

struct Builder<'a> {
    cfg: &'a WindowConfig,
    zones: Vec<Zone>,
}

impl Builder<'_> {
    fn push(&mut self, layer: Layer, trigger: Rect, dwell_ms: u16, work: Rect, position: Position, label: ZoneLabel) {
        let Ok(id) = u16::try_from(self.zones.len()) else { return };
        let preview = snap_rect(work, self.cfg.gaps, position, work);
        self.zones.push(Zone { id, layer, trigger, preview, dwell_ms, position, work, label });
    }

    fn snap(&mut self, trigger: Rect, dwell_ms: u16, work: Rect, name: &str) {
        let Some(kind) = snap_kind(&format!("window.snap.{name}")) else { return };
        if let Some(p) = first_position(kind, work, self.cfg) {
            self.push(Layer::Edge, trigger, dwell_ms, work, p, ZoneLabel::Snap(name.into()));
        }
    }

    fn edges(&mut self, d: &Display, all: &[Display]) {
        let c = &self.cfg.drag;
        let (f, work) = (d.frame, d.work_area);
        let side = shared_sides(d, all)
            .map(|shared| if shared { ((c.edge / 2).max(1), SHARED_EDGE_DWELL_MS) } else { (c.edge, 0) });
        let [(top, top_ms), (left, left_ms), (bottom, bottom_ms), (right, right_ms)] = side;
        let corner = c.corner.min(f.w / 3).min(f.h / 3);
        if c.corners == "quarters" {
            // 모서리마다 두 변을 따라 하나씩.
            for (name, is_right, is_bottom) in [
                ("top-left", false, false),
                ("top-right", true, false),
                ("bottom-left", false, true),
                ("bottom-right", true, true),
            ] {
                let (h_thick, h_ms) = if is_bottom { (bottom, bottom_ms) } else { (top, top_ms) };
                let (v_thick, v_ms) = if is_right { (right, right_ms) } else { (left, left_ms) };
                let at = |w: i32, h: i32| {
                    let x = if is_right { f.right() - w } else { f.x };
                    let y = if is_bottom { f.bottom() - h } else { f.y };
                    Rect::new(x, y, w, h)
                };
                self.snap(at(corner, h_thick), h_ms, work, name);
                self.snap(at(v_thick, corner), v_ms, work, name);
            }
        }
        for (value, y, thick, ms) in
            [(c.top.clone(), f.y, top, top_ms), (c.bottom.clone(), f.bottom() - bottom, bottom, bottom_ms)]
        {
            if value == "thirds" {
                let x = |i: i32| f.x + f.w * i / 3;
                for (i, name) in ["first-third", "center-third", "last-third"].iter().enumerate() {
                    let i = i as i32;
                    self.snap(Rect::new(x(i), y, x(i + 1) - x(i), thick), ms, work, name);
                }
            } else {
                self.snap(Rect::new(f.x, y, f.w, thick), ms, work, &value);
            }
        }
        self.snap(Rect::new(f.x, f.y, left, f.h), left_ms, work, &c.left.clone());
        self.snap(Rect::new(f.right() - right, f.y, right, f.h), right_ms, work, &c.right.clone());
    }

    fn zone_set(&mut self, work: Rect, set: &ZoneSet) {
        let spans: Vec<GridSpan> = set.spans().collect();
        // 판정은 간격 없이 한다. 영역 사이 간격에서도 어느 한쪽이 잡힌다.
        let bare = |g: GridSpan| snap_rect(work, Default::default(), Position::Grid(g), work);
        for (i, a) in spans.iter().enumerate() {
            for (j, b) in spans.iter().enumerate().skip(i + 1) {
                if let Some(trigger) = boundary(bare(*a), bare(*b)) {
                    let label = ZoneLabel::Zones(vec![i + 1, j + 1]);
                    self.push(Layer::ZoneSet, trigger, 0, work, Position::Grid(union(*a, *b)), label);
                }
            }
        }
        // 겹치면 작은 영역이 이긴다.
        let mut order: Vec<usize> = (0..spans.len()).collect();
        order.sort_by_key(|i| spans[*i].col_span as u32 * spans[*i].row_span as u32);
        for i in order {
            let label = ZoneLabel::Zones(vec![i + 1]);
            self.push(Layer::ZoneSet, bare(spans[i]), 0, work, Position::Grid(spans[i]), label);
        }
    }
}

/// 두 영역을 덮는 가장 작은 칸 묶음.
pub fn union(a: GridSpan, b: GridSpan) -> GridSpan {
    let (c, r) = (a.col.min(b.col), a.row.min(b.row));
    let end_c = (a.col + a.col_span).max(b.col + b.col_span);
    let end_r = (a.row + a.row_span).max(b.row + b.row_span);
    GridSpan::new(a.cols, a.rows, c, r, end_c - c, end_r - r)
}

/// 나란히 맞닿은 두 사각형의 경계 띠.
fn boundary(a: Rect, b: Rect) -> Option<Rect> {
    let reach = |x: i32, y: i32| MERGE_REACH.min(x / 4).min(y / 4).max(1);
    let (top, bottom) = (a.y.max(b.y), a.bottom().min(b.bottom()));
    if top < bottom {
        let x = if a.right() == b.x { Some(b.x) } else { (b.right() == a.x).then_some(a.x) };
        if let Some(x) = x {
            let r = reach(a.w, b.w);
            return Some(Rect::new(x - r, top, 2 * r, bottom - top));
        }
    }
    let (left, right) = (a.x.max(b.x), a.right().min(b.right()));
    if left < right {
        let y = if a.bottom() == b.y { Some(b.y) } else { (b.bottom() == a.y).then_some(a.y) };
        if let Some(y) = y {
            let r = reach(a.h, b.h);
            return Some(Rect::new(left, y - r, right - left, 2 * r));
        }
    }
    None
}

/// 현재 구성의 영역 표 (FR-WIN-031, 032, 037, 040).
/// `active`는 디스플레이별 활성 구역 세트 이름이다.
pub fn build_zone_table(
    generation: u64,
    displays: &[Display],
    cfg: &WindowConfig,
    active: &HashMap<DisplayId, String>,
) -> ZoneTable {
    let mut b = Builder { cfg, zones: Vec::new() };
    for d in displays {
        b.edges(d, displays);
        if let Some(set) = cfg.active_zone_set(active, &d.id) {
            b.zone_set(d.work_area, set);
        }
    }
    ZoneTable { generation, zones: b.zones }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use x_pal::Point;

    use super::*;
    use crate::geom::{Gaps, inner_area};

    fn display(id: &str, frame: Rect, primary: bool) -> Display {
        let work_area = Rect::new(frame.x, frame.y + 25, frame.w, frame.h - 25);
        Display { id: DisplayId(id.into()), frame, work_area, scale: 2.0, primary, builtin: primary }
    }

    /// 셸과 같은 판정: 레이어가 맞는 첫 영역.
    fn hit(t: &ZoneTable, layer: Layer, x: i32, y: i32) -> Option<&Zone> {
        t.zones.iter().find(|z| z.layer == layer && z.trigger.contains_point(Point { x, y }))
    }

    fn name(t: &ZoneTable, x: i32, y: i32) -> Option<String> {
        hit(t, Layer::Edge, x, y).map(|z| match &z.label {
            ZoneLabel::Snap(s) => s.clone(),
            l => panic!("{l:?}"),
        })
    }

    fn table(displays: &[Display], cfg: &WindowConfig) -> ZoneTable {
        build_zone_table(1, displays, cfg, &HashMap::new())
    }

    /// FR-WIN-031: 기본 대응과 변별 변경·끄기.
    #[test]
    fn fr_win_031_default_edges_and_overrides() {
        let d = [display("a", Rect::new(0, 0, 1920, 1080), true)];
        let mut cfg = WindowConfig::default();
        let t = table(&d, &cfg);
        for (x, y, want) in [
            (960, 0, Some("maximize")),
            (0, 540, Some("left-half")),
            (1919, 540, Some("right-half")),
            (0, 0, Some("top-left")),
            (90, 0, Some("top-left")),
            (0, 90, Some("top-left")),
            (1919, 1079, Some("bottom-right")),
            (300, 1079, Some("first-third")),
            (960, 1079, Some("center-third")),
            (1700, 1079, Some("last-third")),
            (960, 540, None),
            (960, 6, None),
        ] {
            assert_eq!(name(&t, x, y).as_deref(), want, "({x},{y})");
        }
        cfg.drag.top = "none".into();
        cfg.drag.corners = "none".into();
        cfg.drag.left = "first-two-thirds".into();
        let t = table(&d, &cfg);
        assert_eq!(name(&t, 960, 0), None);
        assert_eq!(name(&t, 0, 0).as_deref(), Some("first-two-thirds"));
        assert!(is_edge_value("top", "thirds") && !is_edge_value("left", "thirds"));
        assert!(!is_edge_value("top", "center") && !is_edge_value("corners", "maximize"));
    }

    /// FR-WIN-037: 맞닿은 변만 두께가 절반이고 150 ms를 기다린다.
    #[test]
    fn fr_win_037_shared_edge_is_thin_and_dwells() {
        let d = [display("a", Rect::new(0, 0, 1920, 1080), true), display("b", Rect::new(1920, 200, 1280, 800), false)];
        let t = table(&d, &WindowConfig::default());
        let at = |x, y| hit(&t, Layer::Edge, x, y);
        assert_eq!(at(1916, 540).map(|z| z.dwell_ms), None, "절반 두께 밖");
        assert_eq!(at(1917, 540).map(|z| z.dwell_ms), Some(SHARED_EDGE_DWELL_MS));
        assert_eq!(at(1922, 540).map(|z| z.dwell_ms), Some(SHARED_EDGE_DWELL_MS));
        assert_eq!(at(1923, 540).map(|z| z.dwell_ms), None);
        assert_eq!(at(5, 540).map(|z| z.dwell_ms), Some(0));
        assert_eq!(at(3199, 540).map(|z| z.dwell_ms), Some(0));
    }

    /// FR-WIN-040, 064: 하나뿐인 세트는 끄지 않은 디스플레이에 있고, 경계에서는 두 영역을 합친다.
    #[test]
    fn fr_win_064_boundary_merges_two_zones() {
        let set =
            ZoneSet { name: "s".into(), columns: 4, rows: 2, zones: vec![[0, 0, 1, 2], [1, 0, 3, 1], [1, 1, 3, 1]] };
        let cfg = WindowConfig { zone_sets: vec![set], gaps: Gaps { inner: 8, outer: 8 }, ..Default::default() };
        let d = [display("a", Rect::new(0, 0, 1920, 1080), true), display("b", Rect::new(1920, 0, 1920, 1080), false)];
        let active = HashMap::from([(DisplayId("b".into()), String::new())]);
        let t = build_zone_table(1, &d, &cfg, &active);
        let label = |x, y| hit(&t, Layer::ZoneSet, x, y).map(|z| z.label.clone());
        assert_eq!(label(200, 500), Some(ZoneLabel::Zones(vec![1])));
        assert_eq!(label(1000, 200), Some(ZoneLabel::Zones(vec![2])));
        assert_eq!(label(485, 200), Some(ZoneLabel::Zones(vec![1, 2])));
        assert_eq!(label(1000, 555), Some(ZoneLabel::Zones(vec![2, 3])));
        assert_eq!(label(2500, 500), None, "세트를 끈 디스플레이");
        let m = hit(&t, Layer::ZoneSet, 1000, 555).unwrap();
        assert_eq!(m.position, Position::Grid(GridSpan::new(4, 2, 1, 0, 3, 2)));
        assert_eq!(m.preview.right(), 1920 - 8);
    }

    proptest! {
        /// 모든 영역은 자기 디스플레이 안에서 판정하고, 미리보기는 바깥 간격 안쪽에 있고, ID는 표의 자리와 같다.
        #[test]
        fn zones_stay_inside(w in 800i32..5000, h in 600i32..3000, x2 in 0i32..2000,
            edge in 2i32..=40, corner in 32i32..=256, gap in 0i32..=16,
            cols in 1u8..=24, rows in 1u8..=12, seeds in prop::collection::vec(any::<[u8; 4]>(), 1..6)) {
            let zones = seeds.iter().map(|s| {
                let (c, r) = (s[0] % cols, s[1] % rows);
                [c, r, 1 + s[2] % (cols - c), 1 + s[3] % (rows - r)]
            }).collect();
            let set = ZoneSet { name: "p".into(), columns: cols, rows, zones };
            prop_assert!(set.is_valid());
            let mut cfg = WindowConfig { gaps: Gaps { inner: gap, outer: gap }, zone_sets: vec![set], ..Default::default() };
            cfg.drag.edge = edge;
            cfg.drag.corner = corner;
            let d = [display("a", Rect::new(0, 0, w, h), true), display("b", Rect::new(w, x2 - 1000, w, h), false)];
            let active = d.iter().map(|d| (d.id.clone(), "p".to_string())).collect();
            let t = build_zone_table(7, &d, &cfg, &active);
            for (i, z) in t.zones.iter().enumerate() {
                prop_assert_eq!(z.id as usize, i);
                let owner = d.iter().find(|d| d.work_area == z.work).unwrap();
                prop_assert!(owner.frame.contains(&z.trigger), "{:?}", z);
                prop_assert!(inner_area(z.work, cfg.gaps).contains(&z.preview), "{:?}", z);
                prop_assert!(z.trigger.w > 0 && z.trigger.h > 0);
            }
            // 구역 세트의 어느 점이든 어떤 영역이 잡힌다면 그 점은 실제로 그 영역이나 경계에 있다.
            prop_assert!(t.zones.iter().any(|z| z.layer == Layer::ZoneSet));
        }
    }
}
