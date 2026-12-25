//! 창 모듈의 벤치 (specs/02 §10): `cargo bench -p x-mod-window --bench budget`

use std::collections::HashMap;
use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use x_mod_window::config::WindowConfig;
use x_mod_window::geom::{Gaps, GridSpan, Position, snap_rect};
use x_mod_window::zones::build_zone_table;
use x_pal::{Display, DisplayId, Rect};

/// 스냅 사각형 계산: p99 20 µs
fn snap(c: &mut Criterion) {
    let work = Rect::new(0, 25, 3440, 1415);
    let gaps = Gaps { inner: 8, outer: 8 };
    let now = Rect::new(100, 100, 900, 700);
    let mut g = c.benchmark_group("snap_rect");
    for (name, pos) in [
        ("half", Position::Grid(GridSpan::new(2, 1, 0, 0, 1, 1))),
        ("twelfths", Position::Grid(GridSpan::new(12, 12, 3, 4, 6, 5))),
        ("center", Position::CenterKeepSize),
    ] {
        g.bench_function(name, |b| b.iter(|| black_box(snap_rect(black_box(work), gaps, pos, now))));
    }
    g.finish();
}

/// 영역 표 재계산(디스플레이 4대, 구역 세트 포함): p95 2 ms
fn zones(c: &mut Criterion) {
    let set = "[[zone_set]]\nname = \"wide\"\ncolumns = 12\nrows = 2\nzones = [[0,0,3,2],[3,0,3,1],[3,1,3,1],[6,0,3,2],[9,0,3,1],[9,1,3,1]]\n";
    let cfg = WindowConfig::from_toml(&toml::Value::Table(set.parse().expect("설정 예시")));
    assert!(cfg.zone_set("wide").is_some());
    let displays: Vec<Display> = (0..4)
        .map(|i| {
            let frame = Rect::new(i * 2560, 0, 2560, 1440);
            Display {
                id: DisplayId(format!("d{i}")),
                frame,
                work_area: Rect::new(frame.x, 25, 2560, 1415),
                scale: 2.0,
                primary: i == 0,
                builtin: i == 0,
            }
        })
        .collect();
    let active: HashMap<_, _> = displays.iter().map(|d| (d.id.clone(), "wide".to_string())).collect();
    assert!(build_zone_table(1, &displays, &cfg, &active).zones.len() > 24);
    c.bench_function("zone_table_4_displays", |b| {
        b.iter(|| black_box(build_zone_table(1, black_box(&displays), &cfg, &active)))
    });
}

criterion_group!(benches, snap, zones);
criterion_main!(benches);
