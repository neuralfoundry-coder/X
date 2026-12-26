//! 좌표와 사각형. 모든 좌표는 논리 픽셀, 전역 좌표계, 왼쪽 위 원점이다.
//! (macOS의 왼쪽 아래 원점 변환은 PAL 구현이 한다.)

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub const fn right(&self) -> i32 {
        self.x + self.w
    }
    pub const fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn center(&self) -> Point {
        Point { x: self.x + self.w / 2, y: self.y + self.h / 2 }
    }
    pub fn contains_point(&self, p: Point) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }
    pub fn contains(&self, r: &Rect) -> bool {
        r.x >= self.x && r.y >= self.y && r.right() <= self.right() && r.bottom() <= self.bottom()
    }
    pub fn intersection_area(&self, o: &Rect) -> i64 {
        let w = (self.right().min(o.right()) - self.x.max(o.x)).max(0) as i64;
        let h = (self.bottom().min(o.bottom()) - self.y.max(o.y)).max(0) as i64;
        w * h
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.intersection_area(o) > 0
    }
    /// 모든 변이 `tol` 안에서 같은가.
    pub fn approx_eq(&self, o: &Rect, tol: i32) -> bool {
        (self.x - o.x).abs() <= tol
            && (self.y - o.y).abs() <= tol
            && (self.w - o.w).abs() <= tol
            && (self.h - o.h).abs() <= tol
    }
    pub fn is_landscape(&self) -> bool {
        self.w >= self.h
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DisplayId(pub String);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Display {
    pub id: DisplayId,
    /// 디스플레이 전체.
    pub frame: Rect,
    /// 메뉴바, Dock, 작업 표시줄을 뺀 영역.
    pub work_area: Rect,
    /// 배율 (1.0, 1.5, 2.0 …).
    pub scale: f32,
    pub primary: bool,
    pub builtin: bool,
}

/// PAL 구현이 정하는 불투명 창 식별자.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct WindowId(pub u64);

/// 창 정보. 제목은 로그와 기록에 남기지 않는다 (specs/02 §12).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: WindowId,
    /// 앱 식별자 (번들 ID, 실행 파일 이름, WM_CLASS).
    pub app_id: String,
    pub pid: i32,
    pub frame: Rect,
    /// OS 전체 화면 모드인가.
    pub fullscreen: bool,
    pub movable: bool,
    pub resizable: bool,
    /// 시트, 시스템 대화상자 등 배치하면 안 되는 창.
    pub is_dialog: bool,
    /// 메모리에서만 쓴다. 로그 금지.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub title: Option<String>,
}
