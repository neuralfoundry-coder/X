//! 가짜 창의 추가 상태 (specs/02): 보임 여부, OS 타일링, 쓰기 순서 기록.

use std::collections::HashSet;

use x_pal::*;

use crate::World;

pub struct WindowExtra {
    pub tiling: EdgeTiling,
    /// 최소화했거나 다른 데스크톱에 있는 창.
    pub hidden: HashSet<WindowId>,
    /// 다른 데스크톱에 창이 있는 앱.
    pub elsewhere: HashSet<String>,
    pub orders: Vec<(WindowId, FrameOrder)>,
    pub refresh_hz: f32,
}

impl Default for WindowExtra {
    fn default() -> Self {
        Self {
            tiling: EdgeTiling { enabled: Some(false), settings_url: Some("fake:tiling".into()) },
            hidden: HashSet::new(),
            elsewhere: HashSet::new(),
            orders: Vec::new(),
            refresh_hz: 60.0,
        }
    }
}

/// 활성 창이 가장 위에 있다.
pub fn at(w: &World, p: Point) -> Option<WindowInfo> {
    let hit = |i: &&WindowInfo| i.frame.contains_point(p) && !w.window_extra.hidden.contains(&i.id);
    w.focused.and_then(|id| w.windows.get(&id)).filter(hit).or_else(|| w.windows.values().find(hit)).cloned()
}

impl crate::Fake {
    pub fn window_extra<R>(&self, f: impl FnOnce(&mut WindowExtra) -> R) -> R {
        self.with(|w| f(&mut w.window_extra))
    }

    /// 이미 열려 있던 창을 놓는다. 생성 알림은 오지 않는다.
    pub fn put_window(&self, info: WindowInfo) {
        self.with(|w| w.windows.insert(info.id, info));
    }
}
