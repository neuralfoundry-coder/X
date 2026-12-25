//! 부하 애니메이션의 그림 (FR-MON-082). 모두 이 파일의 도형으로 만든 X 고유 디자인이다.
//! macOS 셸의 `Runner.swift`와 같은 모양이며, 좌표는 왼쪽 아래가 0인 18칸 격자다.

use std::f64::consts::{FRAC_PI_2, PI};

use gtk::cairo::{Context, LineCap};

use super::status::SIDE;
use super::style;

const GRID: f64 = 18.0;

pub fn count(character: &str) -> usize {
    if character == "orbit" { 12 } else { 8 }
}

fn setup(cr: &Context, ink: [f64; 4], alpha: f64) {
    let k = f64::from(SIDE) / GRID;
    cr.identity_matrix();
    cr.translate(0.0, f64::from(SIDE));
    cr.scale(k, -k);
    cr.set_line_cap(LineCap::Round);
    style::set_source(cr, ink, alpha);
}

/// `t`는 한 바퀴 안의 위치 (0–1).
pub fn frame(cr: &Context, character: &str, t: f64, ink: [f64; 4]) {
    setup(cr, ink, 1.0);
    draw(cr, character, t);
}

/// 움직이지 않는 그림: 밑에 부하 막대만 있다 (FR-MON-084).
pub fn still(cr: &Context, character: &str, load: f64, ink: [f64; 4]) {
    setup(cr, ink, 1.0);
    cr.translate(2.5, 5.0);
    cr.scale(0.72, 0.72);
    draw(cr, character, 0.0);
    for (alpha, w) in [(0.3, 1.0), (1.0, load.clamp(0.0, 1.0))] {
        setup(cr, ink, alpha);
        fill(cr, 2.0, 1.0, 14.0 * w, 3.0);
    }
}

fn fill(cr: &Context, x: f64, y: f64, w: f64, h: f64) {
    cr.rectangle(x, y, w, h);
    let _ = cr.fill();
}

fn dot(cr: &Context, x: f64, y: f64, w: f64, h: f64) {
    if cr.save().is_ok() {
        cr.translate(x, y);
        cr.scale(w / 2.0, h / 2.0);
        cr.arc(0.0, 0.0, 1.0, 0.0, 2.0 * PI);
        let _ = cr.restore();
    }
    let _ = cr.fill();
}

fn draw(cr: &Context, character: &str, t: f64) {
    match character {
        "hopper" => {
            // 땅에서 눌렸다가 튀어 오르는 방울.
            let y = 4.0 * t * (1.0 - t);
            let squash = (1.0 - y * 4.0).max(0.0);
            let (w, h, half) = (8.0 + 3.0 * squash, 8.0 - 3.0 * squash, 5.0 - 2.5 * y);
            dot(cr, 9.0, 3.0 + y * 6.0 + h / 2.0, w, h);
            fill(cr, 9.0 - half, 1.0, half * 2.0, 1.0);
        }
        "orbit" => {
            // 고리를 따라 도는 점.
            cr.set_line_width(1.2);
            cr.new_path();
            cr.arc(9.0, 9.0, 5.5, 0.0, 2.0 * PI);
            let _ = cr.stroke();
            dot(cr, 9.0, 9.0, 3.0, 3.0);
            let a = FRAC_PI_2 - 2.0 * PI * t;
            dot(cr, 9.0 + 5.5 * a.cos(), 9.0 + 5.5 * a.sin(), 4.8, 4.8);
        }
        _ => {
            // 모서리로 서며 굴러가는 네모. 1/4바퀴마다 같은 모양이라 끊김 없이 이어진다.
            let (s, r, a) = (8.5, 1.6, t * FRAC_PI_2);
            if cr.save().is_ok() {
                cr.translate(9.0, 2.6 + s / 2.0 * (a.cos() + a.sin()));
                cr.rotate(-a);
                let e = s / 2.0 - r;
                cr.new_path();
                for (i, (x, y)) in [(e, e), (-e, e), (-e, -e), (e, -e)].into_iter().enumerate() {
                    let from = i as f64 * FRAC_PI_2;
                    cr.arc(x, y, r, from, from + FRAC_PI_2);
                }
                let _ = cr.fill();
                let _ = cr.restore();
            }
            // 땅의 눈금이 뒤로 흐른다.
            for i in 0..3 {
                let x = f64::from(i) * 6.0 + 6.0 * (1.0 - t);
                fill(cr, x, 1.0, (GRID - x).min(3.0), 1.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use gtk::cairo::{Format, ImageSurface};

    use super::*;

    fn pixels(f: impl FnOnce(&Context)) -> Vec<u8> {
        let mut s = ImageSurface::create(Format::ARgb32, SIDE, SIDE).unwrap();
        f(&Context::new(&s).unwrap());
        s.flush();
        s.data().unwrap().to_vec()
    }

    #[test]
    fn fr_mon_082_084_three_characters_move_and_the_still_picture_shows_load() {
        let ink = [1.0, 1.0, 1.0, 1.0];
        let mut firsts = Vec::new();
        for c in ["tumble", "hopper", "orbit"] {
            let n = count(c);
            assert!((8..=12).contains(&n), "한 캐릭터는 8–12프레임 (§8.4)");
            let all: Vec<_> = (0..n).map(|i| pixels(|cr| frame(cr, c, i as f64 / n as f64, ink))).collect();
            assert!(all.iter().all(|f| f.iter().any(|b| *b != 0)), "{c}: 빈 프레임");
            assert!(all.windows(2).all(|w| w[0] != w[1]), "{c}: 이어진 두 프레임이 같다");
            let ink_of = |load| pixels(|cr| still(cr, c, load, ink)).iter().map(|b| u64::from(*b)).sum::<u64>();
            assert!(ink_of(0.0) < ink_of(0.5) && ink_of(0.5) < ink_of(1.0), "{c}: 막대가 부하를 따르지 않는다");
            firsts.push(all[0].clone());
        }
        assert!(firsts[0] != firsts[1] && firsts[1] != firsts[2] && firsts[0] != firsts[2]);
    }
}
