//! 메뉴바 모듈 동작 (specs/03). 모두 가짜 PAL 위에서 돈다.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use serde_json::json;
use x_core::store::{Ledger, MemoryStore, StateStore};
use x_core::*;
use x_mod_menubar::MenubarModule;
use x_pal::*;
use x_pal_fake::Fake;

const ITEM: &str = "item";

async fn sections(f: &Fake) -> T {
    start(f, Opts { config: SECTIONS, ..Default::default() }).await
}

async fn nap(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

fn unavailable(r: CmdResult) -> bool {
    matches!(r, Err(CommandError::Unavailable { .. }))
}

fn all_visible(t: &T) -> bool {
    t.visible().len() == t.fake.bar(|b| b.items.len()) && !t.fake.bar(|b| b.divider || b.always_divider)
}

// ───────────── 구역 ─────────────

#[tokio::test]
async fn fr_mnb_020_sections_hide_assigned_items() {
    let f = fake();
    let t = sections(&f).await;
    assert_eq!(t.state(), "active");
    assert_eq!(t.visible(), ["com.a#0", "com.clock#0"]);
    assert_eq!(t.signal("menubar.items.count"), json!(3), "잠긴 항목은 세지 않는다");
    assert_eq!(t.signal("menubar.items.hidden-count"), json!(2));
}

#[tokio::test]
async fn fr_mnb_005_divider_exists_only_while_managing() {
    let f = fake();
    let t = start(&f, Opts::default()).await;
    assert_eq!(t.state(), "off");
    assert!(all_visible(&t) && f.bar(|b| b.plans.is_empty()));
    t.set("menubar.manage_others", "true").await;
    assert!(f.bar(|b| b.divider && !b.always_divider), "단순 모드는 구분선 하나");
    t.set("menubar.manage_others", "false").await;
    assert!(all_visible(&t));
}

#[tokio::test]
async fn fr_mnb_023_editor_drag_moves_item_and_saves() {
    let f = fake();
    let t = sections(&f).await;
    t.run("menubar.layout.edit", &[]).await.unwrap();
    let ed = t.view("menubar.editor");
    assert_eq!(ed["editable"], json!(true));
    assert_eq!(ed["zones"].as_array().unwrap().len(), 3);
    t.intent("menubar.editor", json!({"action": "place", "id": "com.a#0", "section": "hidden", "index": 0})).await;
    assert!(!t.shows("com.a"), "곧바로 반영된다");
    let saved = t.core.config.lock()["menubar"]["items"].to_string();
    assert!(saved.contains("com.a"), "{saved}");
}

#[tokio::test]
async fn fr_mnb_024_new_item_stays_shown_unless_configured() {
    let f = fake();
    let t = sections(&f).await;
    let add = |app: &str| {
        let item = f.bar(|b| BarItem { key: ItemKey::new(app, "0"), locked: false, ..b.items[0].clone() });
        f.bar(|b| b.items.insert(0, item));
        f.emit_bar(BarEvent::ItemsChanged);
    };
    add("com.new");
    t.until("새 항목", |t| t.signal("menubar.items.count") == json!(4)).await;
    assert!(t.shows("com.new"));
    t.set("menubar.new_item_section", "'hidden'").await;
    assert!(!t.shows("com.new"));
}

#[tokio::test]
async fn fr_mnb_026_locked_items_cannot_move() {
    let f = fake();
    let t = sections(&f).await;
    let r = t.run("menubar.item.set-section", &[(ITEM, json!("com.clock#0")), ("section", json!("hidden"))]).await;
    assert!(matches!(r, Err(CommandError::InvalidArg { .. })));
    t.run("menubar.layout.edit", &[]).await.unwrap();
    let ed = t.view("menubar.editor").to_string();
    assert!(ed.contains("\"locked\":true"));
    assert!(ed.contains("\"id\":\"x\""), "X 아이콘도 잠금으로 보인다");
    let r = t.run("menubar.item.set-section", &[(ITEM, json!("x")), ("section", json!("hidden"))]).await;
    assert!(r.is_err());
}

#[tokio::test]
async fn fr_mnb_027_relaunched_item_is_hidden_again_within_500ms() {
    let f = fake();
    let t = sections(&f).await;
    let vpn = f.bar(|b| {
        let i = b.items.iter().position(|i| i.key.app == "com.vpn").unwrap();
        b.items.remove(i)
    });
    f.emit_bar(BarEvent::ItemsChanged);
    t.until("사라짐", |t| t.signal("menubar.items.count") == json!(2)).await;
    f.bar(|b| {
        b.hidden.clear();
        b.items.push(BarItem { zone: Zone::Shown, ..vpn });
    });
    assert!(t.shows("com.vpn"));
    let at = Instant::now();
    f.emit_bar(BarEvent::ItemsChanged);
    t.until("다시 숨김", |t| !t.shows("com.vpn")).await;
    assert!(at.elapsed() < Duration::from_millis(500), "{:?}", at.elapsed());
}

#[tokio::test]
async fn set_section_undo_returns_to_previous_zone() {
    let f = fake();
    let t = sections(&f).await;
    let d = t.run("menubar.item.set-section", &[(ITEM, json!("com.a#0")), ("section", json!("hidden"))]).await.unwrap();
    assert!(!t.shows("com.a"));
    (d.undo.unwrap().run)().await.unwrap();
    assert!(t.shows("com.a"));
}

#[tokio::test]
async fn simple_mode_moves_without_writing_config() {
    let f = fake();
    let t = start(&f, Opts { config: "manage_others=true", ..Default::default() }).await;
    t.run("menubar.item.set-section", &[(ITEM, json!("com.a#0")), ("section", json!("hidden"))]).await.unwrap();
    assert!(!t.shows("com.a"));
    assert!(t.core.config.lock()["menubar"].get("items").is_none());
    let r = t.run("menubar.item.set-section", &[(ITEM, json!("com.a#0")), ("section", json!("always-hidden"))]).await;
    assert!(matches!(r, Err(CommandError::InvalidArg { .. })));
}

// ───────────── 드러내기 ─────────────

#[tokio::test]
async fn fr_mnb_030_toggle_reveals_and_hides() {
    let f = fake();
    let t = sections(&f).await;
    t.run("menubar.hidden.toggle", &[]).await.unwrap();
    assert!(t.shows("com.vpn") && !t.shows("com.mic"), "항상 숨김은 그대로다");
    assert_eq!(t.signal("menubar.hidden.revealed"), json!(true));
    t.run("menubar.hidden.toggle", &[]).await.unwrap();
    assert!(!t.shows("com.vpn"));
    assert!(t.rec.huds.lock().is_empty(), "결과가 눈에 보이므로 HUD가 없다");
}

#[tokio::test]
async fn fr_mnb_031_divider_click_toggles() {
    let f = fake();
    let t = sections(&f).await;
    f.emit_bar(BarEvent::DividerClicked(ClickMods::default()));
    t.until("드러남", |t| t.shows("com.vpn")).await;
    f.emit_bar(BarEvent::DividerClicked(ClickMods::default()));
    t.until("숨음", |t| !t.shows("com.vpn")).await;
}

#[tokio::test]
async fn fr_mnb_032_empty_click_respects_setting() {
    let f = fake();
    let t = sections(&f).await;
    let click = BarEvent::Pointer(BarPointer::Click(ClickMods::default()));
    f.emit_bar(click.clone());
    t.until("드러남", |t| t.shows("com.vpn")).await;
    t.run("menubar.hidden.hide", &[]).await.unwrap();
    t.set("menubar.reveal.on_click", "false").await;
    f.emit_bar(click);
    nap(80).await;
    assert!(!t.shows("com.vpn"));
}

#[tokio::test]
async fn fr_mnb_033_hover_waits_for_delay() {
    let f = fake();
    let t = sections(&f).await;
    t.set("menubar.reveal.on_hover", "true").await;
    t.set("menubar.reveal.hover_delay_ms", "150").await;
    let enter = BarEvent::Pointer(BarPointer::Enter { empty: true });
    f.emit_bar(enter.clone());
    nap(30).await;
    f.emit_bar(BarEvent::Pointer(BarPointer::Leave));
    nap(250).await;
    assert!(!t.shows("com.vpn"), "스쳐 지나가면 드러내지 않는다");
    f.emit_bar(enter);
    t.until("드러남", |t| t.shows("com.vpn")).await;
}

#[tokio::test]
async fn fr_mnb_034_scroll_reveals_and_reverse_hides() {
    let f = fake();
    let t = sections(&f).await;
    f.emit_bar(BarEvent::Pointer(BarPointer::Scroll(3.0)));
    nap(60).await;
    assert!(!t.shows("com.vpn"), "기본은 꺼짐");
    t.set("menubar.reveal.on_scroll", "true").await;
    f.emit_bar(BarEvent::Pointer(BarPointer::Scroll(3.0)));
    t.until("드러남", |t| t.shows("com.vpn")).await;
    f.emit_bar(BarEvent::Pointer(BarPointer::Scroll(-3.0)));
    t.until("숨음", |t| !t.shows("com.vpn")).await;
}

#[tokio::test]
async fn fr_mnb_035_rehide_pauses_while_pointer_or_menu_is_active() {
    let f = fake();
    let t = sections(&f).await;
    t.set("menubar.reveal.rehide_after", "'1s'").await;
    t.run("menubar.hidden.show", &[]).await.unwrap();
    f.emit_bar(BarEvent::Pointer(BarPointer::Enter { empty: false }));
    nap(1300).await;
    assert!(t.shows("com.vpn"), "포인터가 메뉴바 위에 있다");
    f.emit_bar(BarEvent::MenuOpened(ItemKey::new("com.vpn", "0")));
    f.emit_bar(BarEvent::Pointer(BarPointer::Leave));
    nap(1300).await;
    assert!(t.shows("com.vpn"), "메뉴가 열려 있다");
    f.emit_bar(BarEvent::MenuClosed(ItemKey::new("com.vpn", "0")));
    t.until("다시 숨음", |t| !t.shows("com.vpn")).await;
}

#[tokio::test]
async fn fr_mnb_035_zero_never_rehides_and_bad_duration_fails() {
    let f = fake();
    let t = sections(&f).await;
    t.set("menubar.reveal.rehide_after", "'0s'").await;
    assert!(t.run("menubar.hidden.show", &[("duration", json!(0))]).await.is_err());
    t.run("menubar.hidden.show", &[]).await.unwrap();
    nap(300).await;
    assert!(t.shows("com.vpn"));
    t.run("menubar.hidden.show", &[("duration", json!(1))]).await.unwrap();
    t.until("지정한 시간 뒤 숨음", |t| !t.shows("com.vpn")).await;
}

#[tokio::test]
async fn fr_mnb_036_modifier_or_command_reveals_always_hidden() {
    let f = fake();
    let t = sections(&f).await;
    t.run("menubar.always-hidden.toggle", &[]).await.unwrap();
    assert!(t.shows("com.mic"));
    t.run("menubar.always-hidden.toggle", &[]).await.unwrap();
    assert!(!t.shows("com.mic"));
    f.emit_bar(BarEvent::DividerClicked(ClickMods { alt: true, shift: false }));
    t.until("⌥ 클릭", |t| t.shows("com.mic")).await;
}

#[tokio::test]
async fn fr_mnb_037_app_switch_hides_again() {
    let f = fake();
    let t = sections(&f).await;
    t.run("menubar.hidden.show", &[]).await.unwrap();
    f.activate("com.other");
    t.until("앱 전환", |t| !t.shows("com.vpn")).await;
    t.set("menubar.reveal.rehide_on_app_switch", "false").await;
    t.run("menubar.hidden.show", &[]).await.unwrap();
    f.activate("com.third");
    nap(80).await;
    assert!(t.shows("com.vpn"));
}

// ───────────── 보조 바 ─────────────

fn notch(f: &Fake) {
    f.bar(|b| b.areas[0].notch = Some(Rect::new(850, 0, 200, 25)));
}

#[tokio::test]
async fn fr_mnb_038_uses_bar_when_there_is_no_room() {
    let f = fake();
    let t = sections(&f).await;
    t.set("menubar.bar.use", "'notch'").await;
    f.bar(|b| b.areas[0].free_width = Some(10));
    f.emit_bar(BarEvent::AreasChanged);
    nap(50).await;
    t.run("menubar.hidden.toggle", &[]).await.unwrap();
    assert_eq!(t.view("menubar.bar")["visible"], json!(true));
    assert!(!t.shows("com.vpn"), "메뉴바에는 펼치지 않는다");
}

#[tokio::test]
async fn fr_mnb_042_bar_use_setting() {
    let f = fake();
    notch(&f);
    let t = sections(&f).await;
    let bar = |t: &T| t.view("menubar.bar")["visible"] == json!(true);
    t.run("menubar.hidden.show", &[]).await.unwrap();
    assert!(!bar(&t) && t.shows("com.vpn"), "never");
    t.run("menubar.hidden.hide", &[]).await.unwrap();
    t.set("menubar.bar.use", "'notch'").await;
    t.run("menubar.hidden.show", &[]).await.unwrap();
    assert!(bar(&t) && !t.shows("com.vpn"), "노치가 있으면 보조 바");
    t.run("menubar.hidden.hide", &[]).await.unwrap();
    f.bar(|b| b.areas[0].notch = None);
    t.set("menubar.bar.use", "'always'").await;
    t.run("menubar.hidden.show", &[]).await.unwrap();
    assert!(bar(&t));
}

#[tokio::test]
async fn fr_mnb_040_bar_lists_hidden_items_and_041_clicks_them() {
    let f = fake();
    let t = sections(&f).await;
    t.run("menubar.bar.toggle", &[]).await.unwrap();
    let vm = t.view("menubar.bar");
    let ids: Vec<_> = vm["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids, ["com.vpn#0"], "항상 숨김은 빠진다");
    assert_eq!(vm["anchor"]["h"], json!(25));
    t.intent("menubar.bar", json!({"action": "activate", "id": "com.vpn#0", "button": "right"})).await;
    f.bar(|b| {
        assert_eq!(b.activated, [(ItemKey::new("com.vpn", "0"), ClickButton::Right)]);
        assert_eq!(b.visible_when_activated, [true]);
    });
    assert_eq!(t.view("menubar.bar")["visible"], json!(false));
}

#[tokio::test]
async fn fr_mnb_043_bar_works_without_images() {
    let f = fake();
    f.set_capability("menubar.image", Capability::blocked("x", Remedy::GrantPermission(Permission::ScreenRecording)));
    let t = sections(&f).await;
    t.run("menubar.bar.toggle", &[]).await.unwrap();
    let i = &t.view("menubar.bar")["items"][0];
    assert_eq!((&i["image_png"], &i["app_id"]), (&json!(null), &json!("com.vpn")));
    assert_eq!(i["title"], json!("사내 VPN"));
}

#[tokio::test]
async fn fr_mnb_044_bar_closes_on_intent_and_timeout() {
    let f = fake();
    let t = sections(&f).await;
    let bar = |t: &T| t.view("menubar.bar")["visible"] == json!(true);
    t.run("menubar.bar.toggle", &[]).await.unwrap();
    t.intent("menubar.bar", json!({"action": "close"})).await;
    assert!(!bar(&t));
    t.set("menubar.reveal.rehide_after", "'1s'").await;
    t.run("menubar.bar.toggle", &[]).await.unwrap();
    t.intent("menubar.bar", json!({"action": "hover", "on": true})).await;
    nap(1200).await;
    assert!(bar(&t), "포인터가 바 위에 있으면 닫지 않는다");
    t.intent("menubar.bar", json!({"action": "hover", "on": false})).await;
    t.until("시간이 지나 닫힘", |t| !bar(t)).await;
}

#[tokio::test]
async fn fr_mnb_045_clipped_items_are_reported_once() {
    let f = fake();
    f.bar(|b| {
        b.clipped.insert(ItemKey::new("com.a", "0"));
    });
    let t = sections(&f).await;
    assert_eq!(t.signal("menubar.items.clipped"), json!(true));
    f.emit_bar(BarEvent::ItemsChanged);
    nap(200).await;
    let n = t.rec.huds.lock().iter().filter(|h| h.text.contains("공간이 모자라")).count();
    assert_eq!(n, 1);
    t.run("menubar.bar.toggle", &[]).await.unwrap();
    assert!(t.view("menubar.bar")["items"].to_string().contains("com.a#0"), "가려진 항목도 보조 바에 나온다");
}

// ───────────── 검색과 클릭 대행 ─────────────

#[tokio::test]
async fn fr_mnb_050_search_by_title_and_app() {
    let f = fake();
    let t = sections(&f).await;
    t.run("menubar.items.search", &[("query", json!("vpn"))]).await.unwrap();
    let rows = |t: &T| -> Vec<String> {
        let v = t.view("menubar.search");
        v["rows"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(rows(&t), ["com.vpn#0"]);
    t.intent("menubar.search", json!({"action": "query", "text": "ㅁㅇㅋ"})).await;
    assert_eq!(rows(&t), ["com.mic#0"], "초성");
    t.intent("menubar.search", json!({"action": "query", "text": "없는것"})).await;
    assert!(rows(&t).is_empty());
    let c = t.signal(x_mod_menubar::CANDIDATES_SIGNAL);
    assert_eq!(c.as_array().unwrap().len(), 3, "팔레트에 줄 후보");
}

#[tokio::test]
async fn fr_mnb_051_hidden_item_is_shown_until_its_menu_closes() {
    let f = fake();
    let t = sections(&f).await;
    let vpn = ItemKey::new("com.vpn", "0");
    t.run("menubar.item.activate", &[(ITEM, json!("com.vpn#0"))]).await.unwrap();
    assert_eq!(f.bar(|b| b.visible_when_activated.clone()), [true]);
    f.emit_bar(BarEvent::MenuOpened(vpn.clone()));
    nap(1700).await;
    assert!(t.shows("com.vpn"), "메뉴가 열려 있는 동안");
    f.emit_bar(BarEvent::MenuClosed(vpn));
    t.until("원래 구역으로", |t| !t.shows("com.vpn")).await;
    // 메뉴가 없는 항목은 잠시 뒤 돌아간다.
    t.run("menubar.item.activate", &[(ITEM, json!("com.vpn#0"))]).await.unwrap();
    t.until("메뉴 없이 돌아감", |t| !t.shows("com.vpn")).await;
}

#[tokio::test]
async fn fr_mnb_051_missing_item_fails_and_failure_rehides() {
    let f = fake();
    let t = sections(&f).await;
    let r = t.run("menubar.item.activate", &[(ITEM, json!("com.gone#0"))]).await;
    assert!(matches!(r, Err(CommandError::Failed { .. })));
    f.with(|w| w.fail_next.insert("menubar.activate", PalError::NotFound));
    assert!(t.run("menubar.item.activate", &[(ITEM, json!("com.vpn#0"))]).await.is_err());
    assert!(!t.shows("com.vpn"));
}

#[tokio::test]
async fn fr_mnb_052_click_kinds() {
    let f = fake();
    let t = sections(&f).await;
    for b in ["left", "right", "alt-left"] {
        t.run("menubar.item.activate", &[(ITEM, json!("com.a#0")), ("button", json!(b))]).await.unwrap();
    }
    let got: Vec<_> = f.bar(|b| b.activated.iter().map(|a| a.1).collect());
    assert_eq!(got, [ClickButton::Left, ClickButton::Right, ClickButton::AltLeft]);
    f.bar(|b| b.buttons = vec![ClickButton::Left]);
    t.run("menubar.items.apply", &[]).await.unwrap();
    assert!(unavailable(t.run("menubar.item.activate", &[(ITEM, json!("com.a#0")), ("button", json!("right"))]).await));
}

#[tokio::test]
async fn fr_mnb_054_shortcut_becomes_a_preset() {
    let f = fake();
    let t = sections(&f).await;
    t.intent("menubar.editor", json!({"action": "shortcut", "id": "com.vpn#0", "chord": "ctrl+alt+v"})).await;
    let p = t.core.presets.lock()[0].clone();
    assert_eq!(p["command"].as_str(), Some("menubar.item.activate"));
    assert!(p["args"].as_str().unwrap().contains("com.vpn#0"));
    assert!(CommandId::is_valid(&format!("user.preset.{}", p["name"].as_str().unwrap())));
    assert!(!p["title"].as_str().unwrap().contains("사내 VPN"), "항목 제목은 파일에 남기지 않는다");
}

// ───────────── 재배치 ─────────────

fn order(f: &Fake) -> Vec<String> {
    f.bar(|b| b.items.iter().map(|i| i.key.app.clone()).collect())
}

#[tokio::test]
async fn fr_mnb_056_editor_order_reaches_the_menu_bar() {
    let f = fake();
    let t = start(&f, Opts { config: "manage_others=true\nmode='sections'\nbar={use='never'}", ..Default::default() })
        .await;
    assert_eq!(order(&f), ["com.a", "com.vpn", "com.mic", "com.clock"]);
    t.intent("menubar.editor", json!({"action": "place", "id": "com.mic#0", "section": "shown", "index": 0})).await;
    assert_eq!(order(&f), ["com.mic", "com.a", "com.vpn", "com.clock"], "잠긴 항목은 제자리");
}

#[tokio::test]
async fn fr_mnb_057_pinned_order_is_restored_after_relaunch() {
    let f = fake();
    let t = start(&f, Opts { config: "manage_others=true\nmode='sections'\nbar={use='never'}", ..Default::default() })
        .await;
    t.intent("menubar.editor", json!({"action": "place", "id": "com.mic#0", "section": "shown", "index": 0})).await;
    f.bar(|b| b.items.swap(0, 2));
    f.emit_bar(BarEvent::ItemsChanged);
    nap(200).await;
    assert_eq!(order(&f)[0], "com.vpn", "기본은 고정하지 않는다");
    t.set("menubar.pin_order", "true").await;
    assert_eq!(order(&f), ["com.mic", "com.a", "com.vpn", "com.clock"]);
}

// ───────────── 꾸미기 ─────────────

#[tokio::test]
async fn fr_mnb_063_layer_follows_the_bar() {
    let f = fake();
    let t = start(&f, Opts { config: "[appearance]\nenabled=true", ..Default::default() }).await;
    let n = |t: &T| t.view("menubar.appearance")["layers"].as_array().map(Vec::len);
    assert_eq!(n(&t), Some(1), "다른 앱 항목 관리와 무관하다");
    f.bar(|b| b.areas[0].visible = false);
    f.emit_bar(BarEvent::AreasChanged);
    t.until("전체 화면", |t| n(t) == Some(0)).await;
    f.bar(|b| b.areas[0].visible = true);
    f.emit_bar(BarEvent::AreasChanged);
    t.until("돌아옴", |t| n(t) == Some(1)).await;
    t.run("menubar.appearance.toggle", &[]).await.unwrap();
    assert_eq!(n(&t), Some(0));
}

#[tokio::test]
async fn fr_mnb_064_spacing_is_recorded_and_restored() {
    let f = fake();
    f.bar(|b| b.spacing = Some(7));
    let t = start(&f, Opts::default()).await;
    t.set("menubar.appearance.item_spacing", "2").await;
    t.set("menubar.appearance.item_spacing", "4").await;
    assert_eq!(f.bar(|b| b.spacing), Some(4));
    assert_eq!(t.store.entries("menubar")[0].original, json!(7), "처음 값을 지킨다");
    t.m.stop().await;
    assert_eq!(f.bar(|b| b.spacing), Some(4), "종료로는 되돌리지 않는다");
    recover(&f, &t.store, RecoveryReason::Disabled).await.unwrap();
    assert_eq!(f.bar(|b| b.spacing), Some(7));
    assert!(t.store.all().is_empty());
}

// ───────────── 임시 덮어쓰기 ─────────────

#[tokio::test]
async fn fr_mnb_070_override_does_not_touch_config() {
    let f = fake();
    let t = sections(&f).await;
    let before = t.core.config.lock().clone();
    t.run("menubar.item.show", &[(ITEM, json!("com.vpn#0"))]).await.unwrap();
    t.run("menubar.item.hide", &[(ITEM, json!("com.a#0"))]).await.unwrap();
    assert!(t.shows("com.vpn") && !t.shows("com.a"));
    assert_eq!(*t.core.config.lock(), before);
}

#[tokio::test]
async fn fr_mnb_071_override_ends_by_time_reset_or_restart() {
    let f = fake();
    let t = sections(&f).await;
    t.run("menubar.item.show", &[(ITEM, json!("com.vpn#0")), ("duration", json!(1))]).await.unwrap();
    assert!(t.shows("com.vpn"));
    t.until("기간이 끝남", |t| !t.shows("com.vpn")).await;
    t.run("menubar.item.show", &[(ITEM, json!("com.vpn#0"))]).await.unwrap();
    t.run("menubar.item.reset", &[]).await.unwrap();
    assert!(!t.shows("com.vpn"));
    t.run("menubar.item.show", &[(ITEM, json!("com.vpn#0"))]).await.unwrap();
    t.m.stop().await;
    let t = start(&f, Opts { config: SECTIONS, store: Some(t.store.clone()), ..Default::default() }).await;
    assert!(!t.shows("com.vpn"), "재시작하면 사라진다");
}

#[tokio::test]
async fn fr_mnb_071_simple_mode_reset_returns_to_original_place() {
    let f = fake();
    f.bar(|b| b.items[0].zone = Zone::Hidden);
    let t = start(&f, Opts { config: "manage_others=true", ..Default::default() }).await;
    assert!(!t.shows("com.a"));
    t.run("menubar.item.show", &[(ITEM, json!("com.a#0"))]).await.unwrap();
    assert!(t.shows("com.a"));
    t.run("menubar.item.reset", &[(ITEM, json!("com.a#0"))]).await.unwrap();
    assert!(!t.shows("com.a"));
}

#[tokio::test]
async fn fr_mnb_072_config_override_applies_without_restart() {
    let f = fake();
    let t = sections(&f).await;
    t.set("menubar.items", "[{app='com.a', item='0', section='hidden'}]").await;
    assert!(!t.shows("com.a") && t.shows("com.vpn") && t.shows("com.mic"));
    t.set("menubar.mode", "'simple'").await;
    assert!(!f.bar(|b| b.always_divider));
}

#[test]
fn fr_mnb_073_templates_use_real_commands() {
    let ids: Vec<String> = MenubarModule.manifest().commands.iter().map(|c| c.id.to_string()).collect();
    let t = x_mod_menubar::rule_templates();
    assert_eq!(t.as_array().unwrap().len(), 3);
    for r in t.as_array().unwrap() {
        assert!(ids.contains(&r["rule"]["do"][0]["run"].as_str().unwrap().to_string()));
        assert!(ids.contains(&r["exit"]["run"].as_str().unwrap().to_string()));
        assert_eq!(r["tier"], json!("pro"));
        let key = r["title"].as_str().unwrap();
        assert_ne!(x_i18n::Catalog::builtin().text(x_i18n::Lang::En, key), key);
    }
}

// ───────────── 안전과 복원 ─────────────

async fn recover(f: &Fake, s: &Arc<MemoryStore>, reason: RecoveryReason) -> Result<(), ModuleError> {
    let ctx = RecoveryContext { module: "menubar", platform: f.platform(), ledger: s.clone(), state: s.clone() };
    MenubarModule.recover(ctx, reason).await
}

#[tokio::test]
async fn fr_mnb_080_no_ledger_no_change() {
    let f = fake();
    let t = start(&f, Opts { config: SECTIONS, ledger: Some(Arc::new(FailLedger)), ..Default::default() }).await;
    assert!(f.bar(|b| b.plans.is_empty()), "장부에 못 적으면 바꾸지 않는다");
    assert_eq!(t.state(), "paused");
    let f = fake();
    let t = sections(&f).await;
    let e = t.store.entries("menubar").remove(0);
    assert_eq!(e.original["os_build"], json!("26B131"));
    assert_eq!(e.original["order"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn fr_mnb_081_every_exit_restores() {
    // 정상 종료
    let f = fake();
    let t = sections(&f).await;
    let before = ["com.a", "com.vpn", "com.mic", "com.clock"];
    t.m.stop().await;
    assert!(all_visible(&t) && t.store.all().is_empty());
    assert_eq!(order(&f), before, "순서도 돌아온다");
    // 크래시, 안전 모드, 모듈 오류, 끔, 제거: stop() 없이 복원 가드만 돈다
    use RecoveryReason::*;
    for reason in [CrashRestart, SafeMode, Faulted, Disabled, Uninstall] {
        let f = fake();
        let t = sections(&f).await;
        assert!(!all_visible(&t));
        recover(&f, &t.store, reason).await.unwrap();
        assert!(all_visible(&t), "{reason:?}");
        assert_eq!(order(&f), before);
    }
}

#[tokio::test]
async fn fr_mnb_081_crash_during_apply_restores_and_holds() {
    let backend = |f: &Fake| f.backend();
    for _ in 0..100 {
        let f = fake();
        let s = Arc::new(MemoryStore::default());
        let snap = f.snapshot().unwrap();
        let plan = BarPlan { divider: true, hide: vec![ItemKey::new("com.vpn", "0")], ..Default::default() };
        // 장부를 적고 절반만 적용한 순간에 죽었다.
        x_mod_menubar::guard::journal(s.as_ref(), s.as_ref(), &backend(&f), &snap, &plan).unwrap();
        f.bar(|b| b.die_during_apply = Some(1));
        assert!(f.apply(&plan).is_err());
        assert_eq!(f.bar_visible().len(), 3);
        recover(&f, &s, RecoveryReason::CrashRestart).await.unwrap();
        assert_eq!(f.bar_visible().len(), 4);
        assert_eq!(s.get("menubar", "hold"), Some(json!("crash")));
    }
    let f = fake();
    let s = Arc::new(MemoryStore::default());
    s.set("menubar", "hold", json!("crash"));
    let t = start(&f, Opts { config: SECTIONS, store: Some(s), ..Default::default() }).await;
    assert_eq!(t.state(), "paused");
    assert!(all_visible(&t), "의심되면 다시 적용하지 않는다");
}

#[tokio::test]
async fn fr_mnb_081_items_hidden_before_x_stay_as_they_were() {
    let f = fake();
    f.bar(|b| {
        b.hidden.insert(ItemKey::new("com.a", "0"));
    });
    let s = Arc::new(MemoryStore::default());
    let snap = f.snapshot().unwrap();
    let plan = BarPlan { hide: snap.items[..2].iter().map(|i| i.key.clone()).collect(), ..Default::default() };
    x_mod_menubar::guard::journal(s.as_ref(), s.as_ref(), &f.backend(), &snap, &plan).unwrap();
    f.apply(&plan).unwrap();
    recover(&f, &s, RecoveryReason::CrashRestart).await.unwrap();
    assert_eq!(f.bar_visible(), ["com.vpn#0", "com.mic#0", "com.clock#0"]);
}

#[tokio::test]
async fn fr_mnb_082_show_all_works_everywhere_and_holds() {
    let f = fake();
    let t = sections(&f).await;
    let d = t.run("menubar.items.show-all", &[]).await.unwrap();
    assert!(d.feedback.is_some(), "언제나 HUD로 알린다");
    assert!(all_visible(&t));
    assert_eq!(t.state(), "paused");
    f.emit_bar(BarEvent::ItemsChanged);
    t.set("menubar.new_item_section", "'hidden'").await;
    nap(150).await;
    assert!(all_visible(&t), "다시 적용할 때까지 숨기지 않는다");
    assert!(unavailable(t.run("menubar.hidden.toggle", &[]).await));
    t.run("menubar.items.apply", &[]).await.unwrap();
    assert!(!t.shows("com.vpn"));
    // 모듈이 없거나 안전 모드: 코어가 직접 부른다
    x_mod_menubar::show_all(&f, t.store.as_ref(), t.store.as_ref()).unwrap();
    assert!(all_visible(&t));
    // 호환 표 범위 밖
    let f = fake();
    let t = start(&f, Opts { config: SECTIONS, verified: false, ..Default::default() }).await;
    t.run("menubar.items.show-all", &[]).await.unwrap();
}

#[tokio::test]
async fn fr_mnb_083_bad_result_reverts_and_pauses() {
    type Fault = fn(&mut x_pal_fake::BarWorld);
    let faults: [Fault; 3] =
        [|b| b.lose_item_on_apply = true, |b| b.no_divider = true, |b| b.hide_everything_on_apply = true];
    for fault in faults {
        let f = fake();
        f.bar(fault);
        let t = sections(&f).await;
        assert_eq!(t.state(), "paused");
        assert!(all_visible(&t));
        assert!(t.has_hud("되돌리고 멈췄습니다"));
        let n = f.bar(|b| b.plans.len());
        f.emit_bar(BarEvent::ItemsChanged);
        nap(150).await;
        assert_eq!(f.bar(|b| b.plans.len()), n, "그 세션 동안 다시 적용하지 않는다");
    }
}

#[tokio::test]
async fn fr_mnb_083_restore_retries_then_reports() {
    let f = fake();
    let t = sections(&f).await;
    f.bar(|b| b.ignore_restores = 1);
    t.m.stop().await;
    assert!(all_visible(&t));
    let f = fake();
    let t = sections(&f).await;
    f.bar(|b| b.ignore_restores = 99);
    t.m.stop().await;
    assert!(t.has_hud("다시 로그인"));
    assert!(!t.store.entries("menubar").is_empty(), "장부를 남겨 다음 시작 때 다시 한다");
}

#[tokio::test]
async fn fr_mnb_084_unverified_build_stays_off_until_confirmed() {
    let f = fake();
    let t = start(&f, Opts { config: SECTIONS, verified: false, ..Default::default() }).await;
    assert_eq!(t.state(), "unverified");
    assert!(f.bar(|b| b.plans.is_empty()));
    t.set("menubar.allow_unverified_os", "true").await;
    assert_eq!(t.state(), "unverified", "설정만으로는 켜지지 않는다");
    assert_eq!(t.view("menubar.consent")["kind"], json!("unverified"));
    t.intent("menubar.consent", json!({"action": "consent", "kind": "unverified", "accept": true})).await;
    assert_eq!(t.state(), "active");
    f.bar(|b| b.os_build = "26C1".into());
    f.emit_bar(BarEvent::CapabilityChanged);
    t.until("새 빌드는 다시 묻는다", |t| t.state() == "unverified").await;
    assert!(all_visible(&t));
}

#[tokio::test]
async fn fr_mnb_085_table_update_stops_a_running_backend() {
    let f = fake();
    let t = sections(&f).await;
    t.bus.set("compat.menubar.table", table(false));
    t.until("검증되지 않음", |t| t.state() == "unverified").await;
    assert!(all_visible(&t));
    t.bus.set("compat.menubar.table", table(true));
    t.until("다시 켜짐", |t| t.state() == "active" && !t.shows("com.vpn")).await;
}

#[tokio::test]
async fn fr_mnb_086_leftover_journal_is_restored_before_anything() {
    let f = fake();
    let t = sections(&f).await;
    let store = t.store.clone();
    // 호환되지 않는 빌드에서 다시 시작해도 먼저 되돌린다.
    let n = f.bar(|b| b.plans.len());
    let t = start(&f, Opts { config: SECTIONS, verified: false, store: Some(store), ..Default::default() }).await;
    assert!(all_visible(&t));
    assert_eq!(f.bar(|b| b.plans.len()), n);
}

#[tokio::test]
async fn fr_mnb_088_only_images_need_screen_recording() {
    let f = fake();
    f.set_capability("menubar.image", Capability::blocked("x", Remedy::GrantPermission(Permission::ScreenRecording)));
    let t = sections(&f).await;
    assert_eq!(t.state(), "active");
    t.run("menubar.bar.toggle", &[]).await.unwrap();
    t.run("menubar.items.search", &[]).await.unwrap();
    t.run("menubar.item.activate", &[(ITEM, json!("com.a#0"))]).await.unwrap();
    assert!(t.rec.requests.lock().is_empty());
    assert_eq!(f.bar(|b| b.image_requests), 0);
    t.set("menubar.bar.show_images", "true").await;
    assert_eq!(t.rec.requests.lock().len(), 1, "이미지를 켤 때만 묻는다");
}

// ───────────── OS 기능, 동의, 능력 ─────────────

#[tokio::test]
async fn fr_mnb_003_widgets_toggle_writes_setting() {
    let f = fake();
    let t = start(&f, Opts::default()).await;
    t.run("menubar.widgets.toggle", &[]).await.unwrap();
    assert_eq!(t.core.config.lock()["menubar"]["own"]["collapsed"], toml::Value::Boolean(true));
    t.run("menubar.widgets.toggle", &[]).await.unwrap();
    assert_eq!(t.core.config.lock()["menubar"]["own"]["collapsed"], toml::Value::Boolean(false));
}

#[tokio::test]
async fn fr_mnb_010_opens_os_settings() {
    let f = fake();
    let t = start(&f, Opts::default()).await;
    t.run("menubar.system.open-settings", &[]).await.unwrap();
    assert_eq!(f.bar(|b| b.os_settings_opened), 1);
    f.with(|w| w.fail_next.insert("menubar.os_settings", PalError::unsupported("x")));
    assert!(unavailable(t.run("menubar.system.open-settings", &[]).await));
}

#[tokio::test]
async fn fr_mnb_013_asks_before_first_use() {
    let f = fake();
    let t = start(&f, Opts { consent: false, ..Default::default() }).await;
    t.set("menubar.manage_others", "true").await;
    let c = t.view("menubar.consent");
    assert_eq!((&c["visible"], &c["kind"]), (&json!(true), &json!("manage")));
    assert!(c["body"].to_string().contains("OS 설정이 더 안전합니다"));
    assert!(f.bar(|b| b.plans.is_empty()) && t.state() == "off");
    t.intent("menubar.consent", json!({"action": "consent", "kind": "manage", "accept": false})).await;
    assert_eq!(t.core.config.lock()["menubar"]["manage_others"], toml::Value::Boolean(false));
    t.set("menubar.manage_others", "true").await;
    t.intent("menubar.consent", json!({"action": "consent", "kind": "manage", "accept": true})).await;
    assert_eq!(t.state(), "active");
}

/// macOS 27 공개 API 백엔드와 같은 모양: 읽고 누를 수만 있다.
#[tokio::test]
async fn read_only_backend_never_changes_the_bar() {
    let f = fake();
    for c in ["menubar.hide", "menubar.reorder", "menubar.image", "menubar.pointer", "menubar.spacing"] {
        f.set_capability(c, Capability::unsupported("x"));
    }
    let t = sections(&f).await;
    assert_eq!(t.state(), "limited");
    assert_eq!(t.signal("menubar.items.hidden-count"), json!(0));
    assert!(unavailable(t.run("menubar.hidden.toggle", &[]).await));
    assert!(unavailable(
        t.run("menubar.item.set-section", &[(ITEM, json!("com.a#0")), ("section", json!("hidden"))]).await
    ));
    t.run("menubar.items.search", &[("query", json!("vpn"))]).await.unwrap();
    t.run("menubar.item.activate", &[(ITEM, json!("com.vpn#0"))]).await.unwrap();
    t.run("menubar.layout.edit", &[]).await.unwrap();
    let ed = t.view("menubar.editor");
    assert_eq!(ed["editable"], json!(false));
    assert!(!ed["note"].as_str().unwrap().is_empty());
    assert!(f.bar(|b| b.plans.is_empty()) && t.store.all().is_empty());
}

#[tokio::test]
async fn permission_loss_stops_and_restores() {
    let f = fake();
    let t = sections(&f).await;
    f.with(|w| {
        w.fail_next.insert(
            "menubar.snapshot",
            PalError::Blocked { reason: "p".into(), remedy: Remedy::GrantPermission(Permission::Accessibility) },
        )
    });
    f.emit_bar(BarEvent::ItemsChanged);
    t.until("꺼짐", |t| t.state() == "off").await;
    assert!(all_visible(&t));
    f.emit_bar(BarEvent::CapabilityChanged);
    t.until("다시 켜짐", |t| t.state() == "active").await;
}

#[tokio::test]
async fn pro_expiry_clears_overrides_only() {
    let f = fake();
    let t = sections(&f).await;
    t.run("menubar.item.show", &[(ITEM, json!("com.vpn#0"))]).await.unwrap();
    t.bus.set(x_core::module::SIGNAL_PRO, json!(false));
    t.until("덮어쓰기 해제", |t| !t.shows("com.vpn")).await;
    assert_eq!(t.state(), "active");
}

#[test]
fn commands_match_spec_table() {
    let m = MenubarModule.manifest();
    assert_eq!(m.commands.len(), 17);
    let on = |os| -> Vec<String> {
        m.commands.iter().filter(|c| c.availability.grade(os) != Grade::X).map(|c| c.id.to_string()).collect()
    };
    assert_eq!(on(OsKind::Linux), ["menubar.widgets.toggle", "menubar.system.open-settings"]);
    let c = |id: &str| m.commands.iter().find(|c| c.id.as_str() == id).unwrap();
    for id in ["menubar.item.show", "menubar.item.hide", "menubar.item.reset"] {
        assert_eq!(c(id).tier, Tier::Pro);
    }
    for id in ["menubar.item.set-section", "menubar.hidden.toggle", "menubar.always-hidden.toggle"] {
        assert_eq!((c(id).tier, c(id).rule_tier), (Tier::Free, Some(Tier::Pro)));
    }
    assert!(m.commands.iter().all(|c| c.risk == Risk::Safe));
}
