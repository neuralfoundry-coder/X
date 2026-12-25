//! 동작 중인 런처: 팔레트 컨트롤러, 색인 관리, 클립보드 감시부, 커맨드 처리.
//!
//! 잠금 순서: `palette` → `engine` → `usage`. 비동기 작업은 잠금을 쥔 채 기다리지 않는다.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use serde_json::json;
use x_core::args::{first_missing, parse_value};
use x_core::bus::CoreEvent;
use x_core::ext_view::{ExtAction, SIGNAL_EXT_VIEW};
use x_core::module::SIGNAL_ARGS_WANTED;
use x_core::scheduler::TimerId;
use x_core::{
    ArgKind, ArgValue, ArgValues, CmdResult, CommandError, Done, Feedback, Invocation, ModuleContext, ModuleError,
    ModuleInstance, Origin,
};
use x_i18n::LocalizedText;
use x_pal::{ClipContent, SystemAction, WindowId};
use x_viewmodel::{
    HintVm, HudKind, HudVm, PaletteIntent, PaletteMode, PaletteVm, PreviewVm, RowVm, SectionVm, ShellRequest,
};

use crate::calc::{CalcOutcome, Currency, evaluate};
use crate::clipboard::{
    ClearRange, ClipFilter, ClipKind, ClipMeta, ClipStore, Inserted, Retention, RetentionState, open_with_secrets,
    skip_reason, start_over,
};
use crate::config::LauncherConfig;
use crate::expand::Expander;
use crate::files::{FileFilter, human_size};
use crate::index::{Apply, Engine, Hit, RowData, SearchOpts, Section, Source, Target, group_hits, sort_hits};
use crate::palette::{
    Action, ActionsState, ArgsState, ClipState, Mode, PAGE, PaletteState, SubKind, WINDOW_SNAPS, action_key,
    action_shortcut, actions_for,
};
use crate::quicklinks::{LinkFile, url_query};
use crate::rates::RateTable;
use crate::selection::Subject;
use crate::services::Inject;
use crate::snippets::{SnippetFile, escape_body};
use crate::usage::Usage;

pub(crate) const MODULE: &str = crate::MODULE_ID;
/// 이보다 늦게 실패하면 팔레트를 다시 열지 않는다.
const REOPEN_WITHIN: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(500);
pub(crate) const PASTE_DELAY: Duration = Duration::from_millis(80);
/// 메모리 검색 한 조각 (FR-LAU-021).
const SLICE_BUDGET: Duration = Duration::from_millis(4);
/// 파일 질의의 첫 한도와 늘리는 배수. 거른 뒤 모자라면 늘려서 다시 묻는다 (FR-LAU-042).
const FILE_BATCH: usize = 200;
const FILE_GROWTH: usize = 8;
/// 팔레트를 닫은 뒤 이전 앱이 앞으로 오기를 기다리는 한도.
const RETURN_WAIT: Duration = Duration::from_millis(500);
const PREVIEW_BYTES: usize = 8 * 1024;
/// 화면이 다른 사람에게 보이고 있다는 신호 (FR-LAU-084).
const ARGS_PREFIX: &str = "ui.args.";
const SHARING_SIGNALS: [&str; 2] = ["capture.record.active", "system.screen.shared"];

/// 지금 받고 있는 인자의 이름 (`power.duration`).
fn wanted_arg(mode: &Mode) -> Option<String> {
    let Mode::Args(a) = mode else { return None };
    let (arg, _) = a.next()?;
    Some(format!("{}.{}", a.spec.id.module(), arg.name))
}

#[derive(Debug, Default)]
struct ClipWatch {
    last_count: Option<u64>,
    /// X 자신이 쓴 변경 횟수 (FR-LAU-074).
    self_count: Option<u64>,
    /// 일시 정지 끝 시각 (유닉스 초). `i64::MAX`면 무기한.
    paused_until: Option<i64>,
    poll_timer: Option<TimerId>,
    prune_timer: Option<TimerId>,
    locked: bool,
}

/// 실행할 부수 효과. 팔레트 잠금을 놓은 뒤 실행한다.
enum Effect {
    Invoke(Invocation),
    Launch(String),
    OpenFile(String),
    Reveal(String),
    Focus(WindowId),
    CloseWindow(WindowId),
    MinimizeWindow(WindowId),
    Terminate {
        app_id: String,
        force: bool,
    },
    WriteClipboard {
        content: ClipContent,
        paste: bool,
    },
    OpenUrl(String),
    OpenLink {
        name: String,
        query: String,
    },
    CopyLink {
        name: String,
        query: String,
    },
    /// 확인을 마친 비웹 링크.
    OpenConfirmed {
        name: String,
        url: String,
    },
    OpenWith {
        app: String,
        targets: Vec<String>,
    },
    UseSnippet {
        name: String,
        paste: bool,
    },
    Hud(HudKind, LocalizedText),
}

pub(crate) struct Shared {
    pub(crate) ctx: ModuleContext,
    pub(crate) cfg: RwLock<LauncherConfig>,
    pub(crate) engine: RwLock<Engine>,
    pub(crate) usage: Mutex<Usage>,
    pub(crate) palette: Mutex<PaletteState>,
    pub(crate) clip: RwLock<Option<Arc<ClipStore>>>,
    watch: Mutex<ClipWatch>,
    polling: AtomicBool,
    pub(crate) apps_ready: AtomicBool,
    pub(crate) snippets: RwLock<SnippetFile>,
    pub(crate) links: RwLock<LinkFile>,
    pub(crate) expander: Mutex<Expander>,
    /// 받은 키 사본의 수. 내용이 아니라 "그사이 무언가 쳤는가"만 본다.
    pub(crate) key_seq: AtomicU64,
    pub(crate) snip_paused_until: Mutex<Option<i64>>,
    pub(crate) listening: AtomicBool,
    /// 켜 두었지만 입력을 받을 수 없다 (권한 등).
    pub(crate) listen_blocked: AtomicBool,
    /// 클립보드를 잠깐 바꾸는 작업을 한 번에 하나로 묶는다.
    pub(crate) inject: Arc<tokio::sync::Mutex<()>>,
    /// 위 작업이 진행 중이라 감시부가 쉰다.
    pub(crate) clip_busy: AtomicBool,
    pub(crate) visible: AtomicBool,
    pub(crate) rates: RwLock<Option<RateTable>>,
    pub(crate) rates_timer: Mutex<Option<TimerId>>,
    pub(crate) provider_strikes: Mutex<HashMap<String, u32>>,
    pub(crate) file_watch: Mutex<Option<notify::RecommendedWatcher>>,
    /// 직전 확인 이후 앞에 있던 앱들. 마지막 것이 지금 앱이다 (FR-LAU-075).
    recent_apps: Mutex<Vec<String>>,
    /// 팔레트를 열기 전에 앞에 있던 앱. 셸이 닫을 때 이 앱으로 포커스를 돌려준다.
    return_to: Mutex<Option<String>>,
    /// 앱이 바뀌었다.
    activated: tokio::sync::Notify,
    /// 첫 조각의 시간 예산. 시험에서 줄인다.
    pub(crate) slice: RwLock<Duration>,
    /// 오늘 날짜를 바꿔 끼울 수 있게 (테스트).
    pub(crate) today: RwLock<Option<chrono::NaiveDate>>,
}

/// `ModuleInstance` 구현.
pub struct LauncherInstance {
    pub(crate) shared: Arc<Shared>,
}

impl std::fmt::Debug for LauncherInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LauncherInstance").finish_non_exhaustive()
    }
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

pub(crate) fn expand_home(p: &str) -> String {
    match p.strip_prefix('~') {
        Some(rest) => format!("{}{rest}", home()),
        None => p.to_string(),
    }
}

fn today_start_unix() -> i64 {
    use chrono::{Local, TimeZone};
    let d = Local::now().date_naive();
    d.and_hms_opt(0, 0, 0)
        .and_then(|dt| Local.from_local_datetime(&dt).earliest())
        .map(|t| t.timestamp())
        .unwrap_or_else(|| x_core::unix_now() - 86_400)
}

impl LauncherInstance {
    pub(crate) async fn start(ctx: ModuleContext) -> Arc<LauncherInstance> {
        let cfg = LauncherConfig::from_value(&ctx.config);
        let usage = Usage::from_json(ctx.env.state.get(MODULE, "frecency"));
        let shared = Arc::new(Shared {
            cfg: RwLock::new(cfg.clone()),
            engine: RwLock::new(Engine::new()),
            usage: Mutex::new(usage),
            palette: Mutex::new(PaletteState::default()),
            clip: RwLock::new(None),
            watch: Mutex::new(ClipWatch::default()),
            polling: AtomicBool::new(false),
            apps_ready: AtomicBool::new(false),
            snippets: RwLock::new(SnippetFile::default()),
            links: RwLock::new(LinkFile::default()),
            expander: Mutex::new(Expander::default()),
            key_seq: AtomicU64::new(0),
            snip_paused_until: Mutex::new(None),
            listening: AtomicBool::new(false),
            listen_blocked: AtomicBool::new(false),
            inject: Arc::default(),
            clip_busy: AtomicBool::new(false),
            visible: AtomicBool::new(false),
            rates: RwLock::new(None),
            rates_timer: Mutex::new(None),
            provider_strikes: Mutex::new(HashMap::new()),
            file_watch: Mutex::new(None),
            recent_apps: Mutex::default(),
            return_to: Mutex::default(),
            activated: tokio::sync::Notify::new(),
            slice: RwLock::new(SLICE_BUDGET),
            today: RwLock::new(None),
            ctx,
        });
        let bus = &shared.ctx.env.bus;
        bus.set("launcher.palette.visible", json!(false));
        bus.set("launcher.clipboard.paused", json!(false));
        bus.set("launcher.snippets.paused", json!(false));
        // 자동 확장에 필요하므로 스니펫은 먼저 읽는다.
        let s = shared.clone();
        let _ = tokio::task::spawn_blocking(move || {
            s.load_files();
            s.watch_files();
        })
        .await;
        // 색인 준비는 낮은 우선순위로 (§8.1).
        let s = shared.clone();
        shared.ctx.tasks.spawn(async move {
            s.refresh_commands();
            s.reload_apps().await;
            s.sync_rates().await;
        });
        shared.watch_sharing();
        shared.watch_active_app().await;
        shared.watch_apps();
        if cfg.enabled && cfg.clipboard.enabled && cfg.sources.clipboard().enabled {
            shared.start_clipboard().await;
        }
        Arc::new(LauncherInstance { shared })
    }
}

impl Shared {
    pub(crate) fn cfg(&self) -> LauncherConfig {
        self.cfg.read().clone()
    }

    pub(crate) fn now(&self) -> i64 {
        x_core::unix_now()
    }

    fn today(&self) -> chrono::NaiveDate {
        self.today.read().unwrap_or_else(|| chrono::Local::now().date_naive())
    }

    pub(crate) fn render(&self, t: &LocalizedText) -> String {
        self.ctx.env.localizer.render(t)
    }

    pub(crate) fn text(&self, key: &str) -> String {
        self.ctx.env.localizer.text(key)
    }

    pub(crate) fn hud(&self, kind: HudKind, text: &LocalizedText) {
        self.ctx.env.shell.hud(HudVm {
            kind,
            icon: "icon.launcher.palette".into(),
            text: self.render(text),
            action: None,
            secondary: None,
            duration_ms: 1800,
            progress: None,
        });
    }

    pub(crate) fn opts(&self, cfg: &LauncherConfig, mode: &Mode) -> SearchOpts {
        let root = matches!(mode, Mode::Root);
        let on = |r: crate::config::SourceRule| root && r.enabled && r.in_root;
        let (commands, system) = (cfg.sources.commands(), cfg.sources.system());
        let apps = cfg.sources.apps();
        let wins = cfg.sources.windows();
        let snips = cfg.sources.snippets();
        let links = cfg.sources.quicklinks();
        let sub_windows = matches!(mode, Mode::Sub(SubKind::Windows));
        let sub_snips = matches!(mode, Mode::Sub(SubKind::Snippets));
        SearchOpts {
            layout_correction: cfg.search.layout_correction,
            choseong: cfg.search.choseong,
            half_life: cfg.search.half_life(),
            now: self.now(),
            commands: on(commands),
            commands_max: commands.max_in_root,
            system: on(system),
            system_max: system.max_in_root,
            apps: on(apps),
            apps_max: apps.max_in_root,
            windows: (root && wins.enabled && wins.in_root) || sub_windows,
            windows_max: if sub_windows { usize::MAX } else { wins.max_in_root },
            snippets: (root && snips.enabled && snips.in_root) || sub_snips,
            snippets_max: if sub_snips { usize::MAX } else { snips.max_in_root },
            links: root && links.enabled && links.in_root,
            links_max: links.max_in_root,
        }
    }

    // ───────────────────────────── 색인 ─────────────────────────────

    pub(crate) fn refresh_commands(&self) {
        let entries = self.ctx.env.commands.entries();
        self.engine.write().set_commands(&entries, &self.ctx.env.localizer);
    }

    pub(crate) async fn reload_apps(self: &Arc<Self>) {
        let apps = self.ctx.blocking(|p| p.apps.list()).await;
        match apps {
            Ok(list) => {
                let lang = self.ctx.env.localizer.lang();
                let search = self.cfg().search;
                {
                    let mut e = self.engine.write();
                    e.transliteration = search.transliteration_aliases;
                    e.app_aliases = search.app_aliases();
                    e.set_apps(&list, lang);
                }
                self.sweep_usage();
                self.apps_ready.store(true, Ordering::SeqCst);
                self.after_async_result();
            }
            Err(e) => tracing::warn!(target: "launcher", "앱 목록을 읽지 못했다: {e}"),
        }
    }

    /// 색인에서 사라진 대상의 사용 기록을 30일 뒤에 지운다 (§8.7).
    fn sweep_usage(&self) {
        let engine = self.engine.read();
        let mut usage = self.usage.lock();
        let changed = usage.sweep(self.now(), |id| {
            // 파일, 창, 제공자 결과는 색인에 없다고 사라진 것이 아니다.
            let known = ["app:", "snip:", "link:"].iter().any(|p| id.starts_with(p));
            known.then(|| engine.find(id).is_some())
        });
        if changed {
            self.ctx.env.state.set(MODULE, "frecency", usage.to_json());
        }
    }

    /// 화면 공유가 시작되거나 끝나면, 또 기다리던 인자 후보가 오면 열려 있는 팔레트를 다시 그린다 (FR-LAU-084, 007).
    fn watch_sharing(self: &Arc<Self>) {
        let mut rx = self.ctx.env.bus.subscribe();
        let weak = Arc::downgrade(self);
        self.ctx.tasks.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match rx.recv().await {
                    Ok(CoreEvent::Signal { id, .. }) if SHARING_SIGNALS.contains(&id.as_str()) => {
                        let Some(s) = weak.upgrade() else { return };
                        s.after_async_result();
                    }
                    Ok(CoreEvent::Signal { id, value }) if id == SIGNAL_EXT_VIEW => {
                        let Some(s) = weak.upgrade() else { return };
                        s.show_extension(value);
                    }
                    Ok(CoreEvent::Signal { id, .. }) if id.starts_with(ARGS_PREFIX) && id != SIGNAL_ARGS_WANTED => {
                        let Some(s) = weak.upgrade() else { return };
                        s.after_candidates(&id);
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                }
            }
        });
    }

    /// 활성 앱을 따라간다. 클립보드 제외 앱 판정과 포커스가 돌아온 때를 아는 데 쓴다.
    async fn watch_active_app(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.ctx.env.platform.windows.watch(Box::new(move |ev| {
            if let (x_pal::WindowEvent::AppActivated(app), Some(s)) = (ev, weak.upgrade()) {
                let mut v = s.recent_apps.lock();
                if v.last() != Some(&app) {
                    v.push(app);
                }
                drop(v);
                s.activated.notify_waiters();
            }
        }));
        let front = self.ctx.blocking(|p| p.windows.frontmost_app()).await.ok().flatten();
        let mut v = self.recent_apps.lock();
        if v.is_empty() {
            v.extend(front);
        }
    }

    /// 직전 확인 이후 앞에 있던 앱들을 꺼낸다. 지금 앱은 다음 확인을 위해 남긴다.
    fn take_recent_apps(&self) -> Vec<String> {
        let mut v = self.recent_apps.lock();
        let last = v.last().cloned();
        std::mem::replace(&mut *v, last.into_iter().collect())
    }

    /// 팔레트를 닫은 뒤 `back`이 다시 앞에 올 때까지 기다린다 (FR-WIN-011, FR-LAU-072).
    /// 셸은 X를 앞에 두고 팔레트를 띄우므로, 기다리지 않으면 커맨드가 X의 창을 보게 된다.
    pub(crate) async fn focus_returned(&self, back: Option<String>) -> bool {
        let Some(app) = back else { return true };
        let until = tokio::time::Instant::now() + RETURN_WAIT;
        loop {
            // 확인하는 사이에 온 알림을 놓치지 않도록 먼저 등록한다.
            let next = self.activated.notified();
            tokio::pin!(next);
            next.as_mut().enable();
            let front = self.ctx.blocking(|p| p.windows.frontmost_app()).await;
            match front {
                Ok(Some(a)) if a == app => return true,
                Ok(Some(_)) => {}
                // 앞의 앱을 알 수 없는 환경에서는 기다릴 근거가 없다.
                _ => return true,
            }
            if tokio::time::Instant::now() >= until {
                return false;
            }
            let _ = tokio::time::timeout_at(until, next).await;
        }
    }

    pub(crate) fn take_return_to(&self) -> Option<String> {
        self.return_to.lock().take()
    }

    /// 클립보드 내용을 가려야 하는가.
    fn concealed(&self) -> bool {
        self.cfg.read().clipboard.hide_when_sharing
            && SHARING_SIGNALS.iter().any(|s| self.ctx.env.bus.get(s) == Some(json!(true)))
    }

    /// 설치·삭제 감시 (FR-LAU-041). 알림마다 다시 읽는다.
    fn watch_apps(self: &Arc<Self>) {
        let weak: Weak<Shared> = Arc::downgrade(self);
        self.ctx.env.platform.apps.watch(Box::new(move |_| {
            if let Some(s) = weak.upgrade() {
                let s2 = s.clone();
                s.ctx.tasks.spawn(async move { s2.reload_apps().await });
            }
        }));
    }

    async fn refresh_windows(self: &Arc<Self>) {
        let list = self.ctx.blocking(|p| p.windows.list()).await;
        let Ok(list) = list else { return };
        let mut engine = self.engine.write();
        let names: HashMap<String, String> = engine
            .apps
            .iter()
            .filter_map(|e| match &e.data.target {
                Target::App { id, .. } => Some((id.clone(), e.data.title.clone())),
                _ => None,
            })
            .collect();
        engine.set_windows(&list, &names);
        drop(engine);
        self.after_async_result();
    }

    /// 기다리던 인자의 후보가 새로 왔다.
    fn after_candidates(self: &Arc<Self>, signal: &str) {
        let mut st = self.palette.lock();
        if !st.visible || st.actions.is_some() || wanted_arg(&st.mode).as_deref() != signal.strip_prefix(ARGS_PREFIX) {
            return;
        }
        let (fresh, msg) = self.compute(&mut st);
        st.merge_late(fresh);
        st.message = msg;
        self.push_vm(&st);
    }

    /// 비동기 결과가 도착했을 때 팔레트를 다시 계산한다 (FR-LAU-022 규칙으로 합침).
    pub(crate) fn after_async_result(self: &Arc<Self>) {
        let mut st = self.palette.lock();
        // 액션 패널이 열려 있으면 미루고, 패널을 닫을 때 반영한다.
        if !st.visible || st.actions.is_some() || matches!(st.mode, Mode::Args(_)) {
            return;
        }
        self.merge_fresh(&mut st);
        self.push_vm(&st);
    }

    fn merge_fresh(self: &Arc<Self>, st: &mut PaletteState) {
        let (fresh, msg) = self.compute(st);
        st.merge_late(fresh);
        st.message = msg;
        self.ensure_file_info(st);
        // 그사이 색인이 바뀌었으면 검색을 처음부터 다시 한다. 한 조각으로 끝나지 않을 수 있다.
        self.spawn_scan(st);
    }

    /// 액션 패널을 닫고, 열려 있는 동안 미뤄 둔 결과를 고른 행은 그대로 둔 채 반영한다.
    fn close_actions(self: &Arc<Self>, st: &mut PaletteState) {
        st.actions = None;
        if !matches!(st.mode, Mode::Args(_)) {
            st.user_moved = true;
            self.merge_fresh(st);
        }
    }

    /// 첫 조각에서 끝나지 않은 메모리 검색을 이어 간다 (FR-LAU-021). 새 입력이 오면 멈춘다.
    fn spawn_scan(self: &Arc<Self>, st: &mut PaletteState) {
        let Some(generation) = st.scan.as_ref().filter(|s| !s.done).map(|s| s.generation) else { return };
        if st.scanning == Some(generation) {
            return;
        }
        st.scanning = Some(generation);
        let s = self.clone();
        self.ctx.tasks.spawn(async move {
            loop {
                tokio::task::yield_now().await;
                {
                    let mut st = s.palette.lock();
                    if !st.visible || st.generation != generation {
                        return;
                    }
                    s.step_scan(&mut st);
                    if st.scan.as_ref().is_some_and(|x| !x.done) {
                        continue;
                    }
                    st.scanning = None;
                }
                s.after_async_result();
                return;
            }
        });
    }

    /// 메모리 검색을 한 조각 나아가게 하고 지금까지의 결과를 돌려준다.
    fn step_scan(&self, st: &mut PaletteState) -> Vec<Hit> {
        let opts = self.opts(&self.cfg(), &st.mode);
        let engine = self.engine.read();
        let mut scan = match st.scan.take() {
            Some(s) if s.generation == st.generation => s,
            _ => engine.begin(st.query.trim(), st.generation, &opts),
        };
        engine.advance(&mut scan, &self.usage.lock(), &opts, Some(Instant::now() + *self.slice.read()));
        let hits = engine.collect(&scan, &opts);
        st.scan = Some(scan);
        hits
    }

    /// 클립보드 화면은 캐시에서 먼저 보여 주고 저장소 전체를 뒤에서 찾는다 (FR-LAU-071).
    fn spawn_clip_query(self: &Arc<Self>, st: &PaletteState) {
        if !matches!(st.mode, Mode::Sub(SubKind::Clipboard)) {
            return;
        }
        let Some(store) = self.clip.read().clone() else { return };
        let generation = st.generation;
        let filter = self.clip_filter(&st.query);
        let s = self.clone();
        self.ctx.tasks.spawn(async move {
            let s2 = s.clone();
            let found = tokio::task::spawn_blocking(move || {
                store.search_all(&filter, &|| s2.palette.lock().generation != generation)
            })
            .await;
            let Ok(found) = found else { return };
            {
                let mut st = s.palette.lock();
                if st.generation != generation || !st.visible {
                    return;
                }
                st.clips = Some((generation, found));
            }
            s.after_async_result();
        });
    }

    fn clip_filter(&self, q: &str) -> ClipFilter {
        let mut f = ClipFilter::parse(q);
        if let Retention::Grace { .. } = self.retention() {
            f.since = Some(self.now() - 90 * 86_400);
        }
        f
    }

    /// 지금 적용할 보존 규칙. Pro가 끝나면 30일 유예를 센다 (FR-LAU-078, §11).
    pub(crate) fn retention(&self) -> Retention {
        // 화면을 그릴 때마다 부르므로 기간을 정해 둔 흔한 경우에는 상태를 읽지 않는다.
        // `match`에 바로 쓰면 읽기 잠금이 갈래 안까지 남아 `step_retention`의 재귀 읽기가 멈출 수 있다.
        let days = self.cfg.read().clipboard.retention_days;
        match days {
            0 => self.step_retention(),
            d => Retention::Days(d.min(90)),
        }
    }

    fn step_retention(&self) -> Retention {
        let store = &self.ctx.env.state;
        let before: RetentionState =
            store.get(MODULE, "retention").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        let mut st = before;
        let days = self.cfg.read().clipboard.retention_days;
        let r = st.step(days, self.ctx.env.commands.pro(), self.now());
        if st != before {
            store.set(MODULE, "retention", json!(st));
        }
        r
    }

    fn prune(&self, store: &ClipStore) {
        if let Retention::Days(d) = self.step_retention() {
            let _ = store.prune(self.now(), d);
        }
    }

    /// 파일 화면에서 고른 파일의 정보를 읽는다 (FR-LAU-009). 내용은 텍스트일 때 앞부분만.
    fn ensure_file_info(self: &Arc<Self>, st: &mut PaletteState) {
        if !matches!(st.mode, Mode::Sub(SubKind::Files)) || !self.cfg.read().palette.show_preview {
            return;
        }
        let Some(Target::File { path, .. }) = st.selected_hit().map(|h| h.data.target.clone()) else { return };
        if st.file_info.as_ref().is_some_and(|(p, _)| *p == path) {
            return;
        }
        let s = self.clone();
        self.ctx.tasks.spawn(async move {
            let p2 = path.clone();
            let Ok(info) = s.ctx.blocking(move |p| p.files.info(&p2, PREVIEW_BYTES)).await else { return };
            let mut st = s.palette.lock();
            // 그사이 다른 파일로 옮겼으면 버린다.
            let still =
                matches!(st.selected_hit().map(|h| &h.data.target), Some(Target::File { path: p, .. }) if *p == path);
            if st.visible && still {
                st.file_info = Some((path, info));
                s.push_vm(&st);
            }
        });
    }

    fn spawn_file_query(self: &Arc<Self>, st: &PaletteState) {
        let cfg = self.cfg();
        let rule = cfg.sources.files();
        let q = st.query.trim().to_string();
        let (enabled, limit) = match st.mode {
            Mode::Root => (rule.enabled && rule.in_root && q.chars().count() >= 3, rule.max_in_root),
            Mode::Sub(SubKind::Files) => (rule.enabled && !q.is_empty(), usize::MAX),
            _ => (false, 0),
        };
        if !enabled || limit == 0 {
            return;
        }
        let generation = st.generation;
        let roots: Vec<String> = cfg.files.include.iter().map(|p| expand_home(p)).collect();
        let excludes: Vec<String> = cfg.files.exclude.clone();
        let hidden = cfg.files.hidden;
        let filter = match st.mode {
            Mode::Root => FileFilter { text: q, ..Default::default() },
            _ => FileFilter::parse(&q),
        };
        let layout = cfg.search.layout_correction;
        let s = self.clone();
        self.ctx.tasks.spawn(async move {
            // OS 색인에는 원문과 한/영 변환 형태만 보낸다 (§8.3).
            // 자음만 있는 질의(초성 검색)는 파일 색인에 보내지 않는다: 원문은 맞을 리 없고
            // 영문 변환("ㅋㅋㅇ" → "zzd")은 엉뚱한 파일을 끌어온다.
            let q = filter.text.clone();
            let consonants_only = !q.is_empty() && q.chars().filter(|c| !c.is_whitespace()).all(x_hangul::is_consonant);
            if consonants_only {
                return;
            }
            let mut queries = filter.queries();
            if layout && !q.is_empty() {
                if let Some(en) = x_hangul::hangul_to_qwerty(&q) {
                    queries.push(en);
                } else if let Some(j) = x_hangul::qwerty_to_jamo(&q) {
                    queries.push(x_hangul::compose(&j));
                }
            }
            let (queries, roots, excludes, filter) =
                (Arc::new(queries), Arc::new(roots), Arc::new(excludes), Arc::new(filter));
            let mut ask = FILE_BATCH.max(limit.saturating_mul(2).min(FILE_BATCH * FILE_GROWTH));
            loop {
                let (s2, queries, roots) = (s.clone(), queries.clone(), roots.clone());
                let (excludes, filter) = (excludes.clone(), filter.clone());
                let (found, more) = s
                    .ctx
                    .blocking(move |p| {
                        let mut seen = std::collections::HashSet::new();
                        let mut all: Vec<x_pal::FileHit> = Vec::new();
                        let mut more = false;
                        let now = s2.now();
                        for qq in queries.iter() {
                            // 그사이 새로 입력했으면 시작하지 않는다 (FR-LAU-021).
                            if s2.palette.lock().generation != generation {
                                return (all, false);
                            }
                            let Ok(hits) = p.files.query(qq, &roots, ask) else { continue };
                            more |= hits.len() >= ask;
                            all.extend(hits.into_iter().filter(|h| {
                                seen.insert(h.path.clone())
                                    && file_allowed(&h.path, &excludes, hidden)
                                    && filter.accepts_kind(&h.name, h.is_dir)
                                    && (filter.modified_days.is_none()
                                        || filter.accepts_modified(
                                            p.files.info(&h.path, 0).ok().and_then(|i| i.modified),
                                            now,
                                        ))
                            }));
                        }
                        (all, more)
                    })
                    .await;
                // 거르고도 모자라면 더 받아 본다. 있는 만큼은 먼저 보인다.
                let more = more && found.len() < limit;
                if !(more && found.is_empty()) {
                    let cfg = s.cfg();
                    let opts = s.opts(&cfg, &Mode::Root);
                    let mut hits = s.engine.read().file_hits(&found, &q, &opts);
                    sort_hits(&mut hits);
                    hits.truncate(limit);
                    let mut st = s.palette.lock();
                    if st.generation != generation || !st.visible {
                        return; // 이전 세대의 응답은 버린다.
                    }
                    st.file_hits = Some((generation, hits));
                    drop(st);
                    s.after_async_result();
                }
                if !more {
                    return;
                }
                ask = ask.saturating_mul(FILE_GROWTH);
            }
        });
    }

    // ───────────────────────────── 검색 → 결과 ─────────────────────────────

    /// 현재 상태로 결과 목록을 만든다.
    pub(crate) fn compute(&self, st: &mut PaletteState) -> (Vec<Hit>, Option<LocalizedText>) {
        let cfg = self.cfg();
        if matches!(st.mode, Mode::Root) {
            return self.root_rows(st, &cfg);
        }
        let q = st.query.trim();
        match &st.mode {
            Mode::Args(a) => self.arg_rows(a, q),
            Mode::Sub(SubKind::Clipboard) => {
                let full = st.clips.as_ref().filter(|(g, _)| *g == st.generation).map(|(_, c)| c.clone());
                self.clipboard_rows(q, full)
            }
            Mode::Sub(SubKind::Snippets) => self.snippet_rows(q, &cfg, &st.mode),
            Mode::Sub(SubKind::Selection) => self.selection_rows(st, q, &cfg),
            Mode::Sub(SubKind::OpenWith) => {
                let row = |e: &crate::index::Entry| {
                    let Target::App { id, .. } = &e.data.target else { return None };
                    Some(self.apply_row(Apply::OpenIn(id.clone()), e.data.title.clone(), e.data.icon.clone()))
                };
                let rows: Vec<Hit> = self.engine.read().apps.iter().filter_map(row).collect();
                let hits = self.filter_rows(rows, q);
                let msg = hits.is_empty().then(|| LocalizedText::new("launcher.selection.no_app"));
                (hits, msg)
            }
            Mode::Sub(SubKind::ConfirmLink) => {
                let Some(p) = &st.pending_link else { return (Vec::new(), None) };
                let mut hits = vec![self.apply_row(Apply::ConfirmLink, p.url.clone(), "icon.launcher.link".into())];
                hits.push(self.builtin_row(Apply::Cancel));
                (hits, Some(LocalizedText::new("launcher.quicklinks.confirm").arg("name", p.name.as_str())))
            }
            Mode::Sub(SubKind::Hidden) => self.hidden_rows(q),
            Mode::Sub(SubKind::Extension) => self.extension_rows(st, q),
            Mode::Sub(SubKind::Windows) => {
                let opts = self.opts(&cfg, &st.mode);
                let engine = self.engine.read();
                let hits: Vec<Hit> = if q.is_empty() {
                    engine.windows.iter().map(|e| Hit::plain(e.data.clone(), 0.0, Section::Windows)).collect()
                } else {
                    engine.search(q, &self.usage.lock(), &opts)
                };
                let msg = hits.is_empty().then(|| LocalizedText::new("launcher.windows.empty"));
                (hits, msg)
            }
            Mode::Sub(SubKind::Files) => {
                let hits = self.current_file_hits(st);
                let msg = if q.is_empty() {
                    Some(LocalizedText::new("launcher.files.prompt"))
                } else if hits.is_empty() {
                    let done = st.file_hits.as_ref().is_some_and(|(g, _)| *g == st.generation);
                    let key = if done { "launcher.files.empty" } else { "launcher.files.searching" };
                    Some(LocalizedText::new(key))
                } else {
                    None
                };
                (hits, msg)
            }
            Mode::Root => unreachable!("위에서 처리했다"),
        }
    }

    fn mk(&self, id: String, source: Source, title: String, icon: String, target: Target) -> RowData {
        RowData { id, source, title, subtitle: String::new(), icon, shortcut: String::new(), target }
    }

    fn apply_row(&self, a: Apply, title: String, icon: String) -> Hit {
        let id = match &a {
            Apply::Link(n) => format!("do:link:{n}"),
            Apply::OpenIn(app) => format!("do:app:{app}"),
            other => format!("do:{}", other.label().0),
        };
        Hit::plain(Arc::new(self.mk(id, Source::Command, title, icon, Target::Apply(a))), 0.0, Section::Actions)
    }

    fn builtin_row(&self, a: Apply) -> Hit {
        let (key, icon) = a.label();
        self.apply_row(a, self.text(key), icon.into())
    }

    /// 제목으로 거른다. 빈 질의면 순서를 그대로 둔다.
    pub(crate) fn filter_rows(&self, rows: Vec<Hit>, q: &str) -> Vec<Hit> {
        let engine = self.engine.read();
        let m = engine.matcher();
        let pq = m.prepare_query(q, true, true);
        if pq.is_empty() {
            return rows;
        }
        let mut out: Vec<Hit> = rows
            .into_iter()
            .filter_map(|mut h| {
                let r = m.score(&pq, &m.prepare(&h.data.title))?;
                h.score = r.score;
                h.ranges = r.ranges;
                Some(h)
            })
            .collect();
        sort_hits(&mut out);
        out
    }

    fn snippet_rows(&self, q: &str, cfg: &LauncherConfig, mode: &Mode) -> (Vec<Hit>, Option<LocalizedText>) {
        let engine = self.engine.read();
        let hits: Vec<Hit> = if q.is_empty() {
            engine.snippets.iter().map(|e| Hit::plain(e.data.clone(), 0.0, Section::Snippets)).collect()
        } else {
            engine.search(q, &self.usage.lock(), &self.opts(cfg, mode))
        };
        let file = self.snippets.read();
        let msg = if let Some((name, e)) = file.errors.first() {
            // 못 읽은 항목을 조용히 숨기지 않는다.
            Some(
                LocalizedText::new("launcher.snippets.broken")
                    .arg("n", file.errors.len())
                    .arg("name", name.as_str())
                    .arg("reason", self.render(&e.message())),
            )
        } else if self.listen_blocked.load(Ordering::SeqCst) {
            Some(LocalizedText::new("launcher.snippets.no_input"))
        } else if hits.is_empty() {
            Some(LocalizedText::new(if file.items.is_empty() {
                "launcher.snippets.empty"
            } else {
                "launcher.snippets.no_match"
            }))
        } else {
            None
        };
        (hits, msg)
    }

    /// 숨긴 결과 목록 (FR-LAU-027).
    fn hidden_rows(&self, q: &str) -> (Vec<Hit>, Option<LocalizedText>) {
        let ids: Vec<String> = self.usage.lock().hidden.iter().cloned().collect();
        let rows = {
            let engine = self.engine.read();
            ids.into_iter()
                .map(|id| {
                    let (title, icon) = match engine.find(&id) {
                        Some(e) => (e.data.title.clone(), e.data.icon.clone()),
                        None => {
                            let name = id.split_once(':').map_or(id.as_str(), |(_, n)| n).to_string();
                            (name, "icon.launcher.palette".to_string())
                        }
                    };
                    let row = self.mk(
                        format!("hidden:{id}"),
                        Source::Command,
                        title,
                        icon,
                        Target::Hidden { id: id.clone() },
                    );
                    Hit::plain(Arc::new(row), 0.0, Section::Hidden)
                })
                .collect()
        };
        let hits = self.filter_rows(rows, q);
        let msg = hits.is_empty().then(|| LocalizedText::new("launcher.hidden.empty"));
        (hits, msg)
    }

    /// 대상에 적용할 수 있는 액션 (FR-LAU-062–065): 내장 액션과, 이 종류를 받겠다고 선언한 커맨드.
    fn selection_rows(&self, st: &PaletteState, q: &str, cfg: &LauncherConfig) -> (Vec<Hit>, Option<LocalizedText>) {
        let Some(subject) = &st.subject else { return (Vec::new(), st.subject_note.clone()) };
        let mut rows = Vec::new();
        match subject {
            Subject::Files(_) => {
                for a in [Apply::OpenFiles, Apply::OpenWith, Apply::Reveal, Apply::CopyText] {
                    let mut h = self.builtin_row(a.clone());
                    if a == Apply::CopyText {
                        let title = self.text("launcher.action.copy_path");
                        h = self.apply_row(a, title, "icon.launcher.clipboard".into());
                    }
                    rows.push(h);
                }
            }
            Subject::Url(_) => {
                rows.extend([Apply::OpenUrl, Apply::CopyText, Apply::SaveLink].map(|a| self.builtin_row(a)));
            }
            Subject::Text(t) => {
                if let Some(CalcOutcome::Value { display, copy, .. }) =
                    evaluate(t.trim(), self.today(), cfg.calculator.decimal_places, Currency::Off)
                {
                    let title = format!("{} {display}", self.text("launcher.selection.calculate"));
                    rows.push(self.apply_row(Apply::Calculate { copy }, title, "icon.launcher.calc".into()));
                }
                rows.extend(self.link_actions(cfg));
                rows.extend([Apply::SaveSnippet, Apply::CopyText].map(|a| self.builtin_row(a)));
            }
        }
        for e in &self.engine.read().commands {
            if let Target::Command { spec, .. } = &e.data.target
                && let Some(args) = subject.args_for(spec)
            {
                let mut h = Hit::plain(e.data.clone(), 0.0, Section::Commands);
                h.args = Some(args);
                rows.push(h);
            }
        }
        let hits = self.filter_rows(rows, q);
        let msg = hits.is_empty().then(|| LocalizedText::new("launcher.selection.no_action"));
        (hits, msg)
    }

    /// 글을 넣을 수 있는 퀵링크. 폴백에 고른 웹 검색이 먼저다.
    fn link_actions(&self, cfg: &LauncherConfig) -> Vec<Hit> {
        let links = self.links.read();
        let mut items: Vec<_> = links.items.iter().filter(|l| l.needs_query()).collect();
        let rank = |l: &&crate::quicklinks::Quicklink| {
            cfg.search
                .fallbacks
                .iter()
                .filter_map(|f| f.strip_prefix("quicklink:"))
                .position(|n| links.find(n).is_some_and(|x| x.name == l.name))
                .unwrap_or(usize::MAX)
        };
        items.sort_by_key(rank);
        items
            .into_iter()
            .map(|l| {
                let title = self.render(&LocalizedText::new("launcher.selection.link").arg("site", l.name.as_str()));
                self.apply_row(Apply::Link(l.name.clone()), title, "icon.launcher.link".into())
            })
            .collect()
    }

    fn current_file_hits(&self, st: &PaletteState) -> Vec<Hit> {
        match &st.file_hits {
            Some((g, h)) if *g == st.generation => h.clone(),
            _ => Vec::new(),
        }
    }

    fn root_rows(&self, st: &mut PaletteState, cfg: &LauncherConfig) -> (Vec<Hit>, Option<LocalizedText>) {
        let opts = self.opts(cfg, &st.mode);
        let mut provided: Vec<Hit> =
            st.provider_hits.values().filter(|(g, _)| *g == st.generation).flat_map(|(_, h)| h.clone()).collect();
        if st.query.trim().is_empty() {
            // 제안이 먼저, 그다음 최근 (FR-LAU-011).
            let recent = self.engine.read().recent(&self.usage.lock(), &opts, 8);
            provided.extend(recent);
            let msg = provided.is_empty().then(|| LocalizedText::new("launcher.palette.empty_hint"));
            return (provided, msg);
        }
        let mut hits = self.step_scan(st);
        let q = st.query.trim();
        let engine = self.engine.read();
        if let Some(h) = engine.inline_args(q, &self.usage.lock(), &opts) {
            hits.retain(|x| x.data.id != h.data.id);
            hits.push(h);
        }
        hits.extend(self.current_file_hits(st));
        hits.extend(self.keyword_search(q, cfg));
        hits.extend(self.url_row(q));
        hits.extend(provided);
        let clip_rule = cfg.sources.clipboard();
        if clip_rule.enabled && clip_rule.in_root {
            let (mut c, _) = self.clipboard_rows(q, None);
            c.truncate(clip_rule.max_in_root);
            hits.extend(c);
        }
        sort_hits(&mut hits);
        let rates = self.rates.read();
        let currency = if cfg.calculator.currency {
            Currency::On { table: rates.as_ref(), now: self.now() }
        } else {
            Currency::Off
        };
        let calc = cfg.sources.calculator();
        let calc_row = (calc.enabled && calc.in_root && calc.max_in_root > 0)
            .then(|| evaluate(q, self.today(), cfg.calculator.decimal_places, currency))
            .flatten()
            .map(|o| self.calc_hit(o));
        let scanning = st.scan.as_ref().is_some_and(|s| !s.done);
        if hits.is_empty() && calc_row.is_none() && !scanning {
            return (self.fallback_rows(q, cfg, &engine), None);
        }
        let mut out = Vec::with_capacity(hits.len() + 1);
        out.extend(calc_row);
        out.extend(hits);
        (group_hits(out), None)
    }

    /// "g 검색어"처럼 웹 검색 키워드로 시작하는 질의 (FR-LAU-107). 한/영 자판이 틀려도 찾는다.
    fn keyword_search(&self, q: &str, cfg: &LauncherConfig) -> Option<Hit> {
        if !cfg.sources.quicklinks().enabled {
            return None;
        }
        let (kw, rest) = q.split_once(char::is_whitespace)?;
        let rest = rest.trim();
        if rest.is_empty() {
            return None;
        }
        let links = self.links.read();
        let swapped = || {
            if !cfg.search.layout_correction {
                return None;
            }
            let en = x_hangul::hangul_to_qwerty(kw);
            en.or_else(|| x_hangul::qwerty_to_jamo(kw).map(|j| x_hangul::compose(&j)))
        };
        let l = links.by_keyword(kw).or_else(|| links.by_keyword(&swapped()?)).filter(|l| l.needs_query())?;
        let title =
            self.render(&LocalizedText::new("launcher.fallback.web").arg("site", l.name.as_str()).arg("query", rest));
        let target = Target::Link { name: l.name.clone(), query: Some(rest.to_string()) };
        let row = self.mk(l.row_id(), Source::Quicklink, title, "icon.launcher.link".into(), target);
        // 키워드를 정확히 쳤으므로 학습된 결과 말고는 모두 앞선다.
        let mut h = Hit::plain(Arc::new(row), 5.0, Section::Links);
        // 검색어는 사용 기록에 남기지 않는다 (§12).
        h.learn_query = kw.to_string();
        Some(h)
    }

    /// 질의가 URL이면 기본 브라우저로 여는 행 (FR-LAU-108).
    fn url_row(&self, q: &str) -> Option<Hit> {
        let url = url_query(q)?;
        let low = q.to_ascii_lowercase();
        let explicit = ["http://", "https://", "www."].iter().any(|p| low.starts_with(p));
        let title = self.render(&LocalizedText::new("launcher.url.open").arg("url", url.as_str()));
        let row = self.mk("url".into(), Source::Quicklink, title, "icon.launcher.web".into(), Target::Url { url });
        Some(Hit::plain(Arc::new(row), if explicit { 20.0 } else { 0.75 }, Section::Links))
    }

    fn calc_hit(&self, out: CalcOutcome) -> Hit {
        let loc = &self.ctx.env.localizer;
        let (title, subtitle, copy, expr) = match out {
            CalcOutcome::Value { display, copy, expr } => (display, expr.clone(), copy, expr),
            CalcOutcome::Date { date, until, diff, expr } => {
                let mut parts = Vec::new();
                if let Some(d) = date {
                    use chrono::Datelike;
                    let wd = loc.text(&format!("launcher.calc.weekday.{}", d.weekday().num_days_from_monday()));
                    parts.push(
                        loc.render(
                            &LocalizedText::new("launcher.calc.date")
                                .arg("y", d.year())
                                .arg("m", d.month())
                                .arg("d", d.day())
                                .arg("wd", wd),
                        ),
                    );
                }
                if let Some(n) = until {
                    let key = if n >= 0 { "launcher.calc.days_left" } else { "launcher.calc.days_ago" };
                    parts.push(loc.render(&LocalizedText::new(key).arg("n", n.abs())));
                }
                if let Some(n) = diff {
                    parts.push(loc.render(&LocalizedText::new("launcher.calc.days_between").arg("n", n.abs())));
                }
                let copy = date.map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_else(|| parts.join(" · "));
                (parts.join(" · "), expr.clone(), copy, expr)
            }
            CalcOutcome::Currency { display, copy, expr, as_of, stale } => {
                // 환율 기준 시각을 늘 함께 보인다 (FR-LAU-103).
                let key = if stale { "launcher.calc.rates_as_of_stale" } else { "launcher.calc.rates_as_of" };
                let when = local_time(as_of);
                let note = loc.render(&LocalizedText::new(key).arg("time", when));
                (display, format!("{expr} · {note}"), copy, expr)
            }
            off @ (CalcOutcome::CurrencyUnavailable | CalcOutcome::CurrencyDisabled) => {
                let (title, hint) = if off == CalcOutcome::CurrencyDisabled {
                    ("launcher.calc.currency_off", "launcher.calc.currency_off_hint")
                } else {
                    ("launcher.calc.rates_failed", "launcher.calc.rates_failed_hint")
                };
                let data = Arc::new(RowData {
                    id: "calc".into(),
                    source: Source::Calc,
                    title: loc.text(title),
                    subtitle: loc.text(hint),
                    icon: "icon.launcher.calc".into(),
                    shortcut: String::new(),
                    target: Target::None,
                });
                return Hit::plain(data, 100.0, Section::Calc);
            }
        };
        let data = Arc::new(RowData {
            id: "calc".into(),
            source: Source::Calc,
            title,
            subtitle,
            icon: "icon.launcher.calc".into(),
            shortcut: String::new(),
            target: Target::Calc { copy, expr },
        });
        // 수식이 온전히 해석될 때만 맨 위 (§8.3).
        Hit::plain(data, 100.0, Section::Calc)
    }

    fn fallback_rows(&self, q: &str, cfg: &LauncherConfig, engine: &Engine) -> Vec<Hit> {
        let loc = &self.ctx.env.localizer;
        cfg.search
            .fallbacks
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                let (title, icon) = if let Some(name) = f.strip_prefix("quicklink:") {
                    let links = self.links.read();
                    let site = links.find(name)?.name.clone();
                    (
                        loc.render(&LocalizedText::new("launcher.fallback.web").arg("site", site).arg("query", q)),
                        "icon.launcher.link",
                    )
                } else if f == "launcher.files.search" {
                    (loc.render(&LocalizedText::new("launcher.fallback.files").arg("query", q)), "icon.launcher.file")
                } else {
                    let e = engine.find(&format!("cmd:{f}"))?;
                    (format!("{}: {q}", e.data.title), "icon.launcher.palette")
                };
                let data = Arc::new(RowData {
                    id: format!("fb:{i}"),
                    source: Source::Fallback,
                    title,
                    subtitle: String::new(),
                    icon: icon.into(),
                    shortcut: String::new(),
                    target: Target::Fallback { target: f.clone(), query: q.to_string() },
                });
                Some(Hit::plain(data, 0.0, Section::Fallback))
            })
            .collect()
    }

    /// `full`이 있으면 저장소 전체 검색 결과, 없으면 메모리 캐시.
    fn clipboard_rows(&self, q: &str, full: Option<Vec<ClipMeta>>) -> (Vec<Hit>, Option<LocalizedText>) {
        let Some(store) = self.clip.read().clone() else {
            let key =
                if self.watch.lock().locked { "launcher.clipboard.locked" } else { "launcher.clipboard.disabled" };
            return (Vec::new(), Some(LocalizedText::new(key)));
        };
        let loc = &self.ctx.env.localizer;
        let concealed = self.concealed();
        let hits: Vec<Hit> = full
            .unwrap_or_else(|| store.search(&self.clip_filter(q)))
            .into_iter()
            .map(|m| {
                let title = if concealed {
                    loc.text("launcher.clipboard.concealed")
                } else if m.oversize {
                    loc.text("launcher.clipboard.oversize")
                } else {
                    match m.kind {
                        ClipKind::Image => loc.text("launcher.clipboard.image"),
                        _ => m.preview.lines().next().unwrap_or("").chars().take(80).collect(),
                    }
                };
                let icon = match m.kind {
                    ClipKind::Text => "icon.launcher.clip-text".to_string(),
                    ClipKind::Image => "icon.launcher.clip-image".into(),
                    ClipKind::Files => "icon.launcher.file".into(),
                    // 견본을 아이콘 자리에 보인다 (FR-LAU-083).
                    ClipKind::Color => match crate::color::parse(&m.preview).filter(|_| !concealed) {
                        Some(c) => format!("color:{}", c.hex()),
                        None => "icon.launcher.color".into(),
                    },
                };
                let data = Arc::new(RowData {
                    id: format!("clip:{}", m.id),
                    source: Source::Clipboard,
                    title,
                    subtitle: m.source_app.clone().unwrap_or_default(),
                    icon,
                    shortcut: String::new(),
                    target: Target::Clip { id: m.id },
                });
                let section = if m.pinned { Section::Pinned } else { Section::Clipboard };
                Hit::plain(data, Source::Clipboard.weight() * 0.7, section)
            })
            .collect();
        let msg = if let Retention::Grace { until } = self.retention() {
            // Pro에서 Free로 바뀐 뒤 30일 동안 (§11)
            let n = store.count_older_than(self.now() - 90 * 86_400);
            (n > 0).then(|| LocalizedText::new("launcher.clipboard.grace").arg("n", n).arg("date", local_time(until)))
        } else {
            None
        };
        let msg = msg.or_else(|| hits.is_empty().then(|| LocalizedText::new("launcher.clipboard.empty")));
        (hits, msg)
    }

    fn arg_rows(&self, a: &ArgsState, q: &str) -> (Vec<Hit>, Option<LocalizedText>) {
        let Some((missing, skippable)) = a.next() else { return (Vec::new(), None) };
        let mk = |id: String, title: String, value: ArgValue| {
            let data = Arc::new(RowData {
                id,
                source: Source::Arg,
                title,
                subtitle: String::new(),
                icon: a.icon.clone(),
                shortcut: String::new(),
                target: Target::ArgValue { value },
            });
            Hit::plain(data, 1.0, Section::Args)
        };
        if let Some(found) = self.arg_candidates(a, missing, skippable, q) {
            return found;
        }
        match &missing.kind {
            ArgKind::Enum { values } => {
                let nq = x_hangul::normalize(q);
                let hits = values
                    .iter()
                    .filter(|v| nq.is_empty() || x_hangul::normalize(v).starts_with(&nq))
                    .map(|v| mk(format!("arg:{v}"), v.clone(), ArgValue::Str(v.clone())))
                    .collect::<Vec<_>>();
                let msg = hits.is_empty().then(|| LocalizedText::new("launcher.args.invalid"));
                (hits, msg)
            }
            ArgKind::Bool => (
                vec![
                    mk("arg:true".into(), self.text("launcher.args.on"), ArgValue::Bool(true)),
                    mk("arg:false".into(), self.text("launcher.args.off"), ArgValue::Bool(false)),
                ],
                None,
            ),
            kind => {
                if q.is_empty() {
                    return (
                        skippable.then(|| self.skip_row(a)).into_iter().collect(),
                        Some(LocalizedText::new("launcher.args.prompt").arg("arg", self.render(&missing.label))),
                    );
                }
                match parse_value(kind, q) {
                    Some(v) => (vec![mk("arg:value".into(), q.to_string(), v)], None),
                    None => (Vec::new(), Some(LocalizedText::new("launcher.args.invalid"))),
                }
            }
        }
    }

    fn skip_row(&self, a: &ArgsState) -> Hit {
        let title = self.text("launcher.args.skip");
        let row = self.mk("arg:skip".into(), Source::Arg, title, a.icon.clone(), Target::SkipArg);
        Hit::plain(Arc::new(row), 1.0, Section::Args)
    }

    /// 모듈이 버스 신호 `ui.args.<모듈>.<인자>`로 내놓은 후보 `[{value, label, detail}]` (FR-LAU-007).
    /// 이름과 설명으로 찾는다. 후보가 없으면 `None`이고 자유 입력으로 받는다.
    fn arg_candidates(
        &self,
        a: &ArgsState,
        arg: &x_core::ArgSpec,
        skippable: bool,
        q: &str,
    ) -> Option<(Vec<Hit>, Option<LocalizedText>)> {
        let module = a.spec.id.as_str().split('.').next()?;
        let signal = self.ctx.env.bus.get(&format!("ui.args.{module}.{}", arg.name))?;
        let list = signal.as_array().filter(|l| !l.is_empty())?;
        let engine = self.engine.read();
        let m = engine.matcher();
        let pq = m.prepare_query(q, true, true);
        let text = |c: &serde_json::Value, k: &str| c[k].as_str().unwrap_or_default().to_string();
        let mut hits: Vec<Hit> = list
            .iter()
            .filter_map(|c| {
                let (value, label, detail) = (text(c, "value"), text(c, "label"), text(c, "detail"));
                let parsed = parse_value(&arg.kind, &value)?;
                let (score, ranges) = if pq.is_empty() {
                    (0.0, Vec::new())
                } else {
                    let by_label = m.score(&pq, &m.prepare(&label));
                    let by_detail = m.score(&pq, &m.prepare(&detail)).map(|r| r.score * 0.9);
                    match (by_label, by_detail) {
                        (Some(l), d) if d.is_none_or(|d| l.score >= d) => (l.score, l.ranges),
                        (_, Some(d)) => (d, Vec::new()),
                        _ => return None,
                    }
                };
                let title = if label.is_empty() { value.clone() } else { label };
                let target = Target::ArgValue { value: parsed };
                let mut row = self.mk(format!("arg:{value}"), Source::Arg, title, a.icon.clone(), target);
                row.subtitle = detail;
                let mut h = Hit::plain(Arc::new(row), score, Section::Args);
                h.ranges = ranges;
                Some(h)
            })
            .collect();
        if !pq.is_empty() {
            sort_hits(&mut hits);
            // 후보는 빠른 선택일 뿐이다. 기간처럼 형식이 있는 인자는 목록에 없는 값도 받는다.
            if !matches!(arg.kind, ArgKind::String)
                && let Some(v) = parse_value(&arg.kind, q)
                && !hits.iter().any(|h| matches!(&h.data.target, Target::ArgValue { value } if *value == v))
            {
                let target = Target::ArgValue { value: v };
                let row = self.mk("arg:value".into(), Source::Arg, q.to_string(), a.icon.clone(), target);
                hits.push(Hit::plain(Arc::new(row), 0.0, Section::Args));
            }
        } else if skippable {
            hits.insert(0, self.skip_row(a));
        }
        let msg = hits.is_empty().then(|| LocalizedText::new("launcher.args.no_match"));
        Some((hits, msg))
    }

    // ───────────────────────────── 뷰 모델 ─────────────────────────────

    fn row_vm(&self, h: &Hit) -> RowVm {
        let disabled = match &h.data.target {
            Target::Command { disabled: Some(r), .. } => Some(self.render(r)),
            _ => None,
        };
        let subtitle = match (&h.args, &h.data.target) {
            (Some(args), Target::Command { spec, .. }) => spec
                .args
                .iter()
                .filter_map(|s| args.get(&s.name).map(|v| format!("{}: {}", self.render(&s.label), arg_display(v))))
                .collect::<Vec<_>>()
                .join(" · "),
            _ => h.data.subtitle.clone(),
        };
        RowVm {
            id: h.data.id.clone(),
            icon: h.data.icon.clone(),
            title: h.data.title.clone(),
            subtitle,
            source: match &h.data.target {
                Target::Provider { label, .. } => label.clone(),
                _ => self.text(h.data.source.label_key()),
            },
            shortcut: h.data.shortcut.clone(),
            badge: self.badge(h),
            disabled_reason: disabled,
            highlight: h.ranges.clone(),
        }
    }

    /// 왜 못 쓰는지 한 단어로: 꺼짐, 권한 필요, Pro (FR-LAU-040).
    fn badge(&self, h: &Hit) -> String {
        let Target::Command { disabled: Some(r), .. } = &h.data.target else { return String::new() };
        let key = if r.key.starts_with("error.module.") {
            "launcher.badge.off"
        } else if r.key == "error.command.pro_required" {
            "launcher.badge.pro"
        } else if r.key.contains("permission") || r.key.contains("blocked") {
            "launcher.badge.permission"
        } else {
            "launcher.badge.unavailable"
        };
        self.text(key)
    }

    fn actions_of(&self, h: &Hit) -> Vec<Action> {
        let paste = self.cfg.read().clipboard.paste_by_default();
        let clip = match &h.data.target {
            Target::Clip { id } => self.clip.read().as_ref().and_then(|s| s.meta(*id)).map(|m| ClipState {
                pinned: m.pinned,
                color: m.kind == ClipKind::Color && !m.oversize,
                has_subject: m.kind != ClipKind::Image && !m.oversize,
            }),
            _ => None,
        };
        let mut v = actions_for(h, paste, clip.unwrap_or_default());
        if matches!(h.data.target, Target::Window { .. }) {
            // 창 모듈이 켜져 있으면 배치 커맨드도 낸다 (§7.2).
            let engine = self.engine.read();
            let on = |id: &&&'static str| {
                let e = engine.find(&format!("cmd:{id}"));
                matches!(e.map(|e| &e.data.target), Some(Target::Command { disabled: None, .. }))
            };
            v.extend(WINDOW_SNAPS.iter().filter(on).map(|id| Action::Snap(id)));
        }
        v
    }

    fn action_label(&self, h: &Hit, a: Action) -> String {
        match (&h.data.target, a) {
            (Target::Provider { actions, .. }, Action::Extra(i)) => {
                actions.get(i).map(|(l, _)| l.clone()).unwrap_or_default()
            }
            (_, Action::Snap(id)) => self.text(&format!("cmd.{id}.title")),
            _ => self.text(a.label_key()),
        }
    }

    fn filtered_actions(&self, h: &Hit, filter: &str) -> Vec<(usize, Action)> {
        let f = x_hangul::normalize(filter);
        let matcher = crate::matcher::TieredMatcher;
        let pq = crate::matcher::Matcher::prepare_query(&matcher, &f, true, true);
        self.actions_of(h)
            .into_iter()
            .enumerate()
            .filter(|(_, a)| {
                f.is_empty()
                    || crate::matcher::Matcher::score(
                        &matcher,
                        &pq,
                        &crate::matcher::Matcher::prepare(&matcher, &self.action_label(h, *a)),
                    )
                    .is_some()
            })
            .collect()
    }

    pub(crate) fn build_vm(&self, st: &PaletteState) -> PaletteVm {
        if !st.visible {
            return PaletteVm { handoff: st.handoff, ..PaletteVm::hidden(st.generation) };
        }
        let cfg = self.cfg.read().clone();
        let os = self.ctx.env.platform.os;
        let (mode, placeholder) = match &st.mode {
            Mode::Root => (PaletteMode::Root, self.text("launcher.palette.placeholder")),
            Mode::Args(a) => {
                let label = a.next().map(|(m, _)| self.render(&m.label)).unwrap_or_default();
                (PaletteMode::Args { chip: a.title.clone(), arg_label: label.clone() }, label)
            }
            Mode::Sub(SubKind::Extension) => self.extension_mode(st),
            Mode::Sub(k) => (PaletteMode::Sub { title: self.text(k.title_key()) }, self.text(k.placeholder_key())),
        };
        let end = (st.window_start + PAGE).min(st.hits.len());
        let mut sections: Vec<SectionVm> = Vec::new();
        let mut last: Option<Section> = None;
        for h in &st.hits[st.window_start.min(end)..end] {
            if last != Some(h.section) {
                sections.push(SectionVm { title: self.text(h.section.title_key()), rows: Vec::new() });
                last = Some(h.section);
            }
            if let Some(s) = sections.last_mut() {
                s.rows.push(self.row_vm(h));
            }
        }
        let sel = st.selected_hit();
        let actions = sel.map(|h| self.actions_of(h)).unwrap_or_default();
        let mut footer = Vec::new();
        if let (Some(h), Some(a)) = (sel, actions.first()) {
            footer.push(HintVm { keys: "↵".into(), label: self.action_label(h, *a) });
        }
        if let (Some(h), Some(a)) = (sel, actions.get(1)) {
            footer.push(HintVm { keys: action_shortcut(os, 1, *a), label: self.action_label(h, *a) });
        }
        footer.push(HintVm {
            keys: if os == x_pal::OsKind::Macos { "⌘K".into() } else { "Ctrl+K".into() },
            label: self.text("launcher.hint.actions"),
        });
        footer.push(HintVm {
            keys: "Esc".into(),
            label: self.text(if matches!(st.mode, Mode::Root) && st.query.is_empty() {
                "launcher.hint.close"
            } else {
                "launcher.hint.back"
            }),
        });
        // 확장의 상세 화면은 미리보기가 곧 내용이다.
        let detail = st.ext.as_ref().is_some_and(|v| v.body.is_some());
        let preview = if cfg.palette.show_preview || detail { sel.and_then(|h| self.preview(st, h)) } else { None };
        let actions_vm = match (&st.actions, sel) {
            (Some(a), Some(h)) => Some(
                self.filtered_actions(h, &a.filter)
                    .into_iter()
                    .map(|(idx, act)| RowVm {
                        id: format!("act:{}", act.id()),
                        icon: String::new(),
                        title: self.action_label(h, act),
                        shortcut: action_shortcut(os, idx, act),
                        ..Default::default()
                    })
                    .collect(),
            ),
            _ => None,
        };
        PaletteVm {
            generation: st.generation,
            visible: true,
            // 액션 패널이 열려 있으면 입력란은 액션 필터다 (FR-LAU-060).
            query: st.actions.as_ref().map_or_else(|| st.query.clone(), |a| a.filter.clone()),
            placeholder: if st.actions.is_some() {
                self.text("launcher.hint.actions_placeholder")
            } else {
                placeholder
            },
            mode,
            sections,
            selected: match &st.actions {
                Some(a) => a.selected as u32,
                None => st.selected.saturating_sub(st.window_start) as u32,
            },
            total: st.hits.len() as u32,
            preview,
            footer,
            message: st.failure.as_ref().or(st.message.as_ref()).map(|m| self.render(m)),
            actions: actions_vm,
            keep_on_blur: !cfg.palette.close_on_blur,
            on_pointer_display: cfg.palette.display == "pointer",
            handoff: false,
        }
    }

    /// 미리보기 (FR-LAU-009). 클립보드 본문은 이때만 복호화한다.
    fn preview(&self, st: &PaletteState, h: &Hit) -> Option<PreviewVm> {
        match &h.data.target {
            Target::ExtItem { .. } => {
                let v = st.ext.as_ref()?;
                Some(PreviewVm { title: v.title.clone(), body: v.body.clone()?, ..Default::default() })
            }
            Target::Clip { .. } if self.concealed() => {
                Some(PreviewVm { body: self.text("launcher.clipboard.concealed_hint"), ..Default::default() })
            }
            Target::Snippet { name } => {
                let file = self.snippets.read();
                let sn = file.items.iter().find(|x| x.name == *name)?;
                let mut meta = Vec::new();
                if let Some(k) = &sn.keyword {
                    meta.push((self.text("launcher.arg.keyword"), k.clone()));
                    let key = format!("launcher.snippets.expand.{}", sn.expand.as_str());
                    meta.push((self.text("launcher.arg.expand"), self.text(&key)));
                }
                if !sn.tags.is_empty() {
                    meta.push((self.text("launcher.preview.tags"), sn.tags.join(", ")));
                }
                let body = sn.body.chars().take(5000).collect();
                Some(PreviewVm { title: sn.name.clone(), body, meta, ..Default::default() })
            }
            Target::File { path, is_dir } if matches!(st.mode, Mode::Sub(SubKind::Files)) => {
                let info = st.file_info.as_ref().filter(|(p, _)| p == path).map(|(_, i)| i);
                let kind = if *is_dir {
                    self.text("launcher.preview.folder")
                } else {
                    h.data.title.rsplit_once('.').map(|(_, e)| e.to_uppercase()).unwrap_or_default()
                };
                let mut meta = vec![(self.text("launcher.preview.kind"), kind)];
                if let Some(i) = info {
                    if !i.is_dir {
                        meta.push((self.text("launcher.preview.size"), human_size(i.size)));
                    }
                    if let Some(t) = i.modified {
                        meta.push((self.text("launcher.preview.modified"), local_time(t)));
                    }
                }
                meta.push((self.text("launcher.preview.path"), h.data.subtitle.clone()));
                Some(PreviewVm {
                    title: h.data.title.clone(),
                    body: info.and_then(|i| i.head.clone()).unwrap_or_default(),
                    meta,
                    // 섬네일은 셸이 OS의 별도 프로세스에 맡긴다. 여기서는 형식을 해석하지 않는다.
                    thumbnail_path: Some(path.clone()),
                    ..Default::default()
                })
            }
            Target::Clip { id } => {
                let store = self.clip.read().clone()?;
                let meta = store.meta(*id)?;
                let content = store.get(*id);
                let body = content
                    .as_ref()
                    .map(|c| {
                        c.text
                            .clone()
                            .or_else(|| c.color.clone())
                            .unwrap_or_else(|| c.files.join("\n"))
                            .chars()
                            .take(5000)
                            .collect()
                    })
                    .unwrap_or_else(|| self.text("launcher.clipboard.oversize"));
                let image_png = content.and_then(|c| c.image_png).filter(|i| i.len() <= 2 * 1024 * 1024);
                let kind_key = match meta.kind {
                    ClipKind::Text => "launcher.clipboard.kind.text",
                    ClipKind::Image => "launcher.clipboard.kind.image",
                    ClipKind::Files => "launcher.clipboard.kind.files",
                    ClipKind::Color => "launcher.clipboard.kind.color",
                };
                let when = local_time(meta.last_used);
                let mut m = vec![
                    (self.text("launcher.preview.kind"), self.text(kind_key)),
                    (self.text("launcher.preview.time"), when),
                ];
                if let Some(app) = &meta.source_app {
                    m.insert(1, (self.text("launcher.preview.source"), app.clone()));
                }
                if meta.kind == ClipKind::Text {
                    m.push((self.text("launcher.preview.chars"), body.chars().count().to_string()));
                }
                let color = (meta.kind == ClipKind::Color).then(|| crate::color::parse(&body)).flatten();
                if let Some(c) = &color {
                    m.push(("HEX".into(), c.hex()));
                    m.push(("RGB".into(), c.rgb()));
                    m.push(("HSL".into(), c.hsl()));
                }
                let swatch = color.map(|c| c.hex());
                Some(PreviewVm { body, image_png, meta: m, swatch, ..Default::default() })
            }
            Target::Calc { expr, .. } => {
                Some(PreviewVm { title: h.data.title.clone(), body: expr.clone(), ..Default::default() })
            }
            _ => None,
        }
    }

    pub(crate) fn push_vm(&self, st: &PaletteState) {
        let wanted = if st.visible { wanted_arg(&st.mode) } else { None };
        self.ctx.env.bus.set(SIGNAL_ARGS_WANTED, json!(wanted));
        self.ctx.env.shell.palette(self.build_vm(st));
    }

    pub(crate) fn recompute(self: &Arc<Self>, st: &mut PaletteState) {
        st.scan = None;
        let (hits, msg) = self.compute(st);
        st.hits = hits;
        st.message = msg;
        st.clamp_window();
    }

    /// 새 세대를 시작한다: 메모리 소스는 바로, 나머지는 뒤에서 (§8.2).
    fn refresh(self: &Arc<Self>, st: &mut PaletteState) {
        st.generation += 1;
        self.tell_extension(st, |v, q| v.live.then(|| ExtAction::Query(q.into())));
        self.requery(st);
    }

    fn requery(self: &Arc<Self>, st: &mut PaletteState) {
        st.selected = 0;
        st.window_start = 0;
        st.user_moved = false;
        st.query_at = Instant::now();
        // 이전 입력의 파일 질의를 멈춘다 (FR-LAU-021).
        self.ctx.env.platform.files.cancel();
        self.recompute(st);
        self.spawn_scan(st);
        self.spawn_file_query(st);
        self.spawn_clip_query(st);
        self.spawn_providers(st);
        self.ensure_file_info(st);
    }

    fn goto(self: &Arc<Self>, st: &mut PaletteState, mode: Mode, query: String) {
        self.leave_extension(st);
        st.mode = mode;
        st.query = query;
        self.refresh(st);
    }

    // ───────────────────────────── 팔레트 조작 ─────────────────────────────

    pub(crate) fn open_palette(self: &Arc<Self>, query: Option<String>, mode: Mode) {
        self.open_palette_with(query, mode, |_| {});
    }

    /// `setup`은 결과를 계산하기 전에 화면 상태를 채운다.
    pub(crate) fn open_palette_with(
        self: &Arc<Self>,
        query: Option<String>,
        mode: Mode,
        setup: impl FnOnce(&mut PaletteState),
    ) {
        self.refresh_commands();
        if !self.visible.load(Ordering::SeqCst) {
            *self.return_to.lock() = self.ctx.env.platform.windows.frontmost_app().ok().flatten();
        }
        let restore_within = self.cfg.read().palette.restore_within();
        let mut st = self.palette.lock();
        self.leave_extension(&mut st);
        // 대상이나 확인이 필요한 화면은 다시 열어도 뜻이 없다.
        let restorable = matches!(
            st.mode,
            Mode::Root | Mode::Sub(SubKind::Clipboard | SubKind::Files | SubKind::Windows | SubKind::Snippets)
        );
        let restore = query.is_none()
            && matches!(mode, Mode::Root)
            && st.closed_at.is_some_and(|t| t.elapsed() < restore_within)
            && restorable;
        if !restore {
            st.query = query.unwrap_or_default();
            st.mode = mode;
        }
        st.subject = None;
        st.subject_note = None;
        st.pending_link = None;
        st.file_info = None;
        st.failure = None;
        setup(&mut st);
        st.visible = true;
        self.visible.store(true, Ordering::SeqCst);
        st.actions = None;
        st.generation = x_viewmodel::next_palette_epoch();
        self.requery(&mut st);
        self.push_vm(&st);
        drop(st);
        self.ctx.env.bus.set("launcher.palette.visible", json!(true));
        let s = self.clone();
        self.ctx.tasks.spawn(async move { s.refresh_windows().await });
    }

    /// 닫는다. 포커스는 셸이 숨길 때 직전 창으로 돌려준다 (FR-LAU-003).
    pub(crate) fn hide(&self, st: &mut PaletteState) {
        if !st.visible {
            return;
        }
        self.leave_extension(st);
        st.visible = false;
        st.actions = None;
        st.closed_at = Some(Instant::now());
        self.visible.store(false, Ordering::SeqCst);
        self.ctx.env.platform.files.cancel();
        // 가져온 선택과 복호화한 미리보기를 붙들고 있지 않는다.
        st.subject = None;
        st.pending_link = None;
        st.clips = None;
        st.file_info = None;
        self.push_vm(st);
        st.handoff = false;
        self.ctx.env.bus.set("launcher.palette.visible", json!(false));
    }

    /// 다른 앱이나 창을 앞으로 가져오면서 닫는다. 이전 앱으로 돌아가는 것과 겨루지 않게 셸에 알린다.
    fn hide_handoff(&self, st: &mut PaletteState) {
        st.handoff = true;
        *self.return_to.lock() = None;
        self.hide(st);
    }

    /// 실행하려고 닫은 팔레트를 입력하던 그대로 다시 열어 이유를 보인다 (FR-CMD-031).
    /// 한참 지났거나 사용자가 이미 다시 열었으면 하던 일을 막지 않고 HUD로 알린다.
    fn show_failure(self: &Arc<Self>, began: Instant, why: LocalizedText) {
        let query = {
            let st = self.palette.lock();
            let busy = st.visible || began.elapsed() > REOPEN_WITHIN;
            (!busy).then(|| match &st.mode {
                Mode::Args(a) => a.learn_query.clone(),
                Mode::Root => st.query.clone(),
                _ => String::new(),
            })
        };
        match query {
            Some(q) => self.open_palette_with(Some(q), Mode::Root, |st| st.failure = Some(why)),
            None => self.hud(HudKind::Error, &why),
        }
    }

    pub(crate) fn toggle(self: &Arc<Self>) {
        let visible = self.palette.lock().visible;
        if visible {
            let mut st = self.palette.lock();
            self.hide(&mut st);
        } else {
            self.open_palette(None, Mode::Root);
        }
    }

    pub(crate) fn on_palette_intent(self: &Arc<Self>, intent: PaletteIntent) {
        let mut effects = Vec::new();
        {
            let mut st = self.palette.lock();
            if !st.visible && !matches!(intent, PaletteIntent::Close) {
                return;
            }
            match intent {
                PaletteIntent::QueryChanged { text, .. } => {
                    if let Some(a) = st.actions.as_mut() {
                        a.filter = text;
                        a.selected = 0;
                    } else {
                        st.query = text;
                        st.failure = None;
                        self.refresh(&mut st);
                    }
                }
                PaletteIntent::Move { delta } => {
                    if let Some(h) = st.selected_hit().cloned()
                        && let Some(a) = st.actions.as_ref()
                    {
                        let n = self.filtered_actions(&h, &a.filter).len();
                        if let Some(a) = st.actions.as_mut()
                            && n > 0
                        {
                            a.selected = (a.selected as i64 + delta as i64).clamp(0, n as i64 - 1) as usize;
                        }
                    } else if !st.hits.is_empty() {
                        st.selected = (st.selected as i64 + delta as i64).clamp(0, st.hits.len() as i64 - 1) as usize;
                        st.user_moved = true;
                        st.clamp_window();
                        self.ensure_file_info(&mut st);
                    }
                }
                PaletteIntent::Complete => self.complete(&mut st),
                PaletteIntent::Activate { secondary } => {
                    effects = self.activate(&mut st, secondary);
                }
                PaletteIntent::ActivateRow { id } if id.starts_with("act:") => {
                    let pos = match (st.selected_hit(), &st.actions) {
                        (Some(h), Some(a)) => {
                            self.filtered_actions(h, &a.filter).iter().position(|(_, x)| id[4..] == *x.id())
                        }
                        _ => None,
                    };
                    if let (Some(i), Some(a)) = (pos, st.actions.as_mut()) {
                        a.selected = i;
                        effects = self.activate(&mut st, false);
                    }
                }
                PaletteIntent::ActivateRow { id } => {
                    if let Some(i) = st.hits.iter().position(|h| h.data.id == id) {
                        st.selected = i;
                        st.actions = None;
                        st.clamp_window();
                        effects = self.activate(&mut st, false);
                    }
                }
                PaletteIntent::Shortcut { key } => {
                    if let Some(h) = st.selected_hit().cloned()
                        && let Some(a) = self.actions_of(&h).into_iter().find(|a| action_key(*a) == Some(key.as_str()))
                    {
                        st.actions = None;
                        effects = self.run_action(&mut st, h, a);
                    }
                }
                PaletteIntent::ToggleActions => {
                    if st.actions.is_some() {
                        self.close_actions(&mut st);
                    } else if st.selected_hit().is_some() {
                        st.actions = Some(ActionsState::default());
                    }
                }
                PaletteIntent::Back => {
                    // 한 번에 한 단계만 (FR-LAU-004).
                    if st.actions.is_some() {
                        self.close_actions(&mut st);
                    } else if !st.query.is_empty() {
                        st.query.clear();
                        self.refresh(&mut st);
                    } else if matches!(st.mode, Mode::Sub(SubKind::OpenWith)) && st.subject.is_some() {
                        self.goto(&mut st, Mode::Sub(SubKind::Selection), String::new());
                    } else if !matches!(st.mode, Mode::Root) {
                        self.goto(&mut st, Mode::Root, String::new());
                    } else {
                        self.hide(&mut st);
                        return;
                    }
                }
                PaletteIntent::Close => {
                    self.hide(&mut st);
                    return;
                }
                PaletteIntent::RequestMore => {
                    if st.window_start + PAGE < st.hits.len() {
                        st.window_start += PAGE;
                        st.selected = st.selected.max(st.window_start);
                        st.clamp_window();
                    }
                }
            }
            if st.visible {
                self.push_vm(&st);
            }
        }
        self.exec(effects);
    }

    /// Tab (FR-LAU-005): 인자가 있는 커맨드와 퀵링크는 인자 입력으로, 나머지는 제목으로 완성한다.
    fn complete(self: &Arc<Self>, st: &mut PaletteState) {
        if st.actions.is_some() || matches!(st.mode, Mode::Args(_)) {
            return;
        }
        let Some(hit) = st.selected_hit().cloned() else { return };
        match &hit.data.target {
            Target::Command { spec, disabled: None } if !spec.args.is_empty() => {
                let args = hit.args.clone().unwrap_or_default();
                let next = spec.args.iter().find(|a| !args.contains_key(&a.name)).map(|a| a.name.clone());
                if next.is_none() {
                    return; // 한 줄에 인자까지 다 적었다. Enter만 남았다.
                }
                // 한 줄에 적은 인자는 학습 기록에 남기지 않는다 (§12).
                let learn = if hit.learn_query.is_empty() { st.query.clone() } else { hit.learn_query.clone() };
                let mut a = self.args_state(&hit, spec, args, learn);
                // Tab으로 들어왔으면 선택 인자도 하나 묻는다.
                a.ask_first = next;
                self.goto(st, Mode::Args(a), String::new());
            }
            Target::Link { name, query: None } if self.link_needs_query(name) => {
                let name = name.clone();
                self.ask_link_query(st, &name);
            }
            Target::Fallback { .. }
            | Target::Apply(_)
            | Target::Calc { .. }
            | Target::ExtItem { .. }
            | Target::None => {}
            _ if hit.data.title != st.query => {
                st.query = hit.data.title.clone();
                self.refresh(st);
            }
            _ => {}
        }
    }

    fn args_state(&self, hit: &Hit, spec: &Arc<x_core::CommandSpec>, args: ArgValues, learn: String) -> ArgsState {
        ArgsState {
            spec: spec.clone(),
            title: hit.data.title.clone(),
            icon: hit.data.icon.clone(),
            row_id: hit.data.id.clone(),
            collected: args,
            learn_query: learn,
            ask: Vec::new(),
            ask_first: None,
        }
    }

    fn link_needs_query(&self, name: &str) -> bool {
        self.links.read().find(name).is_some_and(|l| l.needs_query())
    }

    /// 퀵링크의 `{query}`를 인자로 받는다 (FR-LAU-106).
    fn ask_link_query(self: &Arc<Self>, st: &mut PaletteState, name: &str) {
        let Some(spec) = crate::commands().into_iter().find(|c| c.id.as_str() == "launcher.quicklink.open") else {
            return;
        };
        let a = ArgsState {
            spec: Arc::new(spec),
            title: name.to_string(),
            icon: "icon.launcher.link".into(),
            row_id: self.links.read().find(name).map(|l| l.row_id()).unwrap_or_default(),
            collected: ArgValues::from([("name".to_string(), ArgValue::Str(name.to_string()))]),
            learn_query: st.query.clone(),
            ask: vec![crate::palette::Ask { name: "query", skippable: false }],
            ask_first: None,
        };
        self.goto(st, Mode::Args(a), String::new());
    }

    fn activate(self: &Arc<Self>, st: &mut PaletteState, secondary: bool) -> Vec<Effect> {
        let Some(hit) = st.selected_hit().cloned() else { return Vec::new() };
        let action = if let Some(a) = st.actions.take() {
            let list = self.filtered_actions(&hit, &a.filter);
            match list.get(a.selected) {
                Some((_, act)) => *act,
                None => return Vec::new(),
            }
        } else {
            let list = self.actions_of(&hit);
            match list.get(if secondary { 1 } else { 0 }).or(list.first()) {
                Some(a) => *a,
                None => return Vec::new(),
            }
        };
        self.run_action(st, hit, action)
    }

    fn record_usage(&self, query: &str, id: &str) {
        let mut u = self.usage.lock();
        u.record(query, id, self.now());
        self.ctx.env.state.set(MODULE, "frecency", u.to_json());
    }

    fn invoke_command(
        &self,
        st: &mut PaletteState,
        row_id: &str,
        learn: &str,
        spec_id: &str,
        args: ArgValues,
    ) -> Vec<Effect> {
        self.hide(st);
        self.record_usage(learn, row_id);
        let mut inv = Invocation::new(spec_id.to_string(), Origin::Palette);
        inv.args = args;
        vec![Effect::Invoke(inv)]
    }

    fn run_action(self: &Arc<Self>, st: &mut PaletteState, hit: Hit, action: Action) -> Vec<Effect> {
        let learn = if hit.learn_query.is_empty() { st.query.clone() } else { hit.learn_query.clone() };
        let id = hit.data.id.clone();
        match (&hit.data.target, action) {
            (Target::Command { spec, disabled }, Action::Run) => {
                if let Some(reason) = disabled {
                    return vec![Effect::Hud(HudKind::Warning, reason.clone())];
                }
                let args = hit.args.clone().unwrap_or_default();
                if first_missing(&spec.args, &args).is_some() {
                    let a = self.args_state(&hit, spec, args, learn);
                    self.goto(st, Mode::Args(a), String::new());
                    return Vec::new();
                }
                self.invoke_command(st, &id, &learn, spec.id.as_str(), args)
            }
            (Target::Command { spec, .. }, Action::CopyId) => {
                self.hide(st);
                vec![Effect::WriteClipboard { content: text_clip(spec.id.as_str()), paste: false }]
            }
            (_, Action::HideResult) => {
                {
                    let mut u = self.usage.lock();
                    u.hidden.insert(id);
                    self.ctx.env.state.set(MODULE, "frecency", u.to_json());
                }
                self.recompute(st);
                vec![Effect::Hud(HudKind::Info, LocalizedText::new("launcher.palette.hidden"))]
            }
            (_, Action::Forget) => {
                {
                    let mut u = self.usage.lock();
                    u.forget(&id);
                    self.ctx.env.state.set(MODULE, "frecency", u.to_json());
                }
                self.recompute(st);
                vec![Effect::Hud(HudKind::Info, LocalizedText::new("launcher.palette.forgot"))]
            }
            (Target::App { id: app, .. }, Action::Open) => {
                self.hide_handoff(st);
                self.record_usage(&learn, &id);
                vec![Effect::Launch(app.clone())]
            }
            (Target::App { path, .. }, Action::Reveal) | (Target::File { path, .. }, Action::Reveal) => {
                self.hide_handoff(st);
                vec![Effect::Reveal(path.clone())]
            }
            (Target::App { id: app, .. }, Action::Quit | Action::ForceQuit) => {
                self.hide(st);
                vec![Effect::Terminate { app_id: app.clone(), force: action == Action::ForceQuit }]
            }
            (Target::File { path, .. }, Action::Open) => {
                self.hide_handoff(st);
                self.record_usage(&learn, &id);
                vec![Effect::OpenFile(path.clone())]
            }
            (Target::File { path, .. }, Action::CopyPath) => {
                self.hide(st);
                vec![Effect::WriteClipboard { content: text_clip(path), paste: false }]
            }
            (Target::Window { id: wid }, Action::Focus) => {
                self.hide_handoff(st);
                vec![Effect::Focus(*wid)]
            }
            (Target::Window { id: wid }, Action::Close | Action::Minimize) => {
                self.hide(st);
                vec![if action == Action::Close { Effect::CloseWindow(*wid) } else { Effect::MinimizeWindow(*wid) }]
            }
            (Target::Window { id: wid }, Action::Snap(cmd)) => {
                self.hide(st);
                vec![Effect::Invoke(Self::invocation(cmd, [("window", wid.0.to_string())]))]
            }
            (Target::Clip { id: cid }, Action::Paste | Action::PastePlain | Action::Copy) => {
                let Some(store) = self.clip.read().clone() else { return Vec::new() };
                let Some(content) = store.get(*cid) else {
                    return vec![Effect::Hud(HudKind::Warning, LocalizedText::new("launcher.clipboard.oversize"))];
                };
                store.touch(*cid, self.now());
                self.hide(st);
                let content = if action == Action::PastePlain && content.text.is_some() {
                    ClipContent { text: content.text, ..Default::default() }
                } else {
                    ClipContent {
                        text: content.text,
                        image_png: content.image_png,
                        files: content.files,
                        color: content.color,
                        rtf: content.rtf,
                        html: content.html,
                        ..Default::default()
                    }
                };
                vec![Effect::WriteClipboard { content, paste: action != Action::Copy }]
            }
            (Target::Clip { id: cid }, Action::Pin | Action::Unpin) => {
                if let Some(store) = self.clip.read().clone() {
                    let _ = store.set_pinned(*cid, action == Action::Pin);
                }
                self.reload_clips(st);
                Vec::new()
            }
            (Target::Clip { id: cid }, Action::Delete) => {
                if let Some(store) = self.clip.read().clone() {
                    let _ = store.delete(*cid);
                }
                self.reload_clips(st);
                Vec::new()
            }
            (Target::Clip { id: cid }, Action::CopyHex | Action::CopyRgb | Action::CopyHsl) => {
                let color = self.clip_content(*cid).and_then(|c| crate::color::parse(&c.text.or(c.color)?));
                let Some(c) = color else { return Vec::new() };
                self.hide(st);
                let text = match action {
                    Action::CopyHex => c.hex(),
                    Action::CopyRgb => c.rgb(),
                    _ => c.hsl(),
                };
                vec![Effect::WriteClipboard { content: text_clip(&text), paste: false }]
            }
            (Target::Clip { id: cid }, Action::SaveSnippet) => {
                let text = self.clip_content(*cid).map(|c| c.text.unwrap_or_else(|| c.files.join("\n")));
                if let Some(t) = text.filter(|t| !t.is_empty()) {
                    self.save_as_snippet(st, &t);
                }
                Vec::new()
            }
            (_, Action::Universal | Action::OpenWith) => {
                let subject = match &hit.data.target {
                    Target::Clip { id } => {
                        self.clip_content(*id).and_then(|c| Subject::classify(c.text.or(c.color), c.files))
                    }
                    Target::File { path, .. } => Some(Subject::Files(vec![path.clone()])),
                    Target::Url { url } => Some(Subject::Url(url.clone())),
                    Target::Snippet { name } => {
                        let f = self.snippets.read();
                        f.items.iter().find(|s| s.name == *name).map(|s| Subject::Text(s.body.clone()))
                    }
                    _ => None,
                };
                if subject.is_some() {
                    st.subject = subject;
                    let to = if action == Action::OpenWith { SubKind::OpenWith } else { SubKind::Selection };
                    self.goto(st, Mode::Sub(to), String::new());
                }
                Vec::new()
            }
            (Target::Command { spec, .. }, Action::AssignShortcut) => {
                self.hide_handoff(st);
                vec![Effect::Invoke(Self::invocation(
                    "command.keymap.edit",
                    [("command", spec.id.as_str().to_string())],
                ))]
            }
            (Target::Snippet { name }, Action::Paste | Action::Copy) => {
                self.hide(st);
                self.record_usage(&learn, &id);
                vec![Effect::UseSnippet { name: name.clone(), paste: action == Action::Paste }]
            }
            (Target::Snippet { .. }, Action::Edit) => {
                let path = self.snippets.read().path().map(|p| p.display().to_string());
                self.hide_handoff(st);
                path.map(Effect::OpenFile).into_iter().collect()
            }
            (Target::Link { .. }, Action::Edit) => {
                let path = self.links.read().path().filter(|p| p.exists()).map(|p| p.display().to_string());
                match path {
                    Some(p) => {
                        self.hide_handoff(st);
                        vec![Effect::OpenFile(p)]
                    }
                    // 기본 목록만 있으면 아직 파일이 없다.
                    None => {
                        vec![Effect::Hud(HudKind::Info, LocalizedText::new("launcher.quicklinks.no_file"))]
                    }
                }
            }
            (Target::Snippet { name }, Action::Delete) => {
                let r = self.snippets.write().remove(name).map_err(|e| e.message());
                self.after_removal(st, r)
            }
            (Target::Link { name, .. }, Action::Delete) => {
                let r = self.links.write().remove(name).map_err(|e| e.message());
                self.after_removal(st, r)
            }
            (Target::Link { name, query }, Action::OpenUrl | Action::CopyUrl) => {
                if query.is_none() && self.link_needs_query(name) {
                    self.ask_link_query(st, name);
                    return Vec::new();
                }
                self.record_usage(&learn, &id);
                self.link_effect(st, name, query.as_deref().unwrap_or_default(), action == Action::CopyUrl)
            }
            (Target::Url { url }, Action::OpenUrl) => {
                self.hide_handoff(st);
                vec![Effect::OpenUrl(url.clone())]
            }
            (Target::Url { url }, Action::CopyUrl) => {
                self.hide(st);
                vec![Effect::WriteClipboard { content: text_clip(url), paste: false }]
            }
            (Target::Provider { command, .. }, Action::Run) => {
                self.hide(st);
                self.record_usage(&learn, &id);
                vec![Effect::Invoke((**command).clone())]
            }
            (Target::Provider { actions, .. }, Action::Extra(i)) => {
                self.hide(st);
                actions.get(i).map(|(_, c)| Effect::Invoke(c.clone())).into_iter().collect()
            }
            (Target::ExtItem { id }, Action::Run) => {
                // 화면은 그대로 둔다. 닫거나 바꾸는 것은 확장이 정한다.
                self.tell_extension(st, |_, _| Some(ExtAction::Select(id.clone())));
                Vec::new()
            }
            (Target::Hidden { id }, Action::Unhide) => {
                {
                    let mut u = self.usage.lock();
                    u.hidden.remove(id);
                    self.ctx.env.state.set(MODULE, "frecency", u.to_json());
                }
                self.recompute(st);
                Vec::new()
            }
            (Target::Apply(a), Action::Run) => self.apply(st, a.clone()),
            (Target::Calc { copy, .. }, Action::CopyResult | Action::PasteResult) => {
                self.hide(st);
                vec![Effect::WriteClipboard { content: text_clip(copy), paste: action == Action::PasteResult }]
            }
            (Target::Calc { copy, expr }, Action::CopyWithExpr) => {
                self.hide(st);
                vec![Effect::WriteClipboard { content: text_clip(&format!("{expr} = {copy}")), paste: false }]
            }
            (Target::Fallback { target, query }, Action::OpenUrl | Action::CopyUrl) => {
                let name = target.trim_start_matches("quicklink:");
                // 네트워크로 나가는 시점은 Enter로 링크를 열 때뿐이다 (FR-LAU-109).
                self.link_effect(st, name, query, action == Action::CopyUrl)
            }
            (Target::Fallback { target, query }, Action::Run) => {
                if target == "launcher.files.search" {
                    self.goto(st, Mode::Sub(SubKind::Files), query.clone());
                    return Vec::new();
                }
                let first = self.engine.read().find(&format!("cmd:{target}")).and_then(|e| match &e.data.target {
                    Target::Command { spec, .. } => spec.args.first().map(|a| a.name.clone()),
                    _ => None,
                });
                let mut args = ArgValues::new();
                if let Some(name) = first {
                    args.insert(name, ArgValue::Str(query.clone()));
                }
                self.hide(st);
                let mut inv = Invocation::new(target.clone(), Origin::Palette);
                inv.args = args;
                vec![Effect::Invoke(inv)]
            }
            (Target::ArgValue { .. } | Target::SkipArg, Action::Choose) => {
                let Mode::Args(mut a) = st.mode.clone() else { return Vec::new() };
                let Some(name) = a.next().map(|(m, _)| m.name.clone()) else { return Vec::new() };
                a.ask.retain(|x| x.name != name);
                if a.ask_first.as_ref() == Some(&name) {
                    a.ask_first = None;
                }
                if let Target::ArgValue { value } = &hit.data.target {
                    a.collected.insert(name, value.clone());
                }
                if a.next().is_some() {
                    self.goto(st, Mode::Args(a), String::new());
                    return Vec::new();
                }
                let spec_id = a.spec.id.0.clone();
                self.invoke_command(st, &a.row_id, &a.learn_query, &spec_id, a.collected)
            }
            _ => Vec::new(),
        }
    }

    fn clip_content(&self, id: i64) -> Option<ClipContent> {
        self.clip.read().as_ref()?.get(id)
    }

    /// 고정이나 삭제 뒤 목록을 다시 읽는다. 선택 위치는 지킨다.
    fn reload_clips(self: &Arc<Self>, st: &mut PaletteState) {
        let (selected, window) = (st.selected, st.window_start);
        st.generation += 1;
        self.recompute(st);
        st.selected = selected;
        st.window_start = window;
        st.clamp_window();
        // 뒤늦은 전체 결과가 선택을 맨 위로 되돌리지 않게 한다.
        st.user_moved = true;
        self.spawn_clip_query(st);
    }

    /// 자리표시자로 읽히지 않게 막은 본문을 넣고 이름을 묻는다.
    fn save_as_snippet(self: &Arc<Self>, st: &mut PaletteState, text: &str) {
        let args = ArgValues::from([("text".to_string(), ArgValue::Str(escape_body(text)))]);
        self.ask_here(st, "launcher.snippets.create", args, &[("name", false), ("keyword", true)]);
    }

    fn ask_here(self: &Arc<Self>, st: &mut PaletteState, id: &str, collected: ArgValues, ask: &[(&'static str, bool)]) {
        let Some(spec) = crate::commands().into_iter().find(|c| c.id.as_str() == id) else { return };
        let a = ArgsState {
            title: self.render(&spec.title),
            icon: spec.icon.clone(),
            row_id: format!("cmd:{id}"),
            spec: Arc::new(spec),
            collected,
            learn_query: String::new(),
            ask: ask.iter().map(|&(name, skippable)| crate::palette::Ask { name, skippable }).collect(),
            ask_first: None,
        };
        self.goto(st, Mode::Args(a), String::new());
    }

    fn after_removal(self: &Arc<Self>, st: &mut PaletteState, r: Result<(), LocalizedText>) -> Vec<Effect> {
        match r {
            Ok(()) => {
                self.apply_files();
                self.recompute(st);
                Vec::new()
            }
            Err(e) => vec![Effect::Hud(HudKind::Error, e)],
        }
    }

    /// 퀵링크를 열거나 주소를 복사한다. 선택이 필요하면 이전 앱이 앞에 있어야 하므로 넘김으로 닫지 않는다.
    fn link_effect(&self, st: &mut PaletteState, name: &str, query: &str, copy: bool) -> Vec<Effect> {
        let plain = self.plain_web_url(name, query);
        let needs_app = self.links.read().find(name).is_some_and(|l| l.uses("selection"));
        if copy || needs_app {
            self.hide(st);
        } else {
            self.hide_handoff(st);
        }
        let (name, query) = (name.to_string(), query.to_string());
        vec![match (plain, copy) {
            (Some(url), false) => Effect::OpenUrl(url),
            (Some(url), true) => Effect::WriteClipboard { content: text_clip(&url), paste: false },
            (None, false) => Effect::OpenLink { name, query },
            (None, true) => Effect::CopyLink { name, query },
        }]
    }

    /// 내장 범용 액션 (FR-LAU-063).
    fn apply(self: &Arc<Self>, st: &mut PaletteState, a: Apply) -> Vec<Effect> {
        if a == Apply::Cancel {
            self.hide(st);
            return Vec::new();
        }
        if a == Apply::ConfirmLink {
            let Some(p) = st.pending_link.take() else { return Vec::new() };
            self.hide_handoff(st);
            return vec![Effect::OpenConfirmed { name: p.name, url: p.url }];
        }
        let Some(subject) = st.subject.clone() else { return Vec::new() };
        let files = match &subject {
            Subject::Files(f) => f.clone(),
            _ => Vec::new(),
        };
        match a {
            Apply::Link(name) => self.link_effect(st, &name, &subject.text(), false),
            Apply::SaveSnippet => {
                self.save_as_snippet(st, &subject.text());
                Vec::new()
            }
            Apply::SaveLink => {
                let args = ArgValues::from([("url".to_string(), ArgValue::Str(subject.text()))]);
                self.ask_here(st, "launcher.quicklink.create", args, &[("name", false), ("keyword", true)]);
                Vec::new()
            }
            Apply::Calculate { copy } => {
                self.hide(st);
                vec![Effect::WriteClipboard { content: text_clip(&copy), paste: false }]
            }
            Apply::CopyText => {
                self.hide(st);
                vec![Effect::WriteClipboard { content: text_clip(&subject.text()), paste: false }]
            }
            Apply::OpenUrl => {
                self.hide_handoff(st);
                vec![Effect::OpenUrl(subject.text())]
            }
            Apply::OpenFiles => {
                self.hide_handoff(st);
                files.into_iter().map(Effect::OpenFile).collect()
            }
            Apply::Reveal => {
                self.hide_handoff(st);
                files.into_iter().take(1).map(Effect::Reveal).collect()
            }
            Apply::OpenWith => {
                self.goto(st, Mode::Sub(SubKind::OpenWith), String::new());
                Vec::new()
            }
            Apply::OpenIn(app) => {
                self.hide_handoff(st);
                vec![Effect::OpenWith { app, targets: files }]
            }
            Apply::ConfirmLink | Apply::Cancel => Vec::new(),
        }
    }

    fn exec(self: &Arc<Self>, effects: Vec<Effect>) {
        // 팔레트가 닫혔고 이전 앱으로 돌아가는 중이면 그 앱. 아직 열려 있으면 다음에 쓴다.
        let back =
            if !effects.is_empty() && !self.visible.load(Ordering::SeqCst) { self.take_return_to() } else { None };
        for e in effects {
            let s = self.clone();
            let back = back.clone();
            match e {
                Effect::Hud(kind, text) => self.hud(kind, &text),
                Effect::OpenUrl(url) => self.ctx.env.shell.request(ShellRequest::OpenUrl { url }),
                Effect::Invoke(mut inv) => self.ctx.tasks.spawn(async move {
                    s.focus_returned(back).await;
                    // 확인·권한처럼 버튼이 필요한 것은 디스패처가 HUD로 띄운다. 나머지 이유는 팔레트가 보인다.
                    inv.context.shows_errors = true;
                    let began = Instant::now();
                    if let Err(e) = s.ctx.env.invoker.invoke(inv).await
                        && !e.needs_hud()
                    {
                        s.show_failure(began, e.message());
                    }
                }),
                Effect::OpenLink { name, query } => self.ctx.tasks.spawn(async move {
                    s.focus_returned(back).await;
                    if let Err(e) = s.open_link(&name, &query, true).await {
                        s.hud(HudKind::Warning, &e);
                    }
                }),
                Effect::CopyLink { name, query } => self.ctx.tasks.spawn(async move {
                    s.focus_returned(back).await;
                    s.copy_link(name, query);
                }),
                Effect::OpenConfirmed { name, url } => self.ctx.tasks.spawn(async move {
                    let Some(l) = s.links.read().find(&name).cloned() else { return };
                    s.trust_link(&l);
                    if let Err(e) = s.open_target(&l, url).await {
                        s.hud(HudKind::Error, &e);
                    }
                }),
                Effect::OpenWith { app, targets } => self.ctx.tasks.spawn(async move {
                    let r = s.ctx.blocking(move |p| targets.iter().try_for_each(|t| p.apps.open_with(&app, t))).await;
                    if r.is_err() {
                        s.hud(HudKind::Error, &LocalizedText::new("launcher.error.open"));
                    }
                }),
                Effect::UseSnippet { name, paste } => self.use_snippet(&name, paste, back),
                Effect::Launch(app) => self.ctx.tasks.spawn(async move {
                    let id = app.clone();
                    if let Err(e) = s.ctx.blocking(move |p| p.apps.launch(&app)).await {
                        if matches!(e, x_pal::PalError::NotFound) {
                            // 이미 지워진 앱은 색인에서 뺀다 (§11).
                            s.engine.write().remove_app(&id);
                        }
                        s.hud(HudKind::Error, &LocalizedText::new("launcher.error.launch"));
                    }
                }),
                Effect::OpenFile(path) => self.ctx.tasks.spawn(async move {
                    if s.ctx.blocking(move |p| p.files.open(&path)).await.is_err() {
                        s.hud(HudKind::Error, &LocalizedText::new("launcher.error.open"));
                    }
                }),
                Effect::Reveal(path) => self.ctx.tasks.spawn(async move {
                    let _ = s.ctx.blocking(move |p| p.files.reveal(&path)).await;
                }),
                Effect::Focus(id) => self.ctx.tasks.spawn(async move {
                    if s.ctx.blocking(move |p| p.windows.focus(id)).await.is_err() {
                        s.hud(HudKind::Error, &LocalizedText::new("launcher.error.focus"));
                    }
                }),
                Effect::CloseWindow(id) => self.window_op(move |p| p.windows.close(id)),
                Effect::MinimizeWindow(id) => self.window_op(move |p| p.windows.minimize(id)),
                Effect::Terminate { app_id, force } => self.ctx.tasks.spawn(async move {
                    let _ = s
                        .ctx
                        .blocking(move |p| {
                            for proc_ in
                                p.processes.list()?.into_iter().filter(|x| x.app_id.as_deref() == Some(&app_id))
                            {
                                p.processes.terminate(proc_.pid, force)?;
                            }
                            Ok::<(), x_pal::PalError>(())
                        })
                        .await;
                }),
                Effect::WriteClipboard { content, paste } => self.write_clipboard(content, paste, back),
            }
        }
    }

    fn window_op(self: &Arc<Self>, op: impl FnOnce(&x_pal::Platform) -> x_pal::PalResult<()> + Send + 'static) {
        let s = self.clone();
        self.ctx.tasks.spawn(async move {
            if s.ctx.blocking(op).await.is_err() {
                s.hud(HudKind::Error, &LocalizedText::new("launcher.error.window"));
            }
        });
    }

    pub(crate) fn mark_own(&self, count: u64) {
        self.watch.lock().self_count = Some(count);
    }

    /// 안내 없이 클립보드에만 쓴다.
    pub(crate) async fn write_clipboard_quiet(&self, content: ClipContent) {
        let r = self
            .ctx
            .blocking(move |p| {
                p.clipboard.write(&content)?;
                p.clipboard.change_count()
            })
            .await;
        if let Ok(c) = r {
            self.mark_own(c);
        }
    }

    /// 클립보드에 쓰고(히스토리에 남기지 않음) 필요하면 팔레트가 숨은 뒤 붙여넣는다 (FR-LAU-072).
    ///
    /// `back`이 다시 앞에 오지 않으면 엉뚱한 앱에 붙이지 않고 직접 붙여넣으라고 안내한다 (§11).
    pub(crate) fn write_clipboard(self: &Arc<Self>, content: ClipContent, paste: bool, back: Option<String>) {
        let s = self.clone();
        self.ctx.tasks.spawn(async move {
            let r = s
                .ctx
                .blocking(move |p| {
                    p.clipboard.write(&content)?;
                    p.clipboard.change_count()
                })
                .await;
            match r {
                Ok(count) => {
                    s.watch.lock().self_count = Some(count);
                    if paste && s.focus_returned(back).await {
                        s.paste_later();
                    } else if paste {
                        s.hud(HudKind::Warning, &LocalizedText::new("launcher.clipboard.paste_manually"));
                    } else {
                        s.hud(HudKind::Success, &LocalizedText::new("launcher.clipboard.copied"));
                    }
                }
                Err(_) => s.hud(HudKind::Error, &LocalizedText::new("launcher.error.clipboard")),
            }
        });
    }

    fn paste_later(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.ctx.env.scheduler.after(
            PASTE_DELAY,
            Some(self.ctx.account.clone()),
            Arc::new(move || {
                let Some(s) = weak.upgrade() else { return };
                let s2 = s.clone();
                s.ctx.tasks.spawn(async move {
                    if s2.ctx.blocking(|p| p.text.paste()).await.is_err() {
                        // 붙여넣기 실패: 내용은 클립보드에 둔다 (§11).
                        s2.hud(HudKind::Warning, &LocalizedText::new("launcher.clipboard.paste_manually"));
                    }
                });
            }),
        );
    }

    // ───────────────────────────── 클립보드 감시부 ─────────────────────────────

    pub(crate) async fn start_clipboard(self: &Arc<Self>) {
        if self.clip.read().is_some() {
            return;
        }
        // 감시 경로가 없는 환경(Wayland 동반 구성 요소 없음 등)에서는 올리지 않는다 (§11).
        if !self.ctx.env.platform.clipboard.capabilities().is_available() {
            return;
        }
        let path = self.ctx.env.data_dir.join("clipboard.db");
        let opened = self.ctx.blocking(move |p| open_with_secrets(&path, p.secrets.as_ref())).await;
        let store = match opened {
            Ok(s) => {
                self.watch.lock().locked = false;
                Arc::new(s)
            }
            Err(locked) => {
                // 키를 읽을 수 없으면 "잠김". 기존 저장소는 지우지 않는다 (§11).
                self.watch.lock().locked = locked;
                return;
            }
        };
        let (st2, s2) = (store.clone(), self.clone());
        let _ = tokio::task::spawn_blocking(move || s2.prune(&st2)).await;
        *self.clip.write() = Some(store);
        let count = self.ctx.blocking(|p| p.clipboard.change_count()).await.ok();
        let weak = Arc::downgrade(self);
        let poll = self.ctx.env.scheduler.every(
            POLL,
            Some(self.ctx.account.clone()),
            Arc::new(move || {
                if let Some(s) = weak.upgrade() {
                    let s2 = s.clone();
                    s.ctx.tasks.spawn(async move {
                        s2.poll_clipboard().await;
                    });
                }
            }),
        );
        let weak = Arc::downgrade(self);
        let prune = self.ctx.env.scheduler.every(
            Duration::from_secs(3600),
            Some(self.ctx.account.clone()),
            Arc::new(move || {
                if let Some(s) = weak.upgrade()
                    && let Some(store) = s.clip.read().clone()
                {
                    let s2 = s.clone();
                    s.ctx.tasks.spawn(async move {
                        let _ = tokio::task::spawn_blocking(move || s2.prune(&store)).await;
                    });
                }
            }),
        );
        let mut w = self.watch.lock();
        w.last_count = count;
        w.poll_timer = Some(poll);
        w.prune_timer = Some(prune);
    }

    pub(crate) fn stop_clipboard(&self) {
        let mut w = self.watch.lock();
        for t in [w.poll_timer.take(), w.prune_timer.take()].into_iter().flatten() {
            self.ctx.env.scheduler.cancel(t);
        }
        drop(w);
        *self.clip.write() = None;
    }

    fn paused(&self, now: i64) -> bool {
        let mut w = self.watch.lock();
        match w.paused_until {
            Some(t) if now < t => true,
            Some(_) => {
                w.paused_until = None;
                self.ctx.env.bus.set("launcher.clipboard.paused", json!(false));
                false
            }
            None => false,
        }
    }

    /// 변경 횟수만 보고, 바뀌었을 때만 읽는다 (§8.5). 형식 표식으로 거른 뒤 저장한다.
    pub(crate) async fn poll_clipboard(self: &Arc<Self>) -> Option<Inserted> {
        // X가 클립보드를 잠깐 바꾸는 중이면 보지 않는다. 끝나면 사용자의 변경만 남아 있다.
        if self.clip_busy.load(Ordering::SeqCst) || self.polling.swap(true, Ordering::SeqCst) {
            return None;
        }
        let s = self.clone();
        let r = self
            .ctx
            .blocking(move |p| {
                let store = s.clip.read().clone()?;
                let recent = s.take_recent_apps();
                let count = p.clipboard.change_count().ok()?;
                {
                    let mut w = s.watch.lock();
                    let prev = w.last_count.replace(count);
                    if prev == Some(count) || w.self_count == Some(count) {
                        return None;
                    }
                }
                let now = x_core::unix_now();
                if s.paused(now) {
                    return None;
                }
                // 내용을 읽기 전에 형식 표식과 앱만으로 정한다 (FR-LAU-074).
                let formats = p.clipboard.formats().ok()?;
                let cfg = s.cfg();
                let active = if formats.source_app.is_none() {
                    p.windows.focused().ok().flatten().map(|w| w.app_id)
                } else {
                    None
                };
                if skip_reason(&formats, active.as_deref(), &cfg.clipboard).is_some() {
                    return None;
                }
                // 복사한 뒤 앱을 바꿨을 수 있다. 직전 확인 이후 제외 앱이 앞에 있었으면 기록하지 않는다 (FR-LAU-075).
                if recent.iter().any(|a| cfg.clipboard.is_excluded(a)) {
                    return None;
                }
                let mut content = p.clipboard.read().ok()?;
                // 읽는 사이에 숨김 내용으로 바뀌었을 수 있다.
                if content.concealed || content.transient || content.from_self {
                    return None;
                }
                content.source_app = formats.source_app.or(active);
                store.insert(&content, now, &cfg.clipboard).ok()
            })
            .await;
        self.polling.store(false, Ordering::SeqCst);
        if r.is_some() {
            let st = self.palette.lock();
            if st.visible && matches!(st.mode, Mode::Sub(SubKind::Clipboard)) {
                self.spawn_clip_query(&st);
            }
        }
        r
    }

    // ───────────────────────────── 커맨드 ─────────────────────────────

    async fn handle(self: &Arc<Self>, inv: Invocation) -> CmdResult {
        let query = inv.str_arg("query").map(str::to_string);
        match inv.command.as_str() {
            "launcher.palette.toggle" => {
                self.toggle();
                Ok(Done::ok())
            }
            "launcher.palette.open" => {
                self.open_palette(query, Mode::Root);
                Ok(Done::ok())
            }
            "launcher.clipboard.show" => {
                self.open_palette(Some(query.unwrap_or_default()), Mode::Sub(SubKind::Clipboard));
                Ok(Done::ok())
            }
            "launcher.files.search" => {
                self.open_palette(Some(query.unwrap_or_default()), Mode::Sub(SubKind::Files));
                Ok(Done::ok())
            }
            "launcher.window.switch" => {
                self.open_palette(Some(query.unwrap_or_default()), Mode::Sub(SubKind::Windows));
                Ok(Done::ok())
            }
            "launcher.clipboard.paste-plain" => {
                let current = self.ctx.blocking(|p| p.clipboard.read()).await?;
                let Some(text) = current.text else {
                    return Err(CommandError::failed("launcher.clipboard.no_text"));
                };
                // 서식이 있는 원래 내용은 붙여넣은 뒤 되돌린다.
                if self.inject(Inject { text: text.clone(), ..Default::default() }).await.is_err() {
                    self.write_clipboard_quiet(text_clip(&text)).await;
                    self.hud(HudKind::Warning, &LocalizedText::new("launcher.clipboard.paste_manually"));
                }
                Ok(Done::ok())
            }
            "launcher.clipboard.pause" => {
                let now = self.now();
                let resumed = {
                    let mut w = self.watch.lock();
                    if w.paused_until.is_some_and(|t| now < t) {
                        w.paused_until = None;
                        true
                    } else {
                        w.paused_until = Some(match inv.i64_arg("duration") {
                            Some(secs) if secs > 0 => now + secs,
                            _ => i64::MAX,
                        });
                        false
                    }
                };
                self.ctx.env.bus.set("launcher.clipboard.paused", json!(!resumed));
                // 다음 복사를 기다리지 않고 끝나는 때에 알린다.
                if let (false, Some(secs)) = (resumed, inv.i64_arg("duration").filter(|s| *s > 0)) {
                    let weak = Arc::downgrade(self);
                    self.ctx.env.scheduler.after(
                        Duration::from_secs(secs as u64),
                        Some(self.ctx.account.clone()),
                        Arc::new(move || {
                            if let Some(s) = weak.upgrade() {
                                s.paused(s.now());
                            }
                        }),
                    );
                }
                let key = if resumed { "launcher.clipboard.resumed" } else { "launcher.clipboard.paused" };
                Ok(Done::ok().feedback(Feedback::info("icon.launcher.pause", LocalizedText::new(key))))
            }
            "launcher.clipboard.clear" => {
                let range = ClearRange::parse(inv.str_arg("range"));
                if self.watch.lock().locked && matches!(range, ClearRange::All) {
                    let path = self.ctx.env.data_dir.join("clipboard.db");
                    let now = self.now();
                    self.ctx
                        .blocking(move |p| start_over(&path, p.secrets.as_ref(), now))
                        .await
                        .map_err(|_| CommandError::failed("launcher.clipboard.locked"))?;
                    self.start_clipboard().await;
                    return Ok(Done::ok().feedback(Feedback::success(
                        "icon.launcher.trash",
                        LocalizedText::new("launcher.clipboard.started_over"),
                    )));
                }
                let Some(store) = self.clip.read().clone() else {
                    return Err(CommandError::failed("launcher.clipboard.disabled"));
                };
                let now = self.now();
                let start = today_start_unix();
                let n = tokio::task::spawn_blocking(move || store.clear(range, now, start))
                    .await
                    .map_err(|_| CommandError::failed("launcher.error.clipboard"))?
                    .map_err(|_| CommandError::failed("launcher.error.clipboard"))?;
                Ok(Done::ok().result(json!({ "removed": n })).feedback(Feedback::success(
                    "icon.launcher.trash",
                    LocalizedText::new("launcher.clipboard.cleared"),
                )))
            }
            "launcher.index.rebuild" => {
                let target = inv.str_arg("target").unwrap_or("all").to_string();
                if target == "apps" || target == "all" {
                    self.reload_apps().await;
                }
                if target == "all" {
                    *self.engine.write() = Engine::new();
                    self.refresh_commands();
                    let s = self.clone();
                    let _ = tokio::task::spawn_blocking(move || s.load_files()).await;
                    self.reload_apps().await;
                }
                Ok(Done::ok()
                    .feedback(Feedback::success("icon.launcher.refresh", LocalizedText::new("launcher.index.rebuilt"))))
            }
            "launcher.history.clear" => {
                let mut u = self.usage.lock();
                u.clear();
                self.ctx.env.state.set(MODULE, "frecency", u.to_json());
                Ok(Done::ok()
                    .feedback(Feedback::success("icon.launcher.trash", LocalizedText::new("launcher.history.cleared"))))
            }
            "launcher.system.lock" => self.system(SystemAction::Lock).await,
            "launcher.system.sleep" => self.system(SystemAction::Sleep).await,
            "launcher.system.mute" => self.system(SystemAction::Mute).await,
            "launcher.system.restart" => self.system(SystemAction::Restart).await,
            "launcher.system.shutdown" => self.system(SystemAction::Shutdown).await,
            "launcher.system.logout" => self.system(SystemAction::Logout).await,
            "launcher.system.empty-trash" => self.system(SystemAction::EmptyTrash).await,
            "launcher.snippets.show" => {
                self.open_palette(Some(query.unwrap_or_default()), Mode::Sub(SubKind::Snippets));
                Ok(Done::ok())
            }
            "launcher.snippets.create" => self.create_snippet(&inv).await,
            "launcher.snippets.pause" => Ok(self.toggle_snippets_pause(inv.i64_arg("duration"))),
            "launcher.selection.actions" => {
                self.selection_actions().await;
                Ok(Done::ok())
            }
            "launcher.quicklink.open" => {
                let name = inv.str_arg("name").unwrap_or_default().to_string();
                let user = inv.origin.is_user_surface();
                if query.is_none() && self.link_needs_query(&name) {
                    if !user {
                        return Err(CommandError::invalid("query", "launcher.quicklinks.error.query"));
                    }
                    self.open_palette(Some(String::new()), Mode::Root);
                    let mut st = self.palette.lock();
                    self.ask_link_query(&mut st, &name);
                    self.push_vm(&st);
                    return Ok(Done::ok());
                }
                match self.open_link(&name, &query.unwrap_or_default(), user).await {
                    Ok(()) => Ok(Done::ok()),
                    Err(reason) => Err(CommandError::Failed { reason }),
                }
            }
            "launcher.quicklink.create" => self.create_link(&inv).await,
            "launcher.calculator.update-rates" => self.update_rates().await,
            "launcher.history.hidden" => {
                self.open_palette(Some(String::new()), Mode::Sub(SubKind::Hidden));
                Ok(Done::ok())
            }
            other => Err(CommandError::UnknownCommand(other.to_string())),
        }
    }

    /// 시스템 동작 (FR-LAU-044). 위험도 확인은 디스패처가 한다.
    async fn system(&self, action: SystemAction) -> CmdResult {
        self.ctx
            .blocking(move |p| {
                p.system_actions.capabilities(action).require()?;
                p.system_actions.perform(action)
            })
            .await?;
        let done = Done::ok();
        Ok(match action {
            SystemAction::Mute => {
                done.feedback(Feedback::success("icon.launcher.mute", LocalizedText::new("launcher.system.muted")))
            }
            SystemAction::EmptyTrash => done.feedback(Feedback::success(
                "icon.launcher.trash",
                LocalizedText::new("launcher.system.trash_emptied"),
            )),
            _ => done,
        })
    }
}

pub(crate) fn text_clip(s: &str) -> ClipContent {
    ClipContent { text: Some(s.to_string()), ..Default::default() }
}

/// 지역 시각 (분까지).
fn local_time(unix: i64) -> String {
    chrono::DateTime::from_timestamp(unix, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

fn arg_display(v: &ArgValue) -> String {
    match v {
        ArgValue::Bool(b) => b.to_string(),
        ArgValue::Int(i) => i.to_string(),
        ArgValue::Float(f) => f.to_string(),
        ArgValue::Str(s) => s.clone(),
        ArgValue::List(l) => l.iter().map(arg_display).collect::<Vec<_>>().join(", "),
    }
}

/// 설정의 제외 폴더와 숨김 파일 규칙 (FR-LAU-042).
fn file_allowed(path: &str, excludes: &[String], hidden: bool) -> bool {
    if !hidden && path.split('/').any(|c| c.starts_with('.') && c.len() > 1) {
        return false;
    }
    !excludes.iter().any(|ex| {
        if let Some(name) = ex.strip_prefix("**/") {
            path.split('/').any(|c| c == name)
        } else {
            let p = expand_home(ex);
            path == p || path.starts_with(&format!("{p}/"))
        }
    })
}

#[async_trait]
impl ModuleInstance for LauncherInstance {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        self.shared.handle(inv).await
    }

    async fn on_config_changed(&self, config: &toml::Value) -> Result<(), ModuleError> {
        let cfg = LauncherConfig::from_value(config);
        let want_clip = cfg.enabled && cfg.clipboard.enabled && cfg.sources.clipboard().enabled;
        *self.shared.cfg.write() = cfg;
        let has_clip = self.shared.clip.read().is_some();
        if want_clip && !has_clip {
            self.shared.start_clipboard().await;
        } else if !want_clip && has_clip {
            self.shared.stop_clipboard();
        }
        self.shared.update_listener();
        self.shared.sync_rates().await;
        // 별칭 설정이 앱 색인에 들어간다.
        self.shared.reload_apps().await;
        Ok(())
    }

    async fn on_intent(&self, surface: &str, intent: serde_json::Value) {
        if surface != "palette" {
            return;
        }
        match serde_json::from_value::<PaletteIntent>(intent) {
            Ok(i) => self.shared.on_palette_intent(i),
            Err(e) => tracing::debug!(target: "launcher", "알 수 없는 팔레트 의도: {e}"),
        }
    }

    async fn stop(&self) {
        self.shared.stop_clipboard();
        // 키 사본 구독을 남기지 않는다.
        if self.shared.listening.swap(false, Ordering::SeqCst) {
            let _ = self.shared.ctx.env.input.set_key_listener(None, Vec::new());
        }
        *self.shared.file_watch.lock() = None;
        if let Some(t) = self.shared.rates_timer.lock().take() {
            self.shared.ctx.env.scheduler.cancel(t);
        }
        let mut st = self.shared.palette.lock();
        self.shared.hide(&mut st);
    }

    fn status(&self) -> serde_json::Value {
        let s = &self.shared;
        let visible = s.palette.lock().visible;
        let (apps, commands) = {
            let e = s.engine.read();
            (e.apps.len(), e.commands.len())
        };
        let items = s.clip.read().as_ref().map(|c| c.count());
        let (paused, locked) = {
            let w = s.watch.lock();
            (w.paused_until.is_some_and(|t| s.now() < t), w.locked)
        };
        // Free로 바뀐 뒤 유예가 끝나면 지워질 항목 수 (§11).
        let scheduled = match s.retention() {
            Retention::Grace { .. } => s.clip.read().as_ref().map_or(0, |c| c.count_older_than(s.now() - 90 * 86_400)),
            _ => 0,
        };
        json!({
            "palette_visible": visible,
            "apps_indexed": apps,
            "commands_indexed": commands,
            "clipboard_items": items,
            "clipboard_paused": paused,
            "clipboard_locked": locked,
            "clipboard_scheduled_deletion": scheduled,
            "snippets": s.snippets.read().items.len(),
            "snippets_paused": s.snippets_paused(),
            "snippets_listening": s.listening.load(Ordering::SeqCst) && !s.listen_blocked.load(Ordering::SeqCst),
        })
    }
}
