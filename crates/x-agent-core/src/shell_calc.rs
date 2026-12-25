//! 셸이 그릴 때 바로 필요한 순수 계산. 셸에는 위치를 정하는 규칙을 두지 않는다 (07 §3).
//!
//! 상태를 읽거나 바꾸지 않는다. 입력이 잘못되면 `None`이고 셸은 지금 화면을 그대로 둔다.

use serde::Deserialize;
use serde_json::{Value, json};
use x_mod_window::grid_edit;
use x_pal::Rect;

/// 팔레트가 뜰 자리. 좌표의 원점은 주 디스플레이의 왼쪽 위다.
#[derive(Deserialize)]
struct Palette {
    /// 디스플레이마다 전체와 쓸 수 있는 영역.
    displays: Vec<(Rect, Rect)>,
    /// 활성 창이 있는 디스플레이의 번호.
    active: usize,
    pointer: (i32, i32),
    on_pointer_display: bool,
    /// 열린 뒤에는 처음 정한 디스플레이와 윗변을 지킨다.
    #[serde(default)]
    opened: Option<(usize, i32)>,
    width: i32,
    height: i32,
    /// 위에서부터의 비율.
    top: f64,
}

/// 가로 가운데, 위에서 `top` 비율. 짧은 화면에서는 아래로 넘치지 않게 올린다 (FR-LAU-002).
fn palette(p: &Palette) -> Option<Value> {
    let under = |(x, y): (i32, i32)| {
        p.displays.iter().position(|(f, _)| x >= f.x && x < f.right() && y >= f.y && y < f.bottom())
    };
    let i = match p.opened {
        Some((i, _)) if i < p.displays.len() => i,
        _ => under(p.pointer).filter(|_| p.on_pointer_display).unwrap_or(p.active),
    };
    let i = i.min(p.displays.len().checked_sub(1)?);
    let work = p.displays[i].1;
    let first = work.y + (f64::from(work.h) * p.top).round() as i32;
    let top = p.opened.filter(|(d, _)| *d == i).map_or(first, |(_, y)| y);
    let y = top.min(work.bottom() - p.height).max(work.y);
    Some(json!({ "display": i, "top": top, "frame": Rect::new(work.x + (work.w - p.width) / 2, y, p.width, p.height) }))
}

#[derive(Deserialize)]
struct Grid {
    editor: grid_edit::Editor,
    #[serde(flatten)]
    event: grid_edit::Event,
}

pub fn run(op: &str, input: Value) -> Option<Value> {
    match op {
        "palette" => palette(&serde_json::from_value(input).ok()?),
        "grid" => {
            let g: Grid = serde_json::from_value(input).ok()?;
            serde_json::to_value(g.editor.apply(g.event)).ok()
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(extra: Value) -> Value {
        let rect = |x, y, w, h| Rect::new(x, y, w, h);
        let mut v = json!({
            "displays": [
                [rect(0, 0, 1600, 1000), rect(0, 40, 1600, 960)],
                [rect(1600, -200, 2000, 1200), rect(1600, -200, 2000, 1200)],
            ],
            "active": 0, "pointer": [1700, 0], "on_pointer_display": false,
            "width": 700, "height": 400, "top": 0.25,
        });
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    }

    fn frame(v: &Value) -> Rect {
        serde_json::from_value(v["frame"].clone()).unwrap()
    }

    #[test]
    fn fr_lau_002_palette_place() {
        let v = run("palette", input(json!({}))).unwrap();
        assert_eq!(frame(&v), Rect::new(450, 280, 700, 400), "활성 창의 디스플레이, 위에서 1/4");
        let v = run("palette", input(json!({ "on_pointer_display": true }))).unwrap();
        assert_eq!((v["display"].clone(), frame(&v)), (json!(1), Rect::new(2250, 100, 700, 400)));
        // 포인터가 어느 디스플레이에도 없으면 활성 창의 디스플레이다.
        let v = run("palette", input(json!({ "on_pointer_display": true, "pointer": [-9, -9] }))).unwrap();
        assert_eq!(v["display"], json!(0));
    }

    #[test]
    fn fr_lau_002_palette_keeps_its_top_and_stays_on_screen() {
        // 열린 채 포인터가 옮겨 가고 목록이 길어져도 자리를 지킨다.
        let open = json!({ "on_pointer_display": true, "opened": [0, 280], "height": 600 });
        assert_eq!(frame(&run("palette", input(open)).unwrap()), Rect::new(450, 280, 700, 600));
        let tall = json!({ "opened": [0, 280], "height": 900 });
        assert_eq!(frame(&run("palette", input(tall)).unwrap()), Rect::new(450, 100, 700, 900));
        // 디스플레이가 빠졌다.
        let gone = json!({ "opened": [5, 280] });
        assert_eq!(run("palette", input(gone)).unwrap()["display"], json!(0));
        assert!(run("palette", input(json!({ "displays": [] }))).is_none());
        assert!(run("palette", json!({})).is_none() && run("none", json!({})).is_none());
    }

    #[test]
    fn fr_win_061_grid_editor_round_trip() {
        let e = json!({ "columns": 3, "rows": 1, "gap": 0, "gap_outer": 0, "width": 900, "height": 300,
            "handle": 6, "slop": 4, "zones": [[0, 0, 1, 1]], "selected": null });
        let v = run("grid", json!({ "editor": e, "event": "press", "x": 450.0, "y": 100 })).unwrap();
        let v = run("grid", json!({ "editor": v["editor"], "event": "drag", "x": 800, "y": 100 })).unwrap();
        assert_eq!(v["zones"], json!([[0, 0, 300, 300], [300, 0, 600, 300]]));
        assert_eq!(v["editor"]["selected"], json!(1));
    }
}
