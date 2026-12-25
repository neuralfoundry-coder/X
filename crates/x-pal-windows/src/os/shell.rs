//! C# 셸이 부르는 좌표 변환. 뷰 모델의 좌표는 논리 좌표이고 창 API는 물리 픽셀을 받는다.
//! 배율이 섞인 화면에서도 코어와 같은 표를 쓰도록 여기 하나만 둔다.

use x_pal::{Point, Rect};

use super::displays::map;

/// 논리 사각형 → 물리 사각형 `[x, y, w, h]`.
///
/// # Safety
/// `out`은 정수 네 개를 쓸 수 있는 정렬된 메모리를 가리켜야 한다. 널이면 아무 일도 하지 않는다.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn x_win_rect_to_physical(x: i32, y: i32, w: i32, h: i32, out: *mut i32) {
    let r = std::panic::catch_unwind(|| map().rect_to_physical(Rect::new(x, y, w, h)));
    if let (Ok(r), false) = (r, out.is_null()) {
        // SAFETY: 호출자가 보장한다.
        unsafe { out.cast::<[i32; 4]>().write([r.x, r.y, r.w, r.h]) };
    }
}

/// 물리 점 → 논리 점 `[x, y]`.
///
/// # Safety
/// `out`은 정수 두 개를 쓸 수 있는 정렬된 메모리를 가리켜야 한다. 널이면 아무 일도 하지 않는다.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn x_win_point_to_logical(x: i32, y: i32, out: *mut i32) {
    let p = std::panic::catch_unwind(|| map().point_to_logical(Point { x, y }));
    if let (Ok(p), false) = (p, out.is_null()) {
        // SAFETY: 호출자가 보장한다.
        unsafe { out.cast::<[i32; 2]>().write([p.x, p.y]) };
    }
}
