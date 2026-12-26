//! `rules.toml` 읽기 (FR-CTX-008, 028, 031, 055, 056, 064).

use x_context::rules::*;
use x_pal::OsKind;

/// specs/09 §6.4의 네 예시를 그대로 옮긴 것.
pub const SPEC: &str = include_str!("fixtures/spec-rules.toml");

fn rules(s: &str) -> RuleSet {
    parse_rules(&toml::from_str(s).unwrap(), OsKind::Macos)
}

fn first_issue(body: &str) -> (String, String) {
    let set = rules(&format!("[[rule]]\n{body}"));
    let i = &set.rules[0].issues[0];
    (i.field.clone(), i.text.key.clone())
}

#[test]
fn spec_examples_read_as_written() {
    let set = rules(SPEC);
    assert_eq!(
        set.rules.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["desk", "low-battery", "dock-connected", "travel-full-charge"]
    );
    assert!(set.rules.iter().all(|r| r.issues.is_empty()), "{:?}", set.rules);
    let desk = &set.rules[0];
    assert_eq!((desk.kind, desk.settle, desk.actions.len()), (RuleKind::State, 5, 4));
    assert_eq!(desk.actions[0].on_exit, Some(OnExit::Keep));
    assert_eq!(set.rules[1].margin("env.battery.percent"), 5.0);
    assert_eq!((set.rules[2].cooldown, set.rules[2].notify), (60, true));
    assert_eq!((set.rules[3].priority, set.rules[3].settle), (20, 120));
}

#[test]
fn fr_ctx_008_alias_value_depends_on_os() {
    let src = r#"
        [alias]
        zoom = { macos = "us.zoom.xos", linux = "us.zoom.Zoom" }
        [[rule]]
        id = "a"
        kind = "event"
        on = "env.app.running contains @zoom"
        do = [{ run = "power.awake.start" }]
    "#;
    let t = toml::from_str(src).unwrap();
    assert!(parse_rules(&t, OsKind::Macos).rules[0].issues.is_empty());
    let win = parse_rules(&t, OsKind::Windows);
    assert_eq!(win.rules[0].issues[0].text.key, "context.expr.alias_no_value");
}

#[test]
fn fr_ctx_056_one_bad_rule_does_not_affect_others() {
    let set = rules(
        r#"
        [[rule]]
        id = "bad"
        kind = "state"
        while = "env.power.source = 'ac'"
        do = [{ run = "power.awake.start" }]
        [[rule]]
        id = "good"
        kind = "state"
        while = "env.power.source == 'ac'"
        do = [{ run = "power.awake.start" }]
        [[rule]]
        id = "good"
        kind = "state"
        while = "env.session.locked"
        do = [{ run = "power.awake.start" }]
        "#,
    );
    let i = &set.rules[0].issues[0];
    assert_eq!((i.field.as_str(), i.pos), ("while", Some(17)));
    assert!(set.rules[1].issues.is_empty());
    // 겹친 ID는 뒤의 것이 오류다.
    assert_eq!(set.rules[2].issues[0].text.key, "context.rule.issue.duplicate_id");
}

#[test]
fn fr_ctx_056_field_errors_say_where() {
    let ok = "id = \"a\"\nkind = \"state\"\nwhile = \"env.lid.closed\"\ndo = [{ run = \"a.b.c\" }]\n";
    for (extra, field, key) in [
        ("settle = \"5\"", "settle", "type"),
        ("settle = 5", "settle", "type"),
        ("priority = \"high\"", "priority", "type"),
        ("on_error = \"retry\"", "on_error", "type"),
        ("on = \"env.lid.closed\"", "on", "wrong_kind"),
        ("exit = [{ args = {} }]", "exit.1.run", "missing"),
        ("hysteresis = { \"env.power.source\" = 3 }", "hysteresis.env.power.source", "hysteresis"),
    ] {
        assert_eq!(
            first_issue(&format!("{ok}{extra}")),
            (field.into(), format!("context.rule.issue.{key}")),
            "{extra}"
        );
    }
    for (body, field, key) in [
        ("kind = \"event\"\non = \"env.lid.closed\"\ndo = [{ run = \"a.b.c\" }]", "id", "missing"),
        ("id = \"A b\"\nkind = \"event\"\non = \"env.lid.closed\"\ndo = [{ run = \"a.b.c\" }]", "id", "bad_id"),
        ("id = \"a\"\nkind = \"event\"\ndo = [{ run = \"a.b.c\" }]", "on", "one_trigger"),
        ("id = \"a\"\nkind = \"event\"\non = \"env.lid.closed\"", "do", "missing"),
        (
            "id = \"a\"\nkind = \"event\"\non_change = \"env.time.clock\"\ndo = [{ run = \"a.b.c\" }]",
            "on_change",
            "continuous",
        ),
        (
            "id = \"a\"\nkind = \"event\"\non = \"env.lid.closed\"\ndo = [{ run = \"a.b.c\", on_exit = \"revert\" }]",
            "do.1.on_exit",
            "on_exit",
        ),
    ] {
        assert_eq!(first_issue(body), (field.into(), format!("context.rule.issue.{key}")), "{body}");
    }
    let many =
        format!("{}do = [{}]", ok.replace("do = [{ run = \"a.b.c\" }]\n", ""), "{ run = \"a.b.c\" },".repeat(17));
    assert_eq!(first_issue(&many).1, "context.rule.issue.too_many_actions");
}

#[test]
fn fr_ctx_064_cycles_are_found_through_declared_signals() {
    let set = rules(
        r#"
        [[rule]]
        id = "a"
        kind = "event"
        on = "power.awake.active"
        do = [{ run = "launcher.clipboard.pause" }]
        [[rule]]
        id = "b"
        kind = "event"
        on = "launcher.clipboard.paused"
        do = [{ run = "power.awake.toggle" }]
        [[rule]]
        id = "c"
        kind = "event"
        on = "launcher.clipboard.paused"
        do = [{ run = "other.x.y" }]
        "#,
    );
    let affects = |c: &str| match c {
        "launcher.clipboard.pause" => vec!["launcher.clipboard.paused".to_string()],
        "power.awake.toggle" => vec!["power.awake.active".to_string()],
        _ => vec![],
    };
    assert_eq!(find_cycles(&set.rules, &affects), vec![vec!["a".to_string(), "b".to_string()]]);
    assert!(find_cycles(&set.rules, &|_| vec![]).is_empty());
}
