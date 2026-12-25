//! 파일 고쳐 쓰기 (FR-CTX-031, 055, 059).

use x_context::edit::*;
use x_context::rules::{RuleSet, parse_rules};
use x_pal::OsKind;

const SPEC: &str = include_str!("fixtures/spec-rules.toml");

fn doc(s: &str) -> toml_edit::DocumentMut {
    s.parse().unwrap()
}

fn read(d: &toml_edit::DocumentMut) -> RuleSet {
    parse_rules(&toml::from_str(&d.to_string()).unwrap(), OsKind::Macos)
}

/// 읽은 규칙을 편집기의 초안으로.
fn draft(set: &RuleSet, id: &str) -> Draft {
    x_context::ui::draft_of(set.get(id).unwrap())
}

#[test]
fn fr_ctx_055_saving_without_changes_keeps_every_byte() {
    let mut d = doc(SPEC);
    let set = read(&d);
    for r in &set.rules {
        save_rule(&mut d, Some(&r.id), &draft(&set, &r.id)).unwrap();
    }
    assert_eq!(d.to_string(), SPEC);
}

#[test]
fn fr_ctx_055_edit_keeps_comments_order_and_unknown_keys() {
    let src = SPEC.replace("settle = \"5s\"", "settle = \"5s\"  # 잠깐 기다림\nfuture_key = 3");
    let mut d = doc(&src);
    let set = read(&d);
    let mut x = draft(&set, "desk");
    x.settle = Some("8s".into());
    x.actions.remove(1);
    save_rule(&mut d, Some("desk"), &x).unwrap();
    let out = d.to_string();
    assert!(out.contains("settle = \"8s\"  # 잠깐 기다림\nfuture_key = 3"), "{out}");
    assert!(out.contains("# 창 배치는 되돌리지 않는다"));
    let after = read(&d);
    assert_eq!(
        after.rules.iter().map(|r| &r.id).collect::<Vec<_>>(),
        set.rules.iter().map(|r| &r.id).collect::<Vec<_>>()
    );
    assert_eq!(after.rules[0].actions.len(), 3);
    assert_eq!(after.rules[1..], set.rules[1..]);
}

#[test]
fn fr_ctx_031_unsupported_rule_is_left_untouched() {
    let focus = "[[rule]]\nid = \"focus\"\nkind = \"state\"\nwhile = \"env.focus.active\"  # macOS 전용\ndo = [{ run = \"x.y.z\", extra = 1 }]\n";
    let mut d = doc(&format!("{focus}\n{SPEC}"));
    set_enabled(&mut d, "desk", false).unwrap();
    assert!(d.to_string().starts_with(focus));
    assert!(!read(&d).get("desk").unwrap().enabled);
    set_enabled(&mut d, "desk", true).unwrap();
    assert!(read(&d).get("desk").unwrap().enabled);
}

#[test]
fn new_rule_and_errors() {
    let mut d = doc("");
    let mut x = Draft {
        id: "a".into(),
        kind: "event".into(),
        enabled: true,
        on: Some("env.lid.closed".into()),
        actions: vec![DraftAction { run: "power.awake.stop".into(), ..Default::default() }],
        ..Default::default()
    };
    save_rule(&mut d, None, &x).unwrap();
    assert_eq!(save_rule(&mut d, None, &x), Err("context.rule.issue.duplicate_id"));
    x.id = "나쁨".into();
    assert_eq!(save_rule(&mut d, None, &x), Err("context.rule.issue.bad_id"));
    let set = read(&d);
    assert!(set.rules[0].issues.is_empty(), "{:?}", set.rules[0]);
    remove(&mut d, "rule", "a").unwrap();
    assert!(read(&d).rules.is_empty());
    assert_eq!(remove(&mut d, "rule", "a"), Err("context.edit.not_found"));
}

#[test]
fn fr_ctx_008_alias_edit_changes_only_this_os() {
    let mut d = doc(SPEC);
    set_alias(&mut d, "macos", "zoom", Some("new.zoom")).unwrap();
    set_alias(&mut d, "macos", "desk-layout", Some("d:0123456789ab")).unwrap();
    let out = d.to_string();
    assert!(out.contains("macos = \"new.zoom\", windows = \"Zoom.exe\""), "{out}");
    assert!(out.contains("desk-layout = \"d:0123456789ab\""));
    assert!(set_alias(&mut d, "macos", "Bad Name", Some("x")).is_err());
}

#[test]
fn fr_ctx_059_export_then_import_adds_disabled_copies_with_aliases() {
    let profiles = doc("[[profile]]\nid = \"p\"\n[profile.set.window]\ngap = 8\n");
    let text = export(&doc(SPEC), &["dock-connected".into()], &profiles, &["p".into()]);
    assert!(text.contains("office-dock") && !text.contains("zoom") && !text.contains("low-battery"), "{text}");
    let (mut r, mut p) = (doc(SPEC), doc(""));
    let got = import(&mut r, &mut p, &text).unwrap();
    assert_eq!((got.rules, got.profiles), (vec!["dock-connected-2".to_string()], vec!["p".to_string()]));
    let set = read(&r);
    let new = set.get("dock-connected-2").unwrap();
    assert!(!new.enabled && new.issues.is_empty());
    assert!(p.to_string().contains("gap = 8"));
    // 다른 값의 별칭은 덮지 않고 알린다.
    let other =
        "[alias]\noffice-dock = \"0000:0000\"\n[[rule]]\nid = \"z\"\nkind = \"event\"\non = \"env.lid.closed\"\n";
    assert_eq!(import(&mut r, &mut p, other).unwrap().kept_aliases, ["office-dock"]);
    assert_eq!(import(&mut r, &mut p, "a = ["), Err("context.edit.not_toml"));
    assert_eq!(import(&mut r, &mut p, "a = 1"), Err("context.edit.nothing_to_import"));
}

#[test]
fn fr_ctx_040_profile_values_are_written_at_the_setting_path() {
    let mut d = doc("# 내 프로필\n");
    save_profile(&mut d, None, "low", "저전력", 50, None).unwrap();
    set_profile_value(&mut d, "low", "monitor.interval", Some(&toml::Value::String("10s".into()))).unwrap();
    set_profile_value(&mut d, "low", "window.gap", Some(&toml::Value::Integer(4))).unwrap();
    set_profile_value(&mut d, "low", "window.gap", None).unwrap();
    let p = x_context::profiles::parse_profiles(&toml::from_str(&d.to_string()).unwrap());
    assert_eq!((p[0].name.as_str(), p[0].priority), ("저전력", 50));
    assert_eq!(p[0].set["monitor"]["interval"].as_str(), Some("10s"));
    assert!(p[0].set.get("window").and_then(|w| w.get("gap")).is_none());
    assert!(d.to_string().contains("# 내 프로필"));
}
