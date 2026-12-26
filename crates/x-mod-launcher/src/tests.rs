//! 모듈 수준 시험 (가짜 PAL). 요구사항 ID를 이름에 적는다.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use x_core::accounting::Accounting;
use x_core::bus::SignalBus;
use x_core::manager::InputService;
use x_core::scheduler::Scheduler;
use x_core::store::MemoryStore;
use x_core::tasks::TaskSet;
use x_core::{
    ArgKind, ArgSpec, ArgValue, CommandCatalog, CommandEntry, CommandError, CommandSpec, Invocation, Invoker,
    Localizer, ModuleContext, ModuleEnv, ModuleFactory, ModuleInstance, Origin, Outcome, OutcomeStatus, ProviderHit,
    ProviderInfo,
};
use x_i18n::{Catalog, Lang, LocalizedText};
use x_pal::{AppEntry, ClipContent, FileHit};
use x_pal_fake::{Call, Fake, Profile};
use x_viewmodel::{
    HudVm, PaletteIntent, PaletteMode, PaletteVm, PanelVm, SafeModeVm, SettingsVm, ShellRequest, ShellSink,
    StatusItemsVm,
};

use crate::LauncherInstance;
use crate::clipboard::Inserted;
use crate::index::{Engine, SearchOpts};
use crate::instance::Shared;
use crate::usage::Usage;

mod services;

// ───────────────────────────── 시험 도구 ─────────────────────────────

#[derive(Default)]
struct RecSink {
    palettes: Mutex<Vec<PaletteVm>>,
    huds: Mutex<Vec<HudVm>>,
    requests: Mutex<Vec<ShellRequest>>,
}

impl ShellSink for RecSink {
    fn palette(&self, vm: PaletteVm) {
        self.palettes.lock().push(vm);
    }
    fn hud(&self, vm: HudVm) {
        self.huds.lock().push(vm);
    }
    fn status_items(&self, _: StatusItemsVm) {}
    fn panel(&self, _: PanelVm) {}
    fn settings(&self, _: SettingsVm) {}
    fn safe_mode(&self, _: SafeModeVm) {}
    fn request(&self, r: ShellRequest) {
        self.requests.lock().push(r);
    }
}

impl RecSink {
    fn last(&self) -> PaletteVm {
        self.palettes.lock().last().cloned().expect("팔레트 뷰 모델이 없다")
    }
}

#[derive(Default)]
struct RecInvoker {
    calls: Mutex<Vec<Invocation>>,
    /// 다음 호출이 낼 오류.
    fail: Mutex<Option<CommandError>>,
}

#[async_trait]
impl Invoker for RecInvoker {
    async fn invoke(&self, inv: Invocation) -> Result<Outcome, CommandError> {
        self.calls.lock().push(inv);
        if let Some(e) = self.fail.lock().take() {
            return Err(e);
        }
        Ok(Outcome { status: OutcomeStatus::Done, result: None, message: None, undoable: false, undo_token: None })
    }
}

/// 시험용 검색 제공자.
#[derive(Clone)]
struct TestProvider {
    id: &'static str,
    title: &'static str,
    hits: Vec<ProviderHit>,
    delay: Duration,
}

#[derive(Default)]
struct TestCatalog {
    entries: Vec<CommandEntry>,
    providers: Mutex<Vec<TestProvider>>,
    /// 제공자가 받은 질의.
    asked: Mutex<Vec<(String, String)>>,
    dir: Option<std::path::PathBuf>,
    pro: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl CommandCatalog for TestCatalog {
    fn entries(&self) -> Vec<CommandEntry> {
        self.entries.clone()
    }
    fn providers(&self) -> Vec<ProviderInfo> {
        let title = |t: &str| LocalizedText::new(t);
        self.providers.lock().iter().map(|p| ProviderInfo { id: p.id.into(), title: title(p.title) }).collect()
    }
    async fn search(&self, provider: &str, query: &str, _limit: usize) -> Vec<ProviderHit> {
        self.asked.lock().push((provider.into(), query.into()));
        let p = self.providers.lock().iter().find(|p| p.id == provider).cloned().unwrap();
        tokio::time::sleep(p.delay).await;
        p.hits
    }
    fn pro(&self) -> bool {
        self.pro.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn config_dir(&self) -> Option<std::path::PathBuf> {
        self.dir.clone()
    }
}

fn entry(spec: CommandSpec) -> CommandEntry {
    CommandEntry { spec, disabled_reason: None, shortcut: None, aliases: Vec::new() }
}

/// 사전에 없는 키는 키 그대로 보이므로 제목을 그대로 쓸 수 있다.
fn titled(id: &str, title: &str) -> CommandSpec {
    let mut s = CommandSpec::new(id, "icon.test");
    s.title = LocalizedText::new(title);
    s.description = LocalizedText::new("");
    s
}

fn test_commands() -> Vec<CommandEntry> {
    let mut v: Vec<CommandEntry> = crate::commands().into_iter().map(entry).collect();
    v.push(entry(
        titled("power.awake.start", "Keep Awake")
            .keywords(&["awake", "깨어 있기"])
            .arg(ArgSpec::new("duration", ArgKind::Duration).required()),
    ));
    v.push(CommandEntry {
        disabled_reason: Some(LocalizedText::new("error.module.disabled").arg("module", "window")),
        ..entry(titled("window.snap.left-half", "Snap Left Half"))
    });
    v
}

fn app(id: &str, name: &str, ko: Option<&str>) -> AppEntry {
    let mut localized = vec![("en".to_string(), name.to_string())];
    if let Some(k) = ko {
        localized.push(("ko".to_string(), k.to_string()));
    }
    AppEntry {
        id: id.into(),
        name: name.into(),
        localized_names: localized,
        path: format!("/Applications/{name}.app"),
        running: false,
    }
}

fn test_apps() -> Vec<AppEntry> {
    vec![
        app("com.kakao.KakaoTalk", "KakaoTalk", Some("카카오톡")),
        app("com.google.Chrome", "Google Chrome", None),
        app("com.apple.calculator", "Calculator", Some("계산기")),
        app("com.apple.Notes", "Notes", Some("메모")),
        app("com.apple.Keynote", "Keynote", None),
        app("com.apple.Safari", "Safari", None),
        app("com.tinyspeck.slackmacgap", "Slack", None),
        app("com.apple.camera", "Photo Booth", Some("포토 부스")),
    ]
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!(
        "x-launcher-mod-{}-{}-{}",
        std::process::id(),
        name,
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    d
}

struct Harness {
    fake: Fake,
    sink: Arc<RecSink>,
    invoker: Arc<RecInvoker>,
    inst: Arc<LauncherInstance>,
    catalog: Arc<TestCatalog>,
}

impl Harness {
    async fn new(config: &str) -> Self {
        Self::with(config, test_apps(), test_commands()).await
    }

    async fn with(config: &str, apps: Vec<AppEntry>, commands: Vec<CommandEntry>) -> Self {
        let dir = temp_dir("config");
        Self::build(config, apps, TestCatalog { entries: commands, dir: Some(dir), ..Default::default() }).await
    }

    async fn build(config: &str, apps: Vec<AppEntry>, catalog: TestCatalog) -> Self {
        let fake = Fake::new(Profile::Macos);
        fake.with(|w| w.apps = apps);
        let catalog = Arc::new(catalog);
        let platform = fake.platform();
        let rt = tokio::runtime::Handle::current();
        let sink = Arc::new(RecSink::default());
        let invoker = Arc::new(RecInvoker::default());
        let store = Arc::new(MemoryStore::default());
        let accounting = Accounting::new();
        let data_dir = temp_dir("data");
        let env = ModuleEnv {
            input: InputService::new(platform.input.clone()),
            platform,
            bus: SignalBus::new(),
            scheduler: Scheduler::start(&rt),
            ledger: store.clone(),
            state: store,
            shell: sink.clone(),
            localizer: Arc::new(Localizer::new(Catalog::builtin(), Lang::Ko)),
            data_dir: data_dir.clone(),
            cache_dir: data_dir.join("cache"),
            accounting: accounting.clone(),
            invoker: invoker.clone(),
            commands: catalog.clone(),
            runtime: rt.clone(),
        };
        let account = accounting.account("launcher");
        let ctx = ModuleContext {
            id: "launcher",
            env,
            config: toml::from_str(config).unwrap(),
            tasks: TaskSet::new("launcher", Arc::new(|_, msg| panic!("모듈 패닉: {msg}")), account.clone(), rt),
            account,
        };
        let inst = LauncherInstance::start(ctx).await;
        let h = Self { fake, sink, invoker, inst, catalog };
        h.wait(|s| s.apps_ready.load(std::sync::atomic::Ordering::SeqCst)).await;
        h
    }

    fn shared(&self) -> &Arc<Shared> {
        &self.inst.shared
    }

    async fn wait(&self, f: impl Fn(&Shared) -> bool) {
        for _ in 0..1500 {
            if f(self.shared()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("조건을 기다리다 시간이 지났다");
    }

    async fn intent(&self, i: PaletteIntent) {
        use x_core::ModuleInstance;
        self.inst.on_intent("palette", serde_json::to_value(i).unwrap()).await;
    }

    async fn run(&self, id: &str) -> x_core::CmdResult {
        use x_core::ModuleInstance;
        self.inst.handle(Invocation::new(id, Origin::Palette)).await
    }

    async fn query(&self, q: &str) -> PaletteVm {
        self.intent(PaletteIntent::QueryChanged { text: q.into(), composing: false }).await;
        self.sink.last()
    }
}

fn first_title(vm: &PaletteVm) -> String {
    vm.rows().next().map(|r| r.title.clone()).unwrap_or_default()
}

fn engine() -> (Engine, Localizer) {
    let loc = Localizer::new(Catalog::builtin(), Lang::Ko);
    let mut e = Engine::new();
    e.set_commands(&test_commands(), &loc);
    e.set_apps(&test_apps(), Lang::Ko);
    (e, loc)
}

fn top(e: &Engine, u: &Usage, q: &str) -> String {
    e.search(q, u, &SearchOpts { now: 1_000_000, ..Default::default() })
        .first()
        .map(|h| h.data.id.clone())
        .unwrap_or_default()
}

// ───────────────────────────── 검색 ─────────────────────────────

#[test]
fn korean_search_fr_lau_030_034() {
    let (e, _) = engine();
    let u = Usage::default();
    for q in ["ㅋㅋㅇ", "zkzkdh", "캌", "카카오", "kakao", "카카오톡", "KakaoTalk"] {
        assert_eq!(top(&e, &u, q), "app:com.kakao.KakaoTalk", "질의 {q}");
    }
    assert_eq!(top(&e, &u, "초개ㅡㄷ"), "app:com.google.Chrome");
    assert_eq!(top(&e, &u, "chrome"), "app:com.google.Chrome");
    // 한국어·영어 이름 모두 (FR-LAU-034)
    assert_eq!(top(&e, &u, "계산기"), "app:com.apple.calculator");
    assert_eq!(top(&e, &u, "calcu"), "app:com.apple.calculator");
}

#[test]
fn commands_found_in_both_languages_fr_lau_035() {
    let (e, _) = engine();
    let u = Usage::default();
    assert_eq!(top(&e, &u, "클립보드 히스"), "cmd:launcher.clipboard.show");
    assert_eq!(top(&e, &u, "clipboard hist"), "cmd:launcher.clipboard.show");
    assert_eq!(top(&e, &u, "휴지통"), "cmd:launcher.system.empty-trash");
    assert_eq!(top(&e, &u, "ㅎㅈㅌ"), "cmd:launcher.system.empty-trash");
}

#[test]
fn ranking_is_deterministic_and_prefix_beats_substring_fr_lau_023_024() {
    let (e, _) = engine();
    let u = Usage::default();
    let ids = |q: &str| -> Vec<String> {
        e.search(q, &u, &SearchOpts { now: 1_000_000, ..Default::default() })
            .iter()
            .map(|h| h.data.id.clone())
            .collect()
    };
    let first = ids("note");
    let pn = first.iter().position(|i| i == "app:com.apple.Notes").unwrap();
    let pk = first.iter().position(|i| i == "app:com.apple.Keynote").unwrap();
    assert!(pn < pk, "접두 일치가 부분 문자열보다 위: {first:?}");
    for q in ["note", "s", "ㅋ", "kakao", "a"] {
        let base = ids(q);
        for _ in 0..100 {
            assert_eq!(ids(q), base);
        }
    }
}

#[test]
fn frecency_and_learning_fr_lau_025_026() {
    let mut apps = test_apps();
    apps.push(app("com.test.alpha1", "Alpha One", None));
    apps.push(app("com.test.alpha2", "Alpha Two", None));
    apps.push(app("com.kakao.KakaoMap", "KakaoMap", Some("카카오맵")));
    let mut e = Engine::new();
    e.set_apps(&apps, Lang::Ko);
    let mut u = Usage::default();
    let now = 1_000_000;
    // 동점은 제목 코드포인트 순: "Alpha One" < "Alpha Two"
    assert_eq!(top(&e, &u, "alpha"), "app:com.test.alpha1");
    for _ in 0..3 {
        u.record("x", "app:com.test.alpha2", now - 86_400);
    }
    assert_eq!(top(&e, &u, "alpha"), "app:com.test.alpha2", "프리컨시");
    // 오래된 기록은 반감기로 줄어든다: 1년 전 기록은 순서를 바꾸지 못한다
    let mut old = Usage::default();
    old.record("x", "app:com.test.alpha2", now - 365 * 86_400);
    old.record("x", "app:com.test.alpha1", now - 86_400);
    assert_eq!(top(&e, &old, "alpha"), "app:com.test.alpha1");
    // 학습: "kaka"에서 카카오톡을 골랐다 → 같은 질의에서 맨 위, 연장 질의에서도 가산
    let mut u = Usage::default();
    assert_eq!(top(&e, &u, "kaka"), "app:com.kakao.KakaoMap", "짧은 이름이 더 많이 덮는다");
    u.record("kaka", "app:com.kakao.KakaoTalk", now);
    assert_eq!(top(&e, &u, "kaka"), "app:com.kakao.KakaoTalk");
    assert_eq!(top(&e, &u, "kakao"), "app:com.kakao.KakaoTalk", "연장 질의 가산");
    assert_eq!(top(&e, &u, "kak"), "app:com.kakao.KakaoTalk", "접두 질의 가산");
    // M이 0이면 프리컨시가 높아도 나오지 않는다
    assert!(e.search("zzzz", &u, &SearchOpts { now, ..Default::default() }).is_empty());
}

#[test]
fn inline_args_parse_fr_lau_007() {
    let (e, _) = engine();
    let u = Usage::default();
    let h = e.inline_args("awake 2h", &u, &SearchOpts::default()).expect("인자 해석");
    assert_eq!(h.data.id, "cmd:power.awake.start");
    assert_eq!(h.args.unwrap().get("duration"), Some(&ArgValue::Int(7200)));
    assert_eq!(h.learn_query, "awake");
    assert!(e.inline_args("awake banana", &u, &SearchOpts::default()).is_none());
}

// ───────────────────────────── 팔레트 ─────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn palette_toggle_and_query_fr_lau_001_020() {
    let h = Harness::new("").await;
    h.run("launcher.palette.toggle").await.unwrap();
    let vm = h.sink.last();
    assert!(vm.visible);
    assert_eq!(h.shared().ctx.env.bus.get("launcher.palette.visible"), Some(serde_json::json!(true)));
    let g0 = vm.generation;
    let vm = h.query("ㅋㅋㅇ").await;
    assert!(vm.generation > g0);
    assert_eq!(first_title(&vm), "카카오톡");
    assert_eq!(vm.sections[0].rows[0].source, "앱");
    h.run("launcher.palette.toggle").await.unwrap();
    assert!(!h.sink.last().visible);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activate_app_launches_and_records_usage_fr_lau_041() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    h.query("초개ㅡㄷ").await;
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    assert!(!h.sink.last().visible, "실행 전에 닫는다");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(h.fake.calls().contains(&Call::Launch("com.google.Chrome".into())));
    let saved = h.shared().ctx.env.state.get("launcher", "frecency").unwrap();
    let u = Usage::from_json(Some(saved));
    assert!(u.frecency.contains_key("app:com.google.Chrome"));
    assert_eq!(u.learned.get("초개ㅡㄷ").unwrap().result, "app:com.google.Chrome");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_with_required_arg_enters_args_mode_fr_lau_007() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("keep awake").await;
    assert_eq!(first_title(&vm), "Keep Awake");
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    let vm = h.sink.last();
    match &vm.mode {
        PaletteMode::Args { chip, .. } => assert_eq!(chip, "Keep Awake"),
        m => panic!("인자 단계가 아니다: {m:?}"),
    }
    assert!(vm.message.is_some(), "빈 입력이면 안내 문구");
    let vm = h.query("banana").await;
    assert_eq!(vm.total, 0);
    let vm = h.query("2h").await;
    assert_eq!(vm.total, 1);
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    assert!(!h.sink.last().visible);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let calls = h.invoker.calls.lock().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].command.as_str(), "power.awake.start");
    assert_eq!(calls[0].origin, Origin::Palette);
    assert_eq!(calls[0].args.get("duration"), Some(&ArgValue::Int(7200)));
    // 학습 기록에는 인자 텍스트가 없다 (§12)
    let u = Usage::from_json(h.shared().ctx.env.state.get("launcher", "frecency"));
    assert!(u.learned.contains_key("keep awake"));
    assert!(u.learned.keys().all(|k| !k.contains("2h")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inline_args_invoke_directly_fr_lau_007() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("awake 2h").await;
    let row = vm.rows().next().unwrap();
    assert_eq!(row.id, "cmd:power.awake.start");
    assert!(row.subtitle.contains("2h") || row.subtitle.contains("7200"));
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let calls = h.invoker.calls.lock().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].args.get("duration"), Some(&ArgValue::Int(7200)));
    let u = Usage::from_json(h.shared().ctx.env.state.get("launcher", "frecency"));
    assert!(u.learned.contains_key("awake") && !u.learned.contains_key("awake 2h"));
}

/// 실패하면 입력하던 그대로 다시 열어 이유를 보인다. 확인·권한은 디스패처의 HUD에 맡긴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failure_is_shown_in_the_palette_fr_cmd_031() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    h.query("awake 2h").await;
    *h.invoker.fail.lock() = Some(CommandError::failed("launcher.error.open"));
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(h.invoker.calls.lock()[0].context.shows_errors, "디스패처가 HUD를 또 띄우지 않는다");
    let vm = h.sink.last();
    assert!(vm.visible && vm.query == "awake 2h", "{vm:?}");
    assert!(vm.message.is_some() && h.sink.huds.lock().is_empty());
    let vm = h.query("awake 3h").await;
    assert!(vm.message.is_none(), "고치면 사라진다");

    *h.invoker.fail.lock() = Some(CommandError::NeedsConfirmation);
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!h.sink.last().visible);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_command_shows_reason_fr_lau_040() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("snap left").await;
    let row = vm.rows().next().unwrap();
    assert_eq!(row.id, "cmd:window.snap.left-half");
    assert!(row.disabled_reason.is_some());
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    assert!(h.sink.last().visible, "비활성 행은 팔레트를 닫지 않는다");
    assert_eq!(h.sink.huds.lock().len(), 1);
    assert!(h.invoker.calls.lock().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn calculator_row_on_top_fr_lau_100() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("1+2*3").await;
    assert_eq!(first_title(&vm), "7");
    assert_eq!(vm.sections[0].title, "계산");
    let vm = h.query("10평").await;
    assert!(first_title(&vm).ends_with("㎡"), "{}", first_title(&vm));
    let vm = h.query("100f to c").await;
    assert_eq!(first_title(&vm), "37.78 °C");
    let vm = h.query("2^10").await;
    assert_eq!(first_title(&vm), "1,024");
    *h.shared().today.write() = chrono::NaiveDate::from_ymd_opt(2026, 11, 19);
    let vm = h.query("오늘+3일").await;
    assert_eq!(first_title(&vm), "2026년 11월 22일 (일)");
    let vm = h.query("2026-12-25까지").await;
    assert!(first_title(&vm).contains("36일 남음"));
    // Enter는 복사 (기본 액션)
    h.query("1+2*3").await;
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.fake.with(|w| w.clipboard.text.clone()).as_deref(), Some("7"));
    assert!(!h.fake.calls().contains(&Call::Paste));
}

/// `⌘1–9`가 모두 가리킬 행이 있어야 한다.
#[test]
fn nine_rows_for_number_keys_fr_lau_005() {
    assert_eq!(crate::palette::PAGE, 9);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn palette_vm_holds_at_most_12_rows_fr_lau_021() {
    let apps: Vec<AppEntry> =
        (0..50).map(|i| app(&format!("com.test.app{i:02}"), &format!("Appy {i:02}"), None)).collect();
    let h = Harness::with("", apps, Vec::new()).await;
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("appy").await;
    assert_eq!(vm.rows().count(), crate::palette::PAGE);
    assert_eq!(vm.total, 50);
    h.intent(PaletteIntent::RequestMore).await;
    let vm = h.sink.last();
    assert_eq!(vm.rows().count(), crate::palette::PAGE);
    assert_eq!(vm.rows().next().unwrap().title, "Appy 09");
    for _ in 0..30 {
        h.intent(PaletteIntent::Move { delta: 1 }).await;
    }
    let vm = h.sink.last();
    assert!(vm.rows().count() <= 12);
    assert!((vm.selected as usize) < vm.rows().count());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn esc_steps_back_one_level_fr_lau_004() {
    let h = Harness::new("").await;
    h.run("launcher.files.search").await.unwrap();
    assert!(matches!(h.sink.last().mode, PaletteMode::Sub { .. }));
    h.query("abc").await;
    h.intent(PaletteIntent::Back).await;
    let vm = h.sink.last();
    assert_eq!(vm.query, "");
    assert!(matches!(vm.mode, PaletteMode::Sub { .. }));
    h.intent(PaletteIntent::Back).await;
    assert!(matches!(h.sink.last().mode, PaletteMode::Root));
    h.intent(PaletteIntent::Back).await;
    assert!(!h.sink.last().visible);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fallback_opens_web_search_fr_lau_050() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("qqqxxzz").await;
    assert_eq!(vm.total, 3);
    assert_eq!(vm.sections[0].title, "다음으로 찾기");
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    let reqs = h.sink.requests.lock().clone();
    assert_eq!(reqs, vec![ShellRequest::OpenUrl { url: "https://www.google.com/search?q=qqqxxzz".into() }]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_in_root_after_three_chars_fr_lau_042() {
    let h = Harness::new("").await;
    h.fake.with(|w| {
        w.files = (0..10)
            .map(|i| FileHit {
                path: format!("/Users/u/Documents/report{i}.pdf"),
                name: format!("report{i}.pdf"),
                is_dir: false,
            })
            .collect();
        w.files.push(FileHit { path: "/Users/u/.hidden/report.txt".into(), name: "report.txt".into(), is_dir: false });
    });
    h.run("launcher.palette.open").await.unwrap();
    let vm = h.query("re").await;
    assert!(vm.rows().all(|r| !r.id.starts_with("file:")));
    h.query("repo").await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let vm = h.sink.last();
    let files: Vec<_> = vm.rows().filter(|r| r.id.starts_with("file:")).collect();
    assert_eq!(files.len(), 5, "max_in_root");
    assert!(files.iter().all(|f| !f.id.contains(".hidden")));
    // 하위 화면은 제한 없이
    h.run("launcher.files.search").await.unwrap();
    h.query("report").await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(h.sink.last().total, 10);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn window_switch_focuses_fr_lau_045() {
    let h = Harness::new("").await;
    h.run("launcher.window.switch").await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let vm = h.sink.last();
    assert_eq!(vm.total, 1);
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(h.fake.calls().contains(&Call::Focus(x_pal::WindowId(1))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn action_panel_and_secondary_fr_lau_060() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    h.query("chrome").await;
    h.intent(PaletteIntent::ToggleActions).await;
    let vm = h.sink.last();
    let acts = vm.actions.clone().unwrap();
    assert_eq!(acts[0].title, "열기");
    assert_eq!(acts[1].shortcut, "⌘↵");
    h.intent(PaletteIntent::QueryChanged { text: "위치".into(), composing: true }).await;
    let vm = h.sink.last();
    assert_eq!(vm.actions.as_ref().unwrap().len(), 1);
    assert_eq!(vm.query, "위치", "입력란은 액션 필터를 보인다");
    h.intent(PaletteIntent::Back).await;
    assert!(h.sink.last().actions.is_none());
    assert_eq!(h.sink.last().query, "chrome", "액션 검색은 본 질의를 바꾸지 않는다");
    // ⌘Enter = 두 번째 액션 (위치 보기)
    h.intent(PaletteIntent::Activate { secondary: true }).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(h.fake.calls().contains(&Call::Open("/Applications/Google Chrome.app".into())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn system_actions_fr_lau_044() {
    let h = Harness::new("").await;
    h.run("launcher.system.mute").await.unwrap();
    assert!(h.fake.calls().contains(&Call::SystemAction(x_pal::SystemAction::Mute)));
    for (id, action) in [
        ("lock", x_pal::SystemAction::Lock),
        ("sleep", x_pal::SystemAction::Sleep),
        ("restart", x_pal::SystemAction::Restart),
        ("shutdown", x_pal::SystemAction::Shutdown),
        ("logout", x_pal::SystemAction::Logout),
        ("empty-trash", x_pal::SystemAction::EmptyTrash),
    ] {
        h.run(&format!("launcher.system.{id}")).await.unwrap();
        assert!(h.fake.calls().contains(&Call::SystemAction(action)), "{id}");
    }
}

// ───────────────────────────── 클립보드 ─────────────────────────────

fn text(s: &str) -> ClipContent {
    ClipContent { text: Some(s.into()), ..Default::default() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_watcher_skips_concealed_and_dedupes_fr_lau_070_074_075() {
    let h = Harness::new("").await;
    let s = h.shared().clone();
    assert!(s.clip.read().is_some());
    assert!(s.poll_clipboard().await.is_none(), "변경 없음");
    h.fake.external_copy(text("hello"));
    assert!(matches!(s.poll_clipboard().await, Some(Inserted::New(_))));
    h.fake.external_copy(ClipContent { concealed: true, ..text("p@ssw0rd") });
    assert!(s.poll_clipboard().await.is_none());
    h.fake.external_copy(ClipContent { transient: true, ..text("otp") });
    assert!(s.poll_clipboard().await.is_none());
    h.fake.external_copy(ClipContent { source_app: Some("com.1password.1password".into()), ..text("pw2") });
    assert!(s.poll_clipboard().await.is_none());
    h.fake.external_copy(text("world"));
    s.poll_clipboard().await;
    h.fake.external_copy(text("hello"));
    assert!(matches!(s.poll_clipboard().await, Some(Inserted::Bumped(_))));
    let store = s.clip.read().clone().unwrap();
    let list: Vec<String> = store.list().into_iter().map(|m| m.preview).collect();
    assert_eq!(list, vec!["hello".to_string(), "world".to_string()]);
    assert_eq!(store.count(), 2);
    // X 자신이 쓴 것은 기록하지 않는다
    h.fake.platform().clipboard.write(&text("from x")).unwrap();
    assert!(s.poll_clipboard().await.is_none());
    // 일시 정지
    h.run("launcher.clipboard.pause").await.unwrap();
    assert_eq!(s.ctx.env.bus.get("launcher.clipboard.paused"), Some(serde_json::json!(true)));
    h.fake.external_copy(text("during pause"));
    assert!(s.poll_clipboard().await.is_none());
    h.run("launcher.clipboard.pause").await.unwrap();
    assert_eq!(store.count(), 2);
    // 키는 비밀 저장소에 있다
    assert!(h.fake.with(|w| w.secrets.contains_key("clipboard.key")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_watcher_runs_on_scheduler() {
    let h = Harness::new("").await;
    h.fake.external_copy(text("scheduled"));
    h.wait(|s| s.clip.read().as_ref().is_some_and(|c| c.count() == 1)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_sub_view_pastes_after_hide_fr_lau_071_072() {
    let h = Harness::new("").await;
    let s = h.shared().clone();
    h.fake.external_copy(text("국민은행 계좌 123-456"));
    s.poll_clipboard().await;
    h.fake.external_copy(text("other"));
    s.poll_clipboard().await;
    h.run("launcher.clipboard.show").await.unwrap();
    let vm = h.query("계좌").await;
    assert_eq!(vm.total, 1);
    let p = vm.preview.clone().expect("미리보기");
    assert_eq!(p.body, "국민은행 계좌 123-456");
    h.fake.clear_calls();
    h.intent(PaletteIntent::Activate { secondary: false }).await;
    assert!(!h.sink.last().visible);
    tokio::time::sleep(Duration::from_millis(400)).await;
    let calls = h.fake.calls();
    let w = calls.iter().position(|c| *c == Call::ClipboardWrite).expect("쓰기");
    let p = calls.iter().position(|c| *c == Call::Paste).expect("붙여넣기");
    assert!(w < p);
    // 붙여넣으려고 쓴 내용은 새 항목이 아니다
    s.poll_clipboard().await;
    assert_eq!(s.clip.read().as_ref().unwrap().count(), 2);
}

/// 키가 사라지면 "잠김"이고, 저장소는 그대로 둔다. 사용자가 고르면 새로 시작한다 (§11).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_key_locks_history_until_user_starts_over_fr_lau_076() {
    let h = Harness::new("").await;
    let s = h.shared().clone();
    h.fake.external_copy(text("옛 기록"));
    s.poll_clipboard().await;
    let path = s.ctx.env.data_dir.join("clipboard.db");
    for lose in [true, false] {
        s.stop_clipboard();
        *s.clip.write() = None;
        h.fake.with(|w| {
            if lose {
                w.secrets.clear();
            } else {
                w.secrets.values_mut().for_each(|v| *v = vec![9; 32]);
            }
        });
        // 키가 다른 경우를 보려면 기록이 있어야 한다.
        let before = std::fs::metadata(&path).unwrap().len();
        s.start_clipboard().await;
        assert!(s.clip.read().is_none(), "잠겨 있다");
        assert_eq!(h.inst.status()["clipboard_locked"], true);
        h.run("launcher.clipboard.show").await.unwrap();
        assert!(h.sink.last().message.unwrap().contains("잠겨"));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), before);
        let clear = |r: &str| {
            Invocation::new("launcher.clipboard.clear", Origin::Palette).with_arg("range", ArgValue::Str(r.into()))
        };
        assert!(h.inst.handle(clear("today")).await.is_err(), "일부만 지울 수는 없다");
        h.inst.handle(clear("all")).await.unwrap();
        assert_eq!(s.clip.read().as_ref().unwrap().count(), 0);
        h.fake.external_copy(text("새 기록"));
        s.poll_clipboard().await;
        assert_eq!(s.clip.read().as_ref().unwrap().count(), 1);
    }
    let kept = std::fs::read_dir(path.parent().unwrap()).unwrap().flatten();
    assert!(kept.filter(|e| e.file_name().to_string_lossy().contains("locked-")).count() >= 1, "옛 파일을 남긴다");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_off_is_explained_fr_lau_071() {
    let h = Harness::new("[clipboard]\nenabled = false").await;
    assert!(h.shared().clip.read().is_none());
    h.run("launcher.clipboard.show").await.unwrap();
    assert_eq!(h.sink.last().message.as_deref(), Some("클립보드 히스토리가 꺼져 있습니다"));
}

/// 조합 중 이동은 질의를 건드리지 않고, Enter가 겹쳐 와도 한 번만 실행한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enter_while_composing_runs_once_fr_lau_036() {
    let h = Harness::new("").await;
    h.run("launcher.palette.open").await.unwrap();
    h.intent(PaletteIntent::QueryChanged { text: "카카옽".into(), composing: true }).await;
    assert_eq!(first_title(&h.sink.last()), "카카오톡");
    h.intent(PaletteIntent::Move { delta: 1 }).await;
    h.intent(PaletteIntent::Move { delta: -1 }).await;
    assert_eq!(h.sink.last().query, "카카옽");
    for _ in 0..2 {
        h.intent(PaletteIntent::Activate { secondary: false }).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let launches = h.fake.calls().into_iter().filter(|c| matches!(c, Call::Launch(_))).count();
    assert_eq!(launches, 1);
}

/// 코드가 쓰는 문구가 두 언어에 모두 있다.
#[test]
fn every_text_key_exists() {
    let c = Catalog::builtin();
    let mut n = 0;
    for f in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap().flatten() {
        let path = f.path();
        if path.extension().is_none_or(|e| e != "rs") || path.file_name().is_some_and(|n| n == "tests.rs") {
            continue;
        }
        let src = std::fs::read_to_string(&path).unwrap();
        for lit in src.split('"').skip(1) {
            let prefixes = ["calc", "clipboard", "action", "snippets", "quicklinks", "selection", "hidden", "badge"];
            let more = ["section", "source", "sub", "preview", "args", "files", "fallback", "error", "provider", "url"];
            let ours = |p: &&str| lit.strip_prefix("launcher.").is_some_and(|r| r.starts_with(&format!("{p}.")));
            let is_key = lit.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._".contains(c));
            let command = crate::commands().iter().any(|c| c.id.as_str() == lit);
            if !is_key || command || !prefixes.iter().chain(&more).any(ours) {
                continue;
            }
            // 신호 이름과 설정 키는 문구가 아니다.
            if lit.ends_with(".paused") && !c.has(Lang::Ko, lit) || lit.ends_with('.') {
                continue;
            }
            n += 1;
            for lang in Lang::ALL {
                assert!(c.has(lang, lit), "{lang:?} {lit} ({})", path.display());
            }
        }
    }
    assert!(n > 100, "{n}");
}

// ───────────────────────────── 매니페스트·사전 ─────────────────────────────

#[test]
fn manifest_commands_and_locales() {
    let m = crate::LauncherModule.manifest();
    assert_eq!(m.id, "launcher");
    assert_eq!(m.commands.len(), 25);
    assert!(m.commands.iter().all(|c| !c.planned), "선언만 한 커맨드가 없다");
    let c = Catalog::builtin();
    for cmd in &m.commands {
        assert!(x_core::CommandId::is_valid(cmd.id.as_str()), "{}", cmd.id);
        for lang in Lang::ALL {
            assert!(c.has(lang, &cmd.title.key), "{lang:?} {}", cmd.title.key);
            assert!(c.has(lang, &cmd.description.key), "{lang:?} {}", cmd.description.key);
            for a in &cmd.args {
                assert!(c.has(lang, &a.label.key), "{lang:?} {}", a.label.key);
            }
        }
    }
    assert!(c.has(Lang::Ko, "module.launcher.title"));
    let confirm: Vec<_> =
        m.commands.iter().filter(|c| c.risk == x_core::Risk::Confirm).map(|c| c.id.0.clone()).collect();
    assert_eq!(confirm.len(), 6, "{confirm:?}");
}

#[test]
fn locale_keys_match() {
    let parse = |p: &str| -> Vec<String> {
        let src = std::fs::read_to_string(p).unwrap();
        let mut c = Catalog::default();
        c.load(Lang::Ko, &src).unwrap();
        let mut k: Vec<String> = c.keys(Lang::Ko).map(String::from).collect();
        k.sort();
        k
    };
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../locales");
    assert_eq!(parse(&format!("{root}/ko/launcher.toml")), parse(&format!("{root}/en/launcher.toml")));
}

#[test]
fn late_results_do_not_jump_above_selection_fr_lau_022() {
    use crate::index::{Hit, RowData, Section, Source, Target};
    use crate::palette::PaletteState;
    let mk = |id: &str, score: f32| {
        Hit::plain(
            Arc::new(RowData {
                id: id.into(),
                source: Source::App,
                title: id.into(),
                subtitle: String::new(),
                icon: String::new(),
                shortcut: String::new(),
                target: Target::None,
            }),
            score,
            Section::Apps,
        )
    };
    let mut st = PaletteState { hits: vec![mk("a", 0.9), mk("b", 0.8), mk("c", 0.7)], ..Default::default() };
    st.selected = 1;
    st.user_moved = true;
    st.merge_late(vec![mk("z", 5.0), mk("a", 0.9), mk("b", 0.8), mk("c", 0.7)]);
    let ids: Vec<_> = st.hits.iter().map(|h| h.data.id.clone()).collect();
    assert_eq!(ids, vec!["a", "b", "z", "c"]);
    assert_eq!(st.selected, 1);
    // 움직이지 않았고 100 ms 안이면 다시 정렬해도 된다
    let mut st = PaletteState { hits: vec![mk("a", 0.9)], ..Default::default() };
    st.merge_late(vec![mk("z", 5.0), mk("a", 0.9)]);
    assert_eq!(st.hits[0].data.id, "z");
}

/// 성능 예산 (§10): 앱 500개 + 커맨드 2,000개에서 질의 하나가 4 ms 안.
/// `cargo test -p x-mod-launcher --release -- --ignored bench_search_budget`
#[test]
#[ignore]
fn bench_search_budget() {
    let loc = Localizer::new(Catalog::builtin(), Lang::Ko);
    let words = ["window", "snap", "left", "right", "awake", "clipboard", "screen", "capture", "move", "half"];
    let ko = ["창", "왼쪽", "오른쪽", "깨어 있기", "클립보드", "화면", "캡처", "이동", "절반", "모니터"];
    let mut cmds = Vec::new();
    for i in 0..2000 {
        let t = format!("{} {} {} {i}", words[i % 10], words[(i / 10) % 10], ko[(i / 3) % 10]);
        let mut s = titled(&format!("bench.group-{}.action-{i}", i % 37), &t);
        s.keywords = vec![ko[i % 10].to_string(), words[(i * 7) % 10].to_string()];
        cmds.push(entry(s));
    }
    let names = ["카카오톡", "Google Chrome", "계산기", "Visual Studio Code", "메모", "Safari", "슬랙", "포토샵"];
    let apps: Vec<AppEntry> = (0..500)
        .map(|i| {
            app(
                &format!("com.bench.app{i}"),
                &format!("{} {i}", names[i % 8]),
                Some(&format!("{} 앱{i}", names[(i + 3) % 8])),
            )
        })
        .collect();
    let mut e = Engine::new();
    let t0 = std::time::Instant::now();
    e.set_commands(&cmds, &loc);
    e.set_apps(&apps, Lang::Ko);
    eprintln!("색인 구축: {:?}", t0.elapsed());
    let mut u = Usage::default();
    for i in 0..200 {
        u.record(&format!("q{i}"), &format!("cmd:bench.group-{}.action-{i}", i % 37), 1_000_000 - i);
    }
    let opts = SearchOpts { now: 1_000_000, ..Default::default() };
    let queries =
        ["w", "win", "window snap", "ㅋㅋㅇ", "zkzkdh", "캌", "초개ㅡㄷ", "vsc", "왼쪽", "ㅊ", "awake 2h", "xyzq"];
    let mut worst = Duration::ZERO;
    for q in queries {
        // 첫 실행은 스레드 지역 매처 준비를 포함한다.
        let _ = e.search(q, &u, &opts);
        let mut samples = Vec::new();
        for _ in 0..20 {
            let t = std::time::Instant::now();
            let hits = e.search(q, &u, &opts);
            let _ = e.inline_args(q, &u, &opts);
            std::hint::black_box(hits);
            samples.push(t.elapsed());
        }
        samples.sort();
        let p95 = samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
        eprintln!("{q:>12}: p95 {p95:?}");
        worst = worst.max(p95);
    }
    assert!(worst < Duration::from_millis(4), "가장 느린 질의 p95 {worst:?}");
}
