//! macOS 26: 구분선 항목의 폭을 늘려 왼쪽 항목을 화면 밖으로 미는 방식 (specs/03 §8.4). 공개 `NSStatusItem`만 쓴다.
//!
//! 상태 항목은 오른쪽 끝에 붙어 왼쪽으로 쌓이므로, X의 항목이 아주 넓어지면 그 왼쪽 항목은 자리를 잃는다.
//! 프로세스가 끝나면 OS가 X의 항목을 없애므로 밀려난 항목은 저절로 돌아온다(`volatile`).
//!
//! macOS 27은 메뉴바 전체를 창 하나로 그려 이 방식이 통하는지 알 수 없으므로 26에서만 고른다.
//! 26 기기에서 실행해 보지 못했다. 그래서 호환 표에도 넣지 않았고, 사용자가 검증되지 않은 OS에서의 사용을
//! 허용해야 돈다.

use std::cell::RefCell;
use std::sync::Arc;

use objc2::rc::{Retained, autoreleasepool};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSScreen, NSStatusBar, NSStatusItem, NSTextAlignment};
use objc2_foundation::{NSObject, NSString};
use parking_lot::Mutex;
use x_pal::menubar::*;
use x_pal::{PalError, PalResult};

use crate::context::on_main_wait;

pub const ID: &str = "macos-divider";
/// 펼친 구분선의 폭 (pt).
const OPEN: f64 = 14.0;

pub type Emit = Arc<dyn Fn(BarEvent) + Send + Sync>;
/// 구분선 클릭을 받을 곳.
static EMIT: Mutex<Option<Emit>> = Mutex::new(None);

/// 이 OS에서 고를 방식인가.
pub fn supported(os: [u32; 3]) -> bool {
    os[0] == 26
}

// ───────────── 계산 ─────────────

/// 구분선의 왼쪽 끝 x. 없으면 `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Marks {
    pub divider: Option<f64>,
    pub always: Option<f64>,
}

impl Marks {
    /// 항목이 놓인 구역. 항상 숨김 구분선은 숨김 구분선의 왼쪽에 있을 때만 뜻이 있다.
    pub fn zone(&self, item: &x_pal::Rect) -> Zone {
        let mid = f64::from(item.x) + f64::from(item.w) / 2.0;
        match (self.divider, self.always) {
            (Some(d), Some(a)) if a < d && mid < a => Zone::AlwaysHidden,
            (Some(d), _) if mid < d => Zone::Hidden,
            _ => Zone::Shown,
        }
    }
}

/// 어느 구분선을 넓힐 것인가 (숨김, 항상 숨김). 구분선 방식은 구역 전체만 숨기므로, 보여야 하는 항목이
/// 하나라도 있는 구역은 펼친다. 잠긴 항목이 왼쪽에 있어도 밀어내지 않는다.
pub fn widen(items: &[BarItem], marks: &Marks, hide: &[ItemKey]) -> (bool, bool) {
    // 구역이 비었으면 `None`, 아니면 모두 숨겨야 하는가.
    let all = |z: Zone| {
        items
            .iter()
            .filter(|i| marks.zone(&i.frame) == z)
            .map(|i| !i.locked && hide.contains(&i.key))
            .reduce(|a, b| a && b)
    };
    let (hidden, always) = (all(Zone::Hidden), all(Zone::AlwaysHidden));
    // 숨김 구분선을 넓히면 항상 숨김 구역도 함께 밀린다.
    let divider = hidden == Some(true) && always != Some(false);
    (divider, always == Some(true) && !divider)
}

/// 왼쪽 항목이 어느 화면에서도 보이지 않을 폭.
fn wide(widest_screen: f64) -> f64 {
    (widest_screen * 2.0).clamp(500.0, 10_000.0)
}

// ───────────── 상태 항목 (메인 스레드) ─────────────

define_class!(
    // SAFETY: NSObject를 상속하고 상태가 없다.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "XMenuBarDividerTarget"]
    struct Target;

    impl Target {
        #[unsafe(method(clicked:))]
        fn clicked(&self, _sender: &NSObject) {
            let f = NSEvent::modifierFlags_class();
            let mods = ClickMods {
                alt: f.contains(NSEventModifierFlags::Option),
                shift: f.contains(NSEventModifierFlags::Shift),
            };
            let emit = EMIT.lock().clone();
            if let Some(emit) = emit {
                emit(BarEvent::DividerClicked(mods));
            }
        }
    }
);

#[derive(Default)]
struct Bar {
    divider: Option<Retained<NSStatusItem>>,
    always: Option<Retained<NSStatusItem>>,
    target: Option<Retained<Target>>,
}

thread_local! {
    /// 메인 스레드에서만 쓴다.
    static BAR: RefCell<Bar> = RefCell::default();
}

fn make(mtm: MainThreadMarker, target: &Target, name: &str, glyph: &str) -> Retained<NSStatusItem> {
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(OPEN);
    // 사용자가 ⌘으로 끌어 놓은 자리를 OS가 기억한다.
    item.setAutosaveName(Some(&NSString::from_str(name)));
    if let Some(b) = item.button(mtm) {
        b.setTitle(&NSString::from_str(glyph));
        // 넓어져도 글자는 화면에 남는 오른쪽 끝에 보인다.
        b.setAlignment(NSTextAlignment::Right);
        // SAFETY: Target은 clicked:를 구현하고 BAR가 프로세스 수명 동안 붙든다.
        unsafe {
            b.setTarget(Some(target));
            b.setAction(Some(sel!(clicked:)));
        }
        b.sendActionOn(NSEventMask::LeftMouseUp);
    }
    item
}

/// 구분선을 있어야 하는 만큼만 둔다.
fn ensure(divider: bool, always: bool) -> PalResult<()> {
    on_main_wait(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        autoreleasepool(|_| {
            BAR.with_borrow_mut(|b| {
                let target = b
                    .target
                    .get_or_insert_with(|| {
                        let t = Target::alloc(mtm).set_ivars(());
                        // SAFETY: NSObject의 지정 초기화.
                        unsafe { msg_send![super(t), init] }
                    })
                    .clone();
                let set = |slot: &mut Option<Retained<NSStatusItem>>, want: bool, name, glyph| {
                    if !want {
                        if let Some(i) = slot.take() {
                            NSStatusBar::systemStatusBar().removeStatusItem(&i);
                        }
                    } else if slot.is_none() {
                        *slot = Some(make(mtm, &target, name, glyph));
                    }
                };
                // 새 항목은 왼쪽 끝에 생기므로 숨김 구분선을 먼저 만든다.
                set(&mut b.divider, divider, "x.menubar.divider", "‹");
                set(&mut b.always, always, "x.menubar.always-divider", "«");
            })
        })
    })
    .ok_or(PalError::Timeout)
}

/// 구분선의 자리.
pub fn marks() -> PalResult<Marks> {
    on_main_wait(|| {
        let Some(mtm) = MainThreadMarker::new() else { return Marks::default() };
        autoreleasepool(|_| {
            BAR.with_borrow(|b| {
                let x = |i: &Option<Retained<NSStatusItem>>| {
                    i.as_ref().and_then(|i| i.button(mtm)?.window()).map(|w| w.frame().origin.x)
                };
                Marks { divider: x(&b.divider), always: x(&b.always) }
            })
        })
    })
    .ok_or(PalError::Timeout)
}

fn set_wide(divider: bool, always: bool) -> PalResult<()> {
    on_main_wait(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        autoreleasepool(|_| {
            let screens = NSScreen::screens(mtm);
            let full = wide(screens.iter().map(|s| s.frame().size.width).fold(0.0, f64::max));
            BAR.with_borrow(|b| {
                for (item, on) in [(&b.divider, divider), (&b.always, always)] {
                    if let Some(i) = item {
                        i.setLength(if on { full } else { OPEN });
                    }
                }
            })
        })
    })
    .ok_or(PalError::Timeout)
}

/// 메뉴바가 새 폭으로 다시 놓일 때까지. 알려 주는 알림이 없다.
fn settle() {
    std::thread::sleep(std::time::Duration::from_millis(150));
}

pub fn listen(emit: Emit) {
    *EMIT.lock() = Some(emit);
}

/// `items`는 지금 항목을 읽는 함수다. 구분선을 만든 뒤의 자리로 판단한다.
pub fn apply(plan: &BarPlan, items: impl Fn() -> PalResult<Vec<BarItem>>) -> PalResult<()> {
    ensure(plan.divider, plan.always_divider)?;
    settle();
    let (divider, always) = widen(&items()?, &marks()?, &plan.hide);
    set_wide(divider, always)?;
    settle();
    Ok(())
}

/// X의 항목을 없애면 밀려난 항목이 모두 돌아온다. 다른 앱의 순서는 바꾼 적이 없다.
pub fn restore() -> PalResult<()> {
    ensure(false, false)?;
    settle();
    Ok(())
}

#[cfg(test)]
mod tests {
    use x_pal::Rect;

    use super::*;

    fn item(n: i32, x: i32, locked: bool) -> BarItem {
        BarItem {
            key: ItemKey::new(format!("app{n}"), "0"),
            app_name: String::new(),
            title: None,
            frame: Rect::new(x, 0, 30, 24),
            zone: Zone::Shown,
            visible: true,
            locked,
            stable: true,
        }
    }

    fn keys(items: &[&BarItem]) -> Vec<ItemKey> {
        items.iter().map(|i| i.key.clone()).collect()
    }

    #[test]
    fn only_macos_26_uses_the_divider() {
        assert!(supported([26, 0, 0]) && supported([26, 6, 1]));
        assert!(!supported([27, 0, 0]) && !supported([27, 2, 1]));
    }

    #[test]
    fn fr_mnb_021_022_zones_follow_the_dividers() {
        let m = Marks { divider: Some(500.0), always: Some(300.0) };
        let z = |x| m.zone(&Rect::new(x, 0, 30, 24));
        assert_eq!([z(200), z(400), z(520)], [Zone::AlwaysHidden, Zone::Hidden, Zone::Shown]);
        // 넓힌 구분선은 왼쪽 끝이 화면 밖으로 나가고, 밀려난 항목은 그보다 왼쪽에 있다.
        let m = Marks { divider: Some(-3000.0), always: Some(-3200.0) };
        assert_eq!(m.zone(&Rect::new(-3100, 0, 30, 24)), Zone::Hidden);
        assert_eq!(m.zone(&Rect::new(520, 0, 30, 24)), Zone::Shown);
        // 사용자가 항상 숨김 구분선을 오른쪽으로 끌어 놓았으면 무시한다.
        let m = Marks { divider: Some(500.0), always: Some(700.0) };
        assert_eq!(m.zone(&Rect::new(600, 0, 30, 24)), Zone::Shown);
        assert_eq!(m.zone(&Rect::new(100, 0, 30, 24)), Zone::Hidden);
        assert_eq!(Marks::default().zone(&Rect::new(1, 0, 30, 24)), Zone::Shown, "구분선이 없으면 모두 표시");
    }

    #[test]
    fn fr_mnb_020_030_036_which_divider_widens() {
        let (a, h, s) = (item(0, 200, false), item(1, 400, false), item(2, 600, false));
        let items = [a.clone(), h.clone(), s.clone()];
        let m = Marks { divider: Some(500.0), always: Some(300.0) };
        assert_eq!(widen(&items, &m, &keys(&[&a, &h])), (true, false), "둘 다 숨김");
        assert_eq!(widen(&items, &m, &keys(&[&a])), (false, true), "숨김만 드러냄");
        assert_eq!(widen(&items, &m, &[]), (false, false), "모두 드러냄");
        assert_eq!(widen(&items, &m, &keys(&[&h])), (false, false), "항상 숨김만 드러낼 방법은 없다");
        // 하나를 잠시 보여야 하면 그 구역을 펼친다.
        let h2 = item(3, 430, false);
        assert_eq!(widen(&[h.clone(), h2, s.clone()], &m, &keys(&[&h])), (false, false));
        // 잠긴 항목은 밀어내지 않는다. 빈 구역은 넓히지 않는다.
        assert_eq!(widen(&[h.clone(), item(4, 350, true)], &m, &keys(&[&h])), (false, false));
        assert_eq!(widen(&[s], &m, &[]), (false, false));
        assert_eq!(widen(std::slice::from_ref(&a), &m, &keys(&[&a])), (false, true));
    }

    #[test]
    fn wide_enough_for_every_screen() {
        assert_eq!([wide(0.0), wide(1728.0), wide(7680.0)], [500.0, 3456.0, 10_000.0]);
    }
}
