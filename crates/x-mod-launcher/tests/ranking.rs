//! 순위 고정 시험 (specs/01 §13). 색인, 사용 기록, 질의를 고정하고 결과 순서를 기대값과 비교한다.
//!
//! `ranking/{ko,en}.tsv`의 한 줄은 `질의 ⇥ 찾으려는 대상 ⇥ 기대하는 위 세 행`이다.
//! 가중치를 일부러 바꿨을 때만 `X_UPDATE_RANKING=1`로 셋째 열을 다시 만들고 차이를 검토한다.

use std::path::{Path, PathBuf};

use x_core::{CommandEntry, Localizer};
use x_i18n::{Catalog, Lang};
use x_mod_launcher::index::{Engine, SearchOpts};
use x_mod_launcher::usage::Usage;
use x_pal::AppEntry;

const NOW: i64 = 1_760_000_000;
const DAY: i64 = 86_400;

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ranking")
}

fn fixture() -> (Engine, Usage) {
    let mut e = Engine::new();
    let entries: Vec<CommandEntry> = x_mod_launcher::commands()
        .into_iter()
        .map(|spec| CommandEntry { spec, disabled_reason: None, shortcut: None, aliases: Vec::new() })
        .collect();
    e.set_commands(&entries, &Localizer::new(Catalog::builtin(), Lang::Ko));
    let apps: Vec<AppEntry> = std::fs::read_to_string(dir().join("apps.tsv"))
        .unwrap()
        .lines()
        .map(|l| {
            let mut c = l.split('\t');
            let (id, name, ko) = (c.next().unwrap(), c.next().unwrap(), c.next().unwrap_or_default());
            let mut localized_names = vec![("en".to_string(), name.to_string())];
            if !ko.is_empty() {
                localized_names.push(("ko".to_string(), ko.to_string()));
            }
            let path = format!("/Applications/{name}.app");
            AppEntry { id: id.into(), name: name.into(), localized_names, path, running: false }
        })
        .collect();
    e.set_apps(&apps, Lang::Ko);
    // 고정 사용 기록: 자주 쓴 것, 오래된 것, 한 번 쓴 것
    let mut u = Usage::default();
    for (id, times, age) in [
        ("app:com.kakao.KakaoTalk", 6, 1),
        ("app:com.google.Chrome", 9, 0),
        ("app:com.apple.Terminal", 3, 2),
        ("app:com.apple.stocks", 5, 200),
        ("cmd:launcher.system.lock", 1, 3),
    ] {
        for _ in 0..times {
            u.record("", id, NOW - age * DAY);
        }
    }
    (e, u)
}

fn check(lang: &str) {
    let (e, u) = fixture();
    let opts = SearchOpts { now: NOW, ..Default::default() };
    let top = |q: &str| -> Vec<String> { e.search(q, &u, &opts).iter().take(3).map(|h| h.data.id.clone()).collect() };
    let path = dir().join(format!("{lang}.tsv"));
    let text = std::fs::read_to_string(&path).unwrap();
    let rows: Vec<Vec<&str>> = text.lines().map(|l| l.split('\t').collect()).collect();
    assert!(rows.len() >= 200, "{lang}: {}건", rows.len());
    if std::env::var_os("X_UPDATE_RANKING").is_some() {
        let out: String = rows.iter().map(|r| format!("{}\t{}\t{}\n", r[0], r[1], top(r[0]).join(" "))).collect();
        std::fs::write(&path, out).unwrap();
        return;
    }
    let base: Vec<Vec<String>> = rows.iter().map(|r| top(r[0])).collect();
    let mut wrong = Vec::new();
    for (r, got) in rows.iter().zip(&base) {
        if got.join(" ") != r[2] {
            wrong.push(format!("{:?}: {} (기대 {})", r[0], got.join(" "), r[2]));
        }
        assert!(got.iter().any(|g| g == r[1]), "{:?}에서 {}가 위 세 행에 없다", r[0], r[1]);
    }
    assert!(wrong.is_empty(), "{}건이 다르다\n{}", wrong.len(), wrong.join("\n"));
    for _ in 0..99 {
        for (r, want) in rows.iter().zip(&base) {
            assert_eq!(&top(r[0]), want, "{:?}: 반복해도 같아야 한다", r[0]);
        }
    }
}

#[test]
fn korean_ranking_is_pinned_fr_lau_023_030_033_034() {
    check("ko");
}

#[test]
fn english_ranking_is_pinned_fr_lau_023_024_026() {
    check("en");
}

/// 두벌식으로 한 타씩 치는 동안 목표가 사라지지 않는다. 각 단계의 문자열은 입력기가 만드는 조합과 같다.
#[test]
fn target_never_disappears_while_composing_fr_lau_031_032() {
    let (e, u) = fixture();
    let opts = SearchOpts { now: NOW, ..Default::default() };
    let mut steps = 0;
    for l in std::fs::read_to_string(dir().join("apps.tsv")).unwrap().lines() {
        let c: Vec<&str> = l.split('\t').collect();
        if c[2].is_empty() {
            continue;
        }
        let keys = x_hangul::jamo(c[2]);
        for n in 1..=keys.chars().count() {
            let typed: String = keys.chars().take(n).collect();
            let shown = x_hangul::compose(&typed);
            let hits = e.search(&shown, &u, &opts);
            assert!(hits.iter().any(|h| h.data.id == format!("app:{}", c[0])), "{} 도중 {shown:?}에서 사라졌다", c[2]);
            steps += 1;
        }
    }
    assert!(steps > 150);
}
