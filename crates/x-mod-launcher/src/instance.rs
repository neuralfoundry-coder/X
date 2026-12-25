//! 동작 중인 런처: 팔레트 컨트롤러, 색인 관리, 클립보드 감시부, 커맨드 처리.
//!
//! 잠금 순서: `palette` → `engine` → `usage`. 비동기 작업은 잠금을 쥔 채 기다리지 않는다.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use serde_json::json;
use x_core::args::{first_missing, parse_value};
use x_core::scheduler::TimerId;
use x_core::{
    ArgKind, ArgValue, ArgValues, CmdResult, CommandError, Done, Feedback, Invocation, ModuleContext, ModuleError,
    ModuleInstance, Origin,
};
use x_i18n::LocalizedText;
use x_pal::{Capability, ClipContent, SystemAction, WindowId};
use x_viewmodel::{
    HintVm, HudKind, HudVm, PaletteIntent, PaletteMode, PaletteVm, PreviewVm, RowVm, SectionVm, ShellRequest,
};

use crate::calc::{CalcOutcome, evaluate};
use crate::clipboard::{ClearRange, ClipKind, ClipStore, Inserted, load_or_create_key, skip_reason};
use crate::config::LauncherConfig;
use crate::index::{Engine, Hit, RowData, SearchOpts, Section, Source, Target, group_hits, sort_hits};
use crate::palette::{
    Action, ActionsState, ArgsState, Mode, PAGE, PaletteState, SubKind, action_shortcut, actions_for,
    builtin_quicklink, quicklink_url,
};
use crate::usage::Usage;

const MODULE: &str = crate::MODULE_ID;
const POLL: Duration = Duration::from_millis(500);
const PASTE_DELAY: Duration = Duration::from_millis(80);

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
    Terminate { app_id: String, force: bool },
    WriteClipboard { content: ClipContent, paste: bool },
    OpenUrl(String),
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

fn not_in_this_version() -> CommandError {
    CommandError::Unavailable {
        reason: LocalizedText::new("launcher.not_in_this_version"),
        capability: Capability::unsupported("launcher.not_in_this_version"),
    }
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

fn expand(p: &str) -> String {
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
            today: RwLock::new(None),
            ctx,
        });
        let bus = &shared.ctx.env.bus;
        bus.set("launcher.palette.visible", json!(false));
        bus.set("launcher.clipboard.paused", json!(false));
        bus.set("launcher.snippets.paused", json!(false));
        // 색인 준비는 낮은 우선순위로 (§8.1).
        let s = shared.clone();
        shared.ctx.tasks.spawn(async move {
            s.refresh_commands();
            s.reload_apps().await;
        });
        shared.watch_apps();
        if cfg.enabled && cfg.clipboard.enabled && cfg.sources.clipboard().enabled {
            shared.start_clipboard().await;
        }
        Arc::new(LauncherInstance { shared })
    }
}

impl Shared {
    fn cfg(&self) -> LauncherConfig {
        self.cfg.read().clone()
    }

    fn now(&self) -> i64 {
        x_core::unix_now()
    }

    fn today(&self) -> chrono::NaiveDate {
        self.today.read().unwrap_or_else(|| chrono::Local::now().date_naive())
    }

    fn render(&self, t: &LocalizedText) -> String {
        self.ctx.env.localizer.render(t)
    }

    fn text(&self, key: &str) -> String {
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

    fn opts(&self, cfg: &LauncherConfig, mode: &Mode) -> SearchOpts {
        let root = matches!(mode, Mode::Root);
        let apps = cfg.sources.apps();
        let wins = cfg.sources.windows();
        let sub_windows = matches!(mode, Mode::Sub(SubKind::Windows));
        SearchOpts {
            layout_correction: cfg.search.layout_correction,
            choseong: cfg.search.choseong,
            half_life: cfg.search.half_life(),
            now: self.now(),
            commands: root,
            apps: root && apps.enabled && apps.in_root,
            apps_max: apps.max_in_root,
            windows: (root && wins.enabled && wins.in_root) || sub_windows,
            windows_max: if sub_windows { usize::MAX } else { wins.max_in_root },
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
                self.engine.write().set_apps(&list, lang);
                self.apps_ready.store(true, Ordering::SeqCst);
                self.after_async_result();
            }
            Err(e) => tracing::warn!(target: "launcher", "앱 목록을 읽지 못했다: {e}"),
        }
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

    /// 비동기 결과가 도착했을 때 팔레트를 다시 계산한다 (FR-LAU-022 규칙으로 합침).
    fn after_async_result(&self) {
        let mut st = self.palette.lock();
        if !st.visible || st.actions.is_some() || matches!(st.mode, Mode::Args(_)) {
            return;
        }
        let (fresh, msg) = self.compute(&st);
        st.merge_late(fresh);
        st.message = msg;
        self.push_vm(&st);
    }

    fn spawn_file_query(self: &Arc<Self>, st: &PaletteState) {
        let cfg = self.cfg();
        let rule = cfg.sources.files();
        let q = st.query.trim().to_string();
        let (enabled, limit) = match st.mode {
            Mode::Root => (rule.enabled && rule.in_root && q.chars().count() >= 3, rule.max_in_root),
            Mode::Sub(SubKind::Files) => (rule.enabled && !q.is_empty(), 50),
            _ => (false, 0),
        };
        if !enabled || limit == 0 {
            return;
        }
        let generation = st.generation;
        let roots: Vec<String> = cfg.files.include.iter().map(|p| expand(p)).collect();
        let excludes: Vec<String> = cfg.files.exclude.clone();
        let hidden = cfg.files.hidden;
        let layout = cfg.search.layout_correction;
        let s = self.clone();
        self.ctx.tasks.spawn(async move {
            // OS 색인에는 원문과 한/영 변환 형태만 보낸다 (§8.3).
            // 자음만 있는 질의(초성 검색)는 파일 색인에 보내지 않는다: 원문은 맞을 리 없고
            // 영문 변환("ㅋㅋㅇ" → "zzd")은 엉뚱한 파일을 끌어온다.
            let consonants_only = q.chars().filter(|c| !c.is_whitespace()).all(x_hangul::is_consonant);
            if consonants_only {
                return;
            }
            let mut queries = vec![q.clone()];
            if layout {
                if let Some(en) = x_hangul::hangul_to_qwerty(&q) {
                    queries.push(en);
                } else if let Some(j) = x_hangul::qwerty_to_jamo(&q) {
                    queries.push(x_hangul::compose(&j));
                }
            }
            let found = s
                .ctx
                .blocking(move |p| {
                    let mut all: Vec<x_pal::FileHit> = Vec::new();
                    for qq in &queries {
                        if let Ok(hits) = p.files.query(qq, &roots, limit * 2) {
                            for h in hits {
                                if !all.iter().any(|a| a.path == h.path) {
                                    all.push(h);
                                }
                            }
                        }
                    }
                    all
                })
                .await;
            let found: Vec<_> = found.into_iter().filter(|f| file_allowed(&f.path, &excludes, hidden)).collect();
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
        });
    }

    // ───────────────────────────── 검색 → 결과 ─────────────────────────────

    /// 현재 상태로 결과 목록을 만든다.
    pub(crate) fn compute(&self, st: &PaletteState) -> (Vec<Hit>, Option<LocalizedText>) {
        let cfg = self.cfg();
        let q = st.query.trim();
        match &st.mode {
            Mode::Args(a) => self.arg_rows(a, q),
            Mode::Sub(SubKind::Clipboard) => self.clipboard_rows(q),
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
                    Some(LocalizedText::new("launcher.files.searching"))
                } else {
                    None
                };
                (hits, msg)
            }
            Mode::Root => self.root_rows(st, &cfg),
        }
    }

    fn current_file_hits(&self, st: &PaletteState) -> Vec<Hit> {
        match &st.file_hits {
            Some((g, h)) if *g == st.generation => h.clone(),
            _ => Vec::new(),
        }
    }

    fn root_rows(&self, st: &PaletteState, cfg: &LauncherConfig) -> (Vec<Hit>, Option<LocalizedText>) {
        let q = st.query.trim();
        let opts = self.opts(cfg, &st.mode);
        let engine = self.engine.read();
        let usage = self.usage.lock();
        if q.is_empty() {
            let recent = engine.recent(&usage, &opts, 8);
            let msg = recent.is_empty().then(|| LocalizedText::new("launcher.palette.empty_hint"));
            return (recent, msg);
        }
        let mut hits = engine.search(q, &usage, &opts);
        if let Some(h) = engine.inline_args(q, &usage, &opts) {
            hits.retain(|x| x.data.id != h.data.id);
            hits.push(h);
        }
        drop(usage);
        hits.extend(self.current_file_hits(st));
        let clip_rule = cfg.sources.clipboard();
        if clip_rule.enabled && clip_rule.in_root {
            let (mut c, _) = self.clipboard_rows(q);
            c.truncate(clip_rule.max_in_root);
            hits.extend(c);
        }
        sort_hits(&mut hits);
        let mut calc_row = None;
        if let Some(out) = evaluate(q, self.today(), cfg.calculator.decimal_places, crate::calc::Currency::Off) {
            calc_row = Some(self.calc_hit(out));
        }
        if hits.is_empty() && calc_row.is_none() {
            return (self.fallback_rows(q, cfg, &engine), None);
        }
        let mut out = Vec::with_capacity(hits.len() + 1);
        out.extend(calc_row);
        out.extend(hits);
        (group_hits(out), None)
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
            CalcOutcome::Currency { .. } | CalcOutcome::CurrencyUnavailable | CalcOutcome::CurrencyDisabled => {
                let data = Arc::new(RowData {
                    id: "calc".into(),
                    source: Source::Calc,
                    title: loc.text("launcher.calc.currency_off"),
                    subtitle: loc.text("launcher.calc.currency_off_hint"),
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
                    let (site, _) = builtin_quicklink(name)?;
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

    fn clipboard_rows(&self, q: &str) -> (Vec<Hit>, Option<LocalizedText>) {
        let Some(store) = self.clip.read().clone() else {
            let key =
                if self.watch.lock().locked { "launcher.clipboard.locked" } else { "launcher.clipboard.disabled" };
            return (Vec::new(), Some(LocalizedText::new(key)));
        };
        let loc = &self.ctx.env.localizer;
        let hits: Vec<Hit> = store
            .search(q)
            .into_iter()
            .map(|m| {
                let title = if m.oversize {
                    loc.text("launcher.clipboard.oversize")
                } else {
                    match m.kind {
                        ClipKind::Image => loc.text("launcher.clipboard.image"),
                        _ => m.preview.lines().next().unwrap_or("").chars().take(80).collect(),
                    }
                };
                let icon = match m.kind {
                    ClipKind::Text => "icon.launcher.clip-text",
                    ClipKind::Image => "icon.launcher.clip-image",
                    ClipKind::Files => "icon.launcher.file",
                    ClipKind::Color => "icon.launcher.color",
                };
                let data = Arc::new(RowData {
                    id: format!("clip:{}", m.id),
                    source: Source::Clipboard,
                    title,
                    subtitle: m.source_app.clone().unwrap_or_default(),
                    icon: icon.into(),
                    shortcut: String::new(),
                    target: Target::Clip { id: m.id },
                });
                let section = if m.pinned { Section::Pinned } else { Section::Clipboard };
                Hit::plain(data, Source::Clipboard.weight() * 0.7, section)
            })
            .collect();
        let msg = hits.is_empty().then(|| LocalizedText::new("launcher.clipboard.empty"));
        (hits, msg)
    }

    fn arg_rows(&self, a: &ArgsState, q: &str) -> (Vec<Hit>, Option<LocalizedText>) {
        let Some(missing) = first_missing(&a.spec.args, &a.collected) else { return (Vec::new(), None) };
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
                        Vec::new(),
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
            source: self.text(h.data.source.label_key()),
            shortcut: h.data.shortcut.clone(),
            badge: String::new(),
            disabled_reason: disabled,
            highlight: h.ranges.clone(),
        }
    }

    fn actions_of(&self, h: &Hit) -> Vec<Action> {
        let cfg = self.cfg.read();
        let pinned = match &h.data.target {
            Target::Clip { id } => self.clip.read().as_ref().and_then(|s| s.meta(*id)).is_some_and(|m| m.pinned),
            _ => false,
        };
        actions_for(h, cfg.clipboard.paste_by_default(), pinned)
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
                        &crate::matcher::Matcher::prepare(&matcher, &self.text(a.label_key())),
                    )
                    .is_some()
            })
            .collect()
    }

    pub(crate) fn build_vm(&self, st: &PaletteState) -> PaletteVm {
        if !st.visible {
            return PaletteVm::hidden(st.generation);
        }
        let cfg = self.cfg.read().clone();
        let os = self.ctx.env.platform.os;
        let (mode, placeholder) = match &st.mode {
            Mode::Root => (PaletteMode::Root, self.text("launcher.palette.placeholder")),
            Mode::Args(a) => {
                let label =
                    first_missing(&a.spec.args, &a.collected).map(|m| self.render(&m.label)).unwrap_or_default();
                (PaletteMode::Args { chip: a.title.clone(), arg_label: label.clone() }, label)
            }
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
        if let Some(a) = actions.first() {
            footer.push(HintVm { keys: "↵".into(), label: self.text(a.label_key()) });
        }
        if let Some(a) = actions.get(1) {
            footer.push(HintVm { keys: action_shortcut(os, 1, *a), label: self.text(a.label_key()) });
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
        let preview = if cfg.palette.show_preview { sel.and_then(|h| self.preview(h)) } else { None };
        let actions_vm = match (&st.actions, sel) {
            (Some(a), Some(h)) => Some(
                self.filtered_actions(h, &a.filter)
                    .into_iter()
                    .map(|(idx, act)| RowVm {
                        id: format!("act:{}", act.id()),
                        icon: String::new(),
                        title: self.text(act.label_key()),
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
            message: st.message.as_ref().map(|m| self.render(m)),
            actions: actions_vm,
            keep_on_blur: !cfg.palette.close_on_blur,
            on_pointer_display: cfg.palette.display == "pointer",
        }
    }

    /// 미리보기 (FR-LAU-009). 클립보드 본문은 이때만 복호화한다.
    fn preview(&self, h: &Hit) -> Option<PreviewVm> {
        match &h.data.target {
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
                let when = chrono::DateTime::from_timestamp(meta.last_used, 0)
                    .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
                    .unwrap_or_default();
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
                Some(PreviewVm { title: String::new(), body, image_png, meta: m })
            }
            Target::Calc { expr, .. } => {
                Some(PreviewVm { title: h.data.title.clone(), body: expr.clone(), image_png: None, meta: Vec::new() })
            }
            _ => None,
        }
    }

    pub(crate) fn push_vm(&self, st: &PaletteState) {
        self.ctx.env.shell.palette(self.build_vm(st));
    }

    fn recompute(&self, st: &mut PaletteState) {
        let (hits, msg) = self.compute(st);
        st.hits = hits;
        st.message = msg;
        st.clamp_window();
    }

    // ───────────────────────────── 팔레트 조작 ─────────────────────────────

    pub(crate) fn open_palette(self: &Arc<Self>, query: Option<String>, mode: Mode) {
        self.refresh_commands();
        let restore_within = self.cfg.read().palette.restore_within();
        let mut st = self.palette.lock();
        let restore = query.is_none()
            && matches!(mode, Mode::Root)
            && st.closed_at.is_some_and(|t| t.elapsed() < restore_within)
            && !matches!(st.mode, Mode::Args(_));
        if !restore {
            st.query = query.unwrap_or_default();
            st.mode = mode;
            st.selected = 0;
            st.window_start = 0;
            st.file_hits = None;
        }
        st.visible = true;
        st.actions = None;
        st.generation = x_viewmodel::next_palette_epoch();
        st.user_moved = false;
        st.query_at = Instant::now();
        self.recompute(&mut st);
        self.push_vm(&st);
        self.spawn_file_query(&st);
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
        st.visible = false;
        st.actions = None;
        st.closed_at = Some(Instant::now());
        self.push_vm(st);
        self.ctx.env.bus.set("launcher.palette.visible", json!(false));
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
                        st.generation += 1;
                        st.user_moved = false;
                        st.query_at = Instant::now();
                        st.selected = 0;
                        st.window_start = 0;
                        self.recompute(&mut st);
                        self.spawn_file_query(&st);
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
                    }
                }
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
                PaletteIntent::ToggleActions => {
                    if st.actions.is_some() {
                        st.actions = None;
                    } else if st.selected_hit().is_some() {
                        st.actions = Some(ActionsState::default());
                    }
                }
                PaletteIntent::Back => {
                    // 한 번에 한 단계만 (FR-LAU-004).
                    if st.actions.is_some() {
                        st.actions = None;
                    } else if !st.query.is_empty() {
                        st.query.clear();
                        st.generation += 1;
                        st.selected = 0;
                        st.window_start = 0;
                        self.recompute(&mut st);
                    } else if !matches!(st.mode, Mode::Root) {
                        st.mode = Mode::Root;
                        st.generation += 1;
                        st.selected = 0;
                        self.recompute(&mut st);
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
                    st.mode = Mode::Args(ArgsState {
                        spec: spec.clone(),
                        title: hit.data.title.clone(),
                        icon: hit.data.icon.clone(),
                        row_id: id,
                        collected: args,
                        learn_query: learn,
                    });
                    st.query.clear();
                    st.generation += 1;
                    st.selected = 0;
                    st.window_start = 0;
                    self.recompute(st);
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
                self.hide(st);
                self.record_usage(&learn, &id);
                vec![Effect::Launch(app.clone())]
            }
            (Target::App { path, .. }, Action::Reveal) | (Target::File { path, .. }, Action::Reveal) => {
                self.hide(st);
                vec![Effect::Reveal(path.clone())]
            }
            (Target::App { id: app, .. }, Action::Quit | Action::ForceQuit) => {
                self.hide(st);
                vec![Effect::Terminate { app_id: app.clone(), force: action == Action::ForceQuit }]
            }
            (Target::File { path, .. }, Action::Open) => {
                self.hide(st);
                self.record_usage(&learn, &id);
                vec![Effect::OpenFile(path.clone())]
            }
            (Target::File { path, .. }, Action::CopyPath) => {
                self.hide(st);
                vec![Effect::WriteClipboard { content: text_clip(path), paste: false }]
            }
            (Target::Window { id: wid }, Action::Focus) => {
                self.hide(st);
                vec![Effect::Focus(*wid)]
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
                        ..Default::default()
                    }
                };
                vec![Effect::WriteClipboard { content, paste: action != Action::Copy }]
            }
            (Target::Clip { id: cid }, Action::Pin | Action::Unpin) => {
                if let Some(store) = self.clip.read().clone() {
                    let _ = store.set_pinned(*cid, action == Action::Pin);
                }
                self.recompute(st);
                Vec::new()
            }
            (Target::Clip { id: cid }, Action::Delete) => {
                if let Some(store) = self.clip.read().clone() {
                    let _ = store.delete(*cid);
                }
                self.recompute(st);
                Vec::new()
            }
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
                let Some(url) = quicklink_url(name, query) else { return Vec::new() };
                self.hide(st);
                if action == Action::OpenUrl {
                    // 네트워크로 나가는 시점은 Enter로 링크를 열 때뿐이다 (FR-LAU-109).
                    vec![Effect::OpenUrl(url)]
                } else {
                    vec![Effect::WriteClipboard { content: text_clip(&url), paste: false }]
                }
            }
            (Target::Fallback { target, query }, Action::Run) => {
                if target == "launcher.files.search" {
                    st.mode = Mode::Sub(SubKind::Files);
                    st.query = query.clone();
                    st.generation += 1;
                    st.selected = 0;
                    st.window_start = 0;
                    st.query_at = Instant::now();
                    self.recompute(st);
                    self.spawn_file_query(st);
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
            (Target::ArgValue { value }, Action::Choose) => {
                let Mode::Args(mut a) = st.mode.clone() else { return Vec::new() };
                let Some(missing) = first_missing(&a.spec.args, &a.collected).map(|m| m.name.clone()) else {
                    return Vec::new();
                };
                a.collected.insert(missing, value.clone());
                if first_missing(&a.spec.args, &a.collected).is_some() {
                    st.mode = Mode::Args(a);
                    st.query.clear();
                    st.generation += 1;
                    st.selected = 0;
                    self.recompute(st);
                    return Vec::new();
                }
                let spec_id = a.spec.id.0.clone();
                self.invoke_command(st, &a.row_id, &a.learn_query, &spec_id, a.collected)
            }
            _ => Vec::new(),
        }
    }

    fn exec(self: &Arc<Self>, effects: Vec<Effect>) {
        for e in effects {
            let s = self.clone();
            match e {
                Effect::Hud(kind, text) => self.hud(kind, &text),
                Effect::OpenUrl(url) => self.ctx.env.shell.request(ShellRequest::OpenUrl { url }),
                Effect::Invoke(inv) => self.ctx.tasks.spawn(async move {
                    // 실패 안내는 디스패처가 띄운다. 여기서 또 띄우면 확인·권한 버튼이 있는 HUD를 덮는다.
                    let _ = s.ctx.env.invoker.invoke(inv).await;
                }),
                Effect::Launch(app) => self.ctx.tasks.spawn(async move {
                    if s.ctx.blocking(move |p| p.apps.launch(&app)).await.is_err() {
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
                Effect::WriteClipboard { content, paste } => self.write_clipboard(content, paste),
            }
        }
    }

    /// 클립보드에 쓰고(히스토리에 남기지 않음) 필요하면 팔레트가 숨은 뒤 붙여넣는다 (FR-LAU-072).
    fn write_clipboard(self: &Arc<Self>, content: ClipContent, paste: bool) {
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
                    if paste {
                        s.paste_later();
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
        let opened = self
            .ctx
            .blocking(move |p| {
                let key = load_or_create_key(p.secrets.as_ref()).map_err(|_| true)?;
                ClipStore::open(&path, key).map_err(|e| {
                    tracing::warn!(target: "launcher", "클립보드 저장소를 열지 못했다: {e}");
                    false
                })
            })
            .await;
        let store = match opened {
            Ok(s) => Arc::new(s),
            Err(locked) => {
                // 키를 읽을 수 없으면 "잠김". 기존 저장소는 지우지 않는다 (§11).
                self.watch.lock().locked = locked;
                return;
            }
        };
        let retention = self.cfg.read().clipboard.retention_days();
        let st2 = store.clone();
        let now = self.now();
        let _ = tokio::task::spawn_blocking(move || st2.prune(now, retention)).await;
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
                    let days = s.cfg.read().clipboard.retention_days();
                    let now = s.now();
                    s.ctx.tasks.spawn(async move {
                        let _ = tokio::task::spawn_blocking(move || store.prune(now, days)).await;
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
        if self.polling.swap(true, Ordering::SeqCst) {
            return None;
        }
        let s = self.clone();
        let r = self
            .ctx
            .blocking(move |p| {
                let store = s.clip.read().clone()?;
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
                let content = p.clipboard.read().ok()?;
                let cfg = s.cfg();
                let active = if content.source_app.is_none() {
                    p.windows.focused().ok().flatten().map(|w| w.app_id)
                } else {
                    None
                };
                if skip_reason(&content, active.as_deref(), &cfg.clipboard).is_some() {
                    return None;
                }
                let mut content = content;
                if content.source_app.is_none() {
                    content.source_app = active;
                }
                store.insert(&content, now, &cfg.clipboard).ok()
            })
            .await;
        self.polling.store(false, Ordering::SeqCst);
        if r.is_some() {
            let st = self.palette.lock();
            if st.visible && matches!(st.mode, Mode::Sub(SubKind::Clipboard)) {
                drop(st);
                self.after_async_result();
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
                self.write_clipboard(ClipContent { text: Some(text), ..Default::default() }, true);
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
                let key = if resumed { "launcher.clipboard.resumed" } else { "launcher.clipboard.paused" };
                Ok(Done::ok().feedback(Feedback::info("icon.launcher.pause", LocalizedText::new(key))))
            }
            "launcher.clipboard.clear" => {
                let Some(store) = self.clip.read().clone() else {
                    return Err(CommandError::failed("launcher.clipboard.disabled"));
                };
                let range = ClearRange::parse(inv.str_arg("range"));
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
            "launcher.snippets.show"
            | "launcher.snippets.create"
            | "launcher.snippets.pause"
            | "launcher.selection.actions"
            | "launcher.quicklink.open"
            | "launcher.quicklink.create"
            | "launcher.calculator.update-rates" => Err(not_in_this_version()),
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

fn text_clip(s: &str) -> ClipContent {
    ClipContent { text: Some(s.to_string()), ..Default::default() }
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
            let p = expand(ex);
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
            (w.paused_until.is_some(), w.locked)
        };
        json!({
            "palette_visible": visible,
            "apps_indexed": apps,
            "commands_indexed": commands,
            "clipboard_items": items,
            "clipboard_paused": paused,
            "clipboard_locked": locked,
        })
    }
}
