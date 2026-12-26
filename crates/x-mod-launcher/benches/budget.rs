//! 성능 예산 벤치 (specs/01 §10): `cargo bench -p x-mod-launcher`

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use x_core::{CommandEntry, CommandSpec, Localizer};
use x_i18n::{Catalog, Lang, LocalizedText};
use x_mod_launcher::calc::{Currency, evaluate};
use x_mod_launcher::clipboard::{ClipFilter, ClipStore};
use x_mod_launcher::config::ClipboardCfg;
use x_mod_launcher::expand::Expander;
use x_mod_launcher::index::{Engine, SearchOpts};
use x_mod_launcher::snippets::{Snippet, Trigger};
use x_mod_launcher::usage::Usage;
use x_pal::input::{Key, Mods};
use x_pal::{AppEntry, ClipContent};

const EN: [&str; 10] = ["window", "snap", "left", "right", "awake", "clipboard", "screen", "capture", "move", "half"];
const KO: [&str; 10] = ["창", "왼쪽", "오른쪽", "깨어 있기", "클립보드", "화면", "캡처", "이동", "절반", "모니터"];
const NAMES: [&str; 8] =
    ["카카오톡", "Google Chrome", "계산기", "Visual Studio Code", "메모", "Safari", "슬랙", "포토샵"];

/// 앱 500개, 커맨드 2,000개
fn engine() -> Engine {
    let mut e = commands_only();
    let apps: Vec<AppEntry> = (0..500)
        .map(|i| AppEntry {
            id: format!("com.bench.app{i}"),
            name: format!("{} {i}", NAMES[i % 8]),
            localized_names: vec![("ko".into(), format!("{} 앱{i}", NAMES[(i + 3) % 8]))],
            path: format!("/Applications/{i}.app"),
            running: false,
        })
        .collect();
    e.set_apps(&apps, Lang::Ko);
    e
}

fn commands_only() -> Engine {
    let cmds: Vec<CommandEntry> = (0..2000)
        .map(|i| {
            let mut s = CommandSpec::new(&format!("bench.group-{}.action-{i}", i % 37), "icon.test");
            s.title = LocalizedText::new(format!("{} {} {} {i}", EN[i % 10], EN[(i / 10) % 10], KO[(i / 3) % 10]));
            s.keywords = vec![KO[i % 10].into(), EN[(i * 7) % 10].into()];
            CommandEntry { spec: s, disabled_reason: None, shortcut: None, aliases: Vec::new() }
        })
        .collect();
    let mut e = Engine::new();
    e.set_commands(&cmds, &Localizer::new(Catalog::builtin(), Lang::Ko));
    e
}

/// 키 입력 → 첫 뷰 모델 (코어 구간): p95 4 ms
fn search(c: &mut Criterion) {
    let e = engine();
    let u = Usage::default();
    let opts = SearchOpts { now: 1_000_000, ..Default::default() };
    let mut g = c.benchmark_group("search_2500");
    for q in ["w", "window snap", "ㅋㅋㅇ", "zkzkdh", "캌", "초개ㅡㄷ", "vsc", "xyzq"] {
        g.bench_function(q, |b| b.iter(|| black_box(e.search(black_box(q), &u, &opts))));
    }
    g.finish();
}

/// 레지스트리 전체 검색 (커맨드 2,000개): p95 2 ms (specs/10 §10)
fn registry(c: &mut Criterion) {
    let e = commands_only();
    let u = Usage::default();
    let opts = SearchOpts { now: 1_000_000, ..Default::default() };
    let mut g = c.benchmark_group("registry_2000");
    for q in ["w", "window snap", "창 왼쪽", "xyzq"] {
        g.bench_function(q, |b| b.iter(|| black_box(e.search(black_box(q), &u, &opts))));
    }
    g.finish();
}

/// 클립보드 10,000개: 화면 열기, 본문 검색 p95 30 ms, 복사 → 기록 p95 20 ms
fn clipboard(c: &mut Criterion) {
    let dir = std::env::temp_dir().join(format!("x-launcher-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = ClipStore::open(&dir.join("clip.db"), [7; 32]).unwrap();
    let cfg = ClipboardCfg::default();
    let text = |s: String| ClipContent { text: Some(s), ..Default::default() };
    for i in 0..10_000 {
        let body = format!("{} {} 기록 {i} {}", KO[i % 10], EN[(i / 7) % 10], "본문 채우기 ".repeat(20));
        store.insert(&text(body), 1_000_000 + i as i64, &cfg).unwrap();
    }
    let mut g = c.benchmark_group("clipboard_10000");
    g.sample_size(20);
    g.bench_function("open_view_cached", |b| b.iter(|| black_box(store.search(&ClipFilter::parse("")))));
    g.bench_function("open_store_and_list", |b| {
        b.iter(|| ClipStore::open(&dir.join("clip.db"), [7; 32]).unwrap().list().len())
    });
    for (name, q) in [("body_search_hit", "기록 1234"), ("body_search_miss", "없는말")] {
        g.bench_function(name, |b| b.iter(|| black_box(store.search_all(&ClipFilter::parse(q), &|| false))));
    }
    let mut n = 0;
    g.bench_function("record_10kb", |b| {
        b.iter_batched(
            || {
                n += 1;
                text(format!("{n} {}", "가나다 ".repeat(1000)))
            },
            |t| store.insert(&t, 2_000_000, &cfg).unwrap(),
            BatchSize::SmallInput,
        )
    });
    g.finish();
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 스니펫 매칭: 키 이벤트당 p99 20 µs
fn snippets(c: &mut Criterion) {
    let items: Vec<Snippet> = (0..500)
        .map(|i| Snippet {
            name: format!("s{i}"),
            body: "본문".into(),
            keyword: Some(if i % 2 == 0 { format!(";kw{i}") } else { format!(";주소{i}") }),
            tags: Vec::new(),
            expand: if i % 2 == 0 { Trigger::Immediate } else { Trigger::Delimiter },
        })
        .collect();
    let mut x = Expander::new(&items);
    let keys = [Key::Semicolon, Key::K, Key::W, Key::Num1, Key::Space, Key::W, Key::N, Key::Backspace];
    let mut i = 0;
    c.bench_function("snippet_key_500", |b| {
        b.iter(|| {
            i = (i + 1) % keys.len();
            black_box(x.on_key(keys[i], Mods::NONE, false, 1))
        })
    });
}

fn calculator(c: &mut Criterion) {
    let today = chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
    c.bench_function("calc", |b| {
        b.iter(|| {
            for q in ["1.5억 / 12", "32평", "오늘 + 45일", "window snap"] {
                black_box(evaluate(q, today, 10, Currency::Off));
            }
        })
    });
}

criterion_group!(benches, search, registry, clipboard, snippets, calculator);
criterion_main!(benches);
