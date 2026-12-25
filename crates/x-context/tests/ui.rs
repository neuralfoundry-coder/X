//! 편집기·시뮬레이터·갤러리와 성능 예산 (specs/09 §7, §10).

mod common;

use std::collections::BTreeMap;
use std::time::Instant;

use common::*;
use serde_json::json;
use x_context::edit::{Draft, DraftAction};
use x_context::engine::Engine;
use x_context::host::Host;
use x_context::rules::parse_rules;
use x_context::ui::{self, EditorState, Text};
use x_context::value::Value;
use x_context::{cards, gallery};
use x_core::CommandEntry;
use x_i18n::LocalizedText;
use x_pal::OsKind;

/// 키와 인자를 그대로 보여 준다.
struct Keys;
impl Text for Keys {
    fn render(&self, t: &LocalizedText) -> String {
        t.key.clone()
    }
}

fn commands(r: &Rig) -> Vec<CommandEntry> {
    [
        "window.layout.apply",
        "power.awake.start",
        "power.charge.set-limit",
        "context.profile.activate",
        "input.pointer.set",
    ]
    .iter()
    .filter_map(|id| r.host.command(id))
    .map(|i| CommandEntry {
        disabled_reason: i.error.map(|e| e.message()),
        spec: i.spec,
        shortcut: None,
        aliases: vec![],
    })
    .collect()
}

fn over(items: &[(&str, &str)]) -> BTreeMap<String, Value> {
    items.iter().map(|(k, v)| (k.to_string(), Engine::parse_virtual(k, v).unwrap())).collect()
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_072_simulator_explains_each_part_with_current_values() {
    let cond = "env.power.source == 'ac' and (env.display.external >= 1 or not env.session.locked)";
    let r = rig(&state("a", cond, "", AWAKE)).await;
    let s = r.engine.simulate(&BTreeMap::new()).remove(0);
    assert_eq!((s.now, s.then, s.runs), (Some(false), Some(false), false));
    let root = &s.explain[0].1;
    assert_eq!((root.node, root.result), ("and", Some(false)));
    assert_eq!(root.children[0].result, Some(false));
    assert_eq!(root.children[0].current, [("env.power.source".to_string(), Some("'battery'".to_string()))]);
    assert_eq!((root.children[1].node, root.children[1].result), ("or", Some(true)));
    let vm = ui::simulator(&r.engine, &Keys, &BTreeMap::new(), &BTreeMap::new());
    assert_eq!(vm.rules[0].parts.iter().map(|p| p.depth).collect::<Vec<_>>(), [0, 1, 1, 2, 2, 3]);
    assert!(vm.signals.iter().any(|s| s.id == "env.power.source" && s.options.len() == 2));
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_073_virtual_values_never_run_anything() {
    let rules =
        state("a", AC, "", AWAKE) + &event("b", "env.session.locked", "if = \"env.power.source == 'ac'\"", AWAKE);
    let r = rig(&rules).await;
    let runs = |o: &BTreeMap<String, Value>| r.engine.simulate(o).iter().map(|s| s.runs).collect::<Vec<_>>();
    assert_eq!(runs(&over(&[("env.power.source", "ac")])), [true, false]);
    assert_eq!(runs(&over(&[("env.power.source", "ac"), ("env.session.locked", "true")])), [true, true]);
    assert_eq!(runs(&over(&[("env.session.locked", "true")])), [false, false]);
    r.secs(30).await;
    assert!(r.ran().is_empty() && r.records().is_empty());
    assert_eq!(r.engine.read_signal("env.power.source").unwrap(), Some(Value::str("battery")), "저장소는 그대로다");
    assert!(Engine::parse_virtual("env.battery.percent", "많이").is_none());
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_038_every_template_fills_into_a_valid_rule() {
    let r = rig("").await;
    let all = gallery::templates();
    assert_eq!(all.len(), 9);
    for t in &all {
        let values: BTreeMap<String, String> = t.slot.iter().map(|s| (s.id.clone(), "home".to_string())).collect();
        if let Some(s) = t.slot.iter().find(|s| s.default.is_none()) {
            let missing: BTreeMap<_, _> = values.clone().into_iter().filter(|(k, _)| *k != s.id).collect();
            assert_eq!(gallery::fill(t, "이름".into(), &missing).unwrap_err(), s.id);
        }
        let f = gallery::fill(t, "이름".into(), &values).unwrap();
        let mut doc = toml_edit::DocumentMut::new();
        for (k, v) in &f.aliases {
            x_context::edit::set_alias(&mut doc, "macos", k, Some(v)).unwrap();
        }
        x_context::edit::save_rule(&mut doc, None, &f.draft).unwrap();
        let set = parse_rules(&toml::from_str(&doc.to_string()).unwrap(), OsKind::Macos);
        assert!(set.rules[0].issues.is_empty(), "{}: {:?}", t.id, set.rules[0].issues);
        assert!(!doc.to_string().contains('{') || !doc.to_string().contains("{profile}"), "{doc}");
    }
    // 쓸 수 없는 신호를 쓰는 템플릿은 이유와 함께 흐리게 보인다.
    let vm = ui::gallery(&r.engine, &Keys, &commands(&r), &all, false, &BTreeMap::new());
    let focus = vm.iter().find(|t| t.id == "focus-profile").unwrap();
    assert!(!focus.enabled && focus.reason.is_some());
    assert!(vm.iter().find(|t| t.id == "desk-awake").unwrap().enabled);
}

fn draft(cond: &str, run: &str, args: &[(&str, serde_json::Value)]) -> Draft {
    Draft {
        id: "new".into(),
        kind: "state".into(),
        enabled: true,
        hold: Some(cond.into()),
        actions: vec![DraftAction {
            run: run.into(),
            args: args.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
            on_exit: None,
        }],
        ..Default::default()
    }
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_057_cards_and_text_save_the_same_expression() {
    let text = "env.display.external >= 1 and not env.session.locked";
    let same = ui::edit_cards(text, |_| {}).unwrap();
    assert_eq!(same, cards::normalize(text, &Default::default()).unwrap());
    let edited = ui::edit_cards(text, |c| c.items[0].value = "2".into()).unwrap();
    assert_eq!(edited, "env.display.external >= 2 and not env.session.locked");
    assert!(ui::edit_cards("env.session.locked and (env.lid.closed or env.window.fullscreen)", |_| {}).is_none());

    let r = rig("").await;
    let mut s = EditorState { draft: draft(text, "power.awake.start", &[]), ..Default::default() };
    let vm = ui::editor(&r.engine, &Keys, &commands(&r), &s);
    assert!(!vm.conditions[0].as_text && vm.conditions[0].cards.len() == 2 && vm.can_save, "{:?}", vm.errors);
    s.text_mode.insert("while".into());
    assert!(ui::editor(&r.engine, &Keys, &commands(&r), &s).conditions[0].as_text);
    s = EditorState {
        draft: draft("env.session.locked and (env.lid.closed or env.window.fullscreen)", "power.awake.start", &[]),
        ..Default::default()
    };
    let vm = ui::editor(&r.engine, &Keys, &commands(&r), &s);
    assert!(vm.conditions[0].as_text && !vm.conditions[0].can_use_cards && vm.can_save);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_058_editor_shows_current_values_schema_inputs_and_reasons() {
    let r = rig("").await;
    r.host.off_modules.lock().insert("window".into());
    let cmds = commands(&r);
    let s =
        EditorState { draft: draft(AC, "power.charge.set-limit", &[("limit", json!("이상"))]), ..Default::default() };
    let vm = ui::editor(&r.engine, &Keys, &cmds, &s);
    let sig = |id: &str| vm.signals.iter().find(|s| s.id == id).unwrap().clone();
    assert_eq!(sig("env.power.source").detail, "battery");
    assert!(!sig("env.focus.active").enabled && !sig("env.focus.active").detail.is_empty());
    let layout = vm.commands.iter().find(|c| c.id == "window.layout.apply").unwrap();
    assert!(!layout.enabled && !layout.detail.is_empty());
    let a = &vm.actions[0];
    assert_eq!((a.args[0].name.as_str(), a.args[0].required), ("limit", true));
    assert!(a.args[0].error.is_some() && !vm.can_save);
    assert_eq!(a.notes, ["context.editor.needs_approval"]);
    assert_eq!(vm.conditions[0].cards[0].suggestions.len(), 2, "열거의 값을 고른다");
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_025_022_editor_marks_irreversible_actions_and_bad_expressions() {
    let r = rig("").await;
    let s = EditorState {
        draft: draft("env.power.source > 3", "window.layout.apply", &[("name", json!("a"))]),
        ..Default::default()
    };
    let vm = ui::editor(&r.engine, &Keys, &commands(&r), &s);
    assert_eq!(vm.actions[0].notes, ["context.editor.not_reverted"]);
    assert!(vm.actions[0].exits.is_empty());
    assert!(vm.conditions[0].error.is_some() && !vm.can_save);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_064_cycle_is_warned_but_can_be_saved() {
    let r = rig(&state("other", "power.awake.active", "", "{ run = \"input.pointer.set\", args = { value = \"1\" } }"))
        .await;
    let mut cmds = commands(&r);
    let i = cmds.iter().position(|c| c.spec.id.as_str() == "input.pointer.set").unwrap();
    cmds[i].spec = cmds[i].spec.clone().signals(&["env.power.source"]);
    let s = EditorState { draft: draft(AC, "power.awake.start", &[]), ..Default::default() };
    let vm = ui::editor(&r.engine, &Keys, &cmds, &s);
    assert_eq!(vm.warnings, ["context.editor.cycle"]);
    assert!(vm.can_save, "{:?}", vm.errors);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_029_056_rows_show_state_reason_and_fix_button() {
    let limit = "{ run = \"power.charge.set-limit\", args = { limit = \"80%\" } }";
    let r = rig(&(state("bad", "env.power.source >", "", AWAKE) + &state("risky", AC, "", limit))).await;
    let rows = ui::rule_rows(&r.engine, &Keys, &commands(&r));
    assert_eq!(rows[0].state, "error");
    assert!(rows[0].reason.as_ref().unwrap().contains("while"), "{:?}", rows[0].reason);
    assert_eq!((rows[1].state.as_str(), rows[1].buttons[0].op.as_str()), ("needs_approval", "approve"));
}

/// 규칙 200개. 예산은 릴리스 빌드 기준이므로 디버그에서는 넉넉히 본다.
#[tokio::test(start_paused = true)]
async fn fr_ctx_060_200_rules_stay_in_budget() {
    let slack = if cfg!(debug_assertions) { 10 } else { 1 };
    let mut text = String::new();
    for i in 0..200 {
        let cond =
            format!("env.power.source == 'ac' and env.display.external >= {} or env.battery.percent <= 5", i % 9 + 1);
        text += &state(&format!("r{i}"), &cond, "", AWAKE);
    }
    let table = toml::from_str::<toml::Table>(&text).unwrap();
    let p95 = |mut v: Vec<u128>| {
        v.sort();
        v[v.len() * 95 / 100]
    };
    let parse: Vec<_> = (0..20)
        .map(|_| {
            let t = Instant::now();
            assert_eq!(parse_rules(&table, OsKind::Macos).rules.len(), 200);
            t.elapsed().as_micros()
        })
        .collect();
    assert!(p95(parse.clone()) < 30_000 * slack, "{parse:?}");
    let r = start(Setup { rules: text, pro: true, ..Default::default() }).await;
    let mut eval = Vec::new();
    for i in 0..20 {
        let t = Instant::now();
        r.engine.simulate(&over(&[("env.power.source", if i % 2 == 0 { "ac" } else { "battery" })]));
        eval.push(t.elapsed().as_micros());
    }
    assert!(p95(eval.clone()) < 5_000 * slack, "{eval:?}");
}
