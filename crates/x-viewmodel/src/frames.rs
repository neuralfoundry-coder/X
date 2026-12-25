//! 큰 이미지를 복사하지 않고 셸에 넘기는 통로 (ADR-004: 대용량 버퍼는 직렬화하지 않는다).
//!
//! 코어는 [`publish`]로 등록하고 뷰 모델에는 [`FrameRef`]만 넣는다. 셸은 `x-ffi`의 `frame_acquire`로
//! 주소를 얻어 그리고, 다 쓰면 `frame_release`를 부른다. 코어 손잡이와 셸 참조가 모두 없어지면 버려진다.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use serde::{Deserialize, Serialize};

/// RGBA8, 알파를 곱하지 않은 값.
#[derive(Debug)]
pub struct FrameData {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

impl FrameData {
    pub fn pixel(&self, x: i64, y: i64) -> Option<[u8; 4]> {
        if x < 0 || y < 0 || x >= self.w.into() || y >= self.h.into() {
            return None;
        }
        let i = (y as usize * self.w as usize + x as usize) * 4;
        self.rgba.get(i..i + 4).map(|p| [p[0], p[1], p[2], p[3]])
    }
}

/// 뷰 모델에 넣는 이미지 참조.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRef {
    pub id: u64,
    pub w: u32,
    pub h: u32,
}

struct Entry {
    data: Arc<FrameData>,
    core: bool,
    shell: u32,
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static FRAMES: LazyLock<Mutex<HashMap<u64, Entry>>> = LazyLock::new(Mutex::default);

fn frames() -> std::sync::MutexGuard<'static, HashMap<u64, Entry>> {
    FRAMES.lock().unwrap_or_else(|e| e.into_inner())
}

/// 코어 쪽 손잡이. 버리면 셸이 쥐고 있지 않은 한 이미지도 버려진다.
#[derive(Debug)]
pub struct FrameHandle(FrameRef);

impl FrameHandle {
    pub fn get(&self) -> FrameRef {
        self.0
    }
}

impl Drop for FrameHandle {
    fn drop(&mut self) {
        let mut f = frames();
        if let Some(e) = f.get_mut(&self.0.id) {
            e.core = false;
            if e.shell == 0 {
                f.remove(&self.0.id);
            }
        }
    }
}

pub fn publish(w: u32, h: u32, rgba: Vec<u8>) -> FrameHandle {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    frames().insert(id, Entry { data: Arc::new(FrameData { w, h, rgba }), core: true, shell: 0 });
    FrameHandle(FrameRef { id, w, h })
}

/// 코어 안에서 읽는다 (선택 모델의 돋보기 등).
pub fn get(id: u64) -> Option<Arc<FrameData>> {
    frames().get(&id).map(|e| e.data.clone())
}

/// 셸이 참조를 하나 얻는다. [`release`]를 부를 때까지 주소가 유효하다.
pub fn acquire(id: u64) -> Option<Arc<FrameData>> {
    let mut f = frames();
    let e = f.get_mut(&id)?;
    e.shell += 1;
    Some(e.data.clone())
}

pub fn release(id: u64) {
    let mut f = frames();
    if let Some(e) = f.get_mut(&id) {
        e.shell = e.shell.saturating_sub(1);
        if e.shell == 0 && !e.core {
            f.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_lives_until_both_sides_let_go() {
        let h = publish(1, 1, vec![1, 2, 3, 4]);
        let id = h.get().id;
        assert_eq!(acquire(id).unwrap().pixel(0, 0), Some([1, 2, 3, 4]));
        drop(h);
        assert!(get(id).is_some(), "셸이 쓰는 동안 남는다");
        release(id);
        assert!(get(id).is_none());
        let h = publish(1, 1, vec![0; 4]);
        let id = h.get().id;
        drop(h);
        assert!(acquire(id).is_none());
    }
}
