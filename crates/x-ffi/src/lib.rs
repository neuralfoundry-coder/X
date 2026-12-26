//! 셸–코어 경계 (07 §8, ADR-004).
//!
//! 원칙:
//! - 뷰 모델을 민다: 코어 → 셸은 `ShellCallbacks::on_view(kind, json)` 하나다. `kind`는
//!   `palette`, `hud`, `status_items`, `panel`, `settings`, `safe_mode`, `request`.
//! - 의도를 받는다: 셸 → 코어 호출은 블로킹하지 않고 즉시 반환한다.
//! - 모든 진입점은 패닉을 잡아 경계를 넘지 않게 한다 (07 §5.4).
//!
//! 뷰 모델은 UniFFI 레코드 대신 JSON으로 넘긴다. 프레임당 한두 번 수준의 큰 단위 호출이라
//! 직렬화 비용이 예산 안이고, 세 셸이 같은 형식을 쓴다. (ADR-004 결정과의 차이는 문서에 기록)

mod alloc;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use x_agent_core::{Agent, AgentOptions};
use x_core::Origin;
use x_viewmodel::*;

uniffi::setup_scaffolding!();

pub mod capture;

/// 셸이 구현하는 콜백. 임의 스레드에서 불린다.
#[uniffi::export(callback_interface)]
pub trait ShellCallbacks: Send + Sync {
    fn on_view(&self, kind: String, json: String);
}

struct Sink(Box<dyn ShellCallbacks>);

impl Sink {
    fn send<T: serde::Serialize>(&self, kind: &str, vm: &T) {
        if let Ok(json) = serde_json::to_string(vm) {
            let _ = catch_unwind(AssertUnwindSafe(|| self.0.on_view(kind.to_string(), json)));
        }
    }
}

impl ShellSink for Sink {
    fn palette(&self, vm: PaletteVm) {
        self.send("palette", &vm)
    }
    fn hud(&self, vm: HudVm) {
        self.send("hud", &vm)
    }
    fn status_items(&self, vm: StatusItemsVm) {
        self.send("status_items", &vm)
    }
    fn panel(&self, vm: PanelVm) {
        self.send("panel", &vm)
    }
    fn settings(&self, vm: SettingsVm) {
        self.send("settings", &vm)
    }
    fn safe_mode(&self, vm: SafeModeVm) {
        self.send("safe_mode", &vm)
    }
    fn request(&self, request: ShellRequest) {
        self.send("request", &request)
    }
    fn view(&self, kind: &str, vm: serde_json::Value) {
        self.send(kind, &vm)
    }
}

fn origin(s: &str) -> Origin {
    match s {
        "hotkey" => Origin::Hotkey,
        "palette" => Origin::Palette,
        "panel" => Origin::Panel,
        "settings" => Origin::Settings,
        "hud" => Origin::Hud,
        "cli" => Origin::Cli,
        s if s.starts_with("url:") => Origin::Url(s[4..].to_string()),
        _ => Origin::Palette,
    }
}

#[cfg(target_os = "macos")]
fn platform() -> (x_pal::Platform, Option<Arc<dyn x_pal::Permissions>>) {
    (x_pal_macos::platform(), Some(Arc::new(x_pal_macos::MacPermissions)))
}

#[cfg(target_os = "windows")]
fn platform() -> (x_pal::Platform, Option<Arc<dyn x_pal::Permissions>>) {
    (x_pal_windows::platform(), None)
}

#[cfg(target_os = "linux")]
fn platform() -> (x_pal::Platform, Option<Arc<dyn x_pal::Permissions>>) {
    (x_pal_linux::platform(), None)
}

/// 로그 한 파일의 크기. 넘으면 시작할 때 `x.log.1`로 넘긴다.
const LOG_MAX: u64 = 5 * 1024 * 1024;

fn open_log() -> Option<std::fs::File> {
    let dir = x_config::Dirs::resolve().logs;
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("x.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_MAX) {
        let _ = std::fs::rename(&path, dir.join("x.log.1"));
    }
    std::fs::OpenOptions::new().create(true).append(true).open(path).ok()
}

/// 표준 오류와 로그 파일에 함께 쓴다. 진단 번들이 이 파일을 담는다 (FR-SET-100).
struct Tee(Option<Arc<std::sync::Mutex<std::fs::File>>>);

impl std::io::Write for Tee {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(b);
        if let Some(mut f) = self.0.as_ref().and_then(|f| f.lock().ok()) {
            let _ = f.write_all(b);
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 로그를 켜고 수준을 바꾸는 함수를 돌려준다. `X_LOG`가 있으면 설정보다 앞선다.
fn init_logging() -> Option<x_agent_core::LogLevelFn> {
    use tracing_subscriber::EnvFilter;
    let file = open_log().map(|f| Arc::new(std::sync::Mutex::new(f)));
    let from_env = EnvFilter::try_from_env("X_LOG").ok();
    let fixed = from_env.is_some();
    let builder = tracing_subscriber::fmt()
        .with_env_filter(from_env.unwrap_or_else(|| EnvFilter::new("info")))
        .with_ansi(false)
        .with_writer(move || Tee(file.clone()))
        .with_filter_reloading();
    let handle = builder.reload_handle();
    if builder.try_init().is_err() || fixed {
        return None;
    }
    Some(Arc::new(move |level: &str| {
        let _ = handle.reload(EnvFilter::new(level));
    }))
}

/// 셸이 그릴 때 바로 필요한 순수 계산. 입력이 잘못되면 빈 문자열.
#[uniffi::export]
pub fn shell_calc(op: String, json: String) -> String {
    let run = || {
        let v = serde_json::from_str(&json).ok()?;
        x_agent_core::shell_calc::run(&op, v).map(|v| v.to_string())
    };
    catch_unwind(AssertUnwindSafe(run)).ok().flatten().unwrap_or_default()
}

#[derive(uniffi::Object)]
pub struct XCore {
    agent: Option<Arc<Agent>>,
}

#[uniffi::export]
impl XCore {
    /// 에이전트를 띄운다. 실패하면 아무것도 하지 않는 객체를 돌려준다(셸이 죽지 않게).
    #[uniffi::constructor]
    pub fn new(callbacks: Box<dyn ShellCallbacks>, lang: String) -> Arc<Self> {
        let log_level = init_logging();
        x_core::accounting::enable_memory_tracking();
        let r = catch_unwind(AssertUnwindSafe(|| {
            let (platform, permissions) = platform();
            Agent::start(AgentOptions {
                paid_tiers: false,
                require_terms: true,
                platform,
                permissions,
                shell: Arc::new(Sink(callbacks)),
                system_lang: lang,
                dirs: None,
                control_api: true,
                watchdog: true,
                log_level,
            })
        }));
        let agent = match r {
            Ok(Ok(a)) => Some(a),
            Ok(Err(e)) => {
                tracing::error!(error = %e, "에이전트 시작 실패");
                None
            }
            Err(_) => {
                tracing::error!("에이전트 시작 중 패닉");
                None
            }
        };
        Arc::new(Self { agent })
    }

    pub fn invoke(&self, command: String, args_json: String, origin_name: String, confirmed: bool) {
        let Some(a) = &self.agent else { return };
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let args = serde_json::from_str(&args_json).unwrap_or(serde_json::json!({}));
            a.invoke(&command, args, origin(&origin_name), confirmed);
        }));
    }

    pub fn palette_intent(&self, json: String) {
        let Some(a) = &self.agent else { return };
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Ok(v) = serde_json::from_str(&json) {
                a.palette_intent(v);
            }
        }));
    }

    pub fn settings_intent(&self, json: String) {
        let Some(a) = &self.agent else { return };
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Ok(v) = serde_json::from_str(&json) {
                a.settings_intent(v);
            }
        }));
    }

    /// 모듈이 `on_view`로 띄운 화면의 의도.
    pub fn module_intent(&self, module: String, surface: String, json: String) {
        let Some(a) = &self.agent else { return };
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Ok(v) = serde_json::from_str(&json) {
                a.module_intent(&module, &surface, v);
            }
        }));
    }

    pub fn panel(&self, visible: bool) {
        let Some(a) = &self.agent else { return };
        let _ = catch_unwind(AssertUnwindSafe(|| a.panel(visible)));
    }

    pub fn status_json(&self) -> String {
        self.agent.as_ref().map(|a| a.status_json().to_string()).unwrap_or_else(|| "{}".into())
    }

    pub fn shutdown(&self) {
        if let Some(a) = &self.agent {
            let _ = catch_unwind(AssertUnwindSafe(|| a.shutdown()));
        }
    }
}
