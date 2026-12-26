//! 훅 콜백의 벤치: `cargo bench -p x-pal --bench budget`
//!
//! 예산: 콜백 전체 p99 200 µs, 단축키 판정 p99 50 µs, 포인터 이동 통과 p99 5 µs (12 §2, specs/07 §10).

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use x_pal::DeviceClass;
use x_pal::input::{
    Chord, EmergencyCombo, HookCore, HookShared, HookTable, Key, Mods, RawEvent, ScrollParams, hook_queue,
};
use x_pal::input_transform::{InputTable, Resolved};

/// 단축키 256개와 스크롤 변환을 켠 표.
fn table() -> HookTable {
    let mut t = HookTable::default();
    for m in 0..16u8 {
        for k in 0..16u16 {
            if let Some(key) = Key::from_u16(k) {
                t.hotkeys.insert(Chord { mods: Mods(m), key }, u32::from(m) * 16 + u32::from(k));
            }
        }
    }
    let scroll = ScrollParams { invert_v: true, speed: 1.5, ..ScrollParams::IDENTITY };
    let r = Resolved { scroll, ..Default::default() };
    t.input = Some(InputTable::by_class(r, Resolved::default(), Resolved::default()));
    t
}

fn hook(c: &mut Criterion) {
    let hit = *table().hotkeys.keys().max().expect("단축키가 있다");
    let events = [
        ("hotkey", RawEvent::KeyDown { key: hit.key, mods: hit.mods, repeat: false }),
        ("other_key", RawEvent::KeyDown { key: Key::F5, mods: Mods::NONE, repeat: false }),
        ("scroll", RawEvent::Scroll { dx: 0.0, dy: 3.0, continuous: false, device: DeviceClass::Mouse }),
        ("pointer_move", RawEvent::MouseMove),
    ];
    let mut g = c.benchmark_group("hook");
    for (name, ev) in events {
        let shared = HookShared::new(table());
        let (p, mut rx) = hook_queue();
        let mut core = HookCore::new(shared.clone(), p, EmergencyCombo::BothShiftEsc);
        let mut now = 1;
        g.bench_function(name, |b| {
            b.iter(|| {
                now += 1000;
                black_box(core.on_event(black_box(&ev), false, now));
                while rx.pop().is_ok() {}
                shared.mark_drained(now);
            })
        });
    }
    g.finish();
}

criterion_group!(benches, hook);
criterion_main!(benches);
