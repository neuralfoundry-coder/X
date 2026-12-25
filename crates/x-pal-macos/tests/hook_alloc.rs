//! 훅 판정이 할당하지 않고 예산 안에 끝나는지 (FR-INP-060). 할당을 세려면 `GlobalAlloc`이 필요해
//! `unsafe`가 허용된 이 크레이트에 둔다. 이벤트를 만들거나 보내지 않으므로 권한과 상관없다.

#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::Ordering;
use std::time::Instant;

use x_pal::DeviceClass;
use x_pal::input::*;

struct Counting;

thread_local! {
    static COUNT: Cell<Option<u64>> = const { Cell::new(None) };
}

fn note() {
    let _ = COUNT.try_with(|c| c.set(c.get().map(|n| n + 1)));
}

// SAFETY: 모든 일을 System에 그대로 넘긴다. 세는 일은 할당하지 않는 스레드 지역 값만 만진다.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        note();
        // SAFETY: 호출자의 약속을 그대로 넘긴다.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        note();
        // SAFETY: 위와 같다.
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        note();
        // SAFETY: 위와 같다.
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

fn table() -> HookTable {
    let mut r = Resolved {
        scroll: ScrollParams { invert_v: true, invert_h: false, speed: 1.5, smooth: true },
        modifiers: [ScrollModifier::Horizontal, ScrollModifier::Zoom, ScrollModifier::Fast(3.0), ScrollModifier::None],
        gesture: Some(GestureRule { button: 5, threshold: 40.0, dirs: [Some(1), Some(2), Some(3), Some(4)] }),
        ..Default::default()
    };
    r.buttons[2] = ButtonAction::Act(0);
    r.buttons[3] = ButtonAction::Remap(2);
    r.buttons[4] = ButtonAction::Block;
    let chord = Chord { mods: Mods::CMD, key: Key::K };
    HookTable {
        hotkeys: [(chord, 1)].into(),
        mouse_hotkeys: [(MouseChord { mods: Mods::CMD, button: 6 }, 2)].into(),
        input: Some(InputTable::by_class(r, r, r)),
        ..Default::default()
    }
}

/// 모든 변환을 켠 이벤트 20만 개, 도중에 표 교체와 비상 해제까지 할당 0회. 이 모듈의 몫은 p99 100 µs다.
#[test]
fn fr_inp_060_hook_never_allocates_and_meets_budget() {
    let shared = HookShared::new(table());
    // 녹화 중 관찰도 같은 경로를 지난다 (FR-CAP-060).
    shared.observe.store(true, Ordering::Relaxed);
    let (tx, mut rx) = hook_queue();
    let drain = std::thread::spawn({
        let shared = shared.clone();
        move || {
            let mut retired = Vec::new();
            let mut n = 0u64;
            while !shared.bypass.load(Ordering::Acquire) {
                while rx.pop().is_ok() {
                    n += 1;
                }
                shared.mark_drained(monotonic_us());
                // 실제 서비스처럼 옛 표는 이쪽에서 버린다.
                retired.push(shared.table.swap(std::sync::Arc::new(table())));
                retired.retain(|t| std::sync::Arc::strong_count(t) > 1);
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
            n
        }
    });
    let mut core = HookCore::new(shared.clone(), tx, EmergencyCombo::BothShiftEsc).with_waker(drain.thread().clone());
    core.prepare();
    let wheel = |continuous| RawEvent::Scroll { dx: 0.0, dy: 1.0, continuous, device: DeviceClass::Mouse };
    let button = |button, down| RawEvent::MouseButton { button, down };
    let key = |down| {
        let (key, mods) = (Key::K, Mods::CMD);
        if down { RawEvent::KeyDown { key, mods, repeat: false } } else { RawEvent::KeyUp { key, mods } }
    };
    let script = [
        (wheel(false), Mods::NONE),
        (wheel(true), Mods::SHIFT),
        (wheel(false), Mods::CTRL),
        (wheel(false), Mods::ALT),
        (button(2, true), Mods::NONE),
        (button(2, false), Mods::NONE),
        (button(3, true), Mods::NONE),
        (RawEvent::ExtraButtonDrag { button: 3 }, Mods::NONE),
        (button(3, false), Mods::NONE),
        (button(4, true), Mods::NONE),
        (button(4, false), Mods::NONE),
        (button(5, true), Mods::NONE),
        (RawEvent::ExtraButtonDrag { button: 5 }, Mods::NONE),
        (button(5, false), Mods::NONE),
        (button(6, true), Mods::CMD),
        (button(6, false), Mods::CMD),
        (key(true), Mods::CMD),
        (key(false), Mods::CMD),
        (RawEvent::MouseMove, Mods::NONE),
    ];
    const N: usize = 200_000;
    let mut took = vec![0u32; N];
    let mut changed = 0u32;
    COUNT.set(Some(0));
    for (i, t) in took.iter_mut().enumerate() {
        let (ev, mods) = script[i % script.len()];
        let meta = EventMeta { mods, x: (i % 97) as f32, y: 0.0, ..Default::default() };
        let start = Instant::now();
        let d = core.on_event_with(&ev, &meta, monotonic_us());
        *t = start.elapsed().as_nanos() as u32;
        changed += (d != Decision::Pass) as u32;
    }
    for (key, down) in [(Key::LeftShift, true), (Key::RightShift, true)] {
        core.on_event(&RawEvent::Modifier { key, down, mods: Mods::SHIFT }, false, 1);
    }
    core.on_event(&RawEvent::KeyDown { key: Key::Escape, mods: Mods::SHIFT, repeat: false }, false, 2);
    let allocs = COUNT.replace(None).unwrap();
    assert_eq!(allocs, 0, "훅 경로에서 할당했다");
    assert!(shared.bypass.load(Ordering::Acquire));
    assert!(changed as usize > N / 4, "변환이 실제로 일어나야 한다: {changed}");
    assert!(drain.join().unwrap() > 0);
    took.sort_unstable();
    let p99 = took[N * 99 / 100];
    println!("p50 {} ns, p99 {p99} ns, max {} ns", took[N / 2], took[N - 1]);
    assert!(p99 < 100_000, "p99 {p99} ns");
}
