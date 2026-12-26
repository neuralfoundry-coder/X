//! 엔진 전체 동작 (specs/09 §13의 수용 기준 포함).

mod common;

use std::time::Duration;

use common::*;
use x_context::engine::{Fix, RuleState, Saved, Settings};
use x_context::host::{ActionResult, EventKind, Notice};
use x_context::sources::Group;
use x_core::bus::Bounds;
use x_pal::*;

const SPEC: &str = include_str!("fixtures/spec-rules.toml");
const SPEC_PROFILES: &str =
    "[[profile]]\nid = \"wide\"\nname = \"넓은 화면\"\n[[profile]]\nid = \"low-power\"\nname = \"저전력\"\n";

fn external(fake: &Fake, on: bool) {
    let mut d = fake.with(|w| w.displays.clone());
    d.truncate(1);
    d[0].builtin = true;
    if on {
        let mut e = d[0].clone();
        e.id = DisplayId("ext".into());
        e.builtin = false;
        e.primary = false;
        e.frame.x = d[0].frame.w;
        d.push(e);
    }
    fake.set_displays(d);
}

use x_pal_fake::Fake;

async fn spec_rig() -> Rig {
    let r = start(Setup {
        rules: SPEC.into(),
        profiles: SPEC_PROFILES.into(),
        approved: vec!["desk:power.charge.set-limit:80%", "travel-full-charge:power.charge.set-limit:100%"],
        prepare: |f| {
            external(f, false);
            f.set_network(NetworkKind::Wifi, Some("office"));
        },
        ..Default::default()
    })
    .await;
    r.secs(1).await;
    assert!(r.ran().is_empty());
    r
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_021_025_042_desk_example_enters_and_reverts() {
    let r = spec_rig().await;
    external(&r.fake, true);
    r.fake.set_power(true);
    r.secs(7).await;
    assert!(r.ran().is_empty(), "디스플레이 3초 + settle 5초 전이다");
    r.secs(2).await;
    assert_eq!(
        r.take(),
        [
            "desk:window.layout.apply(데스크)",
            "desk:power.awake.start()",
            "desk:power.charge.set-limit(80%)",
            "desk:context.profile.activate(넓은 화면)"
        ]
    );
    assert_eq!(r.state("desk"), RuleState::Applied);
    assert_eq!(r.bus.get("context.profile.active"), Some(serde_json::json!(["wide"])));
    external(&r.fake, false);
    r.secs(9).await;
    // 역순으로 되돌리고, keep인 창 배치는 그대로 둔다.
    assert_eq!(r.take(), ["undo desk:power.charge.set-limit=80%", "undo desk:power.awake.start="]);
    assert_eq!(r.bus.get("context.profile.active"), Some(serde_json::json!([])));
    let exit = r.records().into_iter().find(|x| x.event == EventKind::Exited).unwrap();
    let results: Vec<_> = exit.actions.iter().map(|a| a.result).collect();
    assert_eq!(results, [ActionResult::Reverted, ActionResult::Reverted, ActionResult::Reverted, ActionResult::Kept]);
    assert_eq!(r.state("desk"), RuleState::Idle);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_061_low_battery_enters_once_while_flapping() {
    let r = spec_rig().await;
    for _ in 0..100 {
        r.fake.set_battery(20.0, false);
        r.ms(20).await;
        r.fake.set_battery(21.0, false);
        r.ms(20).await;
    }
    assert_eq!(r.records().iter().filter(|x| x.rule == "low-battery" && x.event == EventKind::Entered).count(), 1);
    r.fake.set_battery(25.0, false);
    r.ms(20).await;
    assert_eq!(r.state("low-battery"), RuleState::Applied);
    r.fake.set_battery(26.0, false);
    r.ms(20).await;
    assert_eq!(r.state("low-battery"), RuleState::Idle);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_020_event_example_fires_once_with_guard_cooldown_and_notice() {
    let r = spec_rig().await;
    r.fake.set_usb(&[(0x17ef, 0x30b4)]);
    r.secs(3).await;
    assert_eq!(r.take(), ["dock-connected:window.layout.apply(사무실)"]);
    assert_eq!(r.notices(), [Notice::Ran { name: "사무실 독 연결".into() }]);
    // 1분 안의 재연결은 쿨다운이다.
    r.fake.set_usb(&[]);
    r.secs(3).await;
    r.fake.set_usb(&[(0x17ef, 0x30b4)]);
    r.secs(3).await;
    assert!(r.take().is_empty());
    assert_eq!(r.reasons(EventKind::Skipped), ["context.skip.cooldown"]);
    // 추가 조건이 거짓이면 실행하지 않는다.
    r.fake.set_usb(&[]);
    r.secs(70).await;
    r.fake.with(|w| w.context.locked = Some(true));
    r.fake.emit_system(SystemEvent::ScreenLocked(true));
    r.fake.set_usb(&[(0x17ef, 0x30b4)]);
    r.secs(3).await;
    assert!(r.take().is_empty());
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_026_travel_example_uses_default_operator_and_priority() {
    let r = spec_rig().await;
    r.fake.set_power(true);
    r.fake.set_network(NetworkKind::Wifi, Some("cafe-guest"));
    r.secs(130).await;
    assert_eq!(r.requests(), ["travel-full-charge:power.charge.set-limit=100%"]);
    assert_eq!(r.host.log.lock().priorities, [20]);
    let rec = r.records().pop().unwrap();
    assert_eq!(rec.cause.signal.as_deref(), Some("env.wifi.ssid"));
    r.fake.set_network(NetworkKind::None, None);
    r.secs(130).await;
    assert!(r.requests().is_empty());
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_060_display_flapping_faster_than_settle_does_nothing() {
    let r = rig(&state("d", "env.display.external >= 1", "", AWAKE)).await;
    external(&r.fake, false);
    r.secs(4).await;
    r.take();
    for i in 0..10 {
        external(&r.fake, i % 2 == 0);
        r.secs(2).await;
    }
    assert!(r.take().is_empty());
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_060_simultaneous_changes_are_evaluated_once() {
    let r = rig(&state("d", "env.display.external >= 5 or env.display.count >= 5", "", AWAKE)).await;
    let before = r.engine.evaluations();
    external(&r.fake, true);
    r.secs(4).await;
    let once = r.engine.evaluations() - before;
    assert!(once <= 1, "{once}");
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_028_settle_requires_condition_to_hold() {
    let r = rig(&state("s", AC, "settle = \"10s\"", AWAKE)).await;
    r.fake.set_power(true);
    r.secs(9).await;
    r.fake.set_power(false);
    r.secs(5).await;
    assert!(r.ran().is_empty());
    r.fake.set_power(true);
    r.secs(13).await;
    assert_eq!(r.take(), ["s:power.awake.start()"]);
    // 종료에도 같은 시간을 기다린다.
    r.fake.set_power(false);
    r.secs(5).await;
    r.fake.set_power(true);
    r.secs(20).await;
    assert!(r.take().is_empty());
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_020_on_change_fires_for_each_change() {
    let rules = "[[rule]]\nid = \"n\"\nkind = \"event\"\non_change = \"env.power.source\"\ndo = [{ run = \"input.pointer.note\" }]\n";
    let r = rig(rules).await;
    assert!(r.ran().is_empty(), "첫 값은 변화가 아니다");
    r.fake.set_power(true);
    r.secs(3).await;
    r.fake.set_power(false);
    r.secs(3).await;
    assert_eq!(r.ran().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_023_actions_run_in_order_and_stop_or_continue() {
    let run = "{ run = \"input.pointer.note\", args = { value = \"1\" } }, { run = \"power.awake.stop\" }, { run = \"input.pointer.note\", args = { value = \"2\" } }";
    let rules = event("stop", AC, "", run) + &event("go", AC, "on_error = \"continue\"", run);
    let r = rig(&rules).await;
    r.host.fail.lock().insert("power.awake.stop".into());
    r.fake.set_power(true);
    r.secs(3).await;
    let mut ran = r.ran();
    ran.sort();
    assert_eq!(ran, ["go:input.pointer.note(1)", "go:input.pointer.note(2)", "stop:input.pointer.note(1)"]);
    let rec = r.records().into_iter().find(|x| x.rule == "stop").unwrap();
    let results: Vec<_> = rec.actions.iter().map(|a| a.result).collect();
    assert_eq!(results, [ActionResult::Done, ActionResult::Failed, ActionResult::Skipped]);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_024_privileged_action_waits_for_approval_bound_to_args() {
    let charge =
        |v: &str| state("c", AC, "", &format!("{{ run = \"power.charge.set-limit\", args = {{ limit = \"{v}\" }} }}"));
    let r = start(Setup { rules: charge("80%"), ..Default::default() }).await;
    assert_eq!(r.state("c"), RuleState::NeedsApproval);
    assert_eq!(r.engine.status("c").fix, Some(Fix::Approve));
    assert!(matches!(&r.notices()[..], [Notice::NeedsApproval { .. }]));
    r.fake.set_power(true);
    r.secs(3).await;
    assert!(r.ran().is_empty());
    assert_eq!(r.reasons(EventKind::Skipped), ["context.block.approval"]);
    r.host.approved.lock().insert("c:power.charge.set-limit:80%".into());
    r.engine.recheck();
    r.ms(10).await;
    assert_eq!(r.take(), ["c:power.charge.set-limit(80%)"]);
    // 파일에서 인자를 바꾸면 종료한 뒤 다시 승인을 기다린다.
    r.reload(&charge("100%"));
    r.ms(10).await;
    assert_eq!(r.take(), ["undo c:power.charge.set-limit=80%"]);
    assert_eq!(r.state("c"), RuleState::NeedsApproval);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_025_exit_actions_run_after_revert() {
    let rules = state("e", AC, "exit = [{ run = \"input.pointer.note\", args = { value = \"bye\" } }]", AWAKE);
    let r = rig(&rules).await;
    r.fake.set_power(true);
    r.secs(3).await;
    r.take();
    r.fake.set_power(false);
    r.secs(3).await;
    assert_eq!(r.take(), ["undo e:power.awake.start=", "e:input.pointer.note(bye)"]);
}

fn pointer(id: &str, cond: &str, prio: i32, v: &str) -> String {
    let run = format!("{{ run = \"input.pointer.set\", args = {{ value = \"{v}\" }} }}");
    state(id, cond, &format!("priority = {prio}"), &run)
}

/// 잠금과 배터리로 두 조건을 따로 움직인다.
async fn overlap(hi: i32, lo: i32) -> Rig {
    let rules = pointer("a", "env.session.locked", hi, "A") + &pointer("b", "env.battery.percent <= 20", lo, "B");
    let r = rig(&rules).await;
    r.host.log.lock().values.insert("pointer".into(), "base".into());
    r
}

impl Rig {
    async fn a(&self, on: bool) {
        self.fake.with(|w| w.context.locked = Some(on));
        self.fake.emit_system(SystemEvent::ScreenLocked(on));
        self.ms(10).await;
    }
    async fn b(&self, on: bool) {
        self.fake.set_battery(if on { 10.0 } else { 90.0 }, false);
        self.ms(10).await;
    }
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_026_higher_priority_wins_and_next_value_returns() {
    let r = overlap(10, 0).await;
    r.a(true).await;
    r.b(true).await;
    assert_eq!(r.pointer().as_deref(), Some("A"), "낮은 규칙이 덮지 않는다");
    r.a(false).await;
    assert_eq!(r.pointer().as_deref(), Some("B"), "다음 순위의 값이 유효해진다");
    r.b(false).await;
    assert_eq!(r.pointer().as_deref(), Some("base"));
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_026_same_priority_latest_wins_in_any_exit_order() {
    for first_out in ["a", "b"] {
        let r = overlap(0, 0).await;
        r.a(true).await;
        r.b(true).await;
        assert_eq!(r.pointer().as_deref(), Some("B"));
        if first_out == "a" {
            r.a(false).await;
            assert_eq!(r.pointer().as_deref(), Some("B"));
            r.b(false).await;
        } else {
            r.b(false).await;
            assert_eq!(r.pointer().as_deref(), Some("A"));
            r.a(false).await;
        }
        assert_eq!(r.pointer().as_deref(), Some("base"), "{first_out}");
    }
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_025_plain_undo_is_skipped_after_another_run_on_the_target() {
    let rules = pointer("a", "env.session.locked", 0, "A")
        + &event("e", "env.battery.percent <= 20", "", "{ run = \"input.pointer.note\" }");
    let r = rig(&rules).await;
    r.a(true).await;
    r.b(true).await;
    r.a(false).await;
    assert_eq!(r.pointer().as_deref(), Some("A"));
    assert_eq!(r.records().last().unwrap().actions[0].result, ActionResult::Changed);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_067_user_change_makes_the_rule_yield_until_next_entry() {
    let r = rig(&state("s", AC, "", AWAKE)).await;
    r.fake.set_power(true);
    r.secs(3).await;
    r.take();
    r.user_runs("power.awake.stop");
    r.secs(60).await;
    assert!(r.ran().is_empty(), "조건이 참인 동안 다시 켜지 않는다");
    assert_eq!(r.count(EventKind::Yielded), 1);
    r.fake.set_power(false);
    r.secs(3).await;
    r.take();
    r.fake.set_power(true);
    r.secs(3).await;
    assert_eq!(r.take(), ["s:power.awake.start()"]);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_067_yielded_value_is_not_reverted() {
    let r = rig(&pointer("a", "env.session.locked", 0, "A")).await;
    r.a(true).await;
    r.host.log.lock().values.insert("pointer".into(), "user".into());
    r.user_runs("input.pointer.set");
    r.ms(10).await;
    r.a(false).await;
    assert_eq!(r.pointer().as_deref(), Some("user"));
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_027_disable_exits_and_returns_after_duration() {
    let r = rig(&state("s", AC, "", AWAKE)).await;
    r.fake.set_power(true);
    r.secs(3).await;
    r.take();
    r.engine.disable_rule_for("s", 600);
    r.ms(10).await;
    assert_eq!(r.take(), ["undo s:power.awake.start="]);
    assert_eq!(r.state("s"), RuleState::Off);
    r.secs(590).await;
    assert!(r.ran().is_empty());
    r.secs(15).await;
    assert_eq!(r.take(), ["s:power.awake.start()"]);
    // 파일에서 끄면 종료하고 그대로 있다.
    r.reload(&state("s", AC, "enabled = false", AWAKE));
    r.secs(5).await;
    assert_eq!(r.take(), ["undo s:power.awake.start="]);
    assert_eq!(r.state("s"), RuleState::Off);
}

const BYE: &str = "exit = [{ run = \"input.pointer.note\", args = { value = \"bye\" } }]";

/// 조건이 거짓이 될 때뿐 아니라 끄거나, 고치거나, 막혀서 내려갈 때도 종료 액션까지 한다.
#[tokio::test(start_paused = true)]
async fn fr_ctx_027_turning_off_runs_the_exit_actions() {
    let gone = ["undo e:power.awake.start=", "e:input.pointer.note(bye)"];
    let rules = state("e", AC, BYE, AWAKE);
    let r = rig(&rules).await;
    r.fake.set_power(true);
    r.secs(3).await;
    r.take();
    r.engine.disable_rule_for("e", 60);
    r.ms(10).await;
    assert_eq!(r.take(), gone, "끔");
    r.secs(65).await;
    assert_eq!(r.take(), ["e:power.awake.start()"]);
    r.reload(&state("e", AC, &format!("priority = 3\n{BYE}"), AWAKE));
    r.ms(10).await;
    assert_eq!(r.take()[..2], gone, "고침");
    r.secs(5).await;
    r.take();
    r.host.off_modules.lock().insert("power".into());
    r.engine.recheck();
    r.ms(10).await;
    assert_eq!(r.take(), gone, "막힘");
    // 진입하지 않은 규칙은 종료 처리도 없다.
    let r = rig(&rules).await;
    r.engine.disable_rule_for("e", 60);
    r.ms(10).await;
    assert!(r.take().is_empty());
}

/// 되돌리기가 사용자의 값을 보고 물러났으면 되돌렸다고 적지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_ctx_067_skipped_revert_is_not_recorded_as_done() {
    let r = rig(&pointer("a", "env.session.locked", 0, "A")).await;
    r.a(true).await;
    r.host.log.lock().values.insert("pointer".into(), "silent".into());
    r.a(false).await;
    assert_eq!(r.pointer().as_deref(), Some("silent"));
    let exit = r.records().into_iter().find(|x| x.event == EventKind::Exited).unwrap();
    assert_eq!(exit.actions[0].result, ActionResult::Changed);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_029_030_blocked_rules_show_state_reason_and_fix() {
    let rules = [
        state("lid", "env.lid.closed", "", AWAKE),
        state("ssid", "env.wifi.ssid == 'x'", "", AWAKE),
        state("mod", "launcher.palette.visible", "", AWAKE),
        state("bad", "env.power.sorce == 'ac'", "", AWAKE),
        state("nocmd", AC, "", "{ run = \"nope.x.y\" }"),
    ];
    let r = start(Setup {
        rules: rules.concat(),
        pro: true,
        prepare: |f| {
            f.with(|w| w.lid_closed = None);
            let remedy = Remedy::GrantPermission(Permission::Location);
            f.set_capability("ssid", Capability::blocked("pal.network.location", remedy));
        },
        ..Default::default()
    })
    .await;
    let s = |id: &str| r.engine.status(id);
    assert_eq!(
        (s("lid").state, s("lid").reason.unwrap().key.as_str()),
        (RuleState::SignalUnavailable, "context.signal.no_lid")
    );
    assert_eq!(s("ssid").fix, Some(Fix::Permission(Permission::Location)));
    assert_eq!(s("bad").state, RuleState::Error);
    assert_eq!(s("nocmd").reason.unwrap().key, "context.rule.issue.unknown_command");
    assert_eq!(s("mod").state, RuleState::Idle);
    r.host.off_modules.lock().insert("launcher".into());
    r.engine.recheck();
    r.ms(10).await;
    assert_eq!(s("mod").fix, Some(Fix::EnableModule("launcher".into())));
    r.host.off_modules.lock().insert("power".into());
    r.engine.recheck();
    r.ms(10).await;
    assert_eq!(s("mod").state, RuleState::ModuleOff);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_030_permission_revoked_exits_then_blocks() {
    let r = rig(&state("w", "env.wifi.ssid == 'home'", "", AWAKE)).await;
    r.fake.set_network(NetworkKind::Wifi, Some("home"));
    r.secs(6).await;
    assert_eq!(r.take(), ["w:power.awake.start()"]);
    let remedy = Remedy::GrantPermission(Permission::Location);
    r.fake.set_capability("ssid", Capability::blocked("pal.network.location", remedy));
    r.fake.set_network(NetworkKind::Wifi, Some("home"));
    r.ms(10).await;
    assert_eq!(r.take(), ["undo w:power.awake.start="]);
    assert_eq!(r.state("w"), RuleState::SignalUnavailable);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_032_default_keeps_rule_alive_when_signal_is_unavailable() {
    let r = start(Setup {
        rules: state("w", "env.wifi.ssid ?? '' == ''", "", AWAKE),
        prepare: |f| {
            let remedy = Remedy::GrantPermission(Permission::Location);
            f.set_capability("ssid", Capability::blocked("pal.network.location", remedy));
        },
        ..Default::default()
    })
    .await;
    assert_eq!(r.take(), ["w:power.awake.start()"]);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_004_only_referenced_groups_are_watched_and_permission_is_asked_once() {
    let r = start(Setup {
        rules: state("s", AC, "", AWAKE),
        prepare: |f| {
            let remedy = Remedy::GrantPermission(Permission::Location);
            f.set_capability("ssid", Capability::blocked("pal.network.location", remedy));
        },
        ..Default::default()
    })
    .await;
    assert_eq!(r.engine.watched_groups().into_iter().collect::<Vec<_>>(), [Group::Power]);
    assert_eq!(r.fake.peripheral_watchers(PeripheralKind::Usb), 0);
    assert!(r.host.log.lock().asked.is_empty());
    let two = state("s", AC, "", AWAKE)
        + &state("w", "env.wifi.ssid == 'x'", "", AWAKE)
        + &state("u", "env.usb.devices contains 'a'", "", AWAKE);
    r.reload(&two);
    r.ms(10).await;
    r.reload(&(two + "\n"));
    r.engine.recheck();
    r.ms(10).await;
    assert_eq!(r.host.log.lock().asked, [Permission::Location]);
    assert_eq!(r.fake.peripheral_watchers(PeripheralKind::Usb), 1);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_003_005_module_signal_and_registered_boundaries() {
    let r =
        start(Setup { rules: state("cpu", "monitor.cpu.percent > 80", "", AWAKE), pro: true, ..Default::default() })
            .await;
    // 경계 80과 여유 폭 3.
    assert_eq!(r.bus.boundaries("monitor.cpu.percent"), Some(Bounds::At(vec![77.0, 80.0])));
    assert_eq!(r.bus.boundaries("monitor.memory.percent"), None);
    let before = r.engine.evaluations();
    for v in [10.0, 40.0, 60.0, 75.0] {
        r.bus.set("monitor.cpu.percent", serde_json::json!(v));
        r.ms(5).await;
    }
    assert!(r.engine.evaluations() - before <= 1, "경계 안의 변화는 평가하지 않는다");
    r.bus.set("monitor.cpu.percent", serde_json::json!(85.0));
    r.ms(5).await;
    assert_eq!(r.take(), ["cpu:power.awake.start()"]);
    r.reload("");
    r.ms(5).await;
    assert_eq!(r.bus.boundaries("monitor.cpu.percent"), None);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_033_manual_run_ignores_condition_and_does_not_hold() {
    let r = rig(&state("s", AC, "", AWAKE)).await;
    let (rec, undos) = r.engine.run_now("s").await.unwrap();
    assert_eq!((rec.event, undos.len()), (EventKind::Manual, 1));
    assert_eq!(r.take(), ["s:power.awake.start()"]);
    r.fake.set_power(true);
    r.secs(3).await;
    r.fake.set_power(false);
    r.secs(3).await;
    // 되돌린 것은 진입한 실행 하나뿐이다.
    assert_eq!(r.take(), ["s:power.awake.start()", "undo s:power.awake.start="]);
    assert!(r.engine.run_now("nope").await.is_none());
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_034_time_rules_wake_only_at_boundaries() {
    let r = rig(&state("night", "env.time.clock in 22:00..07:00", "", AWAKE)).await;
    let before = r.engine.evaluations();
    r.secs(10 * 3600 - 60).await;
    assert_eq!(r.engine.evaluations(), before);
    assert!(r.ran().is_empty());
    r.secs(61).await;
    assert_eq!(r.take(), ["night:power.awake.start()"]);
    r.secs(9 * 3600).await;
    assert_eq!(r.take(), ["undo night:power.awake.start="]);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_034_clock_jump_and_weekday_are_reevaluated() {
    let rules = state("sat", "env.time.weekday == 'sat'", "", AWAKE);
    let r = rig(&rules).await;
    r.clock.jump(5 * 86_400);
    r.fake.clock_changed();
    r.ms(10).await;
    assert_eq!(r.take(), ["sat:power.awake.start()"]);
    r.secs(12 * 3600 + 2).await;
    assert_eq!(r.take(), ["undo sat:power.awake.start="]);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_005_idle_wakes_at_threshold_and_on_next_input() {
    let r = rig(&state("idle", "env.idle.duration >= 10m", "", AWAKE)).await;
    r.fake.with(|w| w.idle_seconds = 600.0);
    r.secs(601).await;
    assert_eq!(r.take(), ["idle:power.awake.start()"]);
    r.fake.user_activity();
    r.ms(10).await;
    assert_eq!(r.take(), ["undo idle:power.awake.start="]);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_005_engine_sleeps_when_nothing_changes() {
    let r = spec_rig().await;
    let before = r.engine.wakeups();
    r.secs(600).await;
    assert_eq!(r.engine.wakeups(), before);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_036_free_limit_blocks_later_rules_in_file_order() {
    let rules: Vec<_> =
        (1..=7).map(|i| state(&format!("r{i}"), AC, if i == 2 { "enabled = false" } else { "" }, AWAKE)).collect();
    let r = rig(&rules.concat()).await;
    assert_eq!(r.state("r6"), RuleState::Idle);
    assert_eq!(r.state("r7"), RuleState::TierLimit);
    assert_eq!(r.engine.status("r7").fix, Some(Fix::Upgrade));
    assert!(r.engine.over_limit_if_enabled("r2"));
    r.fake.set_power(true);
    r.secs(3).await;
    assert_eq!(r.ran().len(), 5);
    assert_eq!(r.reasons(EventKind::Skipped), ["context.block.limit"]);
    *r.host.pro.lock() = true;
    r.engine.recheck();
    r.ms(10).await;
    assert_eq!(r.state("r7"), RuleState::Applied);
    assert!(!r.engine.over_limit_if_enabled("r2"));
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_048_menubar_and_pro_commands_need_pro() {
    let rules = state("m", AC, "", "{ run = \"menubar.items.show\" }")
        + &state("p", AC, "", "{ run = \"monitor.report.make\" }");
    let r = rig(&rules).await;
    assert_eq!((r.state("m"), r.state("p")), (RuleState::TierLimit, RuleState::TierLimit));
    *r.host.pro.lock() = true;
    r.engine.recheck();
    r.ms(10).await;
    assert_eq!((r.state("m"), r.state("p")), (RuleState::Idle, RuleState::Idle));
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_062_mutual_trigger_stops_at_depth_and_pauses_both() {
    let rules = event("ping", "launcher.clipboard.paused", "name = \"핑\"", "{ run = \"launcher.clipboard.resume\" }")
        + &event("pong", "not launcher.clipboard.paused", "name = \"퐁\"", "{ run = \"launcher.clipboard.pause\" }");
    let r = rig(&rules).await;
    r.bus.set("launcher.clipboard.paused", serde_json::json!(false));
    r.ms(10).await;
    r.bus.set("launcher.clipboard.paused", serde_json::json!(true));
    r.secs(5).await;
    assert_eq!(r.ran().len(), 4);
    assert_eq!((r.state("ping"), r.state("pong")), (RuleState::LoopPaused, RuleState::LoopPaused));
    let Some(Notice::LoopPaused { names }) = r.notices().pop() else { panic!("알림이 없다") };
    assert!(names.contains(&"핑".to_string()) && names.contains(&"퐁".to_string()));
    let rec = r.records().into_iter().find(|x| x.event == EventKind::LoopPaused).unwrap();
    let text = format!("{:?}", rec.reason);
    assert!(text.contains("핑") && text.contains("퐁"));
    // 사용자가 다시 켤 때까지 멈춰 있다.
    r.secs(600).await;
    assert_eq!(r.ran().len(), 4);
    assert!(r.engine.resume_rule("ping"));
    r.ms(10).await;
    assert_eq!(r.state("ping"), RuleState::Idle);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_063_too_many_runs_in_a_window_pause_the_rule() {
    let r = rig(&state("s", "env.session.locked", "", AWAKE)).await;
    for i in 0..5 {
        r.a(true).await;
        r.a(false).await;
        r.secs(3).await;
        assert_eq!(r.state("s"), RuleState::Idle, "{i}");
    }
    r.a(true).await;
    assert_eq!(r.state("s"), RuleState::LoopPaused);
    assert_eq!(r.count(EventKind::Entered), 5);
    assert!(r.host.log.lock().saved["loop_paused"].get("s").is_some(), "재시작 뒤에도 멈춰 있다");
    // 넉넉한 간격이면 멈추지 않는다.
    let r = rig(&state("s", "env.session.locked", "", AWAKE)).await;
    for _ in 0..10 {
        r.a(true).await;
        r.a(false).await;
        r.secs(15).await;
    }
    assert_eq!(r.count(EventKind::Entered), 10);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_065_startup_enters_state_rules_but_not_events() {
    let rules = state("s", AC, "", AWAKE)
        + &event("e", AC, "", "{ run = \"input.pointer.note\", args = { value = \"e\" } }")
        + &event("x", AC, "at_startup = true", "{ run = \"input.pointer.note\", args = { value = \"x\" } }");
    let r = start(Setup { rules, prepare: |f| f.set_power(true), ..Default::default() }).await;
    let mut ran = r.take();
    ran.sort();
    assert_eq!(ran, ["s:power.awake.start()", "x:input.pointer.note(x)"]);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_066_wake_waits_and_keeps_state_rules() {
    let r = rig(&state("d", "env.display.external >= 1", "", AWAKE)).await;
    external(&r.fake, true);
    r.secs(4).await;
    r.take();
    r.fake.emit_system(SystemEvent::WillSleep);
    external(&r.fake, false);
    r.secs(3600).await;
    r.fake.emit_system(SystemEvent::DidWake);
    r.secs(2).await;
    external(&r.fake, true);
    r.secs(10).await;
    assert!(r.take().is_empty(), "원래 구성으로 돌아왔으면 아무 일도 없다");
    // 돌아오지 않으면 기다린 뒤 보통의 변화로 처리한다.
    r.fake.emit_system(SystemEvent::WillSleep);
    external(&r.fake, false);
    r.fake.emit_system(SystemEvent::DidWake);
    r.ms(2900).await;
    assert!(r.ran().is_empty());
    r.ms(200).await;
    assert_eq!(r.take(), ["undo d:power.awake.start="]);
}

/// 자거나 깨어나는 동안 신호를 읽을 수 없게 되어도 보유를 놓지 않는다.
#[tokio::test(start_paused = true)]
async fn fr_ctx_066_unavailable_signal_during_sleep_keeps_the_rule() {
    let r = rig(&state("w", "env.wifi.ssid == 'home'", "", AWAKE)).await;
    r.fake.set_network(NetworkKind::Wifi, Some("home"));
    r.secs(6).await;
    assert_eq!(r.take(), ["w:power.awake.start()"]);
    let gone = || Capability::blocked("pal.network.location", Remedy::GrantPermission(Permission::Location));
    r.fake.emit_system(SystemEvent::WillSleep);
    r.fake.set_capability("ssid", gone());
    r.fake.set_network(NetworkKind::Wifi, None);
    r.engine.recheck();
    r.secs(600).await;
    assert!(r.ran().is_empty(), "자는 동안");
    r.fake.emit_system(SystemEvent::DidWake);
    r.secs(1).await;
    r.fake.set_capability("ssid", Capability::Available(()));
    r.fake.set_network(NetworkKind::Wifi, Some("home"));
    r.secs(10).await;
    assert!(r.take().is_empty(), "깨어난 뒤 돌아왔으면 그대로다");
    // 깨어난 뒤에도 쓸 수 없으면 그때 내린다.
    r.fake.emit_system(SystemEvent::WillSleep);
    r.fake.set_capability("ssid", gone());
    r.fake.set_network(NetworkKind::Wifi, None);
    r.fake.emit_system(SystemEvent::DidWake);
    r.secs(10).await;
    assert_eq!(r.take(), ["undo w:power.awake.start="]);
    assert_eq!(r.state("w"), RuleState::SignalUnavailable);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_068_engine_pause_and_safe_mode() {
    let rules = state("s", AC, "", AWAKE) + &event("e", AC, "", "{ run = \"input.pointer.note\" }");
    let r = rig(&rules).await;
    assert!(r.engine.toggle_pause(Some(60)));
    assert_eq!(r.bus.get("context.engine.paused"), Some(serde_json::json!(true)));
    r.fake.set_power(true);
    r.secs(3).await;
    assert!(r.ran().is_empty());
    assert_eq!(r.reasons(EventKind::Skipped), ["context.skip.engine_paused"; 2]);
    // 기간이 끝나면 상태 규칙은 지금 조건대로 진입한다. 지나간 이벤트는 되살리지 않는다.
    r.secs(60).await;
    assert_eq!(r.take(), ["s:power.awake.start()"]);
    assert!(!r.engine.is_paused());

    let r = start(Setup {
        rules,
        safe_mode: true,
        profiles: SPEC_PROFILES.into(),
        saved: Saved(
            [("profiles".to_string(), serde_json::json!([{"profile": "wide", "owner": "manual", "seq": 1}]))].into(),
        ),
        prepare: |f| f.set_power(true),
        ..Default::default()
    })
    .await;
    r.secs(10).await;
    assert!(r.ran().is_empty());
    assert_eq!(r.host.log.lock().layers.last().unwrap().len(), 0, "수동 프로필도 적용하지 않는다");
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_069_slow_action_times_out_without_blocking_others() {
    let rules = event("slow", AC, "", "{ run = \"power.awake.stop\" }, { run = \"input.pointer.note\" }")
        + &state("s", AC, "", AWAKE);
    let r = rig(&rules).await;
    r.host.slow.lock().insert("power.awake.stop".into(), Duration::from_secs(60));
    r.fake.set_power(true);
    r.secs(3).await;
    assert_eq!(r.ran(), ["s:power.awake.start()"], "다른 규칙은 기다리지 않는다");
    r.secs(10).await;
    let rec = r.records().into_iter().find(|x| x.rule == "slow").unwrap();
    assert_eq!(rec.actions[0].detail.as_ref().unwrap().key, "context.action.timeout");
    assert_eq!(rec.actions[1].result, ActionResult::Skipped);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_069_condition_ending_during_entry_exits_after_entry_completes() {
    let rules = state("s", "env.session.locked", "", &format!("{{ run = \"input.pointer.note\" }}, {AWAKE}"));
    let r = rig(&rules).await;
    r.host.slow.lock().insert("input.pointer.note".into(), Duration::from_secs(2));
    r.a(true).await;
    r.a(false).await;
    r.secs(3).await;
    assert_eq!(r.ran(), ["s:input.pointer.note()", "s:power.awake.start()", "undo s:power.awake.start="]);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_070_every_run_has_cause_values_and_results() {
    let r = rig(&state("s", "env.power.source == 'ac' and env.battery.percent > 50", "", AWAKE)).await;
    r.fake.set_power(true);
    r.secs(3).await;
    let rec = r.records().pop().unwrap();
    assert_eq!((rec.event, rec.ts), (EventKind::Entered, NOON + 2));
    assert_eq!(rec.cause.signal.as_deref(), Some("env.power.source"));
    assert_eq!((rec.cause.from.as_deref(), rec.cause.to.as_deref()), (Some("'battery'"), Some("'ac'")));
    let values: Vec<_> = rec.values.iter().map(|(k, v)| (k.as_str(), v.as_deref().unwrap())).collect();
    assert_eq!(values, [("env.battery.percent", "90"), ("env.power.source", "'ac'")]);
    assert_eq!((rec.actions[0].command.as_str(), rec.actions[0].result), ("power.awake.start", ActionResult::Done));
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_074_dry_run_records_without_running() {
    for (extra, global) in [("dry_run = true", false), ("", true)] {
        let r = start(Setup {
            rules: state("s", AC, extra, AWAKE) + &event("e", AC, extra, "{ run = \"input.pointer.note\" }"),
            settings: Settings { dry_run: global, ..Default::default() },
            ..Default::default()
        })
        .await;
        r.fake.set_power(true);
        r.secs(3).await;
        r.fake.set_power(false);
        r.secs(3).await;
        assert!(r.ran().is_empty());
        let recs = r.records();
        assert_eq!(recs.iter().filter(|x| x.actions.iter().any(|a| a.result == ActionResult::WouldRun)).count(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_075_repeated_failures_notify_once_until_success() {
    let r = rig(&event("e", "env.session.locked", "", "{ run = \"input.pointer.note\" }")).await;
    let failed = |r: &Rig| r.notices().iter().filter(|n| matches!(n, Notice::Failed { .. })).count();
    r.host.fail.lock().insert("input.pointer.note".into());
    for _ in 0..3 {
        r.a(true).await;
        r.a(false).await;
        r.secs(3).await;
    }
    assert_eq!((failed(&r), r.count(EventKind::Fired)), (1, 3));
    r.host.fail.lock().clear();
    r.a(true).await;
    r.a(false).await;
    r.secs(3).await;
    r.host.fail.lock().insert("input.pointer.note".into());
    r.a(true).await;
    assert_eq!(failed(&r), 2);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_041_manual_profile_expires_and_is_saved() {
    let r = start(Setup { profiles: SPEC_PROFILES.into(), ..Default::default() }).await;
    use x_context::profiles::Owner;
    r.engine.activate_profile("넓은 화면", Owner::Manual, Some(120)).unwrap();
    r.engine.activate_profile("low-power", Owner::Rule("x".into()), None).unwrap();
    assert!(r.engine.activate_profile("없음", Owner::Manual, None).is_none());
    assert_eq!(r.host.log.lock().layers.last().unwrap(), &["low-power", "wide"], "낮은 것부터");
    let saved = r.host.log.lock().saved["profiles"].clone();
    assert_eq!(saved.as_array().unwrap().len(), 1, "규칙이 켠 것은 저장하지 않는다");
    let again = start(Setup {
        profiles: SPEC_PROFILES.into(),
        saved: Saved([("profiles".to_string(), saved)].into()),
        ..Default::default()
    })
    .await;
    assert_eq!(again.engine.active_profiles()[0].id, "wide");
    r.secs(121).await;
    assert_eq!(r.host.log.lock().layers.last().unwrap(), &["low-power"]);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_055_editing_an_applied_rule_exits_then_reenters_and_leaves_others() {
    let r = start(Setup {
        rules: state("s", AC, "", AWAKE) + &state("t", AC, "", AWAKE),
        prepare: |f| f.set_power(true),
        ..Default::default()
    })
    .await;
    r.take();
    // 순서만 바뀐 규칙은 건드리지 않는다.
    r.reload(&(state("t", AC, "", AWAKE) + &state("s", AC, "name = \"새 이름\"", AWAKE)));
    r.ms(10).await;
    assert_eq!(r.take(), ["undo s:power.awake.start=", "s:power.awake.start()"]);
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_009_signals_can_be_read_without_rules() {
    let r = rig("").await;
    assert_eq!(r.engine.read_signal("env.power.source").unwrap().unwrap().to_string(), "'battery'");
    assert!(r.engine.read_signal("env.no.such").is_err());
    assert!(r.engine.watched_groups().is_empty());
}

#[tokio::test(start_paused = true)]
async fn fr_ctx_002_all_env_signals_are_readable_on_a_full_device() {
    let r = start(Setup {
        prepare: |f| {
            f.set_running_apps(&["a", "b"]);
            f.set_focus(Some(true));
            f.set_audio_output(Some("AirPods"));
            f.with(|w| w.lid_closed = Some(false));
        },
        ..Default::default()
    })
    .await;
    for s in x_context::catalog::ENV_SIGNALS {
        let v = r.engine.read_signal(s.id).unwrap_or_else(|e| panic!("{}: {e:?}", s.id));
        assert!(v.is_some(), "{}", s.id);
    }
}
