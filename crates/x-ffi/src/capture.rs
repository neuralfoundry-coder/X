//! 캡처 화면이 쓰는 경계 (specs/08, ADR-004).
//!
//! - 선택 오버레이: 포인터가 움직일 때마다 뷰 모델을 코어 이벤트 루프로 돌리면 늦으므로,
//!   선택 모델(`x-viewmodel`의 순수 상태 기계)을 셸 프로세스 스레드에서 바로 부른다. 판정은 모두 Rust에 있다.
//! - 이미지: JSON에 싣지 않고 주소로 넘긴다.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use x_viewmodel::capture_select::{Mode, Mods, Selection};
use x_viewmodel::frames;

/// 빌린 이미지. `frame_release`를 부를 때까지 `ptr`에서 `len`바이트가 유효하다.
#[derive(uniffi::Record)]
pub struct FrameLease {
    pub ptr: u64,
    pub len: u64,
    pub w: u32,
    pub h: u32,
}

/// RGBA8(알파를 곱하지 않은 값) 이미지를 빌린다. 받았으면 꼭 `frame_release`를 부른다.
#[uniffi::export]
pub fn frame_acquire(id: u64) -> Option<FrameLease> {
    // 레지스트리가 `Arc`를 쥐고 있어 돌려준 뒤에도 주소가 유효하다.
    let f = frames::acquire(id)?;
    Some(FrameLease { ptr: f.rgba.as_ptr() as usize as u64, len: f.rgba.len() as u64, w: f.w, h: f.h })
}

#[uniffi::export]
pub fn frame_release(id: u64) {
    frames::release(id);
}

/// 선택 오버레이 하나의 상태. 입력을 넣으면 그릴 상태(JSON)를 돌려준다.
#[derive(uniffi::Object)]
pub struct CaptureSelection(Mutex<Selection>);

impl CaptureSelection {
    fn step(&self, f: impl FnOnce(&mut Selection)) -> String {
        catch_unwind(AssertUnwindSafe(|| {
            let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut s);
            serde_json::to_string(&s.state()).unwrap_or_default()
        }))
        .unwrap_or_default()
    }
}

/// `init`은 `capture.overlay` 뷰 모델의 `init` 문자열 그대로다. 읽을 수 없으면 `None`.
#[uniffi::export]
pub fn capture_selection(init: String) -> Option<Arc<CaptureSelection>> {
    let init = serde_json::from_str(&init).ok()?;
    catch_unwind(AssertUnwindSafe(|| Arc::new(CaptureSelection(Mutex::new(Selection::new(init)))))).ok()
}

fn mods(shift: bool, alt: bool, command: bool) -> Mods {
    Mods { shift, alt, command }
}

#[uniffi::export]
impl CaptureSelection {
    pub fn state(&self) -> String {
        self.step(|_| {})
    }
    pub fn pointer_move(&self, x: f64, y: f64, shift: bool, alt: bool) -> String {
        self.step(|s| s.pointer_move(x, y, mods(shift, alt, false)))
    }
    pub fn pointer_down(&self, x: f64, y: f64, button: u32, clicks: u32, shift: bool, alt: bool) -> String {
        self.step(|s| s.pointer_down(x, y, button, clicks, mods(shift, alt, false)))
    }
    pub fn pointer_up(&self, x: f64, y: f64, shift: bool, alt: bool) -> String {
        self.step(|s| s.pointer_up(x, y, mods(shift, alt, false)))
    }
    pub fn key(&self, name: String, shift: bool, alt: bool, command: bool) -> String {
        self.step(|s| s.key(&name, mods(shift, alt, command)))
    }
    pub fn action(&self, id: String) -> String {
        self.step(|s| s.action(&id))
    }
    pub fn set_ratio(&self, index: u32) -> String {
        self.step(|s| s.set_ratio(index as usize))
    }
    /// 같은 단축키 묶음의 다른 커맨드가 모드를 바꿨다 (`area` | `window` | `color` | `ruler`).
    pub fn set_mode(&self, init: String) -> String {
        #[derive(serde::Deserialize)]
        struct M {
            mode: Mode,
        }
        self.step(|s| {
            if let Ok(m) = serde_json::from_str::<M>(&init) {
                s.set_mode(m.mode);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_borrowed_by_address_until_released() {
        let h = frames::publish(2, 1, vec![7; 8]);
        let id = h.get().id;
        let l = frame_acquire(id).unwrap();
        assert_eq!((l.len, l.w, l.h), (8, 2, 1));
        assert_eq!(l.ptr, frames::get(id).unwrap().rgba.as_ptr() as usize as u64);
        drop(h);
        assert!(frames::get(id).is_some());
        frame_release(id);
        assert!(frame_acquire(id).is_none());
    }

    #[test]
    fn selection_speaks_json() {
        assert!(capture_selection("{}x".into()).is_none());
        let init = serde_json::json!({
            "mode": "area", "can_switch": true,
            "displays": [{"id": "main", "frame": {"x": 0.0, "y": 0.0, "w": 100.0, "h": 100.0}, "scale": 2.0, "image": null}],
            "windows": [], "elements": [], "snap": false, "adjust": false, "magnifier": false,
            "color_format": "hex", "ratios": [{"kind": "free"}], "pointer": [0.0, 0.0]
        });
        let s = capture_selection(init.to_string()).unwrap();
        s.pointer_down(10.0, 10.0, 0, 1, false, false);
        s.pointer_move(40.0, 30.0, false, false);
        let out: serde_json::Value = serde_json::from_str(&s.pointer_up(40.0, 30.0, false, false)).unwrap();
        assert_eq!(out["outcome"]["outcome"], "area");
        assert_eq!(out["outcome"]["rect"]["w"], 30.0);
    }
}
