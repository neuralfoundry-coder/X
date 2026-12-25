//! 조건 표현식 (FR-CTX-022, 032, 034, 061, 072).

use std::collections::BTreeMap;

use proptest::prelude::*;
use x_context::Value;
use x_context::eval::{TestState, glob};
use x_context::expr::{Aliases, Expr, MAX_DEPTH, MAX_NODES, parse};
use x_core::bus::Bounds;

fn aliases() -> Aliases {
    [("zoom", "us.zoom.xos"), ("keynote", "com.apple.Keynote"), ("office-dock", "17ef:30b4")]
        .into_iter()
        .map(|(k, v)| (k.to_string(), Some(Value::str(v))))
        .chain([("other-os".to_string(), None)])
        .collect()
}

fn compile(s: &str) -> Expr {
    let mut e = parse(s).unwrap_or_else(|e| panic!("{s}: {e:?}"));
    e.check(&aliases()).unwrap_or_else(|e| panic!("{s}: {e:?}"));
    e
}

fn error_key(s: &str) -> (String, usize) {
    let e = match parse(s) {
        Ok(mut e) => e.check(&aliases()).expect_err(s),
        Err(e) => e,
    };
    (e.text.key.trim_start_matches("context.expr.").to_string(), e.pos)
}

type Snap = BTreeMap<&'static str, Value>;

fn run(e: &Expr, snap: &Snap) -> Option<bool> {
    e.eval(&|id: &str| snap.get(id).cloned(), &|_| 0.0, &mut TestState::default())
}

fn check(s: &str, snap: &[(&'static str, Value)]) -> Option<bool> {
    run(&compile(s), &snap.iter().cloned().collect())
}

const SPEC_EXAMPLES: &[&str] = &[
    "env.display.external >= 1 and env.power.source == 'ac'",
    "env.time.weekday in ['mon','tue','wed','thu','fri'] and env.time.clock in 09:00..18:00",
    "env.time.clock in 22:00..07:00",
    "env.app.running contains @zoom or (env.app.frontmost == @keynote and env.window.fullscreen)",
    "env.wifi.ssid ?? '' not in ['', 'home-5g', 'office']",
    "env.idle.duration >= 10m and not power.awake.active",
    "monitor.cpu.percent > 80 and env.power.source == 'battery'",
    "env.audio.output matches '*AirPods*'",
];

#[test]
fn fr_ctx_022_spec_examples_compile_and_roundtrip() {
    for s in SPEC_EXAMPLES {
        let e = compile(s);
        let again = compile(&e.to_string());
        assert_eq!(e.to_string(), again.to_string(), "{s}");
    }
}

#[test]
fn fr_ctx_022_syntax_and_type_errors_have_position() {
    for (src, key, pos) in [
        ("", "empty", 0),
        ("env.power.source ==", "expected_value", 19),
        ("env.power.source == 'ac", "unclosed_string", 20),
        ("(env.session.locked", "missing_paren", 19),
        ("env.session.locked env.lid.closed", "trailing", 19),
        ("env.power == 'ac'", "bad_signal", 0),
        ("env.power.nothing == 'ac'", "unknown_signal", 0),
        ("env.power.source == 1", "type_mismatch", 20),
        ("env.power.source == 'dc'", "bad_enum", 20),
        ("env.power.source", "not_bool", 0),
        ("env.power.source > 'ac'", "not_ordered", 0),
        ("env.app.running == 'x'", "type_mismatch", 19),
        ("env.app.frontmost contains 'x'", "not_set", 0),
        ("env.battery.percent matches '2*'", "not_string", 0),
        ("env.app.frontmost == @nobody", "unknown_alias", 21),
        ("env.app.frontmost == @other-os", "alias_no_value", 21),
        ("env.time.clock in 25:00..07:00", "bad_number", 18),
        ("env.battery.percent in 80..20", "empty_range", 0),
        ("env.battery.percent < 10m", "type_mismatch", 22),
        ("env.wifi.ssid ?? 3 == 'x'", "type_mismatch", 0),
        ("env.session.locked and + 1", "unexpected", 23),
        ("not not env.session.locked", "unexpected", 4),
    ] {
        assert_eq!(error_key(src), (key.to_string(), pos), "{src}");
    }
}

#[test]
fn fr_ctx_022_size_limits() {
    let long = vec!["env.session.locked"; MAX_NODES + 1].join(" or ");
    assert_eq!(error_key(&long).0, "too_long");
    let ok = vec!["env.session.locked"; MAX_NODES - 1].join(" or ");
    compile(&ok);
    let deep = |n: usize| format!("{}env.session.locked{}", "(".repeat(n), ")".repeat(n));
    compile(&deep(MAX_DEPTH - 1));
    assert_eq!(error_key(&deep(MAX_DEPTH)).0, "too_deep");
    // 아주 깊은 입력도 스택을 넘치지 않는다.
    assert_eq!(error_key(&deep(100_000)).0, "too_deep");
}

#[test]
fn fr_ctx_022_continuous_signals_need_constants() {
    assert_eq!(error_key("env.idle.duration > env.idle.duration").0, "needs_constant");
}

#[test]
fn fr_ctx_034_time_ranges_include_start_exclude_end_and_wrap_midnight() {
    let at = |s: &str, h: u16, m: u16| check(s, &[("env.time.clock", Value::Time(h * 60 + m))]).unwrap();
    let day = "env.time.clock in 09:00..18:00";
    assert!(at(day, 9, 0) && at(day, 17, 59));
    assert!(!at(day, 18, 0) && !at(day, 8, 59));
    let night = "env.time.clock in 22:00..07:00";
    assert!(at(night, 22, 0) && at(night, 0, 0) && at(night, 6, 59));
    assert!(!at(night, 7, 0) && !at(night, 21, 59));
    assert_eq!(check("env.time.weekday in ['sat','sun']", &[("env.time.weekday", Value::str("sun"))]), Some(true));
}

#[test]
fn numeric_ranges_include_both_ends() {
    let at = |v| check("env.battery.percent in 20..80", &[("env.battery.percent", Value::Int(v))]).unwrap();
    assert!(at(20) && at(80) && !at(19) && !at(81));
}

#[test]
fn fr_ctx_032_default_operator_replaces_missing_value() {
    let s = "env.wifi.ssid ?? '' not in ['', 'home-5g', 'office']";
    assert_eq!(check(s, &[]), Some(false));
    assert_eq!(check(s, &[("env.wifi.ssid", Value::str("cafe-guest"))]), Some(true));
    assert_eq!(check(s, &[("env.wifi.ssid", Value::str("office"))]), Some(false));
    assert!(compile(s).required_signals().is_empty());
    assert!(
        compile("env.wifi.ssid == 'a' and env.wifi.ssid ?? '' != 'b'").required_signals().contains("env.wifi.ssid")
    );
}

#[test]
fn missing_value_never_turns_a_rule_on() {
    assert_eq!(check("not env.session.locked", &[]), None);
    assert_eq!(check("env.app.frontmost != 'x'", &[]), None);
    // 다른 쪽만으로 결과가 정해지면 모름이 아니다.
    assert_eq!(check("env.session.locked or env.lid.closed", &[("env.lid.closed", Value::Bool(true))]), Some(true));
    assert_eq!(check("env.session.locked and env.lid.closed", &[("env.lid.closed", Value::Bool(false))]), Some(false));
}

#[test]
fn fr_ctx_061_hysteresis_keeps_true_until_margin_is_left() {
    let e = compile("env.battery.percent <= 20");
    let mut st = TestState::default();
    let mut at = |v: i64| e.eval(&|_: &str| Some(Value::Int(v)), &|_| 5.0, &mut st).unwrap();
    assert!(!at(21));
    assert!(at(20));
    assert!(at(25));
    assert!(!at(26));
    assert!(!at(21));
}

#[test]
fn fr_ctx_005_boundaries_include_the_margin() {
    let hyst = |id: &str| if id == "env.battery.percent" { 5.0 } else { 0.0 };
    let b = compile("env.battery.percent <= 20 and env.time.clock in 22:00..07:00 and env.power.source == 'ac'")
        .boundaries(&hyst);
    assert_eq!(b["env.battery.percent"], Bounds::At(vec![20.0, 25.0]));
    assert_eq!(b["env.time.clock"], Bounds::At(vec![420.0, 1320.0]));
    assert_eq!(b["env.power.source"], Bounds::All);
}

#[test]
fn fr_ctx_072_explain_marks_each_part() {
    let e = compile("env.display.external >= 1 and not (env.session.locked or env.lid.closed)");
    let snap = |id: &str| match id {
        "env.display.external" => Some(Value::Int(1)),
        "env.session.locked" => Some(Value::Bool(true)),
        _ => None,
    };
    let x = e.explain(&snap, &|_| 0.0, &TestState::default());
    assert_eq!((x.node, x.result), ("and", Some(false)));
    assert_eq!(x.children[0].result, Some(true));
    assert_eq!(x.children[0].current, vec![("env.display.external".into(), Some("1".into()))]);
    let or = &x.children[1].children[0];
    assert_eq!(or.children.iter().map(|c| c.result).collect::<Vec<_>>(), vec![Some(true), None]);
}

#[test]
fn glob_matches_star_and_question_only() {
    assert!(glob("*AirPods*", "내 AirPods Pro"));
    assert!(glob("a?c", "abc") && !glob("a?c", "ac"));
    assert!(!glob("[ab]", "a"));
    assert!(glob("", "") && glob("***", "") && !glob("", "x"));
}

fn arb_test() -> impl Strategy<Value = String> {
    prop_oneof![
        (0i64..200, prop_oneof![Just("<"), Just("<="), Just(">"), Just(">="), Just("=="), Just("!=")])
            .prop_map(|(n, op)| format!("env.battery.percent {op} {n}%")),
        (0i64..50, 0i64..50).prop_map(|(a, b)| format!("env.battery.percent in {a}..{}", a + b)),
        prop::collection::vec("[a-z가-힣 ]{0,6}", 1..4).prop_map(|v| {
            let items: Vec<_> = v.iter().map(|s| format!("'{s}'")).collect();
            format!("env.wifi.ssid ?? '' not in [{}]", items.join(", "))
        }),
        Just("env.session.locked".to_string()),
        (0u16..24, 0u16..60).prop_map(|(h, m)| format!("env.time.clock in {h:02}:{m:02}..07:00")),
        Just("env.app.running contains @zoom".to_string()),
        Just("env.audio.output matches '*Pods?'".to_string()),
    ]
}

fn arb_expr() -> impl Strategy<Value = String> {
    arb_test().prop_recursive(3, 12, 3, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 2..4).prop_map(|v| format!("({})", v.join(" and "))),
            prop::collection::vec(inner.clone(), 2..4).prop_map(|v| format!("({})", v.join(" or "))),
            inner.prop_map(|e| format!("not ({e})")),
        ]
    })
}

fn snap(pct: Option<i64>, ssid: Option<String>, locked: Option<bool>, time: u16) -> Snap {
    let mut s = Snap::new();
    if let Some(p) = pct {
        s.insert("env.battery.percent", Value::Int(p));
    }
    if let Some(p) = ssid {
        s.insert("env.wifi.ssid", Value::Str(p));
    }
    if let Some(p) = locked {
        s.insert("env.session.locked", Value::Bool(p));
    }
    s.insert("env.time.clock", Value::Time(time));
    s.insert("env.audio.output", Value::str("AirPods2"));
    s
}

proptest! {
    /// 어떤 글자를 넣어도 죽지 않고, 오류 위치는 글 안에 있다.
    #[test]
    fn fr_ctx_022_parser_never_panics(s in "\\PC{0,80}") {
        if let Err(e) = parse(&s) {
            prop_assert!(e.pos <= s.chars().count());
        }
    }

    #[test]
    fn fr_ctx_022_parser_survives_token_soup(v in prop::collection::vec(prop_oneof![
        Just("env.power.source"), Just("and"), Just("or"), Just("not"), Just("in"), Just("["), Just("]"), Just("("),
        Just(")"), Just(".."), Just("??"), Just("=="), Just("'a'"), Just("1"), Just("09:00"), Just("@zoom"), Just(","),
        Just("contains"), Just("matches"), Just("true"), Just("99999999999999999999h"),
    ], 0..40)) {
        if let Ok(mut e) = parse(&v.join(" ")) {
            let _ = e.check(&aliases());
        }
    }

    /// 다시 쓴 식은 같은 모양이고 같은 값을 낸다 (FR-CTX-057의 "어느 쪽으로 편집해도 같다").
    #[test]
    fn fr_ctx_057_printed_expression_means_the_same(
        s in arb_expr(), pct in prop::option::of(0i64..120), ssid in prop::option::of("[a-z]{0,3}"),
        locked in prop::option::of(any::<bool>()), time in 0u16..1440,
    ) {
        let Ok(mut e) = parse(&s) else { return Ok(()) };
        e.check(&aliases()).unwrap();
        let printed = e.to_string();
        let again = compile(&printed);
        prop_assert_eq!(&printed, &again.to_string());
        let snap = snap(pct, ssid, locked, time);
        prop_assert_eq!(run(&e, &snap), run(&again, &snap));
        // 같은 스냅숏이면 항상 같은 결과다.
        prop_assert_eq!(run(&e, &snap), run(&e, &snap));
    }

    /// 경계를 넘지 않는 변화는 결과를 바꾸지 않는다. 그래서 알리지 않아도 된다.
    #[test]
    fn fr_ctx_005_changes_inside_bounds_keep_the_result(s in arb_expr(), h in 0u8..6, steps in prop::collection::vec(0i64..120, 1..20)) {
        let Ok(mut e) = parse(&s) else { return Ok(()) };
        e.check(&aliases()).unwrap();
        let hyst = |id: &str| if id == "env.battery.percent" { f64::from(h) } else { 0.0 };
        let Some(b) = e.boundaries(&hyst).remove("env.battery.percent") else { return Ok(()) };
        let mut st = TestState::default();
        let mut last: Option<(i64, Option<bool>)> = None;
        for p in steps {
            let sn = snap(Some(p), None, Some(false), 100);
            let r = e.eval(&|id: &str| sn.get(id).cloned(), &hyst, &mut st);
            if let Some((q, before)) = last && !b.crosses(q as f64, p as f64) {
                prop_assert_eq!(before, r, "{} → {}", q, p);
            }
            last = Some((p, r));
        }
    }

    #[test]
    fn glob_star_matches_any_infix(a in "[a-z]{0,5}", mid in "\\PC{0,8}", b in "[a-z]{0,5}") {
        let text = format!("{}{}{}", a, mid, b);
        let pattern = format!("{}*{}", a, b);
        prop_assert!(glob(&pattern, &text));
    }
}
