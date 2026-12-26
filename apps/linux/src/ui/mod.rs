//! GTK 화면. 모든 것이 UI 스레드 하나에서 돈다.

mod archive;
mod capture;
mod context;
mod dialog;
mod host;
mod hud;
mod overlay;
mod palette;
mod panel;
mod runner;
mod settings;
mod sheet;
mod status;
mod style;
mod widgets;

use std::cell::{Cell, RefCell};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use gtk::{gio, glib, prelude::*};
use serde_json::json;
use tracing_subscriber::EnvFilter;
use x_agent_core::{Agent, AgentOptions, LogLevelFn};
use x_core::Origin;
use x_viewmodel::ShellRequest;
use x_viewmodel::core_views::{VIEW_CHEATSHEET, VIEW_SHEET};
use x_viewmodel::sheet::{ACTIONS_KIND, RUNNER_KIND, SHEET_KIND};

use crate::core::{Core, Msg, Sink};
use crate::logic::{Link, parse_link};
use crate::tray::Tray;

struct Shell {
    app: gtk::Application,
    core: Core,
    palette: Rc<palette::Palette>,
    hud: Rc<hud::Hud>,
    panel: Rc<panel::Panel>,
    sheets: Rc<sheet::Sheets>,
    settings: Rc<settings::Settings>,
    safe_mode: settings::SafeMode,
    overlay: Rc<overlay::Overlay>,
    status: Rc<status::Status>,
    dialog: Rc<dialog::Dialog>,
    cheatsheet: Rc<dialog::Cheatsheet>,
    archive: Rc<archive::Archive>,
    capture: capture::Capture,
    context: Rc<context::Context>,
    restart: Cell<bool>,
}

fn init_logging() -> Option<LogLevelFn> {
    let from_env = EnvFilter::try_from_env("X_LOG").ok();
    let fixed = from_env.is_some();
    let b = tracing_subscriber::fmt()
        .with_env_filter(from_env.unwrap_or_else(|| EnvFilter::new("info")))
        .with_writer(std::io::stderr)
        .with_filter_reloading();
    let handle = b.reload_handle();
    if b.try_init().is_err() || fixed {
        return None;
    }
    Some(Arc::new(move |level: &str| {
        let _ = handle.reload(EnvFilter::new(level));
    }))
}

/// 앱을 돌린다. 이미 떠 있으면 URL만 넘기고 끝난다.
pub fn run() -> ExitCode {
    let log_level = init_logging();
    x_core::accounting::enable_memory_tracking();
    let app = gtk::Application::builder()
        .application_id(x_i18n::BUNDLE_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    let shell: Rc<RefCell<Option<Rc<Shell>>>> = Rc::default();
    let failed = Rc::new(Cell::new(false));
    let (s, f) = (shell.clone(), failed.clone());
    app.connect_startup(move |app| match Shell::start(app, log_level.clone()) {
        Ok(x) => *s.borrow_mut() = Some(x),
        Err(e) => {
            tracing::error!(error = %e, "에이전트 시작 실패");
            f.set(true);
            app.quit();
        }
    });
    // 아이콘을 눌러 다시 실행하면 설정을 연다. 처음 뜰 때는 조용히 상태 항목만 둔다.
    let first = Cell::new(true);
    let s = shell.clone();
    app.connect_activate(move |_| {
        if !first.replace(false)
            && let Some(x) = &*s.borrow()
        {
            x.core.invoke("settings.window.open", json!({}), Origin::Settings);
        }
    });
    let s = shell.clone();
    app.connect_open(move |_, files, hint| {
        if let Some(x) = &*s.borrow() {
            let (files, links): (Vec<_>, Vec<_>) = files.iter().cloned().partition(|f| f.is_native());
            links.iter().for_each(|f| x.open(&f.uri()));
            // 파일 관리자에서 두 번 눌러 연 압축 파일 (FR-ARC-081)이거나 메뉴에서 고른 동작이다 (FR-ARC-080).
            let action = if hint.is_empty() { "open" } else { hint };
            archive::files(&x.core, &dialog::local_paths(&files), action, false);
        }
    });
    let args: Vec<_> = std::env::args_os().collect();
    let code = match crate::logic::file_action(&args) {
        None => app.run(),
        Some((action, paths)) => {
            if let Err(e) = app.register(gio::Cancellable::NONE) {
                tracing::error!(error = %e, "세션 버스에 등록하지 못했다");
                return ExitCode::FAILURE;
            }
            let files: Vec<_> = paths.iter().map(gio::File::for_path).collect();
            app.open(&files, action);
            if app.is_remote() {
                // 보낸 것이 버스에 닿기 전에 끝나면 사라진다.
                let sent = app.dbus_connection().map(|c| c.flush_sync(gio::Cancellable::NONE));
                return if matches!(sent, Some(Ok(()))) { ExitCode::SUCCESS } else { ExitCode::FAILURE };
            }
            app.run_with_args(&["x-agent"])
        }
    };
    let x = shell.borrow_mut().take();
    if let Some(x) = x {
        x.core.shutdown();
        if x.restart.get()
            && let Ok(me) = std::env::current_exe()
        {
            // 이름(D-Bus)과 소켓을 놓은 뒤에 새로 뜬다.
            let sh = std::process::Command::new("/bin/sh").args(["-c", "sleep 0.5; exec \"$0\""]).arg(me).spawn();
            if let Err(e) = sh {
                tracing::error!(error = %e, "다시 시작하지 못했다");
            }
        }
    }
    if failed.get() || code != glib::ExitCode::SUCCESS { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

impl Shell {
    fn start(app: &gtk::Application, log_level: Option<LogLevelFn>) -> Result<Rc<Self>, Box<dyn std::error::Error>> {
        let platform = x_pal_linux::platform();
        let host = host::Host::new(platform.displays.clone(), platform.windows.clone());
        let (tx, rx) = unbounded();
        let core = Core::default();
        let lang = glib::language_names().first().map_or_else(|| "en".into(), |l| l.replace('_', "-"));
        // 화면보다 먼저 띄운다. 그동안 온 뷰 모델은 큐에 쌓인다.
        core.set(Agent::start(AgentOptions {
            paid_tiers: false,
            require_terms: true,
            platform,
            permissions: None,
            shell: Arc::new(Sink(tx.clone())),
            system_lang: lang,
            dirs: None,
            control_api: true,
            watchdog: true,
            log_level,
        })?);
        let panel = panel::Panel::new(core.clone(), &host);
        let me = Rc::new(Self {
            app: app.clone(),
            palette: palette::Palette::new(core.clone(), &host),
            hud: hud::Hud::new(core.clone(), &host, app),
            sheets: sheet::Sheets::new(core.clone(), &panel),
            settings: settings::Settings::new(core.clone()),
            safe_mode: settings::SafeMode::new(core.clone()),
            overlay: overlay::Overlay::new(core.clone(), &host),
            status: status::Status::new(core.clone(), Tray::start(tx), &panel),
            dialog: dialog::Dialog::new(core.clone()),
            cheatsheet: dialog::Cheatsheet::new(core.clone(), &host),
            archive: archive::Archive::new(core.clone(), &host),
            capture: capture::Capture::new(core.clone(), &host),
            context: context::Context::new(core.clone()),
            panel,
            core,
            restart: Cell::new(false),
        });
        // 창이 없어도 계속 돈다. `quit`으로만 끝난다.
        std::mem::forget(app.hold());
        let m = Rc::downgrade(&me);
        style::init(move || m.upgrade().into_iter().for_each(|me| me.status.redraw()));
        me.actions();
        for sig in [15, 2] {
            // SIGTERM(로그아웃, 패키지 관리자)은 정상 종료다. 크래시로 세지 않는다.
            let app = app.clone();
            glib_unix::unix_signal_add_local(sig, move || {
                app.quit();
                glib::ControlFlow::Break
            });
        }
        glib::spawn_future_local(pump(Rc::downgrade(&me), rx));
        Ok(me)
    }

    /// 알림 버튼이 부르는 동작.
    fn actions(self: &Rc<Self>) {
        let t = glib::VariantTy::new("(ss)").ok();
        let a = gio::SimpleAction::new("invoke", t);
        let core = self.core.clone();
        a.connect_activate(move |_, v| {
            if let Some((command, args)) = v.and_then(|v| v.get::<(String, String)>()) {
                core.invoke_json(&command, &args, Origin::Hud);
            }
        });
        self.app.add_action(&a);
    }

    fn open(&self, url: &str) {
        match parse_link(url) {
            // 어느 앱이 열었는지는 데스크톱이 알려 주지 않는다. 출처를 모르는 URL로 다룬다.
            Some(Link::Run { command, args }) => self.core.invoke(&command, args, Origin::Url("unknown".into())),
            Some(Link::Settings { path }) => {
                self.core.invoke("settings.window.open", json!({"path": path}), Origin::Settings);
            }
            None => tracing::warn!("알 수 없는 URL을 무시했다"),
        }
    }

    fn route(self: &Rc<Self>, m: Msg) {
        match m {
            Msg::Palette(v) => self.palette.apply(v),
            Msg::Hud(v) => self.hud.show(&v),
            Msg::Status(v) => self.status.apply(v),
            Msg::Panel(v) => self.panel.apply(v),
            Msg::Settings(v) => self.settings.apply(v),
            Msg::SafeMode(v) => self.safe_mode.apply(&v),
            Msg::Request(r) => self.request(r),
            Msg::Tray(e) => self.status.event(e),
            Msg::View(k, v) => {
                let bad = |e: serde_json::Error| tracing::error!(kind = k, error = %e, "뷰 모델 형식이 다르다");
                match k.as_str() {
                    SHEET_KIND => serde_json::from_value(v).map_or_else(bad, |v| self.sheets.apply(v)),
                    RUNNER_KIND => serde_json::from_value(v).map_or_else(bad, |v| self.status.runner(v)),
                    ACTIONS_KIND => {
                        let show = |v: x_viewmodel::sheet::ActionsVm| {
                            self.status.menu(v.clone());
                            self.panel.menu(v);
                        };
                        serde_json::from_value(v).map_or_else(bad, show);
                    }
                    VIEW_SHEET => serde_json::from_value(v).map_or_else(bad, |v| self.dialog.apply(v)),
                    VIEW_CHEATSHEET => serde_json::from_value(v).map_or_else(bad, |v| self.cheatsheet.apply(&v)),
                    "context" => self.context.apply(v),
                    "context_override" => serde_json::from_value(v).map_or_else(bad, |v| self.context.ask(&v)),
                    k if k.starts_with("archive_") => self.archive.apply(k, v),
                    k if k.starts_with("capture.") => self.capture.apply(k, v),
                    k if k.starts_with("overlay.") => self.overlay.apply(k, v),
                    k => tracing::debug!(kind = k, "Linux 셸에 아직 없는 화면"),
                }
            }
        }
    }

    fn request(&self, r: ShellRequest) {
        match r {
            ShellRequest::OpenUrl { url } => {
                gio::AppInfo::launch_default_for_uri_async(
                    &url,
                    None::<&gio::AppLaunchContext>,
                    None::<&gio::Cancellable>,
                    |r| {
                        if r.is_err() {
                            tracing::warn!("URL을 열 앱이 없다");
                        }
                    },
                );
            }
            // 줄로 바로 가는 공통 방법이 없어 파일만 연다.
            ShellRequest::EditFile { path, .. } => {
                let kind = gio::content_type_guess(Some(&path), None::<&[u8]>).0;
                let app = gio::AppInfo::default_for_type(&kind, false)
                    .or_else(|| gio::AppInfo::default_for_type("text/plain", false));
                let f = gio::File::for_path(&path);
                if app.is_none_or(|a| a.launch(&[f], None::<&gio::AppLaunchContext>).is_err()) {
                    tracing::warn!("편집기를 열지 못했다");
                }
            }
            ShellRequest::RevealFile { path } => {
                let f = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
                f.open_containing_folder(None::<&gtk::Window>, None::<&gio::Cancellable>, |r| {
                    if r.is_err() {
                        tracing::warn!("파일 관리자를 열지 못했다");
                    }
                });
            }
            // Linux에는 권한 설정 화면이 따로 없다. 안내는 X의 권한 화면에 있다.
            ShellRequest::OpenPermissionSettings { .. } | ShellRequest::RequestPermission { .. } => {
                self.core.invoke("settings.window.open", json!({"path": "permissions"}), Origin::Settings);
            }
            ShellRequest::SetTheme { theme } => {
                style::force(&theme);
                self.status.redraw();
            }
            ShellRequest::Quit | ShellRequest::QuitForGood => self.app.quit(),
            ShellRequest::Restart => {
                self.restart.set(true);
                self.app.quit();
            }
        }
    }
}

async fn pump(shell: std::rc::Weak<Shell>, mut rx: UnboundedReceiver<Msg>) {
    while let Some(m) = rx.next().await {
        let Some(me) = shell.upgrade() else { break };
        me.route(m);
    }
}
