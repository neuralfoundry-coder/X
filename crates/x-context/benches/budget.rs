//! 규칙 엔진의 벤치 (specs/09 §10): `cargo bench -p x-context --bench budget`

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use x_context::eval::TestState;
use x_context::rules::parse_rules;
use x_context::value::Value;
use x_pal::OsKind;

/// 규칙 200개. 식의 모양을 돌려 가며 쓴다.
fn file() -> toml::Table {
    let exprs = [
        "env.display.external >= 1 and env.power.source == 'ac'",
        "env.time.weekday in ['mon','tue','wed','thu','fri'] and env.time.clock in 09:00..18:00",
        "env.app.running contains 'us.zoom.xos' or (env.app.frontmost == 'com.example.a' and env.window.fullscreen)",
        "env.wifi.ssid ?? '' not in ['', 'home-5g', 'office']",
        "env.audio.output matches '*AirPods*' and not env.session.locked",
    ];
    let mut s = String::new();
    for i in 0..200 {
        s += &format!(
            "[[rule]]\nid = \"r{i}\"\nname = \"규칙 {i}\"\nkind = \"state\"\nwhile = \"{}\"\ndo = [{{ run = \"power.awake.start\" }}]\n",
            exprs[i % exprs.len()]
        );
    }
    s.parse().expect("규칙 예시")
}

fn value(id: &str) -> Option<Value> {
    Some(match id {
        "env.display.external" => Value::Int(1),
        "env.power.source" => Value::str("ac"),
        "env.time.weekday" => Value::str("mon"),
        "env.app.running" => Value::set((0..60).map(|i| format!("com.example.app{i}"))),
        "env.app.frontmost" => Value::str("com.example.a"),
        "env.window.fullscreen" | "env.session.locked" => Value::Bool(false),
        "env.audio.output" => Value::str("Example AirPods Pro"),
        _ => return None,
    })
}

/// 모든 규칙의 평가(p95 5 ms)와 다시 읽기·컴파일(p95 30 ms)
fn rules(c: &mut Criterion) {
    let file = file();
    let set = parse_rules(&file, OsKind::Macos);
    assert_eq!(set.rules.iter().filter(|r| r.issues.is_empty() && r.hold.is_some()).count(), 200);
    let snap = |id: &str| value(id);
    c.bench_function("evaluate_200_rules", |b| {
        b.iter(|| {
            for r in &set.rules {
                let hold = r.hold.as_ref().expect("상태 규칙");
                black_box(hold.expr.eval(&snap, &|id| r.margin(id), &mut TestState::default()));
            }
        })
    });
    c.bench_function("compile_200_rules", |b| b.iter(|| black_box(parse_rules(black_box(&file), OsKind::Macos))));
}

criterion_group!(benches, rules);
criterion_main!(benches);
