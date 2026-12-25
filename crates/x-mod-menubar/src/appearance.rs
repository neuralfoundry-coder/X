//! 꾸미기 레이어 계산 (FR-MNB-060–063). 그리기는 셸이 하고 여기서는 칠할 조각만 정한다.

use x_pal::{BarArea, Rect};
use x_viewmodel::menubar::{AppearanceVm, FrameVm, LayerVm};

use crate::config::{Appearance, Shape};

/// 분할 모양에서 조각과 내용 사이의 여백.
const PAD: i32 = 8;

pub fn frame(r: Rect) -> FrameVm {
    FrameVm { x: r.x, y: r.y, w: r.w, h: r.h }
}

/// `items_start`: 항목 쪽이 시작하는 x (디스플레이마다). 모르면 노치나 가운데로 나눈다.
pub fn layers(cfg: &Appearance, areas: &[BarArea], items_start: impl Fn(&BarArea) -> Option<i32>) -> AppearanceVm {
    if !cfg.enabled {
        return AppearanceVm::default();
    }
    let layers = areas
        .iter()
        // 전체 화면이나 자동 숨김으로 메뉴바가 없으면 레이어도 없다 (FR-MNB-063).
        .filter(|a| a.visible && a.frame.w > 0 && a.frame.h > 0)
        .map(|a| LayerVm {
            display: a.display.0.clone(),
            frame: frame(a.frame),
            segments: segments(cfg.shape, a, items_start(a)).into_iter().map(frame).collect(),
            radius: if cfg.shape == Shape::Full { 0.0 } else { a.frame.h as f32 / 2.0 },
            tint: cfg.tint.clone(),
            opacity: cfg.opacity,
            border_color: cfg.border_color.clone(),
            border_width: cfg.border_width,
            shadow: cfg.shadow,
        })
        .collect();
    AppearanceVm { layers }
}

fn segments(shape: Shape, a: &BarArea, items_start: Option<i32>) -> Vec<Rect> {
    let f = a.frame;
    if shape != Shape::Split {
        return vec![f];
    }
    let (left, right) = (f.x, f.x + f.w);
    let mid = f.x + f.w / 2;
    let (notch_l, notch_r) = a.notch.map(|n| (n.x, n.x + n.w)).unwrap_or((mid, mid));
    let menu_end = a.menu_end.map(|x| x + PAD).unwrap_or(notch_l).clamp(left, right);
    let start = items_start.map(|x| x - PAD).unwrap_or(notch_r).clamp(left, right);
    if start <= menu_end {
        // 두 쪽이 맞닿으면 나눌 틈이 없다.
        return vec![f];
    }
    if menu_end == left && start == right {
        // 양쪽 다 내용이 없으면 나눌 기준이 없다.
        return vec![f];
    }
    vec![Rect::new(left, f.y, menu_end - left, f.h), Rect::new(start, f.y, right - start, f.h)]
        .into_iter()
        .filter(|r| r.w > 0)
        .collect()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use x_pal::DisplayId;

    use super::*;
    use crate::config::Config;

    fn area(notch: Option<Rect>, menu_end: Option<i32>) -> BarArea {
        BarArea {
            display: DisplayId("d".into()),
            frame: Rect::new(0, 0, 1000, 32),
            notch,
            menu_end,
            free_width: None,
            visible: true,
            pointer: true,
        }
    }

    fn look(s: &str) -> Appearance {
        Config::parse(&toml::Value::Table(toml::from_str(s).unwrap())).appearance
    }

    #[test]
    fn fr_mnb_060_tint_and_gradient_reach_the_layer() {
        let a = look("[appearance]\nenabled=true\ntint=['#101010','#202020']\nopacity=0.3");
        let vm = layers(&a, &[area(None, None)], |_| None);
        assert_eq!((vm.layers[0].tint.len(), vm.layers[0].opacity), (2, 0.3));
        let off = look("[appearance]\nenabled=false");
        assert!(layers(&off, &[area(None, None)], |_| None).layers.is_empty());
    }

    #[test]
    fn fr_mnb_061_shapes_make_segments() {
        let notch = Some(Rect::new(450, 0, 100, 32));
        let split = look("[appearance]\nenabled=true\nshape='split'");
        let seg = |n, m, s: Option<i32>| layers(&split, &[area(n, m)], |_| s).layers[0].segments.clone();
        let f = |x, w| FrameVm { x, y: 0, w, h: 32 };
        assert_eq!(seg(None, Some(300), Some(800)), [f(0, 308), f(792, 208)]);
        assert_eq!(seg(notch, None, None), [f(0, 450), f(550, 450)]);
        assert_eq!(seg(None, Some(900), Some(800)), [f(0, 1000)], "겹치면 하나로");
        let round = look("[appearance]\nenabled=true\nshape='rounded'");
        assert_eq!(layers(&round, &[area(None, None)], |_| None).layers[0].radius, 16.0);
    }

    #[test]
    fn fr_mnb_062_border_and_shadow() {
        let a = look("[appearance]\nenabled=true\nshadow=true\nborder={color='#ABCDEF',width=2}");
        let l = layers(&a, &[area(None, None)], |_| None).layers.remove(0);
        assert_eq!((l.border_color.as_str(), l.border_width, l.shadow), ("#ABCDEF", 2.0, true));
    }

    #[test]
    fn fr_mnb_063_hidden_menu_bar_has_no_layer() {
        let a = look("[appearance]\nenabled=true");
        let hidden = BarArea { visible: false, ..area(None, None) };
        assert_eq!(layers(&a, &[hidden, area(None, None)], |_| None).layers.len(), 1);
    }

    /// 앱 메뉴도 상태 항목도 막대 안에 없으면 막대 전체를 칠한다. 빈 목록이면 꾸미기가 사라진다.
    #[test]
    fn segments_never_vanish() {
        assert_eq!(segments(Shape::Split, &area(None, Some(-8)), Some(1008)), vec![Rect::new(0, 0, 1000, 32)]);
    }

    proptest! {
        #[test]
        fn segments_stay_inside_and_apart(m in prop::option::of(-50i32..1100), s in prop::option::of(-50i32..1100)) {
            let split = look("[appearance]\nenabled=true\nshape='split'");
            let v = segments(split.shape, &area(None, m), s);
            prop_assert!(!v.is_empty());
            for r in &v { prop_assert!(r.x >= 0 && r.w > 0 && r.x + r.w <= 1000); }
            if v.len() == 2 { prop_assert!(v[0].x + v[0].w < v[1].x); }
        }
    }
}
