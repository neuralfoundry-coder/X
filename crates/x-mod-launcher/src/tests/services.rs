//! 스니펫 확장, 퀵링크, 범용 액션, 제공자, 환율의 모듈 수준 시험.

use std::sync::atomic::Ordering;

use x_core::SelectionKind;
use x_pal::input::{Key, Mods, RawEvent};
use x_pal::{InputLayout, InputState, Selected};

use super::*;

const SNIPPETS: &str = r#"
[[snippet]]
name = "집 주소"
body = "서울시 종로구"
keyword = ";addr"
tags = ["개인"]

[[snippet]]
name = "회사 주소"
body = "성남시"
keyword = ";주소"
expand = "delimiter"

[[snippet]]
name = "인사"
body = "안녕 {cursor}님"
keyword = ";hi"

[[snippet]]
name = "인용"
body = "> {clipboard}"
"#;

async fn with_files(config: &str, files: &[(&str, &str)]) -> Harness {
    let dir = temp_dir("files");
    std::fs::create_dir_all(&dir).unwrap();
    for (n, c) in files {
        std::fs::write(dir.join(n), c).unwrap();
    }
    let cat = TestCatalog { entries: test_commands(), dir: Some(dir), ..Default::default() };
    let h = Harness::build(config, test_apps(), cat).await;
    h.fake.with(|w| {
        w.launcher.record_text = true;
        w.launcher.input_state = InputState { secure: false, layout: InputLayout::Latin };
    });
    h
}

/// 화면에 실리지 않은 행까지 모두.
fn all_ids(h: &Harness) -> Vec<String> {
    h.shared().palette.lock().hits.iter().map(|h| h.data.id.clone()).collect()
}

async fn ms(n: u64) {
    tokio::time::sleep(Duration::from_millis(n)).await;
}

/// US 배열 글자를 입력 허브로 넣는다.
fn type_keys(h: &Harness, s: &str) {
    static NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    for c in s.chars() {
        let (key, mods) = match c {
            ' ' => (Key::Space, Mods::NONE),
            '\u{8}' => (Key::Backspace, Mods::NONE),
            c => {
                let (k, _) = crate::expand::keystrokes(&c.to_string()).unwrap();
                (k[0].key, if k[0].shift { Mods::SHIFT } else { Mods::NONE })
            }
        };
        let now = NOW.fetch_add(1000, Ordering::SeqCst);
        h.fake.inject(RawEvent::KeyDown { key, mods, repeat: false }, now);
        h.fake.inject(RawEvent::KeyUp { key, mods }, now + 1);
    }
}

/// 화면에 영향을 주는 호출만.
fn edits(h: &Harness) -> Vec<Call> {
    let keep = |c: &Call| matches!(c, Call::Tap(..) | Call::PasteText(_) | Call::TypeText(_));
    h.fake.calls().into_iter().filter(keep).collect()
}

/// 고친 일이 `want`가 될 때까지 기다린다. 더 하거나 덜 하면 실패한다.
async fn edited(h: &Harness, want: Vec<Call>) {
    for _ in 0..500 {
        if edits(h).len() >= want.len() {
            break;
        }
        ms(10).await;
    }
    ms(50).await;
    assert_eq!(edits(h), want);
}

fn clip_text(h: &Harness) -> Option<String> {
    h.fake.with(|w| w.clipboard.text.clone())
}

// ───────────────────────────── 스니펫 ─────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keyword_expands_and_restores_clipboard_fr_lau_091_074() {
    let h = with_files("", &[("snippets.toml", SNIPPETS)]).await;
    h.fake.external_copy(text("원래 클립보드"));
    type_keys(&h, "hello ;addr");
    edited(&h, vec![Call::Tap(Key::Backspace, 5), Call::PasteText("서울시 종로구".into())]).await;
    ms(500).await;
    assert_eq!(clip_text(&h).as_deref(), Some("원래 클립보드"));
    // 사용자의 복사만 기록되고 스니펫 본문은 남지 않는다.
    h.shared().poll_clipboard().await;
    let store = h.shared().clip.read().clone().unwrap();
    assert_eq!(store.list().iter().map(|m| m.preview.as_str()).collect::<Vec<_>>(), ["원래 클립보드"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hangul_keyword_waits_for_delimiter_fr_lau_093_094() {
    let h = with_files("", &[("snippets.toml", SNIPPETS)]).await;
    h.fake.with(|w| w.launcher.input_state.layout = InputLayout::Dubeolsik);
    type_keys(&h, ";wnth");
    ms(150).await;
    assert!(edits(&h).is_empty(), "조합 중에는 바꾸지 않는다");
    type_keys(&h, " ");
    edited(&h, vec![Call::Tap(Key::Backspace, 4), Call::PasteText("성남시 ".into())]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_placeholder_and_undo_fr_lau_092_097() {
    let h = with_files("", &[("snippets.toml", SNIPPETS)]).await;
    type_keys(&h, ";hi");
    edited(&h, vec![Call::Tap(Key::Backspace, 3), Call::PasteText("안녕 님".into()), Call::Tap(Key::Left, 1)]).await;
    h.fake.clear_calls();
    ms(350).await;
    // Backspace 한 번은 앱이 이미 처리했다: 네 글자 중 셋이 남는다.
    type_keys(&h, "\u{8}");
    edited(&h, vec![Call::Tap(Key::Right, 1), Call::Tap(Key::Backspace, 3), Call::TypeText(";hi".into())]).await;
    h.fake.clear_calls();
    type_keys(&h, "\u{8}");
    ms(100).await;
    assert!(edits(&h).is_empty(), "한 번만 되돌린다");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn never_expands_where_forbidden_fr_lau_096() {
    let h = with_files("[snippets]\nexclude_apps = [\"com.test.bank\"]", &[("snippets.toml", SNIPPETS)]).await;
    let input = h.shared().ctx.env.input.clone();
    // 비밀번호 입력란
    h.fake.with(|w| w.launcher.input_state.secure = true);
    type_keys(&h, ";addr");
    ms(120).await;
    assert!(edits(&h).is_empty(), "보안 입력");
    h.fake.with(|w| w.launcher.input_state.secure = false);
    // 제외한 앱, 암호 관리자, X 자신
    for app in ["com.test.bank", "com.1password.1password", x_i18n::BUNDLE_ID] {
        input.set_active_app(app);
        type_keys(&h, ";addr");
        ms(80).await;
        assert!(edits(&h).is_empty(), "{app}");
        assert_eq!(h.shared().expander.lock().buffered(), 0, "{app}: 버퍼에도 남지 않는다");
    }
    input.set_active_app("com.test.editor");
    // 팔레트가 떠 있을 때
    h.run("launcher.palette.open").await.unwrap();
    type_keys(&h, ";addr");
    ms(80).await;
    assert!(edits(&h).is_empty(), "팔레트");
    h.intent(PaletteIntent::Close).await;
    // 일시 정지하면 구독 자체를 해제한다.
    h.run("launcher.snippets.pause").await.unwrap();
    assert_eq!(h.shared().ctx.env.bus.get("launcher.snippets.paused"), Some(serde_json::json!(true)));
    assert!(!h.shared().listening.load(Ordering::SeqCst));
    assert!(!input.installed(), "다른 구독이 없으면 훅도 없다");
    type_keys(&h, ";addr");
    ms(80).await;
    assert!(edits(&h).is_empty(), "일시 정지");
    h.run("launcher.snippets.pause").await.unwrap();
    type_keys(&h, ";addr");
    ms(150).await;
    assert_eq!(edits(&h).len(), 2, "재개하면 다시 확장한다");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_off_unsubscribes_fr_lau_096() {
    let h = with_files("", &[("snippets.toml", SNIPPETS)]).await;
    let input = h.shared().ctx.env.input.clone();
    assert!(input.installed());
    h.inst.on_config_changed(&toml::from_str("[snippets]\nauto_expand = false").unwrap()).await.unwrap();
    assert!(!input.installed());
    // 키워드가 없으면 처음부터 구독하지 않는다.
    let h = with_files("", &[("snippets.toml", "[[snippet]]\nname = \"a\"\nbody = \"b\"")]).await;
    assert!(!h.shared().ctx.env.input.installed());
    // 모듈을 내리면 남지 않는다.
    let h = with_files("", &[("snippets.toml", SNIPPETS)]).await;
    h.inst.stop().await;
    assert!(!h.shared().ctx.env.input.installed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typing_on_cancels_expansion_fr_lau_093() {
    let h = with_files("", &[("snippets.toml", SNIPPETS)]).await;
    let s = h.shared().clone();
    // 판정 뒤, 지우기 전에 다른 키가 들어왔다.
    let job = crate::services::Inject {
        text: "x".into(),
        delete: 5,
        seq: Some(s.key_seq.load(Ordering::SeqCst)),
        ..Default::default()
    };
    type_keys(&h, "z");
    h.wait(|s| s.key_seq.load(Ordering::SeqCst) > 0).await;
    h.fake.external_copy(text("그대로"));
    assert_eq!(s.inject(job).await, Err(crate::services::InjectError::Moved));
    assert!(edits(&h).is_empty());
    assert_eq!(clip_text(&h).as_deref(), Some("그대로"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_copy_during_paste_is_kept_fr_lau_074() {
    let h = with_files("", &[("snippets.toml", SNIPPETS)]).await;
    h.fake.external_copy(text("옛것"));
    type_keys(&h, ";addr");
    // 붙여넣은 바로 뒤, 되돌리기 전에 사용자가 새로 복사했다.
    for _ in 0..5000 {
        if edits(&h).iter().any(|c| matches!(c, Call::PasteText(_))) {
            break;
        }
        ms(1).await;
    }
    h.fake.external_copy(text("새것"));
    ms(400).await;
    assert_eq!(clip_text(&h).as_deref(), Some("새것"), "사용자의 복사를 덮어쓰지 않는다");
    h.wait(|s| s.clip.read().as_ref().is_some_and(|c| c.list().iter().any(|m| m.preview == "새것"))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snippet_view_searches_previews_and_pastes_fr_lau_090_008_009() {
    let h = with_files("", &[("snippets.toml", SNIPPETS)]).await;
    h.run("launcher.snippets.show").await.unwrap();
    assert_eq!(h.sink.last().total, 4);
    for q in ["집 주소", ";addr", "종로구", "ㅈㅈㅅ", "개인"] {
        assert_eq!(first_title(&h.query(q).await), "집 주소", "{q}");
    }
    let p = h.sink.last().preview.unwrap();
    assert_eq!(p.body, "서울시 종로구");
    assert!(p.meta.iter().any(|(_, v)| v == ";addr"));
    // 루트에서도 찾는다.
    h.intent(PaletteIntent::Close).await;
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("인용").await;
    assert_eq!(first_title(&vm), "인용");
    h.fake.external_copy(text("원문"));
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    edited(&h, vec![Call::PasteText("> 원문".into())]).await;
    ms(500).await;
    assert_eq!(clip_text(&h).as_deref(), Some("원문"));
    // 두 번째 액션은 복사
    h.run("launcher.snippets.show").await.unwrap();
    h.query("집 주소").await;
    h.intent(PaletteIntent::Activate { secondary: true }).await;
    ms(100).await;
    assert_eq!(clip_text(&h).as_deref(), Some("서울시 종로구"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_snippet_asks_step_by_step_fr_lau_090_099() {
    let h = with_files("", &[("snippets.toml", SNIPPETS)]).await;
    let args = |v: &[(&str, &str)]| {
        let mut i = Invocation::new("launcher.snippets.create", Origin::Palette);
        i.args = v.iter().map(|(k, v)| (k.to_string(), ArgValue::Str(v.to_string()))).collect();
        i
    };
    h.run("launcher.snippets.create").await.unwrap();
    for v in ["전화", "010"] {
        assert!(matches!(h.sink.last().mode, PaletteMode::Args { .. }));
        h.query(v).await;
        h.intent(PaletteIntent::Activate { secondary: false }).await;
    }
    // 키워드는 건너뛸 수 있다.
    assert_eq!(first_title(&h.sink.last()), "건너뛰기");
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(100).await;
    let call = h.invoker.calls.lock().pop().unwrap();
    assert_eq!(call.str_arg("name"), Some("전화"));
    assert_eq!(call.str_arg("text"), Some("010"));
    assert!(call.str_arg("keyword").is_none());
    h.inst.handle(call).await.unwrap();
    assert_eq!(h.shared().snippets.read().items.len(), 5);
    // 경고는 저장하고 알린다. 오류는 저장하지 않는다.
    let warn = h.inst.handle(args(&[("name", "x"), ("text", "y"), ("keyword", ";add")])).await.unwrap();
    assert_eq!(warn.feedback.unwrap().text.key, "launcher.snippets.warn.prefix");
    let err = h.inst.handle(args(&[("name", "z"), ("text", "{nope}")])).await.unwrap_err();
    assert_eq!(err.message().key, "launcher.snippets.error.placeholder");
    // 한글 키워드는 저절로 구분 문자 방식이 된다.
    h.inst.handle(args(&[("name", "ㅎ"), ("text", "y"), ("keyword", ";계좌")])).await.unwrap();
    let last = h.shared().snippets.read().items.last().cloned().unwrap();
    assert_eq!(last.expand, crate::snippets::Trigger::Delimiter);
    // 바로 확장된다.
    type_keys(&h, ";add");
    ms(150).await;
    assert_eq!(edits(&h).last(), Some(&Call::PasteText("y".into())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edited_file_is_reloaded_fr_lau_099() {
    let h = with_files("", &[("snippets.toml", SNIPPETS)]).await;
    let path = h.shared().snippets.read().path().unwrap().to_path_buf();
    ms(300).await;
    std::fs::write(&path, "[[snippet]]\nname = \"하나\"\nbody = \"1\"\n[[snippet]]\nname = \"둘\"\nbody = \"{?}\"")
        .unwrap();
    for _ in 0..100 {
        if h.shared().snippets.read().items.len() == 1 {
            break;
        }
        ms(50).await;
    }
    h.run("launcher.snippets.show").await.unwrap();
    let vm = h.sink.last();
    assert_eq!(first_title(&vm), "하나");
    let msg = vm.message.unwrap();
    assert!(msg.contains("둘") && msg.contains("1개"), "틀린 항목을 알린다: {msg}");
}

// ───────────────────────────── 퀵링크 ─────────────────────────────

const LINKS: &str = r#"
[[quicklink]]
name = "위키"
url = "https://wiki.example.com/?q={query}"
keyword = "w"

[[quicklink]]
name = "번역"
url = "https://tr.example.com/{selection}?c={clipboard}"

[[quicklink]]
name = "슬랙 채널"
url = "slack://channel?id=1"

[[quicklink]]
name = "브라우저 지정"
url = "https://app.example.com/"
app = "com.google.Chrome"

[[quicklink]]
name = "문서함"
url = "/tmp/문서"
"#;

fn urls(h: &Harness) -> Vec<String> {
    let url = |r: &ShellRequest| match r {
        ShellRequest::OpenUrl { url } => Some(url.clone()),
        _ => None,
    };
    h.sink.requests.lock().iter().filter_map(url).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_search_keywords_fr_lau_107_109() {
    let h = with_files("", &[("quicklinks.toml", LINKS)]).await;
    h.run("launcher.palette.open").await.unwrap();
    for (q, url) in [
        ("w 한글 a&b", "https://wiki.example.com/?q=%ED%95%9C%EA%B8%80%20a%26b"),
        ("g rust", "https://www.google.com/search?q=rust"),
        // 한글 상태로 친 "g"
        ("ㅎ rust", "https://www.google.com/search?q=rust"),
    ] {
        h.run("launcher.palette.open").await.unwrap();
        let vm = h.query(q).await;
        assert_eq!(vm.rows().next().unwrap().source, "퀵링크", "{q}");
        assert!(urls(&h).is_empty(), "입력만으로는 아무것도 열지 않는다");
        h.intent(PaletteIntent::Activate { secondary: false }).await;
        assert!(h.sink.last().handoff, "브라우저가 앞으로 온다");
        assert_eq!(std::mem::take(&mut *h.sink.requests.lock()), vec![ShellRequest::OpenUrl { url: url.into() }]);
    }
    // 검색어는 사용 기록에 남지 않는다.
    let raw = h.shared().ctx.env.state.get("launcher", "frecency").unwrap().to_string();
    assert!(!raw.contains("rust") && !raw.contains("한글"), "{raw}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quicklink_kinds_and_placeholders_fr_lau_106() {
    let h = with_files("", &[("quicklinks.toml", LINKS)]).await;
    let open = |name: &str, query: Option<&str>, origin: Origin| {
        let mut i = Invocation::new("launcher.quicklink.open", origin).with_arg("name", ArgValue::Str(name.into()));
        if let Some(q) = query {
            i = i.with_arg("query", ArgValue::Str(q.into()));
        }
        i
    };
    // {query}는 팔레트에서 인자로 받는다.
    h.run("launcher.palette.open").await.unwrap();
    assert_eq!(first_title(&h.query("위키").await), "위키");
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    assert!(matches!(&h.sink.last().mode, PaletteMode::Args { chip, .. } if chip == "위키"));
    h.query("검색어").await;
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(100).await;
    let call = h.invoker.calls.lock().pop().unwrap();
    h.inst.handle(call).await.unwrap();
    assert_eq!(urls(&h), ["https://wiki.example.com/?q=%EA%B2%80%EC%83%89%EC%96%B4"]);
    assert!(h.inst.handle(open("위키", None, Origin::Cli)).await.is_err(), "사람이 없으면 물을 수 없다");
    // 선택과 클립보드
    h.fake.external_copy(text("c d"));
    h.fake.with(|w| w.launcher.selection = Selected { text: Some("a/b".into()), files: vec![] });
    h.inst.handle(open("번역", None, Origin::Hotkey)).await.unwrap();
    assert_eq!(urls(&h).last().unwrap(), "https://tr.example.com/a%2Fb?c=c%20d");
    // 여는 앱 지정
    h.inst.handle(open("브라우저 지정", None, Origin::Hotkey)).await.unwrap();
    let want = Call::OpenWith("com.google.Chrome".into(), "https://app.example.com/".into());
    assert!(h.fake.calls().contains(&want));
    let e = h.inst.handle(open("없는 것", None, Origin::Hotkey)).await.unwrap_err();
    assert_eq!(e.message().key, "launcher.quicklinks.error.missing");
}

/// 웹이 아닌 링크는 처음 한 번 확인을 받는다 (§12).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_web_links_need_first_confirmation_fr_lau_106() {
    let h = with_files("", &[("quicklinks.toml", LINKS)]).await;
    let open = |name: &str, origin: Origin| {
        Invocation::new("launcher.quicklink.open", origin).with_arg("name", ArgValue::Str(name.into()))
    };
    let e = h.inst.handle(open("슬랙 채널", Origin::Url("web".into()))).await.unwrap_err();
    assert_eq!(e.message().key, "launcher.quicklinks.error.unconfirmed");
    h.inst.handle(open("슬랙 채널", Origin::Hotkey)).await.unwrap();
    let vm = h.sink.last();
    assert!(vm.visible && urls(&h).is_empty());
    assert_eq!(first_title(&vm), "slack://channel?id=1", "무엇을 열지 보여 준다");
    // 취소하면 열지 않는다.
    h.intent(PaletteIntent::Move { delta: 1 }).await;
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(80).await;
    assert!(urls(&h).is_empty() && !h.sink.last().visible);
    h.inst.handle(open("슬랙 채널", Origin::Hotkey)).await.unwrap();
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(80).await;
    assert_eq!(urls(&h), ["slack://channel?id=1"]);
    // 그다음부터는 바로 연다.
    h.inst.handle(open("슬랙 채널", Origin::Cli)).await.unwrap();
    assert_eq!(urls(&h).len(), 2);
    // 파일은 경로 그대로
    h.inst.handle(open("문서함", Origin::Hotkey)).await.unwrap();
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(80).await;
    assert!(h.fake.calls().contains(&Call::Open("/tmp/문서".into())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_edit_and_remove_links_fr_lau_106_107() {
    let h = with_files("", &[]).await;
    let inv = Invocation::new("launcher.quicklink.create", Origin::Palette)
        .with_arg("name", ArgValue::Str("지도".into()))
        .with_arg("url", ArgValue::Str("https://map.example/{query}".into()))
        .with_arg("keyword", ArgValue::Str("m".into()));
    h.inst.handle(inv.clone()).await.unwrap();
    let e = h.inst.handle(inv).await.unwrap_err();
    assert_eq!(e.message().key, "launcher.quicklinks.error.duplicate_name");
    h.run("launcher.palette.open").await.unwrap();
    assert!(first_title(&h.query("m 서울").await).contains("지도"));
    // 삭제: 기본 검색도 뺄 수 있다.
    for name in ["지도", "YouTube"] {
        assert_eq!(first_title(&h.query(name).await), name);
        h.intent(PaletteIntent::ToggleActions).await;
        h.intent(PaletteIntent::ActivateRow { id: "act:delete".into() }).await;
        assert!(h.shared().links.read().find(name).is_none(), "{name}");
        h.run("launcher.palette.open").await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn url_query_offers_browser_fr_lau_108() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("https://example.com/a").await;
    assert_eq!(first_title(&vm), "https://example.com/a 열기");
    let vm = h.query("example.com").await;
    assert!(vm.rows().any(|r| r.id == "url"));
    h.intent(PaletteIntent::ActivateRow { id: "url".into() }).await;
    assert_eq!(urls(&h), ["https://example.com"]);
    h.run("launcher.palette.open").await.unwrap();
    assert!(h.query("kakao").await.rows().all(|r| r.id != "url"));
}

// ───────────────────────────── 폴백 ─────────────────────────────

/// 폴백 목록과 순서는 사용자가 정하고 확장 커맨드도 넣을 수 있다. 질의 전체가 첫 인자다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fallbacks_are_configurable_fr_lau_050_051() {
    let mut cmds = test_commands();
    cmds.push(entry(titled("ext.ai.ask", "Ask AI").arg(ArgSpec::new("prompt", ArgKind::String).required())));
    let cfg =
        "[search]\nfallbacks = [\"ext.ai.ask\", \"quicklink:위키\", \"quicklink:none\", \"launcher.files.search\"]";
    let dir = temp_dir("fb");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("quicklinks.toml"), LINKS).unwrap();
    let cat = TestCatalog { entries: cmds, dir: Some(dir), ..Default::default() };
    let h = Harness::build(cfg, test_apps(), cat).await;
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("qqqxxzz 전체 문장").await;
    let titles: Vec<_> = vm.rows().map(|r| r.title.clone()).collect();
    assert_eq!(titles.len(), 3, "없는 퀵링크는 건너뛴다: {titles:?}");
    assert!(titles[0].starts_with("Ask AI") && titles[1].contains("위키"));
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(80).await;
    let call = h.invoker.calls.lock().pop().unwrap();
    assert_eq!((call.command.as_str(), call.str_arg("prompt")), ("ext.ai.ask", Some("qqqxxzz 전체 문장")));
}

// ───────────────────────────── 범용 액션 ─────────────────────────────

fn select(h: &Harness, t: Option<&str>, files: &[&str]) {
    let sel = Selected { text: t.map(Into::into), files: files.iter().map(|f| f.to_string()).collect() };
    h.fake.with(|w| w.launcher.selection = sel);
}

fn with_accepting() -> Vec<CommandEntry> {
    let mut v = test_commands();
    v.push(entry(
        titled("archive.create.zip", "압축")
            .arg(ArgSpec::new("paths", ArgKind::List { item: Box::new(ArgKind::Path) }).required())
            .accepts(&[SelectionKind::Files]),
    ));
    v.push(entry(
        titled("ext.translate.run", "번역하기")
            .arg(ArgSpec::new("text", ArgKind::String).required())
            .arg(ArgSpec::new("lang", ArgKind::Enum { values: vec!["ko".into(), "en".into()] }).required())
            .accepts(&[SelectionKind::Text]),
    ));
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn selection_actions_by_kind_fr_lau_062_063_064() {
    let h = Harness::with("", test_apps(), with_accepting()).await;
    let ids = |_: &PaletteVm| all_ids(&h);
    // 글
    select(&h, Some("12 * 3"), &[]);
    h.run("launcher.selection.actions").await.unwrap();
    let vm = h.sink.last();
    assert!(first_title(&vm).contains("36"));
    let got = ids(&vm);
    assert_eq!(got[1], "do:link:Google", "웹 검색이 먼저: {got:?}");
    assert!(got.contains(&"do:launcher.action.save_snippet".to_string()));
    // 액션 이름으로 찾고, 남은 필수 인자는 이어서 묻는다.
    let vm = h.query("번역").await;
    assert_eq!(ids(&vm), ["cmd:ext.translate.run"]);
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    assert!(matches!(h.sink.last().mode, PaletteMode::Args { .. }));
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(80).await;
    let call = h.invoker.calls.lock().pop().unwrap();
    assert_eq!((call.str_arg("text"), call.str_arg("lang")), (Some("12 * 3"), Some("ko")));
    // URL
    select(&h, Some("https://a.example/x"), &[]);
    h.run("launcher.selection.actions").await.unwrap();
    assert_eq!(ids(&h.sink.last())[0], "do:launcher.action.open");
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    assert_eq!(urls(&h), ["https://a.example/x"]);
    // 파일
    select(&h, None, &["/a.txt", "/b.txt"]);
    h.run("launcher.selection.actions").await.unwrap();
    let got = ids(&h.sink.last());
    assert_eq!(got.len(), 5, "{got:?}");
    h.query("압축").await;
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(80).await;
    let call = h.invoker.calls.lock().pop().unwrap();
    assert_eq!(call.command.as_str(), "archive.create.zip");
    assert_eq!(call.args["paths"].to_json(), serde_json::json!(["/a.txt", "/b.txt"]));
    // 다른 앱으로 열기
    h.run("launcher.selection.actions").await.unwrap();
    h.intent(PaletteIntent::ActivateRow { id: "do:launcher.action.open_with".into() }).await;
    h.query("safari").await;
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(80).await;
    for f in ["/a.txt", "/b.txt"] {
        assert!(h.fake.calls().contains(&Call::OpenWith("com.apple.Safari".into(), f.into())));
    }
    // 접근성으로 읽었으면 복사를 합성하지 않는다. 선택한 내용은 기록에 남지 않는다.
    assert!(!h.fake.calls().contains(&Call::CopyKey));
    let raw = h.shared().ctx.env.state.get("launcher", "frecency").unwrap().to_string();
    assert!(!raw.contains("12 * 3") && !raw.contains("a.txt"), "{raw}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copy_fallback_restores_clipboard_fr_lau_066() {
    let h = Harness::new("").await;
    let s = h.shared().clone();
    h.fake.external_copy(ClipContent { html: Some("<b>원래</b>".into()), ..text("원래") });
    h.fake.with(|w| w.launcher.copy_yields = Some(text("선택한 글")));
    h.run("launcher.selection.actions").await.unwrap();
    assert!(h.fake.calls().contains(&Call::CopyKey));
    assert!(h.sink.last().total > 0);
    h.fake.with(|w| {
        assert_eq!(w.clipboard.text.as_deref(), Some("원래"));
        assert_eq!(w.clipboard.html.as_deref(), Some("<b>원래</b>"), "모든 형식을 되돌린다");
    });
    s.poll_clipboard().await;
    let list: Vec<_> = s.clip.read().as_ref().unwrap().list().into_iter().map(|m| m.preview).collect();
    assert_eq!(list, ["원래"], "가져온 선택은 히스토리에 없다");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn selection_failure_is_explained_fr_lau_062_066() {
    let h = Harness::new("").await;
    h.fake.external_copy(text("원래"));
    // 접근성도 복사도 안 된다.
    h.run("launcher.selection.actions").await.unwrap();
    let vm = h.sink.last();
    assert_eq!(vm.message.as_deref(), Some("이 앱에서는 선택을 가져올 수 없습니다"));
    assert_eq!(vm.total, 0);
    assert_eq!(clip_text(&h).as_deref(), Some("원래"));
    // 비밀번호 입력란에서는 시도하지 않는다.
    h.fake.clear_calls();
    h.fake.with(|w| w.launcher.input_state.secure = true);
    h.run("launcher.selection.actions").await.unwrap();
    assert!(!h.fake.calls().contains(&Call::CopyKey));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn results_offer_universal_actions_fr_lau_065() {
    let h = Harness::with("", test_apps(), with_accepting()).await;
    h.fake.external_copy(text("복사한 {글}"));
    h.shared().poll_clipboard().await;
    h.run("launcher.clipboard.show").await.unwrap();
    h.intent(PaletteIntent::ToggleActions).await;
    h.intent(PaletteIntent::ActivateRow { id: "act:universal".into() }).await;
    assert!(all_ids(&h).contains(&"cmd:ext.translate.run".to_string()));
    // 스니펫으로 저장: 중괄호는 글자 그대로 남는다 (FR-LAU-072).
    h.intent(PaletteIntent::ActivateRow { id: "do:launcher.action.save_snippet".into() }).await;
    h.query("새 스니펫").await;
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(80).await;
    let call = h.invoker.calls.lock().pop().unwrap();
    assert_eq!(call.str_arg("text"), Some(r"복사한 \{글\}"));
    h.inst.handle(call).await.unwrap();
    assert_eq!(h.shared().snippets.read().items.len(), 1);
    // 파일 결과
    h.fake.with(|w| {
        w.files = vec![FileHit { path: "/d/보고서.pdf".into(), name: "보고서.pdf".into(), is_dir: false }]
    });
    h.run("launcher.files.search").await.unwrap();
    h.query("보고서").await;
    ms(150).await;
    h.intent(PaletteIntent::ToggleActions).await;
    h.intent(PaletteIntent::ActivateRow { id: "act:universal".into() }).await;
    assert!(h.sink.last().rows().any(|r| r.id == "cmd:archive.create.zip"));
    assert!(!h.fake.calls().contains(&Call::CopyKey), "OS에서 선택을 가져오지 않는다");
}

// ───────────────────────────── 제공자 ─────────────────────────────

fn hit(id: &str, title: &str, kw: &[&str]) -> ProviderHit {
    ProviderHit {
        id: id.into(),
        title: title.into(),
        subtitle: String::new(),
        icon: "icon.test".into(),
        keywords: kw.iter().map(|k| k.to_string()).collect(),
        command: Invocation::new("menubar.item.click", Origin::Palette).with_arg("id", ArgValue::Str(id.into())),
        actions: vec![("숨기기".into(), Invocation::new("menubar.item.hide", Origin::Palette))],
    }
}

fn provider(id: &'static str, title: &'static str, hits: Vec<ProviderHit>, delay: u64) -> TestProvider {
    TestProvider { id, title, hits, delay: Duration::from_millis(delay) }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn providers_are_sources_fr_lau_047_011() {
    let h = Harness::new("").await;
    *h.catalog.providers.lock() = vec![provider(
        "menubar",
        "메뉴바",
        vec![hit("wifi", "Wi-Fi 메뉴", &["와이파이"]), hit("bt", "Bluetooth", &[])],
        0,
    )];
    // 빈 질의: 제안이 먼저 온다.
    h.run("launcher.palette.open").await.unwrap();
    ms(80).await;
    let vm = h.sink.last();
    assert_eq!(vm.sections[0].title, "제안");
    assert_eq!(vm.total, 2);
    assert_eq!(h.catalog.asked.lock()[0], ("menubar".into(), String::new()));
    // 질의: 런처가 거르고 순위를 매긴다. 한국어 규칙도 같다.
    h.query("ㅇㅇㅍㅇ").await;
    ms(80).await;
    let vm = h.sink.last();
    let row = vm.rows().next().unwrap().clone();
    assert_eq!((row.title.as_str(), row.source.as_str()), ("Wi-Fi 메뉴", "메뉴바"));
    assert!(vm.rows().all(|r| r.title != "Bluetooth"));
    // 보조 액션은 제공자가 정한다.
    h.intent(PaletteIntent::ToggleActions).await;
    assert_eq!(h.sink.last().actions.unwrap()[1].title, "숨기기");
    h.intent(PaletteIntent::ToggleActions).await;
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(80).await;
    let call = h.invoker.calls.lock().pop().unwrap();
    assert_eq!((call.command.as_str(), call.str_arg("id")), ("menubar.item.click", Some("wifi")));
    // 끄면 묻지 않는다.
    h.inst.on_config_changed(&toml::from_str("[sources]\nproviders = { enabled = false }").unwrap()).await.unwrap();
    h.catalog.asked.lock().clear();
    h.run("launcher.palette.open").await.unwrap();
    h.query("wi").await;
    ms(50).await;
    assert!(h.catalog.asked.lock().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_extension_results_go_to_the_bottom_fr_lau_048() {
    let h = Harness::new("").await;
    *h.catalog.providers.lock() = vec![
        provider("ext.fast", "빠른 확장", vec![hit("1", "kakao fast", &[])], 0),
        provider("ext.slow", "느린 확장", vec![hit("1", "kakao", &[])], 400),
    ];
    h.run("launcher.palette.open").await.unwrap();
    h.query("kakao").await;
    ms(200).await;
    assert!(h.sink.last().rows().any(|r| r.id == "prov:ext.fast:1"));
    assert!(h.sink.last().rows().all(|r| r.id != "prov:ext.slow:1"));
    ms(400).await;
    let vm = h.sink.last();
    assert_eq!(vm.rows().last().unwrap().id, "prov:ext.slow:1", "제목이 정확히 맞아도 아래에 붙는다");
    assert_eq!(first_title(&vm), "카카오톡");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn silent_provider_is_dropped_and_warned_fr_lau_047() {
    let h = Harness::new("").await;
    *h.catalog.providers.lock() = vec![provider("menubar", "메뉴바", vec![hit("1", "kakao", &[])], 60_000)];
    h.shared().provider_strikes.lock().insert("menubar".into(), 2);
    h.run("launcher.palette.open").await.unwrap();
    h.query("kakao").await;
    ms(2700).await;
    let vm = h.sink.last();
    assert!(vm.rows().any(|r| r.title.contains("메뉴바") && r.title.contains("응답하지 않습니다")));
    assert_eq!(first_title(&vm), "카카오톡", "나머지는 그대로 쓴다");
}

// ───────────────────────────── 환율 ─────────────────────────────

const RATES: &str = r#"{"base":"USD","date":"2026-12-24","rates":{"KRW":1400.0,"EUR":0.9}}"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn currency_requests_only_when_enabled_fr_lau_103() {
    let server = crate::rates::mock::MockRates::start("200 OK", RATES);
    let cfg = |on: bool| format!("[calculator]\ncurrency = {on}\nrates_url = \"{}\"", server.url);
    let h = Harness::new(&cfg(false)).await;
    h.run("launcher.palette.open").await.unwrap();
    assert_eq!(first_title(&h.query("100 usd").await), "환율 변환이 꺼져 있습니다");
    assert!(h.run("launcher.calculator.update-rates").await.is_err());
    ms(100).await;
    assert!(server.requests.lock().is_empty(), "꺼져 있으면 요청이 0건이다");
    // 켜면 받는다.
    h.inst.on_config_changed(&toml::from_str(&cfg(true)).unwrap()).await.unwrap();
    assert_eq!(server.requests.lock().len(), 1);
    let vm = h.query("100 usd to krw").await;
    assert!(first_title(&vm).contains("140,000"), "{}", first_title(&vm));
    assert!(vm.rows().next().unwrap().subtitle.contains("기준"), "환율 기준 시각");
    // 하루 안에는 다시 받지 않는다. 다시 켜도 캐시를 쓴다.
    h.inst.on_config_changed(&toml::from_str(&cfg(false)).unwrap()).await.unwrap();
    assert!(h.shared().rates.read().is_none() && h.shared().rates_timer.lock().is_none());
    h.inst.on_config_changed(&toml::from_str(&cfg(true)).unwrap()).await.unwrap();
    assert_eq!(server.requests.lock().len(), 1);
    h.run("launcher.calculator.update-rates").await.unwrap();
    assert_eq!(server.requests.lock().len(), 2);
    // 질의한 금액이나 통화는 나가지 않는다.
    // Host 머리글에는 모의 서버의 포트 번호가 있어 우연히 100이 들어갈 수 있다.
    let bare = |r: &String| r.lines().filter(|l| !l.to_lowercase().starts_with("host:")).collect::<Vec<_>>().join("\n");
    assert!(server.requests.lock().iter().map(bare).all(|r| !r.contains("100") && !r.to_lowercase().contains("krw")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_rates_are_reported_fr_lau_103() {
    let h = Harness::new("[calculator]\ncurrency = true").await;
    h.run("launcher.palette.open").await.unwrap();
    assert_eq!(first_title(&h.query("100 usd to krw").await), "환율 정보를 받지 못했습니다");
    let e = h.run("launcher.calculator.update-rates").await.unwrap_err();
    assert_eq!(e.message().key, "launcher.calc.rates_no_provider");
}

// ───────────────────────────── 클립보드 ─────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concealed_content_is_never_read_fr_lau_074() {
    let h = Harness::new("").await;
    let s = h.shared().clone();
    let reads = || h.fake.with(|w| w.launcher.clipboard_reads);
    let before = reads();
    for c in [
        ClipContent { concealed: true, ..text("pw") },
        ClipContent { transient: true, ..text("otp") },
        ClipContent { source_app: Some("com.1password.1password".into()), ..text("pw2") },
    ] {
        h.fake.external_copy(c);
        s.poll_clipboard().await;
    }
    assert_eq!(reads(), before, "형식과 앱만 보고 정한다");
    h.fake.external_copy(text("보통"));
    s.poll_clipboard().await;
    assert_eq!(reads(), before + 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rich_text_pastes_with_or_without_format_fr_lau_070_072() {
    let h = Harness::new("").await;
    let s = h.shared().clone();
    h.fake.external_copy(ClipContent { rtf: Some(b"{\\rtf1 A}".to_vec()), html: Some("<b>A</b>".into()), ..text("A") });
    s.poll_clipboard().await;
    for (secondary, rich) in [(false, true), (true, false)] {
        h.run("launcher.clipboard.show").await.unwrap();
        h.intent(PaletteIntent::Activate { secondary }).await;
        ms(200).await;
        h.fake.with(|w| {
            assert_eq!(w.clipboard.text.as_deref(), Some("A"));
            assert_eq!((w.clipboard.rtf.is_some(), w.clipboard.html.is_some()), (rich, rich));
        });
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_history_search_filter_and_pin_fr_lau_071_073() {
    let h = Harness::new("").await;
    let store = h.shared().clip.read().clone().unwrap();
    let cfg = crate::config::ClipboardCfg::default();
    let now = x_core::unix_now();
    store.insert(&text(&format!("{}깊은 곳", "가 ".repeat(300))), now, &cfg).unwrap();
    for i in 0..400 {
        store.insert(&text(&format!("항목 {i}")), now, &cfg).unwrap();
    }
    h.run("launcher.clipboard.show").await.unwrap();
    ms(300).await;
    assert_eq!(h.sink.last().total, 401, "메모리에 없는 것까지 모두");
    h.query("깊은 곳").await;
    ms(200).await;
    assert_eq!(h.sink.last().total, 1);
    // 고정하면 위쪽 구획에 모인다.
    h.intent(PaletteIntent::ToggleActions).await;
    h.intent(PaletteIntent::ActivateRow { id: "act:pin".into() }).await;
    h.query("").await;
    ms(300).await;
    let vm = h.sink.last();
    assert_eq!(vm.sections[0].title, "고정");
    assert_eq!(vm.sections[0].rows.len(), 1);
    store.prune(now + 400 * 86_400, 1).unwrap();
    assert_eq!(store.count(), 1, "보존 기간이 지나도 고정 항목은 남는다");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn color_items_show_swatch_and_copy_notations_fr_lau_083() {
    let h = Harness::new("").await;
    h.fake.external_copy(text("rgb(51, 102, 204)"));
    h.shared().poll_clipboard().await;
    h.run("launcher.clipboard.show").await.unwrap();
    let vm = h.query("종류:색상").await;
    assert_eq!(vm.rows().next().unwrap().icon, "color:#3366CC");
    assert_eq!(vm.preview.unwrap().swatch.as_deref(), Some("#3366CC"));
    for (act, want) in [("copyhex", "#3366CC"), ("copyhsl", "hsl(220, 60%, 50%)")] {
        h.run("launcher.clipboard.show").await.unwrap();
        h.intent(PaletteIntent::ToggleActions).await;
        h.intent(PaletteIntent::ActivateRow { id: format!("act:{act}") }).await;
        ms(80).await;
        assert_eq!(clip_text(&h).as_deref(), Some(want));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_is_hidden_while_sharing_fr_lau_084() {
    let h = Harness::new("[clipboard]\nhide_when_sharing = true").await;
    h.fake.external_copy(text("비밀 메모"));
    h.shared().poll_clipboard().await;
    h.run("launcher.clipboard.show").await.unwrap();
    assert_eq!(first_title(&h.sink.last()), "비밀 메모");
    // 열려 있는 동안 공유가 시작돼도 바로 가린다.
    h.shared().ctx.env.bus.set("capture.record.active", serde_json::json!(true));
    ms(100).await;
    let vm = h.sink.last();
    assert!(!serde_json::to_string(&vm).unwrap().contains("비밀 메모"));
    h.shared().ctx.env.bus.set("capture.record.active", serde_json::json!(false));
    ms(100).await;
    assert_eq!(first_title(&h.sink.last()), "비밀 메모");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unlimited_retention_is_pro_fr_lau_078() {
    const DAY: i64 = 86_400;
    let cat = TestCatalog { entries: test_commands(), ..Default::default() };
    cat.pro.store(true, Ordering::SeqCst);
    let h = Harness::build("[clipboard]\nretention_days = 0", test_apps(), cat).await;
    let s = h.shared().clone();
    let store = s.clip.read().clone().unwrap();
    let now = x_core::unix_now();
    store.insert(&text("아주 오래된"), now - 400 * DAY, &Default::default()).unwrap();
    store.insert(&text("새것"), now, &Default::default()).unwrap();
    assert_eq!(s.retention(), crate::clipboard::Retention::Unlimited);
    h.run("launcher.clipboard.show").await.unwrap();
    ms(100).await;
    assert_eq!(h.sink.last().total, 2);
    // Free로 바뀌면 숨기고 개수를 알린다. 지우지는 않는다.
    h.catalog.pro.store(false, Ordering::SeqCst);
    h.run("launcher.clipboard.show").await.unwrap();
    ms(100).await;
    let vm = h.sink.last();
    assert_eq!(vm.total, 1);
    assert!(vm.message.unwrap().contains("1개"));
    assert_eq!(h.inst.status()["clipboard_scheduled_deletion"], 1);
    assert_eq!(store.count(), 2);
}

// ───────────────────────────── 팔레트 ─────────────────────────────

/// 앱이나 창을 앞으로 가져오며 닫을 때는 이전 앱으로 돌아가지 말라고 알린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn focus_is_handed_over_only_when_opening_something_fr_lau_003() {
    let h = Harness::new("").await;
    let close = |q: &'static str| {
        let h = &h;
        async move {
            h.run("launcher.palette.open").await.unwrap();
            h.query(q).await;
            h.intent(PaletteIntent::Activate { secondary: false }).await;
            let vm = h.sink.last();
            assert!(!vm.visible);
            vm.handoff
        }
    };
    assert!(close("safari").await, "앱 실행");
    assert!(!close("1+1").await, "복사는 이전 앱으로 돌아간다");
    assert!(!close("휴지통").await, "커맨드는 이전 앱에 적용될 수 있다");
    h.run("launcher.palette.open").await.unwrap();
    h.intent(PaletteIntent::Close).await;
    assert!(!h.sink.last().handoff, "그냥 닫기");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tab_completes_or_enters_args_fr_lau_005() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    h.query("safa").await;
    h.intent(PaletteIntent::Complete).await;
    assert_eq!(h.sink.last().query, "Safari");
    // 선택 인자만 있어도 Tab이면 묻고, 건너뛸 수 있다.
    h.query("기록 일시 정지").await;
    h.intent(PaletteIntent::Complete).await;
    let vm = h.sink.last();
    assert!(matches!(&vm.mode, PaletteMode::Args { arg_label, .. } if arg_label == "기간"));
    h.query("10m").await;
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(80).await;
    let call = h.invoker.calls.lock().pop().unwrap();
    assert_eq!((call.command.as_str(), call.i64_arg("duration")), ("launcher.clipboard.pause", Some(600)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reopening_restores_recent_state_fr_lau_010() {
    let h = Harness::new("[palette]\nrestore_within = \"1s\"").await;
    h.run("launcher.palette.toggle").await.unwrap();
    h.query("safari").await;
    h.intent(PaletteIntent::Close).await;
    h.run("launcher.palette.toggle").await.unwrap();
    assert_eq!(h.sink.last().query, "safari");
    assert_eq!(first_title(&h.sink.last()), "Safari");
    h.intent(PaletteIntent::Close).await;
    ms(1100).await;
    h.run("launcher.palette.toggle").await.unwrap();
    assert_eq!(h.sink.last().query, "", "시간이 지나면 빈 루트");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_results_can_be_restored_fr_lau_027() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    h.query("safari").await;
    h.intent(PaletteIntent::ToggleActions).await;
    h.intent(PaletteIntent::ActivateRow { id: "act:hideresult".into() }).await;
    assert!(h.query("safari").await.rows().all(|r| r.title != "Safari"));
    h.run("launcher.history.hidden").await.unwrap();
    assert_eq!(first_title(&h.sink.last()), "Safari");
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    assert_eq!(h.sink.last().total, 0);
    h.run("launcher.palette.open").await.unwrap();
    assert_eq!(first_title(&h.query("safari").await), "Safari");
    // 결과 하나의 기록 지우기와 전체 초기화
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    let usage = || Usage::from_json(h.shared().ctx.env.state.get("launcher", "frecency"));
    assert!(usage().frecency.contains_key("app:com.apple.Safari"));
    h.run("launcher.palette.open").await.unwrap();
    h.query("safari").await;
    h.intent(PaletteIntent::ToggleActions).await;
    h.intent(PaletteIntent::ActivateRow { id: "act:forget".into() }).await;
    assert!(usage().frecency.is_empty() && usage().learned.is_empty());
    h.shared().usage.lock().record("a", "b", 1);
    h.run("launcher.history.clear").await.unwrap();
    assert!(usage().frecency.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sources_follow_settings_fr_lau_028() {
    let cfg = "[sources]\nsnippets = { max_in_root = 1 }\nquicklinks = { enabled = false }\napps = { in_root = false }\nclipboard = { in_root = true }";
    let h = with_files(cfg, &[("snippets.toml", SNIPPETS)]).await;
    h.fake.external_copy(text("주소 메모"));
    h.shared().poll_clipboard().await;
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("주소").await;
    let count = |p: &str| vm.rows().filter(|r| r.id.starts_with(p)).count();
    assert_eq!((count("snip:"), count("clip:")), (1, 1));
    assert!(h.query("safari").await.rows().all(|r| !r.id.starts_with("app:")));
    assert!(h.query("g rust").await.rows().all(|r| !r.id.starts_with("link:")));
}

/// 조건이 참이 될 때까지 기다린다. 부하가 걸린 기계에서도 고정 대기처럼 흔들리지 않는다.
async fn until(f: impl Fn() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        ms(10).await;
    }
    panic!("5초 안에 조건이 참이 되지 않음");
}

/// 첫 조각에서 끝나지 않아도 이어서 끝까지 찾고, 새 입력이 오면 이전 질의는 버린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_continues_in_slices_fr_lau_021_020() {
    let mut apps: Vec<AppEntry> = (0..900).map(|i| app(&format!("t.{i}"), &format!("Filler {i}"), None)).collect();
    apps.push(app("t.last", "Zebra", None));
    let h = Harness::with("", apps, Vec::new()).await;
    *h.shared().slice.write() = Duration::ZERO;
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("zebra").await;
    assert_eq!(vm.total, 0, "첫 조각에는 아직 없다");
    until(|| first_title(&h.sink.last()) == "Zebra").await;
    // 조각내도 결과는 한 번에 찾은 것과 같다.
    let ids = || h.shared().palette.lock().hits.iter().map(|h| h.data.id.clone()).collect::<Vec<_>>();
    *h.shared().slice.write() = Duration::from_secs(10);
    h.query("filler 1").await;
    let whole = ids();
    assert!(whole.len() > 1);
    h.query("zebra").await;
    *h.shared().slice.write() = Duration::ZERO;
    h.query("filler 1").await;
    until(|| ids() == whole).await;
    h.query("filler").await;
    let g = h.query("zebra").await.generation;
    until(|| h.sink.last().generation == g && h.sink.last().total == 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_view_filters_and_previews_fr_lau_042_009() {
    let h = Harness::new("").await;
    let now = x_core::unix_now();
    h.fake.with(|w| {
        for (name, age) in [("보고서.pdf", 1), ("보고서.txt", 1), ("옛 보고서.pdf", 100)] {
            let path = format!("/d/{name}");
            w.files.push(FileHit { path: path.clone(), name: name.into(), is_dir: false });
            let info = x_pal::FileInfo {
                is_dir: false,
                size: 1500,
                modified: Some(now - age * 86_400),
                head: name.ends_with("txt").then(|| "본문 앞부분".into()),
            };
            w.launcher.file_info.insert(path, info);
        }
    });
    h.run("launcher.files.search").await.unwrap();
    for (q, n) in [("보고서", 3), ("보고서 종류:pdf", 2), ("보고서 종류:pdf 수정:7일", 1), ("보고서 종류:폴더", 0)]
    {
        h.query(q).await;
        ms(150).await;
        assert_eq!(h.sink.last().total, n, "{q}");
    }
    assert_eq!(h.sink.last().message.as_deref(), Some("맞는 파일이 없습니다"));
    h.query("보고서 종류:txt").await;
    ms(200).await;
    let p = h.sink.last().preview.unwrap();
    assert_eq!(p.body, "본문 앞부분");
    assert_eq!(p.thumbnail_path.as_deref(), Some("/d/보고서.txt"));
    assert!(p.meta.iter().any(|(_, v)| v == "1.5 KB"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transliteration_and_user_aliases_fr_lau_037() {
    let h = Harness::new("[search]\napp_aliases = [\"com.apple.Keynote=발표\", \"broken\"]").await;
    h.run("launcher.palette.open").await.unwrap();
    for (q, want) in [("크롬", "Google Chrome"), ("슬랙", "Slack"), ("ㅋㄹ", "Google Chrome"), ("발표", "Keynote")]
    {
        assert_eq!(first_title(&h.query(q).await), want, "{q}");
    }
    let h = Harness::new("[search]\ntransliteration_aliases = false").await;
    h.run("launcher.palette.open").await.unwrap();
    assert_ne!(first_title(&h.query("슬랙").await), "Slack");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unavailable_commands_carry_a_badge_fr_lau_040_006() {
    let mut cmds = test_commands();
    let mut add = |id: &str, title: &str, key: &str| {
        let e = CommandEntry {
            disabled_reason: Some(LocalizedText::new(key)),
            shortcut: Some("⌘1".into()),
            ..entry(titled(id, title))
        };
        cmds.push(e);
    };
    add("macro.run.all", "Qwopro", "error.command.pro_required");
    add("x.need.perm", "Qwoperm", "pal.macos.accessibility_permission");
    let h = Harness::with("", test_apps(), cmds).await;
    h.run("launcher.palette.open").await.unwrap();
    for (q, badge) in [("qwopro", "Pro"), ("qwoperm", "권한 필요"), ("snap left", "꺼짐")] {
        assert_eq!(h.query(q).await.rows().next().unwrap().badge, badge, "{q}");
    }
    let row = h.query("qwopro").await.rows().next().unwrap().clone();
    assert_eq!((row.shortcut.as_str(), row.highlight.as_slice()), ("⌘1", &[(0, 6)][..]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removed_app_leaves_the_index_fr_lau_041() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    h.query("safari").await;
    h.fake.fail_next("apps", x_pal::PalError::NotFound);
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(100).await;
    assert_eq!(h.sink.huds.lock().last().unwrap().text, "앱을 실행하지 못했습니다");
    h.run("launcher.palette.open").await.unwrap();
    assert!(h.query("safari").await.rows().all(|r| r.title != "Safari"));
}

/// 모듈이 신호로 내놓은 후보에서 인자를 고른다. 후보가 없으면 자유 입력이다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn argument_candidates_come_from_signal_fr_lau_007() {
    let mut cmds = test_commands();
    cmds.push(entry(titled("menubar.item.show", "Qwoshow").arg(ArgSpec::new("item", ArgKind::String).required())));
    let h = Harness::with("", test_apps(), cmds).await;
    let list = serde_json::json!([
        { "value": "com.vpn#0", "label": "연결됨", "detail": "회사 VPN" },
        { "value": "com.mic#0", "label": "마이크", "detail": "소리" },
    ]);
    h.shared().ctx.env.bus.set("ui.args.menubar.item", list);
    let enter = || async {
        h.run("launcher.palette.open").await.unwrap();
        h.query("qwoshow").await;
        h.intent(PaletteIntent::Activate { secondary: false }).await;
    };
    enter().await;
    assert_eq!(h.sink.last().total, 2);
    assert_eq!(first_title(&h.query("ㅁㅇㅋ").await), "마이크");
    assert_eq!(h.query("없는것").await.message.as_deref(), Some("맞는 항목이 없습니다"));
    assert_eq!(first_title(&h.query("vpn").await), "연결됨", "설명으로도 찾는다");
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(80).await;
    assert_eq!(h.invoker.calls.lock().pop().unwrap().str_arg("item"), Some("com.vpn#0"));
    h.shared().ctx.env.bus.set("ui.args.menubar.item", serde_json::json!([]));
    enter().await;
    assert_eq!(first_title(&h.query("com.x#1").await), "com.x#1");
}

/// 기간 후보는 빠른 선택이고 목록에 없는 값도 받는다. 후보를 기다리는 인자는 묻는 동안에만 알린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_candidates_and_wanted_signal_fr_pwr_015_fr_mon_074() {
    let h = Harness::new("").await;
    let bus = h.shared().ctx.env.bus.clone();
    let wanted = || bus.get("ui.args.wanted").unwrap_or_default();
    h.run("launcher.palette.open").await.unwrap();
    assert_eq!(wanted(), serde_json::Value::Null);
    h.query("keep awake").await;
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    assert_eq!(wanted(), serde_json::json!("power.duration"));
    // 모듈이 나중에 후보를 올려도 열린 목록에 반영된다.
    let c = |v: &str, l: &str| serde_json::json!({ "value": v, "label": l, "detail": "" });
    bus.set("ui.args.power.duration", serde_json::json!([c("900s", "15분"), c("3600s", "1시간")]));
    for _ in 0..200 {
        if h.sink.last().total == 2 {
            break;
        }
        ms(10).await;
    }
    assert_eq!(h.sink.last().rows().map(|r| r.title.clone()).collect::<Vec<_>>(), ["15분", "1시간"]);
    assert_eq!(first_title(&h.query("45m").await), "45m", "목록에 없는 기간");
    h.query("15").await;
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    ms(80).await;
    let call = h.invoker.calls.lock().pop().unwrap();
    assert_eq!(call.args.get("duration"), Some(&ArgValue::Int(900)));
    assert_eq!(wanted(), serde_json::Value::Null, "닫으면 거둔다");
}

/// 하위 화면은 모두 같은 팔레트 창 안에서 커맨드로 바로 열린다. 확장 화면은 확장의 커맨드가 신호로 연다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_lau_008_every_sub_view_opens_by_command() {
    use x_core::bus::CoreEvent;
    use x_core::ext_view::{ExtView, SIGNAL_EXT_VIEW};
    let h = Harness::new("").await;
    let mut seen = std::collections::BTreeSet::new();
    let mut check = |what: &str, vm: PaletteVm| {
        assert!(vm.visible, "{what}");
        let PaletteMode::Sub { title } = vm.mode else { panic!("{what}: 하위 화면이 아니다") };
        assert!(seen.insert(title.clone()), "{what}: 다른 화면과 제목이 같다 ({title})");
    };
    for id in ["launcher.clipboard.show", "launcher.snippets.show", "launcher.files.search", "launcher.window.switch"] {
        h.run(id).await.unwrap();
        ms(80).await;
        check(id, h.sink.last());
        h.intent(PaletteIntent::Close).await;
        ms(80).await;
        assert!(!h.sink.last().visible, "{id}");
    }
    let view = ExtView { ext: "dev.a".into(), name: "과일".into(), title: "가".repeat(500), ..Default::default() };
    h.shared().ctx.env.bus.emit(CoreEvent::Signal { id: SIGNAL_EXT_VIEW.into(), value: serde_json::json!(view) });
    ms(80).await;
    let vm = h.sink.last();
    let PaletteMode::Sub { title } = &vm.mode else { panic!() };
    assert!(
        title.starts_with("과일 · ") && title.chars().count() < 80,
        "긴 제목이 확장 이름을 밀어내지 못한다: {title}"
    );
    check("ext", vm);
}

/// 확장 화면: `live`면 검색어를 확장에 넘기고 스스로 거르지 않는다. 떠나면 알린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_lau_048_live_extension_view_forwards_queries() {
    use x_core::bus::CoreEvent;
    use x_core::ext_view::*;
    let h = Harness::new("").await;
    let bus = h.shared().ctx.env.bus.clone();
    let mut rx = bus.subscribe();
    let show = |items: &[&str], body: Option<&str>| {
        let items = items.iter().map(|t| ExtItem { id: t.to_lowercase(), title: (*t).into(), ..Default::default() });
        let v = ExtView {
            ext: "dev.a".into(),
            name: "A".into(),
            items: items.collect(),
            live: true,
            body: body.map(String::from),
            ..Default::default()
        };
        bus.emit(CoreEvent::Signal { id: SIGNAL_EXT_VIEW.into(), value: serde_json::json!(v) });
    };
    let mut events = || {
        let mut out = Vec::new();
        while let Ok(e) = rx.try_recv() {
            if let CoreEvent::Signal { id, value } = e
                && id == SIGNAL_EXT_EVENT
            {
                out.push(serde_json::from_value::<ExtEvent>(value).unwrap().action);
            }
        }
        out
    };
    show(&["One", "Two"], None);
    ms(80).await;
    assert_eq!(h.sink.last().total, 2);
    assert_eq!(events(), [], "처음 열 때는 묻지 않는다");
    assert_eq!(h.query("zz").await.total, 2, "거르는 것은 확장이다");
    assert_eq!(events(), [ExtAction::Query("zz".into())]);
    show(&["Three"], None);
    ms(80).await;
    assert_eq!((first_title(&h.sink.last()), h.sink.last().query), ("Three".into(), "zz".into()));
    show(&[], Some("본문"));
    ms(80).await;
    assert_eq!(h.sink.last().preview.unwrap().body, "본문");
    h.intent(PaletteIntent::Close).await;
    ms(80).await;
    assert_eq!(events(), [ExtAction::Close]);
    assert!(bus.list("ui.ext.").is_empty(), "화면 내용과 검색어를 남기지 않는다");
}

// ───────────────────────────── 감사에서 나온 결함 ─────────────────────────────

/// 셸은 팔레트를 띄우며 X를 앞에 둔다. 닫은 뒤 이전 앱이 돌아올 때까지 커맨드도 붙여넣기도 시작하지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn commands_wait_for_the_previous_app_fr_win_011_fr_lau_072() {
    let h = Harness::new("").await;
    let x = x_pal::WindowInfo {
        id: x_pal::WindowId(77),
        app_id: "dev.x".into(),
        ..h.fake.with(|w| w.windows[&x_pal::WindowId(1)].clone())
    };
    h.fake.put_window(x);
    let run = async |q: &str| {
        h.fake.focus_window(Some(x_pal::WindowId(1)));
        h.run("launcher.palette.open").await.unwrap();
        h.fake.focus_window(Some(x_pal::WindowId(77)));
        h.query(q).await;
        h.fake.clear_calls();
        h.intent(PaletteIntent::Activate { secondary: q == "1+1" }).await;
        ms(200).await;
    };
    run("휴지통").await;
    assert!(h.invoker.calls.lock().is_empty(), "아직 X의 창이 앞에 있다");
    h.fake.focus_window(Some(x_pal::WindowId(1)));
    until(|| !h.invoker.calls.lock().is_empty()).await;
    // 붙여넣기: 끝내 돌아오지 않으면 ⌘V를 보내지 않고 안내한다 (§11).
    run("1+1").await;
    assert!(!h.fake.calls().contains(&Call::Paste));
    let hint = h.shared().text("launcher.clipboard.paste_manually");
    until(|| h.sink.huds.lock().iter().any(|v| v.text == hint)).await;
    assert!(!h.fake.calls().contains(&Call::Paste));
    assert_eq!(clip_text(&h).as_deref(), Some("2"));
    run("1+1").await;
    h.fake.focus_window(Some(x_pal::WindowId(1)));
    until(|| h.fake.calls().contains(&Call::Paste)).await;
}

/// 제외 앱에서 복사하고 다음 확인 전에 앱을 바꿔도 기록하지 않는다. 그다음 복사는 기록한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn excluded_app_is_remembered_between_polls_fr_lau_075() {
    let h = Harness::new("[clipboard]\nexclude_apps = [\"com.secret\"]").await;
    let s = h.shared().clone();
    h.fake.activate("com.secret");
    h.fake.external_copy(text("pw"));
    h.fake.activate("com.example.editor");
    s.poll_clipboard().await;
    ms(20).await;
    assert_eq!(s.clip.read().as_ref().unwrap().count(), 0);
    h.fake.external_copy(text("ok"));
    s.poll_clipboard().await;
    until(|| s.clip.read().as_ref().unwrap().count() == 1).await;
}

/// 보존 규칙은 설정 읽기 잠금을 쥔 채 다시 읽지 않는다. 그 사이 쓰기가 기다리면 멈춘다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retention_does_not_deadlock_with_config_change_fr_lau_078() {
    let h = Harness::new("[clipboard]\nretention_days = 0").await;
    let (a, b) = (h.shared().clone(), h.shared().clone());
    let read = tokio::task::spawn_blocking(move || {
        for _ in 0..50_000 {
            let _ = a.retention();
        }
    });
    let write = tokio::task::spawn_blocking(move || {
        for _ in 0..50_000 {
            let c = b.cfg();
            *b.cfg.write() = c;
        }
    });
    tokio::time::timeout(Duration::from_secs(60), async { tokio::join!(read, write) }).await.map(|_| ()).expect("교착");
}

/// 앞쪽 결과가 모두 제외 대상이어도 맞는 파일을 찾고, 파일 화면에는 개수 상한이 없다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_filters_do_not_hide_later_matches_fr_lau_042() {
    let h = Harness::new("").await;
    let hit = |p: String| FileHit { name: p.rsplit('/').next().unwrap().into(), path: p, is_dir: false };
    h.fake.with(|w| {
        w.files.extend((0..1500).map(|i| hit(format!("/d/node_modules/report{i}.txt"))));
        w.files.extend((0..700).map(|i| hit(format!("/d/report{i}.txt"))));
    });
    h.run("launcher.palette.open").await.unwrap();
    h.query("report").await;
    until(|| h.sink.last().rows().any(|r| r.id.starts_with("file:"))).await;
    h.run("launcher.files.search").await.unwrap();
    h.query("report").await;
    until(|| h.sink.last().total == 700).await;
}

/// 색인이 바뀐 뒤 온 결과로 검색이 처음부터 다시 시작돼도 끝까지 간다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scan_restarts_after_index_change_fr_lau_021() {
    let mut apps: Vec<AppEntry> = (0..900).map(|i| app(&format!("t.{i}"), &format!("Filler {i}"), None)).collect();
    apps.push(app("t.last", "Zebra", None));
    let h = Harness::with("", apps.clone(), Vec::new()).await;
    h.run("launcher.palette.open").await.unwrap();
    h.query("zebra").await;
    until(|| h.sink.last().total == 1).await;
    ms(150).await;
    *h.shared().slice.write() = Duration::ZERO;
    apps.push(app("t.last2", "Zebra Two", None));
    h.shared().engine.write().set_apps(&apps, Lang::Ko);
    h.shared().after_async_result();
    until(|| h.sink.last().total == 2).await;
}

/// 액션 패널이 열린 동안 온 결과는 패널을 닫으면 보인다. 고른 행은 그대로다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn results_arriving_under_the_panel_show_on_close_fr_lau_060_022() {
    let h = Harness::new("").await;
    h.catalog.providers.lock().push(provider("t", "제공자", vec![hit("a", "Safari 기록", &[])], 80));
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("safari").await;
    let first = vm.rows().next().unwrap().id.clone();
    h.intent(PaletteIntent::ToggleActions).await;
    ms(300).await;
    h.intent(PaletteIntent::ToggleActions).await;
    let vm = h.sink.last();
    assert!(vm.rows().any(|r| r.id.starts_with("prov:")), "{:?}", vm.sections);
    assert_eq!(vm.rows().next().unwrap().id, first);
}

/// 패널이 보여 주는 창 안 단축키가 실제로 듣는다. 고른 결과에 없는 액션이면 아무 일도 없다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn action_shortcuts_work_fr_lau_060() {
    let h = Harness::new("").await;
    h.fake.external_copy(text("지울 것"));
    h.shared().poll_clipboard().await;
    until(|| h.shared().clip.read().as_ref().unwrap().count() == 1).await;
    let key = |k: &str| PaletteIntent::Shortcut { key: k.into() };
    h.run("launcher.clipboard.show").await.unwrap();
    h.intent(PaletteIntent::ToggleActions).await;
    let shown = h.sink.last().actions.unwrap();
    assert!(shown.iter().any(|a| a.shortcut == "⌘⇧P") && shown.iter().any(|a| a.shortcut == "⌘⌫"));
    h.intent(key("⇧P")).await;
    assert!(h.shared().clip.read().as_ref().unwrap().list()[0].pinned);
    h.intent(key("⇧F")).await;
    assert!(h.sink.last().visible, "클립보드 항목에는 위치 보기가 없다");
    h.intent(key("⌫")).await;
    assert_eq!(h.shared().clip.read().as_ref().unwrap().count(), 0);
}

/// 창 결과에도 보조 액션이 있다. 창 모듈이 꺼져 있으면 배치 커맨드는 내지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn window_results_have_secondary_actions_fr_lau_060() {
    let mut commands = test_commands();
    commands.push(entry(titled("window.snap.maximize", "Maximize")));
    let h = Harness::with("", test_apps(), commands).await;
    h.run("launcher.window.switch").await.unwrap();
    until(|| h.sink.last().total == 1).await;
    h.intent(PaletteIntent::ToggleActions).await;
    let ids: Vec<String> = h.sink.last().actions.unwrap().into_iter().map(|a| a.id).collect();
    assert_eq!(ids.len(), 4, "꺼진 왼쪽 절반은 없다: {ids:?}");
    h.intent(PaletteIntent::ActivateRow { id: ids[3].clone() }).await;
    until(|| !h.invoker.calls.lock().is_empty()).await;
    let call = h.invoker.calls.lock().pop().unwrap();
    assert_eq!((call.command.as_str(), call.str_arg("window")), ("window.snap.maximize", Some("1")));
    h.run("launcher.window.switch").await.unwrap();
    until(|| h.sink.last().total == 1).await;
    h.intent(PaletteIntent::Activate { secondary: true }).await;
    until(|| h.fake.with(|w| w.windows.is_empty())).await;
}

/// 커맨드·시스템 동작·계산기도 소스로서 끄고 개수를 정한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn commands_calculator_and_system_are_sources_fr_lau_028() {
    let ids = async |cfg: &str, q: &str| -> Vec<String> {
        let h = Harness::new(cfg).await;
        h.run("launcher.palette.open").await.unwrap();
        h.query(q).await.rows().map(|r| r.id.clone()).collect()
    };
    let has = |v: &[String], p: &str| v.iter().any(|i| i.starts_with(p));
    assert!(has(&ids("", "휴지통").await, "cmd:launcher.system."));
    assert!(!has(&ids("[sources]\nsystem = { enabled = false }", "휴지통").await, "cmd:launcher.system."));
    let v = ids("[sources]\ncommands = { in_root = false }", "휴지통").await;
    assert!(has(&v, "cmd:launcher.system."), "시스템 동작은 따로다: {v:?}");
    assert!(!has(&ids("[sources]\ncommands = { enabled = false }", "awake 2h").await, "cmd:"));
    let v = ids("[sources]\ncommands = { max_in_root = 1 }", "클립보드").await;
    assert_eq!(v.iter().filter(|i| i.starts_with("cmd:")).count(), 1);
    let n = ids("", "1+1").await.len();
    assert!(n > 0 && !ids("[sources]\ncalculator = { enabled = false }", "1+1").await.iter().any(|i| i == "calc"));
}

/// Tab으로 인자 단계에 들어가도 한 줄에 적은 인자는 학습 기록에 남지 않는다 (§12).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tab_does_not_learn_arguments_fr_lau_026() {
    let mut commands = test_commands();
    commands.push(entry(
        titled("t.two.args", "Twofold")
            .arg(ArgSpec::new("a", ArgKind::Duration).required())
            .arg(ArgSpec::new("b", ArgKind::Bool)),
    ));
    let h = Harness::with("", test_apps(), commands).await;
    h.run("launcher.palette.open").await.unwrap();
    h.query("twofold 2h").await;
    h.intent(PaletteIntent::Complete).await;
    assert!(matches!(h.sink.last().mode, PaletteMode::Args { .. }));
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    until(|| !h.invoker.calls.lock().is_empty()).await;
    let u = Usage::from_json(h.shared().ctx.env.state.get("launcher", "frecency"));
    assert_eq!(u.learned.keys().collect::<Vec<_>>(), ["twofold"]);
}

/// 기간을 정한 일시 중지는 다음 복사를 기다리지 않고 끝난다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timed_clipboard_pause_ends_by_itself_fr_lau_081() {
    let h = Harness::new("").await;
    let inv = Invocation::new("launcher.clipboard.pause", Origin::Palette).with_arg("duration", ArgValue::Int(1));
    h.inst.handle(inv).await.unwrap();
    assert_eq!(h.inst.status()["clipboard_paused"], true);
    until(|| h.shared().ctx.env.bus.get("launcher.clipboard.paused") == Some(serde_json::json!(false))).await;
    assert_eq!(h.inst.status()["clipboard_paused"], false);
}

/// 서식 없이 붙여넣은 뒤 원래 클립보드의 서식이 돌아온다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paste_plain_keeps_the_original_fr_lau_072() {
    let h = Harness::new("").await;
    h.fake.with(|w| w.launcher.record_text = true);
    h.fake.external_copy(ClipContent { html: Some("<b>A</b>".into()), ..text("A") });
    h.run("launcher.clipboard.paste-plain").await.unwrap();
    assert!(h.fake.calls().contains(&Call::PasteText("A".into())));
    until(|| h.fake.with(|w| w.clipboard.html.is_some())).await;
}
