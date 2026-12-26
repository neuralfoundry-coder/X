//! x-agent 조립 (07 §2–3). 셸(Swift·C#·GTK)이 이 크레이트의 [`Agent`] 하나를 띄운다.
//!
//! 시작 순서:
//! 1. 디렉터리, 시작 표식(연속 크래시 → 안전 모드)
//! 2. 설정, 저장소(state.db), 사전
//! 3. 입력 허브 서비스, 모듈 관리자, 디스패처
//! 4. 크래시 재시작이면 복구 장부로 원상 복구 (모듈 로드 전)
//! 5. 단축키 표 → 훅, 즉시 로드 모듈, 설정 감시, 제어 API, 감시 스레드
#![forbid(unsafe_code)]

mod app_control;
mod archive;
mod cloud;
mod compat;
mod conflicts;
mod context;
mod context_ui;
mod control;
mod core_cmds;
mod core_views;
mod data;
pub mod extensions;
mod hud;
mod import;
mod input_page;
mod keymap_page;
pub mod launch;
pub mod manifests;
mod menubar_host;
mod palette;
mod perms;
mod rows;
mod scripts;
mod settings_ui;
mod setup;
pub mod shell_calc;
mod status;
pub mod terms;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use parking_lot::{Mutex, RwLock};
use x_command::{Dispatcher, Keymap, LateInvoker, Registry};
use x_config::{ConfigStore, Dirs};
use x_core::accounting::Accounting;
use x_core::bus::{CoreEvent, SignalBus};
use x_core::manager::{InputService, ModuleManager};
use x_core::module::SIGNAL_ABSENT;
use x_core::scheduler::Scheduler;
use x_core::*;
use x_i18n::{Catalog, Lang, LocalizedText};
use x_pal::input::HookMsg;
use x_pal::{Permissions, Platform};
use x_store::StateDb;
use x_viewmodel::ShellSink;

pub use context::manifest as context_manifest;
pub use x_viewmodel;

/// 셸이 넘기는 시작 옵션.
pub struct AgentOptions {
    pub platform: Platform,
    pub permissions: Option<Arc<dyn Permissions>>,
    pub shell: Arc<dyn ShellSink>,
    /// OS 선호 언어 (`ko-KR` 등).
    pub system_lang: String,
    /// 테스트용 디렉터리. 없으면 OS 기본.
    pub dirs: Option<Dirs>,
    /// 제어 API 서버를 띄울지 (테스트에서 끔).
    pub control_api: bool,
    /// 감시 스레드 (테스트에서 끔).
    pub watchdog: bool,
    /// 로그 수준 바꾸기 (`settings.diagnostics.log_level`). 로그 구독자는 셸 경계가 가진다.
    pub log_level: Option<LogLevelFn>,
    /// 라이선스로 기능을 나눈다. 제품은 모든 기능이 열려 있어 `false`다 (ADR-014).
    pub paid_tiers: bool,
    /// 이용약관에 동의해야 시작한다. 제품은 `true`다.
    pub require_terms: bool,
}

pub type LogLevelFn = Arc<dyn Fn(&str) + Send + Sync>;

pub struct Agent {
    pub(crate) runtime: Option<tokio::runtime::Runtime>,
    log_level: Option<LogLevelFn>,
    pub(crate) handle: tokio::runtime::Handle,
    pub(crate) dirs: Dirs,
    pub(crate) config: Arc<ConfigStore>,
    pub(crate) db: Arc<StateDb>,
    pub(crate) manager: Arc<ModuleManager>,
    pub(crate) dispatcher: Arc<Dispatcher>,
    pub(crate) keymap: RwLock<Keymap>,
    pub(crate) hotkey_slots: RwLock<Vec<CommandId>>,
    /// 순차 단축키의 앞 번호별 (다음 키, 커맨드).
    sequence_hints: RwLock<Vec<Vec<(x_pal::input::Key, CommandId)>>>,
    pub(crate) shell: Arc<dyn ShellSink>,
    pub(crate) localizer: Arc<Localizer>,
    pub(crate) input: Arc<InputService>,
    pub(crate) permissions: Option<Arc<dyn Permissions>>,
    pub(crate) palette: palette::MinimalPalette,
    pub(crate) status: status::StatusComposer,
    pub(crate) settings: settings_ui::SettingsUi,
    pub(crate) context: context::ContextHub,
    pub(crate) safe_mode: AtomicBool,
    pub(crate) launch: Mutex<launch::LaunchInfo>,
    pub(crate) system_lang: String,
    pub(crate) watchers: Mutex<Vec<Box<dyn std::any::Any + Send>>>,
    pub(crate) hud: Arc<hud::HudRouter>,
    pub(crate) views: core_views::CoreViews,
    pub(crate) scripts: scripts::Scripts,
    pub(crate) extensions: extensions::Extensions,
    pub(crate) perms: perms::PermWatch,
    pub(crate) importer: import::Importer,
    pub(crate) conflicts: conflicts::Conflicts,
    pub(crate) compat: compat::Compat,
    pub(crate) setup: setup::Setup,
    pub(crate) keys: keymap_page::KeymapUi,
    pub(crate) data: data::DataUi,
    pub(crate) cloud: cloud::Cloud,
    pub(crate) terms: terms::Terms,
    require_terms: bool,
    /// 이번 실행이 시작될 때 설정 파일이 이미 있었는가 (FR-SET-005).
    had_config: bool,
    pub(crate) started_at: i64,
    /// 단축키 일시 정지: 사용자가 멈춤, 전체 화면 앱이라 멈춤.
    pause: Mutex<(bool, bool, bool)>,
    /// 팔레트·설정 의도. 순서를 지키려고 각각 한 태스크가 차례로 처리한다.
    palette_tx: tokio::sync::mpsc::UnboundedSender<serde_json::Value>,
    settings_tx: tokio::sync::mpsc::UnboundedSender<serde_json::Value>,
    /// 모듈 화면의 의도: (모듈, 표면, 의도).
    module_tx: tokio::sync::mpsc::UnboundedSender<(String, String, serde_json::Value)>,
}

impl std::fmt::Debug for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent").finish_non_exhaustive()
    }
}

/// 모듈 팩토리 목록. 새 모듈은 여기에 더한다.
pub fn module_factories(db: &Arc<StateDb>, system_lang: &str) -> Vec<Arc<dyn ModuleFactory>> {
    vec![
        Arc::new(x_mod_launcher::LauncherModule),
        Arc::new(x_mod_window::WindowModule::default()),
        Arc::new(x_mod_power::PowerModule),
        Arc::new(x_mod_input::InputModule),
        Arc::new(x_mod_monitor::MonitorModule),
        Arc::new(x_mod_archive::ArchiveModule {
            memory: Arc::new(archive::DbMemory(db.clone())),
            locale: system_lang.into(),
            ..Default::default()
        }),
        Arc::<x_mod_capture::CaptureModule>::default(),
        Arc::new(x_mod_menubar::MenubarModule),
    ]
}

pub fn default_config() -> toml::Table {
    toml::from_str(include_str!("defaults.toml")).expect("내장 기본값은 유효해야 한다")
}

/// 프로필이 덮어쓸 수 없는 설정 (FR-CTX-046): 동의·보안·라이선스·헬퍼와 엔진 자신.
pub const PROTECTED_KEYS: &[&str] = &[
    "schema",
    "context",
    "input.safety",
    "settings.backup",
    "settings.diagnostics",
    "settings.helper",
    "settings.license",
    "settings.security",
    "settings.sync",
    "settings.telemetry",
    "settings.update",
];

fn config_store(dirs: Dirs, os_key: &str) -> ConfigStore {
    ConfigStore::new(dirs, default_config(), os_key)
        .with_ranges(config_ranges())
        .with_open_prefixes(&[
            "input.scheme",
            "input.scheme_enabled",
            "input.exceptions",
            "input.default.buttons",
            "input.default.gesture",
            "input.default.scroll.modifier",
            "input.default.pointer.curve",
            "window.quirk",
            "window.zone_set",
            "window.rule",
            "monitor.alerts",
            "settings.diagnostics.module_log_levels",
            "capture.upload",
            "power.charge.schedule",
            "context.settle",
            "menubar.items",
            "menubar.appearance.tint",
            "menubar.appearance.item_spacing",
        ])
        .with_protected(PROTECTED_KEYS)
        .with_choices(settings_ui::choices(&default_config()))
}

/// 공개하는 설정 JSON Schema (09 §2.3). `cargo xtask schema`가 `docs/config.schema.json`과 대조한다.
pub fn config_schema() -> serde_json::Value {
    config_store(Dirs::with_root("/"), "macos").schema_json()
}

/// 숫자 범위 (각 명세 §6).
pub fn config_ranges() -> std::collections::HashMap<String, (f64, f64)> {
    [
        ("settings.backup.history_count", (10.0, 200.0)),
        ("settings.backup.history_days", (7.0, 365.0)),
        ("command.chord_timeout_ms", (500.0, 5000.0)),
        ("command.activity_retention_days", (1.0, 365.0)),
        ("command.script_timeout_s", (1.0, 600.0)),
        ("launcher.search.frecency_half_life_days", (1.0, 90.0)),
        ("launcher.clipboard.retention_days", (0.0, 90.0)),
        ("launcher.clipboard.max_total_mb", (100.0, 20480.0)),
        ("launcher.calculator.decimal_places", (0.0, 12.0)),
        ("window.gap", (0.0, 64.0)),
        ("window.gap_outer", (0.0, 64.0)),
        ("window.align.max_windows", (0.0, 50.0)),
        ("window.drag.edge", (2.0, 40.0)),
        ("window.drag.corner", (32.0, 256.0)),
        ("window.animation.duration_ms", (60.0, 300.0)),
        ("window.radial.dead_zone", (12.0, 64.0)),
        ("window.layout.launch_timeout_s", (3.0, 60.0)),
        ("power.awake.end_below_battery", (0.0, 100.0)),
        ("power.charge.limit", (50.0, 100.0)),
        ("power.charge.overshoot_margin", (2.0, 10.0)),
        ("power.charge.heat.pause_above", (35.0, 45.0)),
        ("power.charge.heat.resume_margin", (1.0, 10.0)),
        ("input.safety.trip_count", (2.0, 10.0)),
        ("input.safety.trip_window_s", (10.0, 600.0)),
        ("input.default.pointer.speed", (0.0, 1.0)),
        ("input.default.scroll.speed", (0.1, 10.0)),
        ("input.default.scroll.step", (10.0, 200.0)),
        ("input.default.scroll.gain", (1.0, 10.0)),
        ("input.default.scroll.duration_ms", (80.0, 1000.0)),
        ("monitor.battery_factor", (1.0, 5.0)),
        ("monitor.top_processes", (1.0, 20.0)),
        ("archive.max_parallel_jobs", (1.0, 8.0)),
        ("archive.extract.preview_max_mb", (1.0, 2048.0)),
        ("archive.extract.limits.ratio", (10.0, 100_000.0)),
        ("archive.extract.limits.ratio_min_gb", (0.0, 100_000.0)),
        ("archive.extract.limits.size_gb", (1.0, 100_000.0)),
        ("archive.extract.limits.entries", (1000.0, 100_000_000.0)),
        ("archive.create.threads", (0.0, 256.0)),
        ("archive.create.split_mb", (0.0, 1_048_576.0)),
        ("capture.quality", (1.0, 100.0)),
        ("capture.record.fps", (30.0, 60.0)),
        ("capture.record.gif_fps", (10.0, 30.0)),
        ("capture.record.gif_max_width", (320.0, 3840.0)),
        ("capture.record.webcam_size", (10.0, 50.0)),
        ("capture.history.retention_days", (0.0, 3650.0)),
        ("capture.history.max_size_mb", (64.0, 65536.0)),
        ("monitor.runner.max_fps", (4.0, 20.0)),
        ("context.log_retention_days", (1.0, 365.0)),
        ("context.limits.chain_depth", (2.0, 8.0)),
        ("menubar.own.cycle_seconds", crate::menubar_host::CYCLE_SECONDS),
        ("menubar.reveal.hover_delay_ms", (0.0, 2000.0)),
        ("menubar.appearance.opacity", (0.0, 1.0)),
        ("menubar.appearance.border.width", (0.0, 3.0)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

fn resolve_lang(setting: &str, system: &str) -> Lang {
    match setting {
        "system" | "" => Lang::from_code(system).unwrap_or(Lang::En),
        code => Lang::from_code(code).unwrap_or(Lang::En),
    }
}

/// 로그 필터: 전체 수준과 모듈별 수준 (FR-SET-100). 모르는 수준은 버린다.
fn log_directives(level: &str, modules: Option<&toml::Table>) -> String {
    let known = |l: &str| matches!(l, "error" | "warn" | "info" | "debug" | "trace" | "off");
    let mut out = vec![if known(level) { level } else { "info" }.to_string()];
    for (m, l) in modules.into_iter().flatten() {
        if let Some(l) = l.as_str().filter(|l| known(l) && m.chars().all(|c| c.is_ascii_alphanumeric())) {
            out.push(format!("x_mod_{m}={l}"));
        }
    }
    out.join(",")
}

#[doc(hidden)]
pub fn setting_label_keys() -> Vec<String> {
    settings_ui::SettingsUi::label_keys()
}

impl Agent {
    /// 에이전트를 띄운다. 자체 tokio 런타임을 만든다.
    pub fn start(opts: AgentOptions) -> Result<Arc<Agent>> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("x-core")
            .enable_all()
            .build()
            .context("런타임")?;
        let handle = runtime.handle().clone();
        let agent = Self::build(opts, Some(runtime), handle.clone())?;
        let a = agent.clone();
        // 동의를 기다리는 동안 화면을 그릴 수 있게 셸을 붙잡지 않는다.
        match agent.wait_for_terms() {
            true => drop(handle.spawn(a.boot_after_terms())),
            false => handle.block_on(a.boot()),
        }
        Ok(agent)
    }

    /// 이미 있는 런타임 위에서 띄운다 (테스트).
    pub async fn start_in(opts: AgentOptions) -> Result<Arc<Agent>> {
        Self::start_in_with(opts, |_| {}).await
    }

    /// 조립한 뒤, 부팅하기 전에 `before`를 부른다 (테스트).
    #[doc(hidden)]
    pub async fn start_in_with(opts: AgentOptions, before: impl FnOnce(&Agent)) -> Result<Arc<Agent>> {
        let handle = tokio::runtime::Handle::current();
        let agent = Self::build(opts, None, handle)?;
        before(&agent);
        match agent.wait_for_terms() {
            true => drop(tokio::spawn(agent.clone().boot_after_terms())),
            false => agent.clone().boot().await,
        }
        Ok(agent)
    }

    /// 이용약관에 동의하지 않았으면 창을 띄우고 `true`를 돌려준다. 그때는 아무것도 시작하지 않는다.
    fn wait_for_terms(self: &Arc<Self>) -> bool {
        let wait = self.require_terms && self.terms.require(self);
        if wait {
            terms::show(self);
        }
        wait
    }

    async fn boot_after_terms(self: Arc<Self>) {
        self.terms.wait().await;
        self.boot().await;
    }

    fn build(
        opts: AgentOptions,
        runtime: Option<tokio::runtime::Runtime>,
        handle: tokio::runtime::Handle,
    ) -> Result<Arc<Agent>> {
        let dirs = opts.dirs.unwrap_or_else(Dirs::resolve);
        dirs.ensure().context("디렉터리")?;
        let had_config = x_config::read_set(&dirs.config).is_ok_and(|s| !s.is_empty());
        let launch = launch::on_start(&dirs.data, &dirs.safe_mode_marker());
        let os = opts.platform.os;

        let config = Arc::new(config_store(dirs.clone(), os.config_key()));
        config.reload();
        let lang_setting =
            config.get("settings.language").and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        let localizer = Arc::new(Localizer::new(Catalog::builtin(), resolve_lang(&lang_setting, &opts.system_lang)));

        let db = Arc::new(StateDb::open(dirs.state_db()).context("state.db")?);
        let input = InputService::new(opts.platform.input.clone());
        if x_core::store::StateStore::get(db.as_ref(), "input", "bypassed").is_some() {
            input.force_bypass();
        }
        let _ = input.set_emergency_combo(
            match config.get("input.safety.bypass").and_then(|v| v.as_str().map(String::from)).as_deref() {
                Some("esc-x5") => x_pal::input::EmergencyCombo::EscFive,
                _ => x_pal::input::EmergencyCombo::BothShiftEsc,
            },
        );

        let bus = SignalBus::new();
        // 설정 옆에 자기 파일을 두는 모듈이 읽는다 (`layouts.toml`).
        bus.set("config.dir", serde_json::json!(dirs.config));
        let scheduler = Scheduler::start(&handle);
        let late = Arc::new(LateInvoker::default());
        let catalog = Arc::new(status::LateCatalog::default());
        let env = ModuleEnv {
            platform: opts.platform.clone(),
            bus: bus.clone(),
            scheduler,
            ledger: db.clone(),
            state: db.clone(),
            shell: opts.shell.clone(),
            localizer: localizer.clone(),
            input: input.clone(),
            data_dir: dirs.data.clone(),
            cache_dir: dirs.cache.clone(),
            accounting: Accounting::new(),
            invoker: late.clone(),
            commands: catalog.clone(),
            runtime: handle.clone(),
        };
        let cfg = config.clone();
        let manager =
            ModuleManager::new(env, Arc::new(move |id| cfg.effective(id)), module_factories(&db, &opts.system_lang));
        manager.set_safe_mode(launch.safe_mode);

        let mut manifests = manager.manifests();
        manifests.push(manifests::command_manifest());
        manifests.push(manifests::settings_manifest());
        manifests.push(context::manifest());
        let registry = Registry::from_manifests(&manifests);
        let dispatcher = Dispatcher::new(os, registry, manager.clone());
        late.bind(&dispatcher);

        let hud = Arc::new(hud::HudRouter {
            shell: opts.shell.clone(),
            localizer: localizer.clone(),
            dispatcher: Arc::downgrade(&dispatcher),
            undo_key: Default::default(),
        });
        dispatcher.set_feedback(hud.clone());
        let dbt = db.clone();
        dispatcher.set_trust(Arc::new(move |kind, source, id| dbt.trusted(kind, source, id.as_str())));
        let dbc = db.clone();
        dispatcher.set_activity(Arc::new(move |e| {
            use x_store::ActivityLog;
            let _ = dbc.record(x_store::ActivityRecord {
                ts: unix_now(),
                command: e.command,
                origin: e.origin,
                status: if e.ok { "done".into() } else { "failed".into() },
                message: e.error,
            });
        }));
        let launcher_enabled = manager.is_available("launcher");
        let keymap = Keymap::build(&config.keymap(), os, launcher_enabled);

        let (palette_tx, mut palette_rx) = tokio::sync::mpsc::unbounded_channel();
        let (settings_tx, mut settings_rx) = tokio::sync::mpsc::unbounded_channel();
        let (module_tx, mut module_rx) = tokio::sync::mpsc::unbounded_channel::<(String, String, _)>();
        let agent = Arc::new(Agent {
            runtime,
            log_level: opts.log_level,
            handle,
            dirs,
            config,
            db,
            manager,
            dispatcher,
            keymap: RwLock::new(keymap),
            hotkey_slots: RwLock::new(Vec::new()),
            sequence_hints: RwLock::default(),
            shell: opts.shell,
            localizer,
            input,
            permissions: opts.permissions,
            palette: palette::MinimalPalette::default(),
            status: status::StatusComposer::default(),
            settings: settings_ui::SettingsUi::default(),
            context: context::ContextHub::default(),
            safe_mode: AtomicBool::new(launch.safe_mode),
            launch: Mutex::new(launch),
            system_lang: opts.system_lang,
            watchers: Mutex::new(Vec::new()),
            hud,
            views: Default::default(),
            scripts: Default::default(),
            extensions: Default::default(),
            perms: Default::default(),
            importer: Default::default(),
            conflicts: Default::default(),
            compat: Default::default(),
            setup: Default::default(),
            keys: Default::default(),
            data: Default::default(),
            cloud: cloud::Cloud::new(opts.paid_tiers),
            terms: Default::default(),
            require_terms: opts.require_terms,
            had_config,
            started_at: unix_now(),
            pause: Default::default(),
            palette_tx,
            settings_tx,
            module_tx,
        });
        catalog.bind(&agent);
        let me = Arc::downgrade(&agent);
        agent.handle.spawn(async move {
            while let Some(json) = palette_rx.recv().await {
                let Some(a) = me.upgrade() else { break };
                a.on_palette_intent(json).await;
            }
        });
        let me = Arc::downgrade(&agent);
        agent.handle.spawn(async move {
            while let Some(json) = settings_rx.recv().await {
                let Some(a) = me.upgrade() else { break };
                a.on_shell_intent(json).await;
            }
        });
        let me = Arc::downgrade(&agent);
        agent.handle.spawn(async move {
            while let Some((module, surface, json)) = module_rx.recv().await {
                let Some(a) = me.upgrade() else { break };
                if let Err(e) = a.manager.intent(&module, &surface, json).await {
                    // 꺼진 모듈에 파일을 끌어다 놓은 경우 등. 켜는 버튼이 있는 HUD를 띄운다.
                    let inv = Invocation::new(format!("{module}.view.intent"), Origin::Panel);
                    x_command::FeedbackSink::failed(a.hud.as_ref(), &inv, &e);
                }
            }
        });
        let data = agent.dirs.data.clone();
        agent.manager.set_load_hook(Arc::new(move |id, start| launch::set_loading(&data, id, start)));
        let a = agent.clone();
        let d = agent.dispatcher.clone();
        let commands = Arc::new(core_cmds::CommandHandler::new(Arc::downgrade(&a)));
        d.register_core("command", commands.clone());
        d.register_fallback("input.transform.resume", commands);
        d.register_core(x_command::USER_MODULE, Arc::new(scripts::ScriptHandler(Arc::downgrade(&a))));
        for c in menubar_host::FALLBACKS {
            d.register_fallback(c, Arc::new(menubar_host::Fallback(Arc::downgrade(&a))));
        }
        extensions::start(&agent);
        d.register_core("settings", Arc::new(core_cmds::SettingsHandler(Arc::downgrade(&a))));

        d.register_core("context", Arc::new(context::ContextHandler(Arc::downgrade(&a))));
        let safe = agent.safe_mode.load(Ordering::SeqCst);
        context::build(&agent, safe);

        if opts.control_api {
            control::start(&agent)?;
        }
        if opts.watchdog {
            let input = agent.input.clone();
            let db = agent.db.clone();
            launch::spawn_watchdog(&agent.handle, move || {
                input.emergency_uninstall();
                x_core::store::StateStore::set(db.as_ref(), "input", "bypassed", serde_json::json!("watchdog"));
            });
        }
        Ok(agent)
    }

    async fn boot(self: Arc<Self>) {
        let (crashed, safe) = {
            let l = self.launch.lock();
            (l.crashed, l.safe_mode)
        };
        // 4. 크래시 재시작이면 모듈 로드 전에 복구 (07 §5.1)
        let mut reverted = Vec::new();
        if crashed || safe {
            let reason = if safe { RecoveryReason::SafeMode } else { RecoveryReason::CrashRestart };
            reverted = self.manager.recover_all(reason).await;
        }
        // 훅 메시지 → 단축키 실행, 비상 해제
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<HookMsg>();
        self.input.subscribe(Arc::new(move |m| {
            if matches!(
                m,
                HookMsg::Hotkey { .. }
                    | HookMsg::HotkeyReleased { .. }
                    | HookMsg::SequenceStart { .. }
                    | HookMsg::Bypassed
            ) {
                let _ = tx.send(m);
            }
        }));
        let me = Arc::downgrade(&self);
        self.handle.spawn(async move {
            while let Some(m) = rx.recv().await {
                let Some(a) = me.upgrade() else { break };
                match m {
                    HookMsg::Hotkey { slot, repeat } => a.on_hotkey(slot, repeat),
                    HookMsg::HotkeyReleased { slot } => a.on_hotkey_released(slot),
                    HookMsg::SequenceStart { prefix } => a.on_sequence(prefix),
                    HookMsg::Bypassed => a.on_bypassed(),
                    _ => {}
                }
            }
        });
        // 활성 앱: 단축키 통과와 앱별 규칙이 본다. 입력 모듈이 꺼져 있어도 따라가야 하므로 코어가 맡는다.
        {
            let me = Arc::downgrade(&self);
            self.manager.env().platform.windows.watch(Box::new(move |ev| {
                let Some(a) = me.upgrade() else { return };
                if let x_pal::WindowEvent::AppActivated(id) = &ev {
                    a.input.set_active_app(id);
                }
                if matches!(
                    ev,
                    x_pal::WindowEvent::AppActivated(_) | x_pal::WindowEvent::Focused(_) | x_pal::WindowEvent::Moved(_)
                ) {
                    a.on_focus_changed();
                }
            }));
            let p = self.manager.env().platform.clone();
            if let Ok(Ok(Some(w))) = tokio::task::spawn_blocking(move || p.windows.focused()).await {
                self.input.set_active_app(&w.app_id);
            }
        }
        self.watch_os_events();
        self.apply_core_settings();
        self.reload_scripts();
        extensions::refresh(&self);
        self.apply_user_commands();
        self.apply_keymap();
        self.on_focus_changed();
        self.watch_bus();
        self.watch_config();
        let me = Arc::downgrade(&self);
        self.manager.env().scheduler.every(
            std::time::Duration::from_secs(24 * 3600),
            None,
            Arc::new(move || {
                if let Some(a) = me.upgrade() {
                    a.purge_activity();
                }
            }),
        );
        // 모듈과 규칙이 처음부터 맞는 티어로 시작하게 한다. 네트워크를 쓰지 않는다.
        self.apply_license();
        // 안전 모드에서 다시 켰다가 또 멈춘 모듈만 끈다 (FR-SET-103).
        let blamed = self.launch.lock().blamed.clone();
        if let Some(m) = blamed {
            settings_ui::set_module_enabled(&self, &m, false).await;
        }
        compat::apply(&self);
        self.manager.start_eager().await;
        // 화면에서 켠 알림은 설정이 아니라 상태에 있어 로드 조건이 보지 못한다 (specs/05 로드 방식).
        if x_core::store::StateStore::get(self.db.as_ref(), "monitor", "overlay").is_some()
            && self.manager.is_available("monitor")
        {
            let _ = self.manager.ensure_loaded("monitor").await;
        }
        context::start(&self);
        // 런처는 팔레트 표시 지연을 줄이려고 미리 준비한다 (07 §5.3).
        let m = self.manager.clone();
        self.handle.spawn(async move {
            let _ = m.ensure_loaded("launcher").await;
        });
        // 되살릴 고정 창이나 끝내지 못한 녹화가 있을 때만 캡처 모듈을 미리 올린다 (FR-CAP-042, 058).
        let pending = [x_mod_capture::PINS_KEY, x_mod_capture::RECORDING_KEY]
            .iter()
            .any(|k| x_core::store::StateStore::get(self.db.as_ref(), x_mod_capture::MODULE_ID, k).is_some());
        if pending && self.manager.is_available(x_mod_capture::MODULE_ID) {
            let m = self.manager.clone();
            self.handle.spawn(async move {
                let _ = m.ensure_loaded(x_mod_capture::MODULE_ID).await;
            });
        }
        self.status.publish(&self);
        if safe {
            self.launch.lock().reverted = reverted;
            settings_ui::show_safe_mode(&self);
        } else if crashed && !reverted.is_empty() {
            self.hud.show(&Feedback::warning("icon.warning", LocalizedText::new("safe_mode.recovered")));
        }
        if self.input.bypassed() {
            self.status.publish(&self);
        }
        self.manager.env().bus.set("settings.safe-mode.active", serde_json::json!(safe));
        self.start_cloud();
        self.check_permissions();
        self.check_conflict_copies();
        let me = Arc::downgrade(&self);
        self.manager.env().scheduler.every(
            std::time::Duration::from_secs(3600),
            None,
            Arc::new(move || {
                if let Some(a) = me.upgrade() {
                    a.check_permissions();
                }
            }),
        );
        if !safe {
            setup::on_boot(&self, self.had_config).await;
        }
        tracing::info!(safe_mode = safe, crashed, "에이전트 시작");
    }

    fn on_hotkey(self: &Arc<Self>, slot: u32, repeat: bool) {
        let Some(cmd) = self.hotkey_slots.read().get(slot as usize).cloned() else { return };
        let me = self.clone();
        self.handle.spawn(async move {
            let mut inv = Invocation::new(cmd, Origin::Hotkey);
            inv.context.repeat = repeat;
            let _ = me.dispatcher.run(inv).await;
        });
    }

    /// 사용자가 단축키를 멈추거나 다시 켠다.
    pub(crate) fn set_hotkeys_paused(&self, paused: bool) -> x_pal::PalResult<()> {
        let v = {
            let mut p = self.pause.lock();
            p.0 = paused;
            p.0 || p.1 || p.2
        };
        self.manager.env().bus.set(crate::menubar_host::HOTKEYS_PAUSED, paused.into());
        self.input.set_hotkeys_paused(v)
    }

    /// 설정 화면에서 단축키를 받는 동안 멈춘다. 이미 쓰는 조합을 눌러도 실행되지 않고 화면으로 간다 (FR-CMD-020).
    pub(crate) fn set_recording(&self, on: bool) {
        let v = {
            let mut p = self.pause.lock();
            if p.2 == on {
                return;
            }
            p.2 = on;
            p.0 || p.1 || p.2
        };
        if let Err(e) = self.input.set_hotkeys_paused(v) {
            tracing::warn!(error = %e, "단축키를 받는 동안의 멈춤을 적용하지 못함");
        }
    }

    pub(crate) fn hotkeys_paused_by_user(&self) -> bool {
        self.pause.lock().0
    }

    /// 활성 창이 바뀌었다: 전체 화면 일시 정지와 보안 입력 표시를 다시 본다.
    fn on_focus_changed(self: &Arc<Self>) {
        self.check_secure_input();
        self.check_permissions();
        if !self.config.get("command.pause_in_fullscreen").and_then(|v| v.as_bool()).unwrap_or(false) {
            // 켜져 있다가 꺼졌으면 멈춤도 푼다.
            self.set_fullscreen_pause(false);
            return;
        }
        let me = self.clone();
        // 창 조회는 다른 앱의 응답을 기다릴 수 있다.
        self.handle.spawn_blocking(move || {
            let full = me.manager.env().platform.windows.focused().ok().flatten().is_some_and(|w| w.fullscreen);
            me.set_fullscreen_pause(full);
        });
    }

    fn set_fullscreen_pause(&self, full: bool) {
        let v = {
            let mut p = self.pause.lock();
            if p.1 == full {
                return;
            }
            p.1 = full;
            p.0 || p.1 || p.2
        };
        if let Err(e) = self.input.set_hotkeys_paused(v) {
            tracing::warn!(error = %e, "전체 화면 일시 정지를 적용하지 못함");
        }
    }

    /// 암호 입력란에서는 OS가 키를 주지 않아 단축키가 동작하지 않는다. 신호로 알리고 풀릴 때까지만 다시 본다.
    fn check_secure_input(self: &Arc<Self>) {
        let on = self.manager.env().platform.host.secure_input();
        let bus = &self.manager.env().bus;
        let was = bus.get("command.secure-input.active").and_then(|v| v.as_bool()).unwrap_or(false);
        bus.set("command.secure-input.active", serde_json::json!(on));
        if on != was {
            self.status.publish(self);
        }
        if on {
            let me = Arc::downgrade(self);
            self.manager.env().scheduler.after(
                std::time::Duration::from_secs(5),
                None,
                Arc::new(move || {
                    if let Some(a) = me.upgrade() {
                        a.check_secure_input();
                    }
                }),
            );
        }
    }

    /// 누르고 있는 동안 동작하는 커맨드에 끝을 알린다 (FR-CMD-019).
    fn on_hotkey_released(&self, slot: u32) {
        if let Some(cmd) = self.hotkey_slots.read().get(slot as usize) {
            self.manager.env().bus.emit(bus::CoreEvent::CommandReleased { command: cmd.to_string() });
        }
    }

    fn sequence_timeout_ms(&self) -> u64 {
        self.config.get("command.chord_timeout_ms").and_then(|v| v.as_integer()).unwrap_or(1500) as u64
    }

    /// 첫 조합을 눌렀다: 이어서 누를 수 있는 키를 보여준다 (FR-CMD-018).
    fn on_sequence(&self, prefix: u32) {
        let hints = self.sequence_hints.read();
        let Some(nexts) = hints.get(prefix as usize) else { return };
        let reg = self.dispatcher.registry();
        let text: Vec<String> = nexts
            .iter()
            .filter_map(|(k, c)| reg.get(c).map(|e| format!("{} {}", k.name(), self.localizer.render(&e.spec.title))))
            .collect();
        self.shell.hud(x_viewmodel::HudVm {
            kind: x_viewmodel::HudKind::Info,
            icon: "icon.command".into(),
            text: text.join("  ·  "),
            action: None,
            secondary: None,
            duration_ms: self.sequence_timeout_ms() as u32,
            progress: None,
        });
    }

    fn on_bypassed(self: &Arc<Self>) {
        x_core::store::StateStore::set(self.db.as_ref(), "input", "bypassed", serde_json::json!("combo"));
        self.manager.env().bus.emit(CoreEvent::InputBypassed);
        self.manager.env().bus.set("input.transform.state", serde_json::json!("bypassed"));
        self.hud.show(
            &Feedback::warning("icon.input", LocalizedText::new("input.bypass.hud"))
                .with_action(LocalizedText::new("input.bypass.resume"), "input.transform.resume"),
        );
        self.status.publish(self);
    }

    /// 비상 해제를 푼다 (input 모듈이 꺼져 있어도 동작해야 한다).
    pub(crate) fn resume_input(&self) {
        self.input.resume();
        x_core::store::StateStore::remove(self.db.as_ref(), "input", "bypassed");
        self.manager.env().bus.emit(CoreEvent::InputResumed);
    }

    /// `location` 표식을 둘 곳. 시험처럼 자리를 따로 준 실행은 그 자리 안에 둔다.
    pub(crate) fn location_home(&self) -> std::path::PathBuf {
        if self.dirs.config == Dirs::resolve().config {
            Dirs::platform_default().config
        } else {
            self.dirs.config.clone()
        }
    }

    /// 단축키 표를 훅에 반영한다.
    pub(crate) fn apply_keymap(&self) {
        let launcher = self.manager.is_available("launcher");
        let platform = &self.manager.env().platform;
        let mut km = Keymap::build(&self.config.keymap(), platform.os, launcher);
        if self.config.get("command.key_mode").and_then(|v| v.as_str().map(|s| s == "character")).unwrap_or(false) {
            km.layout = platform.host.key_layout();
        }
        let (mut map, mut slots) = km.hook_map();
        // 꺼진 모듈이나 등록되지 않은 커맨드의 단축키는 가로채지 않는다.
        let reg = self.dispatcher.registry();
        map.retain(|_, slot| {
            let id = &slots[*slot as usize];
            reg.get(id).is_some()
                && self.dispatcher.availability(id).is_ok()
                && menubar_host::hotkey_usable(self, id.as_str())
        });
        // 마우스 버튼은 키보드와 같은 슬롯 번호를 쓴다 (FR-CMD-019).
        let mut mouse = std::collections::HashMap::new();
        for (chord, id) in km.mouse_map() {
            if self.dispatcher.availability(&id).is_ok() {
                mouse.insert(chord, slots.len() as u32);
                slots.push(id);
            }
        }
        let mut swipes = std::collections::HashMap::new();
        for (chord, id) in km.swipe_map() {
            if self.dispatcher.availability(&id).is_ok() {
                swipes.insert(chord, slots.len() as u32);
                slots.push(id);
            }
        }
        // 순차 단축키: 실행할 수 있는 다음 키가 하나도 없으면 첫 조합도 가로채지 않는다.
        let mut seq =
            x_core::manager::Sequences { timeout_us: self.sequence_timeout_ms() * 1000, ..Default::default() };
        let mut hints = Vec::new();
        for (first, nexts) in km.active_sequences() {
            let prefix = hints.len() as u32;
            let usable: Vec<_> = nexts.into_iter().filter(|(_, c)| self.dispatcher.availability(c).is_ok()).collect();
            if usable.is_empty() {
                continue;
            }
            seq.first.insert(first, prefix);
            for (key, cmd) in &usable {
                seq.next.insert((prefix, *key), slots.len() as u32);
                slots.push(cmd.clone());
            }
            hints.push(usable);
        }
        drop(reg);
        self.input.set_sequences(seq);
        *self.sequence_hints.write() = hints;
        let mut pass = km.passthrough();
        // 창 관리에서 제외한 앱이 활성이면 창 단축키를 가로채지 않는다 (FR-WIN-012).
        let ignored = self.window_ignored();
        for (chord, slot) in &map {
            if slots[*slot as usize].as_str().starts_with("window.") {
                pass.extend(ignored.iter().map(|app| (app.clone(), Some(*chord))));
            }
        }
        *self.hotkey_slots.write() = slots;
        *self.hud.undo_key.write() = km.display_for(&"command.history.undo".into(), platform.os);
        *self.keymap.write() = km;
        if let Err(e) = self.input.set_swipe_hotkeys(swipes) {
            tracing::warn!(error = %e, "트랙패드 쓸기 단축키 등록 실패");
        }
        if let Err(e) = self.input.set_mouse_hotkeys(mouse) {
            tracing::warn!(error = %e, "마우스 단축키 등록 실패");
        }
        if let Err(e) = self.input.set_hotkeys(map, pass) {
            tracing::warn!(error = %e, "단축키 훅 설치 실패 (권한 확인 필요)");
        }
    }

    /// 프리셋·매크로를 레지스트리에 넣는다. 틀린 항목은 빼고 첫 이유를 알린다.
    pub(crate) fn apply_user_commands(&self) {
        let issues = self.dispatcher.set_user_commands(&self.config.commands());
        for i in &issues {
            tracing::warn!(id = %i.id, reason = %i.reason.key, "사용자 커맨드를 쓸 수 없음");
        }
        if let Some(i) = issues.into_iter().next() {
            self.hud.show(&Feedback::warning("icon.warning", i.reason));
        }
    }

    /// HUD의 허용 버튼. 이어서 실행해야 하면 true.
    fn grant_trust(&self, id: &CommandId, trust: &str) -> bool {
        let Some((kind, source)) = trust.split_once(':') else { return false };
        for (target, risk) in self.dispatcher.targets(id) {
            // URL과 다른 클라이언트의 "항상 허용"은 안전한 커맨드에만 있다.
            if kind != "cli" && risk != x_core::Risk::Safe {
                return false;
            }
            if let Err(e) = self.db.trust_add(kind, source, target.as_str()) {
                tracing::warn!(error = %e, "허용 기록 실패");
            }
        }
        kind != "cli"
    }

    /// 창 관리에서 제외한 앱. 창 모듈은 첫 호출 때 로드되므로 그 전에는 설정과 저장된 기록에서 읽는다.
    fn window_ignored(&self) -> Vec<String> {
        let strings = |v: serde_json::Value| serde_json::from_value::<Vec<String>>(v).unwrap_or_default();
        if let Some(v) = self.manager.env().bus.get("window.ignore.apps") {
            return strings(v);
        }
        let stored = |k| x_core::store::StateStore::get(self.db.as_ref(), "window", k).map(strings).unwrap_or_default();
        let mut apps: Vec<String> = self
            .config
            .get("window.ignore")
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        let removed = stored("ignore_removed");
        apps.retain(|a| !removed.contains(a));
        apps.extend(stored("ignore_added"));
        apps
    }

    /// 코어가 직접 쓰는 설정: 백업 보관, 활동 기록 보관, 화면 모드, 로그 수준.
    fn apply_core_settings(&self) {
        let int = |k: &str, d: i64| self.config.get(k).and_then(|v| v.as_integer()).unwrap_or(d);
        self.config.set_history_policy(x_config::HistoryPolicy {
            max_count: int("settings.backup.history_count", 30) as usize,
            max_days: int("settings.backup.history_days", 90) as u64,
        });
        self.purge_activity();
        let text = |k: &str| self.config.get(k).and_then(|v| v.as_str().map(String::from));
        if let Some(theme) = text("settings.theme") {
            self.shell.request(x_viewmodel::ShellRequest::SetTheme { theme });
        }
        if let (Some(f), Some(level)) = (&self.log_level, text("settings.diagnostics.log_level")) {
            let modules = self.config.get("settings.diagnostics.module_log_levels");
            f(&log_directives(&level, modules.as_ref().and_then(|v| v.as_table())));
        }
    }

    fn purge_activity(&self) {
        use x_store::ActivityLog;
        let days = self.config.get("command.activity_retention_days").and_then(|v| v.as_integer()).unwrap_or(30);
        self.db.purge_older_than(days as u32);
        let days = self.config.get("context.log_retention_days").and_then(|v| v.as_integer()).unwrap_or(30);
        self.db.rule_activity_purge(days as u32);
    }

    /// 알림 클릭과 저전력 모드. 어느 모듈에도 속하지 않는다.
    fn watch_os_events(self: &Arc<Self>) {
        let p = &self.manager.env().platform;
        let me = Arc::downgrade(self);
        p.notifications.watch(Box::new(move |click| {
            let Some(a) = me.upgrade().filter(|_| !click.command.is_empty()) else { return };
            let args = serde_json::from_str(&click.args_json).unwrap_or_else(|_| serde_json::json!({}));
            let h = a.handle.clone();
            h.spawn(async move {
                let _ = a.invoke_async(&click.command, args, Origin::Panel, false).await;
            });
        }));
        let me = Arc::downgrade(self);
        p.system_state.watch(Box::new(move |ev| {
            let hint = match ev {
                x_pal::SystemEvent::LowPowerMode(true) => x_core::PowerHint::LowPower,
                x_pal::SystemEvent::LowPowerMode(false) => x_core::PowerHint::Normal,
                _ => return,
            };
            if let Some(a) = me.upgrade() {
                let h = a.handle.clone();
                h.spawn(async move { a.manager.power_hint(hint).await });
            }
        }));
    }

    fn watch_bus(self: &Arc<Self>) {
        let mut rx = self.manager.env().bus.subscribe();
        let me = Arc::downgrade(self);
        self.handle.spawn(async move {
            loop {
                let ev = match rx.recv().await {
                    Ok(e) => e,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                };
                let Some(a) = me.upgrade() else { break };
                match ev {
                    CoreEvent::Signal { id, .. } if id == x_mod_menubar::STATE_SIGNAL => {
                        a.apply_keymap();
                        a.settings.refresh(&a);
                    }
                    // 후보를 내는 모듈이 아직 안 떴으면 올린다. 목록은 그 모듈이 곧 낸다 (FR-MON-074, FR-PWR-015).
                    CoreEvent::Signal { id, value } if id == x_core::module::SIGNAL_ARGS_WANTED => {
                        let module = value.as_str().and_then(|v| v.split('.').next()).map(String::from);
                        if let Some(m) = module.filter(|m| a.manager.is_available(m)) {
                            let _ = a.manager.ensure_loaded(&m).await;
                        }
                    }
                    CoreEvent::Signal { id, value } if id == x_core::ext_view::SIGNAL_EXT_EVENT => {
                        a.extensions.on_signal(&a, value)
                    }
                    CoreEvent::Signal { id, .. } if id.starts_with("ui.args.") || id.starts_with("ui.ext.") => {}
                    CoreEvent::Signal { id, .. } if id.starts_with("ui.") || crate::menubar_host::shows_state(&id) => {
                        a.status.publish(&a)
                    }
                    CoreEvent::Signal { id, value } if id == x_mod_window::CONTROL_OBSERVED => {
                        app_control::on_observed(&a, &value)
                    }
                    CoreEvent::Signal { id, .. } if id == "window.ignore.apps" => a.apply_keymap(),
                    CoreEvent::CommandReleased { command } => a.views.on_released(&a, &command),
                    CoreEvent::Signal { id, value } if id.starts_with(SIGNAL_ABSENT) => {
                        let ids: Vec<String> = serde_json::from_value(value).unwrap_or_default();
                        let ids = ids.into_iter().map(x_core::CommandId::new).collect();
                        a.dispatcher.set_absent(id.trim_start_matches(SIGNAL_ABSENT), ids);
                    }
                    // 규칙이 쓰는 신호를 내는 모듈은 떠 있어야 한다.
                    CoreEvent::Signal { id, value } if id == "context.signals.wanted" => {
                        let ids: Vec<String> = serde_json::from_value(value).unwrap_or_default();
                        for m in ["monitor", "power"] {
                            if ids.iter().any(|i| i.split('.').next() == Some(m)) && a.manager.is_available(m) {
                                let _ = a.manager.ensure_loaded(m).await;
                            }
                        }
                    }
                    CoreEvent::Signal { id, .. } if id.starts_with("env.") => a.context.ui.refresh(&a),
                    // 패널이 열린 동안 규칙이 한 일을 아래쪽 줄에 바로 보인다 (FR-CMD-065).
                    CoreEvent::CommandRun { origin, .. } if origin == "rule" => a.status.refresh_panel(&a),
                    CoreEvent::ModuleState { .. } => {
                        a.status.publish(&a);
                        a.settings.refresh(&a);
                        if a.safe_mode.load(Ordering::SeqCst) {
                            settings_ui::show_safe_mode(&a);
                        }
                    }
                    CoreEvent::InputResumed => {
                        // 어느 경로로 풀었든 표식을 지운다. 남기면 재시작 뒤 다시 걸린다.
                        x_core::store::StateStore::remove(a.db.as_ref(), "input", "bypassed");
                        a.status.publish(&a)
                    }
                    _ => {}
                }
            }
        });
    }

    fn watch_config(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        let handle = self.handle.clone();
        match self.config.watch(move |change| {
            let Some(a) = me.upgrade() else { return };
            handle.spawn(async move { a.on_config_change(change).await });
        }) {
            Ok(w) => self.watchers.lock().push(Box::new(w)),
            Err(e) => tracing::warn!(error = %e, "설정 감시 실패"),
        }
    }

    pub(crate) async fn on_config_change(self: &Arc<Self>, change: x_config::ConfigChange) {
        let mut toggled = false;
        for s in &change.sections {
            match s.as_str() {
                x_config::KEYMAP_SECTION => self.apply_keymap(),
                "command" => {
                    self.apply_core_settings();
                    self.reload_scripts();
                    self.apply_user_commands();
                    self.on_focus_changed();
                    self.status.refresh_panel(self);
                    self.apply_keymap();
                }
                x_config::COMMANDS_SECTION => {
                    self.apply_user_commands();
                    self.apply_keymap();
                    if let Some(e) = self.context.engine() {
                        e.recheck();
                    }
                }
                x_config::RULES_SECTION => context::reload_rules(self),
                x_config::PROFILES_SECTION => context::reload_profiles(self),
                "context" => context::apply_settings(self),
                "settings" => {
                    let l = self
                        .config
                        .get("settings.language")
                        .and_then(|v| v.as_str().map(String::from))
                        .unwrap_or_default();
                    let (old, new) = (self.localizer.lang(), resolve_lang(&l, &self.system_lang));
                    self.localizer.set_lang(new);
                    if old != new {
                        // 모듈이 미리 만들어 둔 문구(타일의 단추 등)도 새 언어로 다시 내보내게 한다.
                        for m in self.manager.manifests() {
                            if self.manager.loaded(m.id).is_some() {
                                toggled |= self.manager.config_changed(m.id).await;
                            }
                        }
                    }
                    self.apply_core_settings();
                    self.sync_autostart();
                    compat::on_settings(self).await;
                    extensions::on_settings(self);
                    self.status.publish(self);
                }
                "input" => {
                    let _ = self.input.set_emergency_combo(
                        match self
                            .config
                            .get("input.safety.bypass")
                            .and_then(|v| v.as_str().map(String::from))
                            .as_deref()
                        {
                            Some("esc-x5") => x_pal::input::EmergencyCombo::EscFive,
                            _ => x_pal::input::EmergencyCombo::BothShiftEsc,
                        },
                    );
                    toggled |= self.manager.config_changed(s).await;
                }
                "menubar" => {
                    toggled |= self.manager.config_changed(s).await;
                    // `[menubar.own]`은 상태 항목 호스트의 것이라 모듈이 꺼져 있어도 반영한다.
                    self.status.publish(self);
                }
                other => toggled |= self.manager.config_changed(other).await,
            }
        }
        if toggled {
            self.apply_keymap();
        }
        if let Some(e) = self.settings.first_new_error(&change.errors) {
            self.hud.show(&Feedback::warning("icon.warning", e.message.clone()));
        }
        self.check_conflict_copies();
        self.check_permissions();
        self.sync_soon();
        self.settings.refresh(self);
        self.context.ui.refresh(self);
    }

    // ───────────────────────────── 셸 의도 ─────────────────────────────

    /// 커맨드 실행 (셸·URL). 즉시 반환한다.
    pub fn invoke(self: &Arc<Self>, command: &str, args: serde_json::Value, origin: Origin, confirmed: bool) {
        let me = self.clone();
        let command = command.to_string();
        self.handle.spawn(async move {
            let _ = me.invoke_async(&command, args, origin, confirmed).await;
        });
    }

    pub async fn invoke_async(
        self: &Arc<Self>,
        command: &str,
        args: serde_json::Value,
        origin: Origin,
        confirmed: bool,
    ) -> Result<Outcome, CommandError> {
        self.invoke_from(command, args, origin, confirmed, None, None).await
    }

    /// JSON 객체를 커맨드의 인자 종류에 맞춰 읽는다.
    pub(crate) fn args_from(&self, command: &str, args: serde_json::Value) -> x_core::ArgValues {
        let reg = self.dispatcher.registry();
        let specs = reg.get(&CommandId::new(command)).map(|e| e.spec.args.as_slice()).unwrap_or_default();
        let serde_json::Value::Object(m) = args else { return Default::default() };
        m.into_iter()
            .filter_map(|(k, v)| {
                let spec = specs.iter().find(|s| s.name == k);
                let val = spec
                    .and_then(|s| x_core::args::from_json(&s.kind, &v))
                    .or_else(|| serde_json::from_value::<ArgValue>(v).ok())?;
                Some((k, val))
            })
            .collect()
    }

    /// `client`는 `xctl`이 아닌 제어 API 클라이언트의 실행 파일, `watch`는 진행률을 받을 곳.
    pub(crate) async fn invoke_from(
        self: &Arc<Self>,
        command: &str,
        args: serde_json::Value,
        origin: Origin,
        mut confirmed: bool,
        client: Option<String>,
        watch: Option<x_command::RunProgressFn>,
    ) -> Result<Outcome, CommandError> {
        let mut inv = Invocation::new(command, origin);
        let mut trust = None;
        if let serde_json::Value::Object(m) = args {
            for (k, v) in m {
                if k == "__confirmed" {
                    // HUD의 "확인" 버튼만 확인을 실어 보낼 수 있다. URL·CLI가 넣은 값은 무시한다.
                    confirmed |= inv.origin == Origin::Hud && v.as_bool().unwrap_or(false);
                    continue;
                }
                if k == "__trust" {
                    trust = v.as_str().filter(|_| inv.origin == Origin::Hud).map(String::from);
                    continue;
                }
                inv.args.extend(self.args_from(command, serde_json::json!({ k: v })));
            }
        }
        if let Some(t) = trust {
            confirmed |= self.grant_trust(&inv.command, &t);
            if !confirmed {
                // 명령줄 호출은 이미 거부로 끝났다. 허용만 기록하고 대신 실행하지는 않는다.
                self.hud.show(&Feedback::success("icon.command", LocalizedText::new("command.trust.granted")));
                return Ok(Outcome {
                    status: x_core::OutcomeStatus::Done,
                    result: None,
                    message: None,
                    undoable: false,
                    undo_token: None,
                });
            }
        }
        inv.context.confirmed = confirmed;
        inv.context.client = client;
        // 패널의 타일을 눌러 실패하면 그 타일에 이유를 적는다 (specs/10 §7.2).
        let tile = (inv.origin == Origin::Panel).then(|| self.status.tile_of(command, &inv.args)).flatten();
        inv.context.shows_errors = tile.is_some();
        let out = self.dispatcher.run_with(inv, watch).await;
        if let Some(t) = tile {
            self.status.note_result(self, t, out.as_ref().err());
        }
        out
    }

    /// 팔레트 의도. 런처가 켜져 있으면 런처로, 아니면 최소 팔레트로.
    pub fn palette_intent(self: &Arc<Self>, json: serde_json::Value) {
        let _ = self.palette_tx.send(json);
    }

    async fn on_palette_intent(self: &Arc<Self>, json: serde_json::Value) {
        if self.terms.pending() {
            return;
        }
        // 패널에서 인자를 받으려고 연 최소 팔레트는 런처가 켜져 있어도 스스로 처리한다.
        if !self.palette.is_filling()
            && self.manager.is_available("launcher")
            && self.manager.intent("launcher", "palette", json.clone()).await.is_ok()
        {
            return;
        }
        self.palette.intent(self, json).await;
    }

    /// 코어 화면(`view`)과 설정 창 의도, 모듈 화면(`{"intent":"module","module","surface","payload"}`)의 의도.
    /// 처리가 끝나야 돌아온다. 셸은 기다리지 않는 [`Agent::settings_intent`]를 쓴다.
    #[doc(hidden)]
    pub async fn on_shell_intent(self: &Arc<Self>, json: serde_json::Value) {
        // 동의하기 전에는 약관 창의 의도만 받는다.
        if self.terms.pending() && json["id"] != terms::SHEET && json["intent"] != "status_icon" {
            return;
        }
        if json.get("view").is_some() {
            return match serde_json::from_value(json) {
                Ok(i) => self.views.intent(self, i).await,
                Err(e) => tracing::warn!(error = %e, "모르는 화면 의도"),
            };
        }
        let text = |k: &str| json[k].as_str().unwrap_or_default();
        match text("intent") {
            "context" => self.context.ui.intent(self, json).await,
            "status_icon" => menubar_host::on_icon_visibility(self, json["visible"].as_bool().unwrap_or(true)),
            _ => self.settings.intent(self, json).await,
        }
    }

    pub fn settings_intent(self: &Arc<Self>, json: serde_json::Value) {
        let _ = self.settings_tx.send(json);
    }

    /// 모듈이 띄운 화면의 의도. 보낸 순서대로 전한다. 설정 의도와 큐를 나눠 서로 막지 않는다.
    pub fn module_intent(&self, module: &str, surface: &str, json: serde_json::Value) {
        if !self.terms.pending() {
            let _ = self.module_tx.send((module.into(), surface.into(), json));
        }
    }

    pub fn panel(self: &Arc<Self>, visible: bool) {
        if self.terms.pending() {
            return;
        }
        self.status.set_panel(self, visible);
        // 위젯을 모두 꺼 두면 모니터가 로드되지 않는다. 대시보드 타일을 그리려면 올려야 한다 (FR-MON-041).
        if visible && self.manager.is_available("monitor") {
            let m = self.manager.clone();
            self.handle.spawn(async move {
                let _ = m.ensure_loaded("monitor").await;
            });
        }
    }

    pub fn status_json(&self) -> serde_json::Value {
        control::app_status(self)
    }

    pub fn localizer(&self) -> &Arc<Localizer> {
        &self.localizer
    }

    /// 버스 신호의 지금 값.
    #[doc(hidden)]
    pub fn signal(&self, id: &str) -> Option<serde_json::Value> {
        self.manager.env().bus.get(id)
    }

    #[doc(hidden)]
    pub fn signal_set(&self, id: &str, v: serde_json::Value) {
        self.manager.env().bus.set(id, v);
    }

    #[doc(hidden)]
    pub fn db(&self) -> &Arc<StateDb> {
        &self.db
    }
    pub fn dispatcher(&self) -> &Arc<Dispatcher> {
        &self.dispatcher
    }

    pub fn manager(&self) -> &Arc<ModuleManager> {
        &self.manager
    }

    pub fn config(&self) -> &Arc<ConfigStore> {
        &self.config
    }

    pub fn handle(&self) -> &tokio::runtime::Handle {
        &self.handle
    }

    /// 정상 종료: 모듈 언로드, 훅 제거, 시작 표식 삭제.
    pub fn shutdown(&self) {
        let m = self.manager.clone();
        let input = self.input.clone();
        self.extensions.host.shut_down();
        if let Some(e) = self.context.engine() {
            e.stop();
        }
        let fut = async move {
            m.shutdown().await;
            input.emergency_uninstall();
        };
        if self.runtime.is_some() {
            self.handle.block_on(fut);
        } else {
            self.handle.spawn(fut);
        }
        self.install_on_quit();
        launch::on_clean_exit(&self.dirs.data);
    }
}
