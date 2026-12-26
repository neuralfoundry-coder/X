//! 설정 창 뷰 모델 (specs/11 §7). 스키마(기본값 + 범위)에서 자동으로 만든다 (FR-SET-054).

use std::sync::Arc;

use parking_lot::Mutex;
use x_config::{Source, Target};
use x_core::manager::ModuleState;
use x_core::{CommandId, Invocation, Origin, ProviderHit};
use x_i18n::LocalizedText;
use x_pal::Permission;
use x_viewmodel::*;

use crate::Agent;
use crate::rows::{info, row, run, section};

/// 사이드바 순서 (06 설정 창): 8개 모듈 | 자동화, 단축키, 확장 | 일반.
const NAV: &[(&str, &str, bool)] = &[
    ("general", "icon.settings", false),
    ("permissions", "icon.settings.permissions", false),
    ("launcher", "icon.launcher", true),
    ("window", "icon.window", false),
    ("menubar", "icon.menubar", false),
    ("archive", "icon.archive", false),
    ("monitor", "icon.monitor", false),
    ("power", "icon.power", false),
    ("input", "icon.input", false),
    ("capture", "icon.module.capture", false),
    ("automation", "icon.context", true),
    ("keymap", "icon.settings.keymap", false),
    ("extensions", "icon.settings.extensions", false),
    ("sync", "icon.settings.sync", true),
    ("updates", "icon.settings.updates", false),
    ("license", "icon.settings.license", false),
    ("storage", "icon.settings.storage", false),
    ("diagnostics", "icon.settings.diagnostics", false),
    ("receipt", "icon.settings.receipt", false),
    ("about", "icon.settings.about", false),
];

/// 코어 설정 키가 보이는 화면. 앞에서부터 맞는 것을 쓴다.
const HOMES: &[(&str, &str)] = &[
    ("settings.permissions", "permissions"),
    ("settings.backup", "sync"),
    ("settings.update", "updates"),
    ("settings.diagnostics", "diagnostics"),
    ("settings.extensions", "extensions"),
    ("settings.telemetry", "diagnostics"),
    ("settings", "general"),
    ("command", "general"),
    ("context", "automation"),
];

fn under(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix).is_some_and(|r| r.is_empty() || r.starts_with('.'))
}

/// 이 설정 키가 있는 화면. 모든 키는 어느 한 화면에 나온다 (FR-SET-054).
pub fn page_of(key: &str) -> String {
    let core = HOMES.iter().find(|(p, _)| under(key, p)).map(|(_, page)| page.to_string());
    core.unwrap_or_else(|| key.split('.').next().unwrap_or(key).into())
}

/// `x://settings/<경로>`가 가리키는 곳: (화면, 강조할 행, 검색어).
pub fn resolve(path: &str, known: impl Fn(&str) -> bool) -> (String, Option<String>, String) {
    let path = path.trim_matches('/');
    if let Some(q) = path.strip_prefix("search") {
        let q = q.trim_start_matches(['/', '?']).trim_start_matches("q=");
        return (String::new(), None, q.into());
    }
    let (first, rest) = path.split_once(['/', '.']).unwrap_or((path, ""));
    let page = NAV.iter().any(|(id, ..)| *id == first);
    if page && rest.is_empty() {
        return (first.into(), None, String::new());
    }
    if first == "keymap" {
        return (first.into(), Some(format!("keymap.{rest}")), String::new());
    }
    // 모듈 화면은 이름이 곧 구획이고, 일반 화면들은 전체 키를 받는다.
    let rest = rest.replace('/', ".");
    for key in [format!("{first}.{rest}"), rest.clone()] {
        if known(&key) {
            return (page_of(&key), Some(key), String::new());
        }
    }
    // 없는 경로는 가장 비슷한 것을 찾게 한다.
    let last = path.rsplit(['/', '.']).next().unwrap_or(path).replace('_', " ");
    (if page { first.into() } else { "general".into() }, None, last)
}

/// 값을 바꿔도 Pro가 아니면 쓰이지 않는 설정 (각 명세의 티어 표).
const PRO_KEYS: &[&str] = &[
    "capture.record.show_clicks",
    "capture.record.show_keys",
    "capture.record.webcam",
    "capture.record.webcam_corner",
    "capture.record.webcam_mirror",
    "capture.record.webcam_shape",
    "capture.record.webcam_size",
    "capture.redact",
    "capture.upload",
    "monitor.history.always_record",
    "power.charge.heat",
];

fn is_pro_key(key: &str) -> bool {
    PRO_KEYS.iter().any(|p| under(key, p))
}

/// 값을 바꿔 둔 Pro 설정의 이름. Pro가 아니면 멈춘다 (FR-SET-095).
pub(crate) fn pro_settings_in_use(a: &Agent) -> Vec<String> {
    let mut leaves = Vec::new();
    flatten("", &toml::Value::Table(a.config.effective_all()), &mut leaves);
    let changed = |k: &str| a.config.get_explain(k).is_some_and(|e| e.source != Source::Default);
    leaves.iter().filter(|(k, _)| is_pro_key(k) && changed(k)).map(|(k, _)| SettingsUi::label(a, k)).collect()
}

/// 설정 화면에 보이는 PAL 능력: 이름, 이것이 없으면 쓸모없는 설정, 상태.
fn caps_of(a: &Agent, page: &str) -> Vec<(&'static str, &'static [&'static str], x_pal::Capability)> {
    let p = &a.manager.env().platform;
    match page {
        "window" => vec![("windows", &["window"], p.windows.capabilities())],
        "input" => vec![
            ("input", &["input.default.scroll", "input.fullscreen", "input.safety"], a.input.capabilities()),
            ("pointer", &["input.default.pointer"], p.pointer.capabilities()),
        ],
        "launcher" => vec![
            ("apps", &["launcher.sources.apps"], p.apps.capabilities()),
            ("files", &["launcher.files", "launcher.sources.files"], p.files.capabilities()),
            ("clipboard", &["launcher.clipboard", "launcher.sources.clipboard"], p.clipboard.capabilities()),
        ],
        "power" => vec![("power", &["power.awake"], p.power.capabilities())],
        "monitor" => {
            vec![("processes", &["monitor.top_processes", "monitor.group_by_app"], p.processes.capabilities())]
        }
        "capture" => vec![("capture", &["capture"], p.capture.capabilities())],
        _ => vec![],
    }
}

/// 해결 버튼: 막힌 능력이 알려 준 시스템 설정을 연다 (FR-SET-055).
pub(crate) fn fix_capability(a: &Agent, name: &str) -> x_core::CmdResult {
    use x_pal::{Capability, Remedy};
    let all = NAV.iter().flat_map(|(page, ..)| caps_of(a, page));
    match all.into_iter().find(|c| c.0 == name).map(|c| c.2) {
        Some(Capability::Blocked { remedy: Remedy::ChangeSystemSetting(url), .. }) => {
            a.shell.request(ShellRequest::OpenUrl { url });
            Ok(x_core::Done::ok())
        }
        _ => Err(x_core::CommandError::failed("settings.status.nothing_to_fix")),
    }
}

/// 이 모듈이 오류로 내려간 이유. 재시도 한도를 넘겨 꺼진 것도 알린다 (FR-SET-105).
pub(crate) fn fault_of(a: &Agent, id: &str) -> Option<String> {
    let s = a.manager.statuses().into_iter().find(|m| m.id == id)?;
    let gave_up = s.state == ModuleState::Disabled && s.failures > x_core::manager::MAX_RETRIES;
    if s.state != ModuleState::Faulted && !gave_up {
        return None;
    }
    let key = if gave_up { "settings.fault.gave_up" } else { "settings.fault.reason" };
    Some(a.localizer.render(&LocalizedText::new(key).arg("error", s.last_error.unwrap_or_default())))
}

/// M1에 없는 모듈.
const LATER: &[&str] = &[];

/// 문자열 값의 선택지 (각 명세 §6).
fn options(key: &str) -> Option<&'static [&'static str]> {
    Some(match key {
        "settings.language" => &["system", "ko", "en", "ja", "zh-Hans", "zh-Hant", "de", "fr", "es"],
        "settings.update.channel" => &["stable", "beta"],
        "settings.theme" => &["system", "light", "dark"],
        "settings.diagnostics.log_level" => &["error", "warn", "info", "debug"],
        "command.key_mode" => &["physical", "character"],
        "launcher.palette.display" => &["active-window", "pointer"],
        "launcher.clipboard.default_action" => &["paste", "copy"],
        "window.drag.native" => &["ask", "x", "os"],
        "window.drag.zone_modifier" => &["shift", "alt", "ctrl", "cmd"],
        "window.drag.edges.corners" => &["quarters", "none"],
        "window.drag.edges.top" | "window.drag.edges.bottom" => {
            &["maximize", "almost-maximize", "thirds", "top-half", "bottom-half", "none"]
        }
        "window.drag.edges.left" => &["left-half", "first-third", "first-two-thirds", "maximize", "none"],
        "window.drag.edges.right" => &["right-half", "last-third", "last-two-thirds", "maximize", "none"],
        "window.preview.motion" => &["system", "full", "reduced"],
        "input.fullscreen" => &["keep", "off"],
        "input.safety.bypass" => &["both-shift-esc", "esc-x5"],
        "input.default.scroll.direction" | "input.default.scroll.direction_horizontal" => {
            &["system", "natural", "standard"]
        }
        "input.default.scroll.easing" => &["expo-out", "cubic-out", "quad-out", "linear"],
        "input.default.pointer.acceleration" => &["system", "on", "off", "curve"],
        k if k.starts_with("input.default.scroll.modifier.") => &["none", "horizontal", "zoom"],
        "monitor.interval" => &["1s", "2s", "5s", "10s"],
        "monitor.widgets.layout" => &["separate", "combined"],
        "capture.format" => &["png", "jpeg", "webp"],
        "capture.scale" | "capture.record.scale" => &["native", "1x"],
        "capture.area.confirm" => &["release", "adjust"],
        "capture.area.snap" => &["off", "window", "element"],
        "capture.area.color_format" => &["hex", "rgb", "hsl"],
        "capture.thumbnail.corner" | "capture.record.webcam_corner" => {
            &["bottom-right", "bottom-left", "top-right", "top-left"]
        }
        "capture.record.format" => &["mp4", "gif"],
        "capture.record.codec" => &["h264", "hevc"],
        "capture.record.webcam_shape" => &["circle", "rounded"],
        "capture.redact.style" => &["fill", "pixelate", "blur"],
        "monitor.panel_interval" => &["1s", "2s"],
        "monitor.runner.character" => &["default", "tumble", "hopper", "orbit"],
        "monitor.runner.source" => &["cpu", "gpu", "memory"],
        "menubar.mode" => &["simple", "sections"],
        "menubar.new_item_section" => &["shown", "hidden"],
        "menubar.own.icon" => &["default", "none"],
        "menubar.reveal.always_hidden_modifier" => &["alt", "shift", "none"],
        "menubar.bar.use" => &["notch", "always", "never"],
        "menubar.appearance.shape" => &["full", "split", "rounded"],
        k if k.starts_with("monitor.widgets.") && k.ends_with(".style") => &["text", "bar", "sparkline"],
        "archive.open_action" => &["smart", "browse", "here"],
        "archive.extract.conflict" => &["ask", "overwrite", "skip", "rename"],
        "archive.extract.normalize" => &["auto", "nfc", "nfd", "keep"],
        "archive.create.format" => &["zip", "7z", "tar", "tar.gz", "tar.bz2", "tar.xz", "tar.zst", "tar.lz4"],
        "archive.create.preset" => &["store", "fast", "normal", "max"],
        "archive.create.normalize" => &["nfc", "keep"],
        _ => return None,
    })
}

/// 기본값에 있는 키의 선택지 전부. JSON Schema에 쓴다.
pub(crate) fn choices(defaults: &toml::Table) -> std::collections::HashMap<String, Vec<String>> {
    let mut leaves = Vec::new();
    flatten("", &toml::Value::Table(defaults.clone()), &mut leaves);
    leaves
        .into_iter()
        .filter_map(|(k, _)| options(&k).map(|o| (k.clone(), o.iter().map(|s| s.to_string()).collect())))
        .collect()
}

#[derive(Default)]
pub struct SettingsUi {
    st: Mutex<St>,
}

#[derive(Default)]
struct St {
    visible: bool,
    page: String,
    search: String,
    /// 강조할 행. 한 번 그리면 지운다.
    highlight: Option<String>,
    /// 이미 알린 설정 파일 오류. 고치면 빠지므로 다시 생기면 다시 알린다.
    announced: std::collections::HashSet<i64>,
}

fn flatten(prefix: &str, v: &toml::Value, out: &mut Vec<(String, toml::Value)>) {
    match v {
        toml::Value::Table(t) => {
            for (k, v) in t {
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten(&key, v, out);
            }
        }
        toml::Value::Array(a) if a.iter().any(|x| x.is_table()) => {}
        _ => out.push((prefix.to_string(), v.clone())),
    }
}

/// 셸이 직접 그리는 문구 (`settings.ui.*`). 셸에는 문구를 두지 않는다.
pub(crate) fn shell_labels(a: &Agent, keys: &[&str]) -> std::collections::BTreeMap<String, String> {
    keys.iter().map(|k| (k.to_string(), a.localizer.text(&format!("settings.ui.{k}")))).collect()
}

const CYCLE_KEY: &str = "menubar.own.cycle_seconds";

/// 이 빌드에 있는 화면. 라이선스를 나누지 않으면 그 화면은 없다 (ADR-014).
fn nav(a: &Agent) -> impl Iterator<Item = &'static (&'static str, &'static str, bool)> + use<> {
    let paid = a.cloud.paid_tiers;
    NAV.iter().filter(move |n| paid || n.0 != "license")
}

impl SettingsUi {
    pub fn open(&self, a: &Arc<Agent>, path: Option<&str>) {
        let to = path.filter(|p| !p.is_empty()).map(|p| {
            let known = |k: &str| a.config.get(k).is_some_and(|v| !v.is_table());
            resolve(p, known)
        });
        {
            let mut s = self.st.lock();
            s.visible = true;
            if let Some((page, highlight, search)) = to {
                if !page.is_empty() {
                    s.page = page;
                }
                (s.highlight, s.search) = (highlight, search);
            }
            if s.page.is_empty() {
                s.page = "general".into();
            }
        }
        self.push(a);
    }

    pub fn refresh(&self, a: &Arc<Agent>) {
        if self.st.lock().visible {
            self.push(a);
        }
    }

    pub async fn intent(&self, a: &Arc<Agent>, json: serde_json::Value) {
        let Ok(intent) = serde_json::from_value::<SettingsIntent>(json) else { return };
        match intent {
            SettingsIntent::Navigate { page } => {
                self.st.lock().search.clear();
                return self.open(a, Some(&page));
            }
            SettingsIntent::Search { text } => self.st.lock().search = text,
            SettingsIntent::SetValue { key, toml_value } => {
                if let Some(t) = key.strip_prefix("trust:") {
                    // 허용은 HUD에서만 하고 여기서는 철회만 한다.
                    if let (Some((kind, rest)), "false") = (t.split_once(':'), toml_value.trim())
                        && let Some((source, command)) = rest.rsplit_once(':')
                    {
                        a.db.trust_remove(kind, source, command);
                        if let Some(e) = a.context.engine() {
                            e.recheck();
                        }
                    }
                } else if key == "power.charge.allow_below_80" && toml_value.trim() == "true" {
                    // 헬퍼 허용까지 이어져야 하므로 배터리 화면의 스위치와 같은 길로 켠다 (FR-PWR-042).
                    let args = serde_json::json!({ "id": "below-80", "value": "true" });
                    let _ = a.invoke_async("power.view.intent", args, x_core::Origin::Settings, false).await;
                } else if key == "shortcut-set" {
                    let name = crate::rows::literal(&toml_value).and_then(|v| v.as_str().map(String::from));
                    match crate::import::apply_set(a, &name.unwrap_or_default()).await {
                        Ok(_) => {}
                        Err(e) => a.hud.show(&x_core::Feedback::warning("icon.warning", e.message())),
                    }
                } else if key == "config-dir" {
                    let to = crate::rows::literal(&toml_value).and_then(|v| v.as_str().map(String::from));
                    if let Err(e) = crate::data::move_config(a, &to.unwrap_or_default()) {
                        a.hud.show(&x_core::Feedback::warning("icon.warning", e));
                    }
                } else if crate::cloud::set_value(a, &key, &toml_value).await
                    || crate::keymap_page::set_value(a, &key, &toml_value).await
                    || crate::app_control::set_value(a, &key)
                    || crate::extensions::set_value(a, &key, &toml_value)
                    || crate::compat::set_value(a, &key, &toml_value).await
                {
                    // 그 화면이 처리했다.
                } else if key.starts_with("storage.") {
                    crate::data::ask_clear(a, key.trim_start_matches("storage."));
                } else if crate::input_page::set_value(a, &key, &toml_value).await {
                    // 입력 페이지의 장치·스킴 행이다.
                } else if let Some((module, key)) = key.strip_prefix("module:").and_then(|k| k.split_once(':')) {
                    // 모듈이 `ui.settings.<모듈>`로 내놓은 행은 그 모듈이 처리한다.
                    let value: toml::Value = toml::from_str::<toml::Table>(&format!("v = {toml_value}"))
                        .ok()
                        .and_then(|mut t| t.remove("v"))
                        .unwrap_or(toml::Value::String(toml_value.clone()));
                    let intent = serde_json::json!({ "key": key, "value": value });
                    if let Err(e) = a.manager.intent(module, "settings", intent).await {
                        a.hud.show(&x_core::Feedback::warning("icon.warning", e.message()));
                    }
                } else if let Some(cmd) = key.strip_prefix("keymap.") {
                    let v = toml_value.trim().trim_matches('"').to_string();
                    if let Err(e) = write_binding(a, cmd, &v) {
                        tracing::warn!(error = %e, "단축키 저장 실패");
                    }
                    a.apply_keymap();
                } else if a.context.ui.ask_override(a, &key, &toml_value) {
                    // 프로필이 정한 값이다. 어디에 쓸지 묻고 답을 기다린다 (FR-CTX-047).
                } else {
                    // 이 기기의 값이 있으면 그것을 고쳐야 화면에 보이는 값이 바뀐다.
                    let local = a.config.get_explain(&key).is_some_and(|e| e.source == Source::Local);
                    let target = if local { Target::Local } else { Target::Config };
                    match a.config.set(&key, &toml_value, target) {
                        Ok(change) => a.on_config_change(change).await,
                        Err(e) => a.hud.show(&x_core::Feedback::warning("icon.warning", e.message())),
                    }
                }
            }
            SettingsIntent::ResetKey { key } => {
                if let Some(cmd) = key.strip_prefix("keymap.") {
                    let _ = remove_binding(a, cmd);
                    a.apply_keymap();
                } else {
                    for t in [Target::Local, Target::Config] {
                        if let Ok(change) = a.config.reset_key(&key, t) {
                            a.on_config_change(change).await;
                        }
                    }
                }
            }
            SettingsIntent::SetLocal { key, local } => set_local(a, &key, local).await,
            SettingsIntent::RevealKey { key } => {
                let args = serde_json::json!({ "key": key });
                let _ = a.invoke_async("settings.config.edit", args, x_core::Origin::Settings, false).await;
            }
            SettingsIntent::ResetSection { section } => {
                // 확인을 받아야 하므로 커맨드로 부른다. 확인 버튼은 HUD에 뜬다.
                let inv = x_core::Invocation::new("settings.config.reset", x_core::Origin::Settings)
                    .with_arg("section", x_core::ArgValue::Str(section));
                let _ = a.dispatcher.run(inv).await;
            }
            SettingsIntent::SetModuleEnabled { module, enabled } => {
                crate::conflicts::switch_module(a, &module, enabled).await;
            }
            SettingsIntent::RevealConfig => {
                a.shell.request(ShellRequest::RevealFile {
                    path: a.config.file_path(x_config::ConfigFile::Config).display().to_string(),
                });
            }
            SettingsIntent::RecordShortcut { on } => return a.set_recording(on),
            SettingsIntent::Close => {
                a.set_recording(false);
                self.st.lock().visible = false;
                return;
            }
        }
        self.push(a);
    }

    /// 설정 화면에 이름이 필요한 문구 키: 기본값이 있는 모든 설정과 그 선택지 (FR-SET-051, 120).
    #[doc(hidden)]
    pub fn label_keys() -> Vec<String> {
        let defaults: toml::Value = toml::from_str(include_str!("defaults.toml")).expect("기본값");
        let mut flat = Vec::new();
        flatten("", &defaults, &mut flat);
        // 모듈 스위치는 모듈 이름을 쓴다.
        flat.retain(|(k, _)| k != "schema" && !(k.ends_with(".enabled") && k.matches('.').count() == 1));
        let mut out: Vec<_> = flat.iter().map(|(k, _)| format!("settings.key.{k}")).collect();
        out.extend(flat.iter().filter_map(|(k, _)| options(k)).flatten().map(|o| format!("settings.option.{o}")));
        out
    }

    fn label(a: &Agent, key: &str) -> String {
        let lk = format!("settings.key.{key}");
        let t = a.localizer.text(&lk);
        if t != lk {
            return t;
        }
        // 사전에 없으면 키 마지막 마디를 읽기 좋게 (문자열을 지어내지 않고 키를 보여준다).
        key.rsplit('.').next().unwrap_or(key).replace('_', " ")
    }

    fn source_label(a: &Agent, s: Source) -> String {
        a.localizer.text(match s {
            Source::Default => "settings.source.default",
            Source::File => "settings.source.file",
            Source::OsOverride => "settings.source.os",
            Source::Local => "settings.source.local",
            Source::Profile => "settings.source.profile",
            Source::Session => "settings.source.session",
        })
    }

    /// 값의 출처. 프로필이 정했으면 어느 프로필인지와 기본 설정 값을 함께 보인다 (FR-CTX-045).
    fn source_text(a: &Agent, e: Option<&x_config::Explain>) -> String {
        let Some(e) = e else { return Self::source_label(a, Source::Default) };
        let Some(p) = e.layers.iter().rev().find_map(|l| l.profile.as_ref()) else {
            return Self::source_label(a, e.source);
        };
        let base = e.layers.iter().rev().find(|l| !matches!(l.source, Source::Profile | Source::Session));
        let key = if e.source == Source::Session { "settings.source.pinned" } else { "settings.source.profile_named" };
        let base = base.map(|l| l.value.to_string()).unwrap_or_default();
        a.localizer.render(&LocalizedText::new(key).arg("profile", &p.1).arg("value", base))
    }

    fn row(a: &Agent, key: &str, value: &toml::Value) -> SettingRowVm {
        let explain = a.config.get_explain(key);
        let default = explain.as_ref().and_then(|e| e.default.clone());
        let source = explain.as_ref().map(|e| e.source).unwrap_or(Source::Default);
        let range = crate::config_ranges().get(key).copied();
        let control = match (value, options(key)) {
            (toml::Value::Boolean(b), _) => ControlVm::Toggle { on: *b },
            (toml::Value::Integer(i), _) => ControlVm::Number {
                value: *i as f64,
                min: range.map(|r| r.0).unwrap_or(0.0),
                max: range.map(|r| r.1).unwrap_or(100_000.0),
                step: 1.0,
                unit: if key == CYCLE_KEY { a.localizer.text("settings.unit.seconds") } else { String::new() },
            },
            (toml::Value::Float(f), _) => ControlVm::Number {
                value: *f,
                min: range.map(|r| r.0).unwrap_or(0.0),
                max: range.map(|r| r.1).unwrap_or(100_000.0),
                step: if key == CYCLE_KEY { 0.5 } else { 0.1 },
                unit: if key == CYCLE_KEY { a.localizer.text("settings.unit.seconds") } else { String::new() },
            },
            (toml::Value::String(s), Some(opts)) => ControlVm::Choice {
                value: s.clone(),
                options: opts
                    .iter()
                    .map(|o| {
                        let k = format!("settings.option.{o}");
                        let t = a.localizer.text(&k);
                        (o.to_string(), if t == k { o.to_string() } else { t })
                    })
                    .collect(),
            },
            (toml::Value::String(s), None) => ControlVm::Text { value: s.clone() },
            // 표의 목록(구역 세트, 규칙)은 글자로 고치면 깨지므로 보여 주기만 한다.
            (toml::Value::Array(arr), _) if arr.iter().any(|v| v.is_table()) => {
                ControlVm::Info { value: arr.len().to_string() }
            }
            (toml::Value::Array(arr), _) => ControlVm::List {
                values: arr.iter().map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).collect(),
                options: if key == "menubar.own.cycle_items" { crate::menubar_host::cycle_options(a) } else { vec![] },
            },
            (other, _) => ControlVm::Info { value: other.to_string() },
        };
        let error = a.config.issues().into_iter().find(|i| i.key.as_deref() == Some(key));
        let base = (!matches!(source, Source::Default | Source::File)).then(|| {
            let mut layers = explain.iter().flat_map(|e| &e.layers);
            let v = layers.rfind(|l| l.source == Source::File).map(|l| &l.value).or(default.as_ref());
            v.map(|v| v.to_string()).unwrap_or_default()
        });
        let show_key = a.config.get("settings.show_config_keys").and_then(|v| v.as_bool()).unwrap_or(false);
        // 흔한 출처는 말하지 않는다. 다른 층이 정한 값만 알린다 (FR-SET-060).
        let plain = matches!(source, Source::Default | Source::File) && !show_key;
        let pro = a.cloud.paid_tiers && is_pro_key(key);
        SettingRowVm {
            key: key.to_string(),
            label: Self::label(a, key),
            description: Self::describe(a, key),
            control,
            modified: source != Source::Default && default.as_ref() != Some(value),
            source: if plain { String::new() } else { Self::source_text(a, explain.as_ref()) },
            show_key,
            disabled_reason: (pro && !a.is_pro()).then(|| a.localizer.text("sync.needs_pro")),
            pro,
            local: Some(source == Source::Local),
            base,
            error: error.map(|i| a.localizer.render(&i.message)),
        }
    }

    fn describe(a: &Agent, key: &str) -> String {
        let k = format!("settings.desc.{key}");
        let d = a.localizer.text(&k);
        if d == k { String::new() } else { d }
    }

    /// 이 화면에 나오는 설정 키들을 하위 표별로 묶는다.
    fn config_sections(a: &Arc<Agent>, page: &str) -> Vec<SettingSectionVm> {
        let mut leaves = Vec::new();
        flatten("", &toml::Value::Table(a.config.effective_all()), &mut leaves);
        let mut groups: Vec<(String, Vec<SettingRowVm>)> = Vec::new();
        // 이 기기가 지원하지 않는 것의 설정은 이유와 함께 막는다 (FR-SET-055).
        let caps = caps_of(a, page);
        let missing = |k: &str| {
            caps.iter().filter(|c| c.1.iter().any(|p| under(k, p))).find_map(|c| match &c.2 {
                x_pal::Capability::Unsupported { reason } => Some(a.localizer.render(reason)),
                _ => None,
            })
        };
        for (k, v) in leaves {
            // 켜기는 화면 위의 스위치다.
            if page_of(&k) != page || !k.contains('.') || k.matches('.').count() == 1 && k.ends_with(".enabled") {
                continue;
            }
            let group = k.rsplit_once('.').map(|(g, _)| g.to_string()).unwrap_or_default();
            let mut row = Self::row(a, &k, &v);
            row.disabled_reason = missing(&k).or(row.disabled_reason);
            match groups.iter_mut().find(|(g, _)| *g == group) {
                Some((_, rows)) => rows.push(row),
                None => groups.push((group, vec![row])),
            }
        }
        groups
            .into_iter()
            .map(|(g, rows)| {
                let key = format!("settings.section.{g}");
                let t = a.localizer.text(&key);
                let title = match g.split_once('.') {
                    _ if t != key => t,
                    None => a.localizer.render(&LocalizedText::new(format!("module.{g}.title"))),
                    Some((_, rest)) => rest.replace('.', " · "),
                };
                SettingSectionVm { title, rows }
            })
            .collect()
    }

    fn module_page(a: &Arc<Agent>, id: &str) -> SettingsPageVm {
        let title = a.localizer.render(&LocalizedText::new(format!("module.{id}.title")));
        if LATER.contains(&id) {
            return SettingsPageVm {
                id: id.into(),
                title,
                availability: vec![AvailabilityVm {
                    status: a.localizer.text("settings.status.later"),
                    reason: a.localizer.text("settings.status.later_reason"),
                    ..Default::default()
                }],
                ..Default::default()
            };
        }
        let mut sections = Self::config_sections(a, id);
        if id == "power" {
            // 자주 바꾸는 충전을 앞에 두고, 잔량과 온도를 보며 고르는 화면으로 바로 간다.
            let t = |k: &str| a.localizer.text(k);
            let title = t("settings.section.power.charge");
            sections.sort_by_key(|s| s.title.starts_with(&t("settings.section.power.awake")));
            if let Some(s) = sections.iter_mut().find(|s| s.title == title) {
                let desc = t("cmd.power.battery.show.desc");
                let label = t("cmd.power.battery.show.title");
                s.rows.sort_by_key(|r| {
                    let first = ["power.charge.enabled", "power.charge.limit", "power.charge.allow_below_80"];
                    first.iter().position(|k| *k == r.key).unwrap_or(first.len())
                });
                s.rows.insert(0, run("power.battery.show", serde_json::json!({}), label, desc, t("settings.open")));
            }
        }
        if id == "input" {
            // 가장 많이 찾는 것을 맨 위에 둔다: 마우스 휠만 반대로.
            let first = a.localizer.text("settings.section.input.reverse");
            sections.sort_by_key(|s| s.title != first);
            sections.extend(crate::input_page::sections(a));
        }
        if id == "window" {
            sections.push(SettingSectionVm {
                title: String::new(),
                rows: vec![crate::setup::set_row(a), crate::keymap_page::window_radial_row(a)],
            });
        }
        // 설정 값이 아닌 목록(저장한 배치 등)은 모듈이 신호로 내놓는다.
        if let Some(v) = a.manager.env().bus.get(&format!("ui.settings.{id}"))
            && let Ok(mut own) = serde_json::from_value::<Vec<SettingSectionVm>>(v)
        {
            sections.append(&mut own);
        }
        if id == "archive" {
            // 형식마다 고르는 창은 커맨드가 띄운다 (FR-ARC-081). 온보딩도 같은 커맨드를 쓴다.
            sections.push(SettingSectionVm {
                title: a.localizer.text("settings.section.archive.association"),
                rows: vec![SettingRowVm {
                    key: "archive.association".into(),
                    label: a.localizer.text("cmd.archive.association.set.title"),
                    description: a.localizer.text("cmd.archive.association.set.desc"),
                    control: ControlVm::Button {
                        label: a.localizer.text("archive.association.choose"),
                        command: Some("archive.association.set".into()),
                        args_json: String::new(),
                        destructive: false,
                    },
                    modified: false,
                    source: String::new(),
                    show_key: false,
                    disabled_reason: None,
                    pro: false,
                    local: None,
                    base: None,
                    error: None,
                }],
            });
        }
        if id == "menubar" {
            // "X 항목"을 맨 앞에 둔다: 모든 모듈의 위젯을 한 목록으로 켜고 끈다 (FR-MNB-002).
            let own_title = a.localizer.text("settings.section.menubar.own");
            let at = sections.iter().position(|s| s.title == own_title);
            let mut own = at.map(|i| sections.remove(i)).unwrap_or(SettingSectionVm { title: own_title, rows: vec![] });
            for k in crate::menubar_host::widget_keys(a) {
                if let Some(v) = a.config.get(&k) {
                    own.rows.push(Self::row(a, &k, &v));
                }
            }
            // 구획 이름이 모듈 이름과 같은 것은 `[menubar]` 바로 아래 값이다.
            if let Some(s) = sections.iter_mut().find(|s| s.title == title) {
                s.title = a.localizer.text("settings.section.menubar.others");
            }
            sections.insert(0, own);
            sections.push(crate::menubar_host::data_section(a));
        }
        sections.extend(crate::compat::sections(a, id));
        let state = a.manager.state(id);
        let usage = a.manager.env().accounting.snapshot().get(id).copied().unwrap_or_default();
        let up = (x_core::unix_now() - a.started_at).max(60) as f64 / 60.0;
        let memory = if x_core::accounting::memory_tracking() {
            crate::rows::bytes(usage.memory_bytes)
        } else {
            a.localizer.text("settings.usage_unknown")
        };
        let usage_line = state
            .map(|s| {
                a.localizer.render(
                    &LocalizedText::new("settings.usage")
                        .arg("state", a.localizer.text(&format!("settings.state.{}", s.as_str())))
                        .arg("cpu", usage.handler_ns / 1_000_000)
                        .arg("calls", usage.invocations)
                        .arg("memory", memory)
                        .arg("wakeups", format!("{:.1}", usage.wakeups as f64 / up)),
                )
            })
            .unwrap_or_default();
        if id != "automation" {
            let t = |k: &str| a.localizer.text(k);
            let to = serde_json::json!({ "path": "receipt" });
            let desc = t("settings.receipt.about");
            let more = run("settings.window.open", to, t("module.receipt.title"), desc, t("settings.receipt.more"));
            // 요약은 머리글에 있다. 자세히 보는 자리는 설정을 가리지 않게 맨 아래에 둔다.
            sections.push(section("", vec![more]));
        }
        let mut availability = Vec::new();
        if let Some(reason) = fault_of(a, id) {
            availability.push(AvailabilityVm {
                ok: false,
                status: a.localizer.text("settings.state.faulted"),
                reason,
                remedy_label: Some(a.localizer.text("settings.fault.retry")),
                remedy_command: Some("settings.module.enable".into()),
                remedy_args: serde_json::json!({ "module": id }).to_string(),
            });
        }
        let caps = caps_of(a, id);
        let summary = summary(a, &caps.iter().map(|c| &c.2).collect::<Vec<_>>());
        for (name, _, c) in caps {
            availability.push(cap_vm(a, name, c));
        }
        if id == "menubar" {
            availability = crate::menubar_host::availability(a);
        }
        if id == "input" && a.input.bypassed() {
            availability.push(AvailabilityVm {
                ok: false,
                status: a.localizer.text("input.bypass.badge"),
                reason: a.localizer.text("input.bypass.hud"),
                remedy_label: Some(a.localizer.text("input.bypass.resume")),
                remedy_command: Some("input.transform.resume".into()),
                remedy_args: "{}".into(),
            });
        }
        if id == "automation" {
            let (rules, paused) = a.context.engine().map(|e| (e.rules().len(), e.is_paused())).unwrap_or_default();
            availability.push(AvailabilityVm {
                ok: !paused,
                status: a.localizer.text(if paused { "context.engine.paused" } else { "settings.status.available" }),
                reason: a.localizer.render(&LocalizedText::new("context.settings.summary").arg("count", rules)),
                remedy_label: Some(a.localizer.text("context.settings.open")),
                remedy_command: Some("context.rule.edit".into()),
                ..Default::default()
            });
        }
        SettingsPageVm {
            id: id.into(),
            title,
            module_enabled: (id != "automation").then(|| a.manager.is_enabled(id)),
            usage: usage_line,
            sections,
            availability,
            errors: errors_of(a, id),
            error_args: error_args(a, id),
            error_open: a.localizer.text("settings.error.open"),
            summary,
            ..Default::default()
        }
    }

    /// 미리 허용한 호출의 목록. 끄면 철회한다 (specs/10 §8.6).
    fn trust_section(a: &Arc<Agent>) -> Option<SettingSectionVm> {
        let rows: Vec<_> =
            a.db.trust_list()
                .into_iter()
                .map(|(kind, source, command)| {
                    // 규칙의 출처에는 인자의 지문이 붙어 있다. 이름만 보인다.
                    let who = source.split('#').next().unwrap_or_default().to_string();
                    let title = a.dispatcher.registry().get(&CommandId::new(&command)).map(|e| e.spec.title.clone());
                    SettingRowVm {
                        key: format!("trust:{kind}:{source}:{command}"),
                        label: title.map(|t| a.localizer.render(&t)).unwrap_or_else(|| command.clone()),
                        description: command,
                        control: ControlVm::Toggle { on: true },
                        source: a
                            .localizer
                            .render(&LocalizedText::new(format!("command.trust.kind.{kind}")).arg("source", who)),
                        ..Default::default()
                    }
                })
                .collect();
        (!rows.is_empty()).then(|| SettingSectionVm { title: a.localizer.text("command.trust.section"), rows })
    }

    /// 모든 권한의 상태, 쓰는 기능, 시스템 설정 바로가기 (FR-SET-030, 033).
    fn permissions_page(a: &Arc<Agent>) -> SettingsPageVm {
        let needed = crate::perms::needed(a);
        let rows = needed.iter().map(|(p, m)| crate::perms::settings_card(a, *p, m)).collect();
        let mut sections = vec![SettingSectionVm { title: String::new(), rows }];
        sections.extend(crate::app_control::sections(a));
        let others = [
            Permission::Accessibility,
            Permission::InputMonitoring,
            Permission::ScreenRecording,
            Permission::FullDiskAccess,
            Permission::Automation,
            Permission::Notifications,
            Permission::Location,
        ];
        let rows: Vec<_> = others
            .into_iter()
            .filter(|p| !needed.iter().any(|(n, _)| n == p))
            .map(|p| crate::perms::settings_card(a, p, &[]))
            .collect();
        sections.push(SettingSectionVm { title: a.localizer.text("settings.permissions.others"), rows });
        sections.extend(Self::config_sections(a, "permissions"));
        sections.extend(Self::trust_section(a));
        Self::plain(a, "permissions", sections)
    }

    /// 모듈이 아닌 화면.
    fn plain(a: &Arc<Agent>, id: &str, sections: Vec<SettingSectionVm>) -> SettingsPageVm {
        SettingsPageVm {
            id: id.into(),
            title: a.localizer.text(&format!("module.{id}.title")),
            sections,
            errors: errors_of(a, id),
            error_args: error_args(a, id),
            error_open: a.localizer.text("settings.error.open"),
            ..Default::default()
        }
    }

    fn general_page(a: &Arc<Agent>) -> SettingsPageVm {
        let t = |k: &str| a.localizer.text(k);
        let mut sections = Self::config_sections(a, "general");
        // 메뉴바에 늘 보이는 것이라 첫 화면의 맨 위에서 바로 바꾼다 (FR-MNB-007).
        let icon = ["menubar.own.cycle", CYCLE_KEY, "menubar.own.cycle_items"];
        let icon = icon.into_iter().filter_map(|k| a.config.get(k).map(|v| Self::row(a, k, &v))).collect();
        // 커맨드 설정보다 언어와 시작 방식을 먼저 본다.
        let first = t("settings.section.settings");
        sections.sort_by_key(|s| s.title != first);
        sections.insert(0, section(t("settings.section.menubar.cycle"), icon));
        let go =
            |id: &str, k: &str| run(id, serde_json::json!({}), t(&format!("cmd.{id}.title")), t(k), t("settings.open"));
        sections.push(section(
            t("settings.section.setup"),
            vec![
                go("settings.onboarding.start", "cmd.settings.onboarding.start.desc"),
                go("settings.import.start", "cmd.settings.import.start.desc"),
                go("settings.config.reset", "cmd.settings.config.reset.desc"),
                go("settings.app.uninstall", "cmd.settings.app.uninstall.desc"),
            ],
        ));
        Self::plain(a, "general", sections)
    }

    fn sync_page(a: &Arc<Agent>) -> SettingsPageVm {
        let t = |k: &str| a.localizer.text(k);
        let mut sections = crate::cloud::sync_sections(a);
        let dir = a.dirs.config.display().to_string();
        let folder = ControlVm::Text { value: dir.clone() };
        let managed = crate::data::managed_elsewhere(&a.dirs.config);
        let desc = t(if managed { "settings.folder.managed" } else { "settings.folder.desc" });
        sections.push(section(
            t("settings.folder.title"),
            vec![row("config-dir", t("settings.folder.label"), desc, folder)],
        ));
        let copies = a.config.conflict_copies();
        if !copies.is_empty() {
            let rows = copies
                .iter()
                .map(|(c, o)| run("settings.backup.conflicts", serde_json::json!({}), c, o, t("copy.review")));
            sections.push(section(t("copy.title"), rows.collect()));
        }
        let go = |id: &str| {
            run(
                id,
                serde_json::json!({}),
                t(&format!("cmd.{id}.title")),
                t(&format!("cmd.{id}.desc")),
                t("settings.open"),
            )
        };
        sections.push(section(
            t("settings.section.backup"),
            vec![go("settings.backup.restore"), go("settings.bundle.export"), go("settings.bundle.import")],
        ));
        sections.extend(Self::config_sections(a, "sync"));
        Self::plain(a, "sync", sections)
    }

    fn updates_page(a: &Arc<Agent>) -> SettingsPageVm {
        let mut sections = crate::cloud::update_sections(a);
        if let Some(n) = a.whats_new() {
            let title = a.localizer.render(&LocalizedText::new("update.updated").arg("version", &n.version));
            sections.insert(0, section(title, n.notes.lines().map(|l| info(l, "")).collect()));
        }
        sections.push(crate::compat::update_section(a));
        sections.extend(Self::config_sections(a, "updates"));
        Self::plain(a, "updates", sections)
    }

    fn diagnostics_page(a: &Arc<Agent>) -> SettingsPageVm {
        let t = |k: &str| a.localizer.text(k);
        let mut sections = Self::config_sections(a, "diagnostics");
        let go = |id: &str| {
            run(
                id,
                serde_json::json!({}),
                t(&format!("cmd.{id}.title")),
                t(&format!("cmd.{id}.desc")),
                t("settings.open"),
            )
        };
        sections.push(section("", vec![go("settings.diagnostics.export"), go("settings.safe-mode.enter")]));
        Self::plain(a, "diagnostics", sections)
    }

    /// 전체 모듈의 리소스 영수증 (FR-SET-057).
    fn receipt_page(a: &Arc<Agent>) -> SettingsPageVm {
        let up = (x_core::unix_now() - a.started_at).max(60) as f64 / 60.0;
        let rows = a
            .manager
            .manifests()
            .iter()
            .map(|m| {
                let u = a.manager.env().accounting.get(m.id);
                let v = LocalizedText::new("settings.receipt.line")
                    .arg("cpu", u.handler_ns / 1_000_000)
                    .arg("wakeups", format!("{:.1}", u.wakeups as f64 / up))
                    .arg("calls", u.invocations)
                    .arg("tasks", u.tasks_spawned);
                let state = a.manager.state(m.id).map(|s| s.as_str()).unwrap_or("active");
                SettingRowVm {
                    description: a.localizer.text(&format!("settings.state.{state}")),
                    ..info(a.localizer.render(&m.title), a.localizer.render(&v))
                }
            })
            .collect();
        let own = own_memory(a).map(|b| info(a.localizer.text("settings.receipt.memory"), crate::rows::bytes(b)));
        let mut sections = vec![section(a.localizer.text("settings.receipt.modules"), rows)];
        sections.push(section("", own.into_iter().collect()));
        Self::plain(a, "receipt", sections)
    }

    fn about_page(a: &Arc<Agent>) -> SettingsPageVm {
        let t = |k: &str| a.localizer.text(k);
        let host = &a.manager.env().platform.host;
        let rows = vec![
            info(t("update.current"), env!("CARGO_PKG_VERSION")),
            info(t("settings.about.os"), host.os_version().unwrap_or_default()),
            info(t("settings.about.data"), a.dirs.data.display().to_string()),
            info(t("settings.about.logs"), a.dirs.logs.display().to_string()),
            SettingRowVm {
                key: "about.terms".into(),
                description: t("cmd.settings.terms.show.desc"),
                control: ControlVm::Button {
                    label: t("settings.notices.open"),
                    command: Some("settings.terms.show".into()),
                    args_json: String::new(),
                    destructive: false,
                },
                ..info(t("cmd.settings.terms.show.title"), String::new())
            },
            SettingRowVm {
                key: "about.notices".into(),
                description: t("cmd.settings.notices.show.desc"),
                control: ControlVm::Button {
                    label: t("settings.notices.open"),
                    command: Some("settings.notices.show".into()),
                    args_json: String::new(),
                    destructive: false,
                },
                ..info(t("cmd.settings.notices.show.title"), String::new())
            },
        ];
        Self::plain(a, "about", vec![section("", rows)])
    }

    /// 아직 알리지 않은 첫 오류. 오류마다 한 번만 알린다 (FR-SET-066).
    pub(crate) fn first_new_error<'a>(&self, all: &'a [x_config::ConfigIssue]) -> Option<&'a x_config::ConfigIssue> {
        let errors: Vec<_> = all.iter().filter(|e| e.is_error()).collect();
        let now = errors.iter().map(|e| issue_id(e)).collect();
        let before = std::mem::replace(&mut self.st.lock().announced, now);
        errors.into_iter().find(|e| !before.contains(&issue_id(e)))
    }

    fn push(&self, a: &Arc<Agent>) {
        let (visible, page, search, highlight) = {
            let mut s = self.st.lock();
            (s.visible, s.page.clone(), s.search.clone(), s.highlight.take())
        };
        let nav = nav(a)
            .map(|(id, icon, group)| NavItemVm {
                id: (*id).into(),
                title: a.localizer.render(&LocalizedText::new(format!("module.{id}.title"))),
                icon: (*icon).into(),
                badge: if LATER.contains(id) { a.localizer.text("settings.badge.later") } else { String::new() },
                group_start: *group,
            })
            .collect();
        let mut page_vm = match page.as_str() {
            "keymap" => crate::keymap_page::page(a),
            "extensions" => crate::extensions::page(a, Self::config_sections(a, "extensions")),
            "general" => Self::general_page(a),
            "permissions" => Self::permissions_page(a),
            "sync" => Self::sync_page(a),
            "updates" => Self::updates_page(a),
            "license" => Self::plain(a, "license", crate::cloud::license_sections(a)),
            "storage" => Self::plain(a, "storage", vec![section("", crate::data::storage_rows(a))]),
            "diagnostics" => Self::diagnostics_page(a),
            "receipt" => Self::receipt_page(a),
            "about" => Self::about_page(a),
            other => Self::module_page(a, other),
        };
        page_vm.icon = NAV.iter().find(|n| n.0 == page_vm.id).map(|n| n.1.to_string()).unwrap_or_default();
        page_vm.about = a.localizer.text(&format!("settings.page.{}", page_vm.id));
        page_vm.link = format!("x://settings/{page}");
        page_vm.highlight = highlight.filter(|h| page_vm.sections.iter().any(|s| s.rows.iter().any(|r| r.key == *h)));
        let search_results = if search.trim().is_empty() { vec![] } else { self.search(a, &search) };
        a.shell.settings(SettingsVm {
            visible,
            nav,
            page: page_vm,
            search,
            search_results,
            labels: shell_labels(
                a,
                &[
                    "window",
                    "search",
                    "reset",
                    "modified",
                    "copy_key",
                    "copy_link",
                    "reveal",
                    "local",
                    "base",
                    "reset_section",
                    "shortcut_hint",
                    "recording",
                    "more",
                ],
            ),
        });
    }

    /// 설정 검색 (FR-SET-051): 이름, 설명, 키, 키워드를 모든 언어로 찾는다. 런처와 같은 한글 규칙이다.
    fn search(&self, a: &Arc<Agent>, q: &str) -> Vec<RowVm> {
        let forms = x_hangul::query_forms(q, true, true);
        let mut leaves = Vec::new();
        flatten("", &toml::Value::Table(a.config.effective_all()), &mut leaves);
        // 사전에 없는 키는 키 자체가 돌아온다.
        let words = |keys: &[String]| -> Vec<String> {
            let all = keys
                .iter()
                .flat_map(|k| a.localizer.all_langs(&LocalizedText::new(k)).into_iter().filter(move |t| t != k));
            all.collect()
        };
        let mut hits: Vec<(u8, RowVm)> = Vec::new();
        let mut add = |id: String, title: String, names: Vec<String>, more: Vec<String>| {
            let any = |v: &[String]| v.iter().any(|n| crate::palette::matches(&forms, n));
            let rank = if any(&names) {
                0
            } else if any(&more) {
                1
            } else {
                return;
            };
            let page =
                a.localizer.text(&format!("module.{}.title", if id.contains('.') { page_of(&id) } else { id.clone() }));
            let subtitle = if id.contains('.') { format!("{page} · {id}") } else { page };
            hits.push((rank, RowVm { id, title, subtitle, icon: "icon.settings".into(), ..Default::default() }));
        };
        for (id, ..) in nav(a) {
            let keys = [format!("module.{id}.title")];
            add(id.to_string(), a.localizer.text(&keys[0]), words(&keys), words(&[format!("settings.keywords.{id}")]));
        }
        for (k, _) in leaves.into_iter().filter(|(k, _)| k.contains('.')) {
            let label = Self::label(a, &k);
            let mut names = words(&[format!("settings.key.{k}")]);
            names.extend([label.clone(), k.clone()]);
            let more = words(&[format!("settings.desc.{k}"), format!("settings.keywords.{k}")]);
            add(k, label, names, more);
        }
        hits.sort_by_key(|h| h.0);
        hits.into_iter().take(30).map(|h| h.1).collect()
    }
}

/// 팔레트의 설정 항목 검색 (FR-LAU-049). 순위는 런처가 매기므로 이름과 키를 모든 언어로 넘긴다.
pub(crate) fn provider_hits(a: &Arc<Agent>, _query: &str) -> Vec<ProviderHit> {
    let mut leaves = Vec::new();
    flatten("", &toml::Value::Table(a.config.effective_all()), &mut leaves);
    leaves
        .into_iter()
        .filter(|(k, _)| k.contains('.'))
        .map(|(key, _)| {
            let named = LocalizedText::new(format!("settings.key.{key}"));
            let mut keywords = a.localizer.all_langs(&named);
            keywords.extend([key.clone(), key.replace(['.', '_'], " ")]);
            ProviderHit {
                id: key.clone(),
                title: SettingsUi::label(a, &key),
                subtitle: key.clone(),
                icon: "icon.settings".into(),
                keywords,
                command: Invocation::new("settings.window.open", Origin::Palette)
                    .with_arg("path", x_core::ArgValue::Str(key)),
                actions: Vec::new(),
            }
        })
        .collect()
}

/// [`errors_of`]의 각 줄을 여는 인자.
fn error_args(a: &Agent, page: &str) -> Vec<String> {
    let list = a.config.issues().into_iter();
    let here = list.filter(|i| i.key.as_deref().is_none_or(|k| page_of(k) == page));
    here.map(|i| serde_json::json!({ "issue": issue_id(&i) }).to_string()).collect()
}

/// 오류를 가리키는 번호. 순서로 찾으면 그사이 목록이 바뀌었을 때 다른 줄이 열린다.
pub(crate) fn issue_id(i: &x_config::ConfigIssue) -> i64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    (&i.file, i.line, &i.key).hash(&mut h);
    (h.finish() >> 32) as i64
}

/// 이 화면에 해당하는 설정 파일 오류. 파일 전체의 문법 오류는 어디서나 보인다 (FR-SET-066).
fn errors_of(a: &Agent, page: &str) -> Vec<String> {
    let here = |k: &Option<String>| k.as_deref().is_none_or(|k| page_of(k) == page);
    let list = a.config.issues().into_iter().filter(|i| here(&i.key));
    list.map(|i| {
        let file = i.file.as_ref().and_then(|f| f.file_name()).map(|f| f.to_string_lossy().into_owned());
        let at = [file, i.line.map(|l| l.to_string()), i.key.clone()];
        let at: Vec<_> = at.into_iter().flatten().collect();
        let m = a.localizer.render(&i.message);
        if at.is_empty() { m } else { format!("{m} ({})", at.join(":")) }
    })
    .collect()
}

/// 이 프로세스가 쓰는 메모리.
fn own_memory(a: &Agent) -> Option<u64> {
    let pid = std::process::id() as i32;
    a.manager.env().platform.processes.list().ok()?.into_iter().find(|p| p.pid == pid)?.resident_bytes
}

fn summary(a: &Agent, caps: &[&x_pal::Capability]) -> String {
    if caps.is_empty() {
        return String::new();
    }
    let ok = caps.iter().filter(|c| matches!(c, x_pal::Capability::Available(()))).count();
    a.localizer.text(match ok {
        0 => "settings.summary.none",
        n if n == caps.len() => "settings.summary.all",
        _ => "settings.summary.some",
    })
}

/// "이 기기에만 적용"을 켜거나 끈다. 지금 값은 그대로 두고 자리만 옮긴다.
async fn set_local(a: &Arc<Agent>, key: &str, local: bool) {
    let Some(v) = a.config.get(key) else { return };
    let r = if local {
        a.config.set_value(key, v, Target::Local)
    } else {
        // 먼저 기본 파일에 적어야 실패해도 값이 사라지지 않는다.
        a.config.set_value(key, v, Target::Config).and_then(|_| a.config.reset_key(key, Target::Local))
    };
    match r {
        Ok(c) => a.on_config_change(c).await,
        Err(e) => a.hud.show(&x_core::Feedback::warning("icon.warning", e.message())),
    }
}

/// PAL 능력 값 그대로 보여 준다. 버튼은 해결 방법의 종류를 따른다 (FR-SET-055).
fn cap_vm(a: &Agent, name: &str, cap: x_pal::Capability) -> AvailabilityVm {
    use x_pal::{Capability, Remedy};
    let t = |k: &str| a.localizer.text(k);
    let of = |s: &str| format!("{} — {}", t(&format!("settings.feature.{name}")), t(s));
    let (reason, remedy) = match cap {
        Capability::Available(()) => {
            return AvailabilityVm { ok: true, status: of("settings.status.available"), ..Default::default() };
        }
        Capability::Unsupported { reason } => {
            let reason = a.localizer.render(&reason);
            return AvailabilityVm { status: of("settings.status.unsupported"), reason, ..Default::default() };
        }
        Capability::Blocked { reason, remedy } => (a.localizer.render(&reason), remedy),
    };
    let mut vm = AvailabilityVm { status: of("settings.status.permission"), reason, ..Default::default() };
    match remedy {
        Remedy::GrantPermission(p) => {
            vm.remedy_label = Some(t("settings.permissions.open"));
            vm.remedy_command = Some("settings.permissions.show".into());
            vm.remedy_args = serde_json::json!({ "permission": p.id() }).to_string();
        }
        Remedy::ChangeSystemSetting(_) => {
            vm.status = of("settings.status.blocked");
            vm.remedy_label = Some(t("settings.permissions.open"));
            vm.remedy_command = Some("settings.capability.fix".into());
            vm.remedy_args = serde_json::json!({ "name": name }).to_string();
        }
        // 설치할 것이 아직 앱에 들어 있지 않다. 눌러도 되지 않는 버튼 대신 사실을 적는다.
        Remedy::InstallCompanion(_) => {
            vm.status = of("settings.status.blocked");
            vm.reason = format!("{} {}", vm.reason, t("settings.status.no_companion"));
        }
        Remedy::UpgradeOs { min } => {
            vm.status = of("settings.status.blocked");
            let up = a.localizer.render(&LocalizedText::new("settings.status.upgrade").arg("min", min));
            vm.reason = format!("{} {up}", vm.reason);
        }
        Remedy::Manual(how) => {
            vm.status = of("settings.status.blocked");
            vm.reason = format!("{} {}", vm.reason, a.localizer.render(&how));
        }
    }
    vm
}

pub async fn set_module_enabled(a: &Arc<Agent>, module: &str, enabled: bool) {
    if enabled && a.manager.safe_mode() {
        crate::launch::set_trying(&a.dirs.data, module);
    }
    let _ = a.config.set(&format!("{module}.enabled"), if enabled { "true" } else { "false" }, Target::Config);
    if let Err(e) = a.manager.set_enabled(module, enabled).await {
        a.hud.show(&x_core::Feedback::warning("icon.warning", e.message()));
    }
    a.apply_keymap();
    a.settings.refresh(a);
}

pub(crate) fn keymap_doc(a: &Agent) -> anyhow::Result<(std::path::PathBuf, toml_edit::DocumentMut)> {
    let path = a.config.file_path(x_config::ConfigFile::Keymap);
    let src = std::fs::read_to_string(&path).unwrap_or_else(|_| "schema = 1\n".into());
    Ok((path, src.parse::<toml_edit::DocumentMut>()?))
}

pub(crate) fn write_binding(a: &Agent, cmd: &str, chord: &str) -> anyhow::Result<()> {
    let os = a.manager.env().platform.os;
    if let Some(m) = x_command::parse_mouse_chord(chord, os) {
        let km = a.keymap.read();
        if let Some(other) = km.mouse.iter().find(|(c, l)| c.as_str() != cmd && l.contains(&m)).map(|(c, _)| c.clone())
        {
            a.hud.show(&x_core::Feedback::warning(
                "icon.warning",
                LocalizedText::new("settings.keymap.conflict").arg("command", other.as_str()),
            ));
            anyhow::bail!("중복");
        }
    } else if let Some(m) = x_command::parse_swipe_chord(chord, os) {
        let km = a.keymap.read();
        if let Some((other, _)) = km.swipes.iter().find(|(c, l)| c.as_str() != cmd && l.contains(&m)) {
            a.hud.show(&x_core::Feedback::warning(
                "icon.warning",
                LocalizedText::new("settings.keymap.conflict").arg("command", other.as_str()),
            ));
            anyhow::bail!("중복");
        }
    } else if !chord.is_empty() {
        let c = x_command::parse_chord(chord, os).ok_or_else(|| anyhow::anyhow!("단축키 형식"))?;
        // FR-CMD-021: 내부 중복은 저장을 막는다.
        if let Some(other) = a.keymap.read().conflict(&c, &CommandId::new(cmd)) {
            a.hud.show(&x_core::Feedback::warning(
                "icon.warning",
                LocalizedText::new("settings.keymap.conflict").arg("command", other.as_str()),
            ));
            anyhow::bail!("중복");
        }
    }
    let (path, mut doc) = keymap_doc(a)?;
    if doc.get("bindings").is_none() {
        doc["bindings"] = toml_edit::table();
    }
    doc["bindings"][cmd] = toml_edit::value(chord);
    x_config::atomic_write(&path, doc.to_string().as_bytes())?;
    a.config.reload();
    Ok(())
}

fn remove_binding(a: &Agent, cmd: &str) -> anyhow::Result<()> {
    let (path, mut doc) = keymap_doc(a)?;
    if let Some(t) = doc.get_mut("bindings").and_then(|t| t.as_table_like_mut()) {
        t.remove(cmd);
    }
    x_config::atomic_write(&path, doc.to_string().as_bytes())?;
    a.config.reload();
    Ok(())
}

/// 커맨드에 인자를 채운 프리셋을 만들고 단축키를 배정한다 (FR-MNB-054). 단축키가 비면 둘 다 지운다.
pub fn bind_preset(
    a: &Agent,
    name: &str,
    title: &str,
    command: &str,
    args_json: &str,
    chord: &str,
) -> Result<(), x_core::CommandError> {
    let id = format!("user.preset.{name}");
    let failed = |_| x_core::CommandError::failed("settings.preset.failed");
    if !CommandId::is_valid(&id) {
        return Err(failed(()));
    }
    if chord.is_empty() {
        remove_binding(a, &id).map_err(|_| failed(()))?;
    } else {
        // 단축키가 겹치거나 틀리면 프리셋도 만들지 않는다.
        write_binding(a, &id, chord).map_err(|_| x_core::CommandError::failed("settings.preset.bad_chord"))?;
    }
    let path = a.config.file_path(x_config::ConfigFile::Commands);
    let src = std::fs::read_to_string(&path).unwrap_or_else(|_| "schema = 1\n".into());
    let mut doc: toml_edit::DocumentMut = src.parse().map_err(|_| failed(()))?;
    let list = doc.entry("preset").or_insert(toml_edit::Item::ArrayOfTables(Default::default()));
    let list = list.as_array_of_tables_mut().ok_or_else(|| failed(()))?;
    list.retain(|t| t.get("name").and_then(|v| v.as_str()) != Some(name));
    if !chord.is_empty() {
        let mut t = toml_edit::Table::new();
        t["name"] = toml_edit::value(name);
        t["title"] = toml_edit::value(title);
        t["command"] = toml_edit::value(command);
        let args: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(args_json).map_err(|_| failed(()))?;
        let mut inline = toml_edit::InlineTable::new();
        for (k, v) in &args {
            if let Some(s) = v.as_str() {
                inline.insert(k, s.into());
            }
        }
        t["args"] = toml_edit::value(inline);
        list.push(t);
    }
    x_config::atomic_write(&path, doc.to_string().as_bytes()).map_err(|_| failed(()))?;
    a.config.reload();
    a.apply_user_commands();
    a.apply_keymap();
    Ok(())
}

pub fn show_safe_mode(a: &Arc<Agent>) {
    let (reason, suspect, reverted, blamed) = {
        let l = a.launch.lock();
        (
            l.reason.clone().unwrap_or_else(|| "safe_mode.reason.crashes".into()),
            l.suspect.clone(),
            l.reverted.clone(),
            l.blamed.clone(),
        )
    };
    let modules = a
        .manager
        .manifests()
        .into_iter()
        .filter(|m| !m.system)
        .map(|m| SafeModeModuleVm {
            id: m.id.into(),
            title: a.localizer.render(&m.title),
            suspect: suspect.as_deref() == Some(m.id),
            enabled: a.manager.is_available(m.id),
        })
        .collect();
    a.shell.safe_mode(SafeModeVm {
        visible: true,
        title: a.localizer.text("safe_mode.title"),
        reason: a.localizer.text(&reason),
        reverted: reverted
            .into_iter()
            .map(|m| a.localizer.render(&LocalizedText::new(format!("module.{m}.title"))))
            .collect(),
        modules,
        reverted_label: a.localizer.text("safe_mode.reverted"),
        suspect_label: a.localizer.text("safe_mode.suspect"),
        note: blamed.map(|m| {
            let name = a.localizer.text(&format!("module.{m}.title"));
            a.localizer.render(&LocalizedText::new("safe_mode.blamed").arg("module", name))
        }),
        buttons: safe_mode_buttons(a),
    });
}

fn safe_mode_buttons(a: &Agent) -> Vec<SheetButtonVm> {
    let b = |id: &str, key: &str, style| SheetButtonVm {
        id: id.into(),
        label: a.localizer.text(key),
        style,
        enabled: true,
    };
    let mut v = vec![b("diagnostics", "diagnostics.title", ButtonStyle::Normal)];
    // 업데이트가 원인일 수 있다 (FR-SET-104).
    if a.can_roll_back() {
        v.push(b("rollback", "update.rollback", ButtonStyle::Normal));
    }
    v.push(b("all", "safe_mode.enable_all", ButtonStyle::Normal));
    v.push(b("start", "safe_mode.start", ButtonStyle::Primary));
    v
}

/// 안전 모드 창의 버튼 (FR-SET-103).
pub async fn safe_mode_button(a: &Arc<Agent>, b: &str) {
    let run = async |id: &str| {
        let _ = a.invoke_async(id, serde_json::json!({}), x_core::Origin::Settings, true).await;
    };
    match b {
        "diagnostics" => run("settings.diagnostics.export").await,
        "rollback" => run("settings.update.rollback").await,
        "start" => run("settings.safe-mode.exit").await,
        "all" => {
            // 설정에서 켜 둔 것만 올린다. 하나씩 올려야 문제를 일으킨 모듈을 가려낼 수 있다.
            let all = a.manager.manifests();
            let wanted = all.iter().filter(|m| !m.system).map(|m| m.id).filter(|m| {
                let on = a.config.get(&format!("{m}.enabled")).and_then(|v| v.as_bool()).unwrap_or(false);
                on && !a.manager.is_available(m)
            });
            // 다툴 앱이 실행 중인 모듈은 나머지를 켠 뒤 한 번에 묻는다 (FR-SET-047).
            let (ask, go): (Vec<_>, Vec<_>) = wanted.partition(|m| !crate::conflicts::rivals(a, m).is_empty());
            for m in go {
                set_module_enabled(a, m, true).await;
            }
            show_safe_mode(a);
            crate::conflicts::ask_switch(a, &ask, true);
        }
        _ => {}
    }
}
