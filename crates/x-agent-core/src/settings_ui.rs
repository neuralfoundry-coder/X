//! 설정 창 뷰 모델 (specs/11 §7). 스키마(기본값 + 범위)에서 자동으로 만든다 (FR-SET-054).

use std::sync::Arc;

use parking_lot::Mutex;
use x_config::{Source, Target};
use x_core::{CommandId, Invocation, Origin, ProviderHit};
use x_i18n::LocalizedText;
use x_pal::{Permission, PermissionState};
use x_viewmodel::*;

use crate::Agent;

/// 사이드바 순서 (06 설정 창): 8개 모듈 | 자동화, 단축키, 확장 | 일반.
const NAV: &[(&str, &str, bool)] = &[
    ("launcher", "icon.launcher", false),
    ("window", "icon.window", false),
    ("menubar", "icon.menubar", false),
    ("archive", "icon.launcher.folder", false),
    ("monitor", "icon.monitor", false),
    ("power", "icon.power", false),
    ("input", "icon.input", false),
    ("capture", "icon.module.capture", false),
    ("automation", "icon.command", true),
    ("keymap", "icon.command", false),
    ("extensions", "icon.app", false),
    ("general", "icon.settings", true),
    ("permissions", "icon.settings", false),
];

/// M1에 없는 모듈.
const LATER: &[&str] = &["extensions"];

/// 문자열 값의 선택지 (각 명세 §6).
fn options(key: &str) -> Option<&'static [&'static str]> {
    Some(match key {
        "settings.language" => &["system", "ko", "en"],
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

#[derive(Default)]
pub struct SettingsUi {
    st: Mutex<St>,
}

#[derive(Default)]
struct St {
    visible: bool,
    page: String,
    search: String,
    /// 보여 줄 설정 키.
    focus: Option<String>,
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

impl SettingsUi {
    pub fn open(&self, a: &Arc<Agent>, path: Option<&str>) {
        {
            let mut s = self.st.lock();
            s.visible = true;
            if let Some(p) = path.filter(|p| !p.is_empty()) {
                s.page = match p.split(['/', '.']).next().unwrap_or("general") {
                    // 이 두 구획의 설정은 "일반" 화면에 있다.
                    "settings" | "command" if p.contains('.') => "general".into(),
                    other => other.to_string(),
                };
                s.focus = p.contains('.').then(|| p.to_string());
                s.search.clear();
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
                let mut s = self.st.lock();
                s.page = page.split('.').next().unwrap_or(&page).to_string();
                s.focus = None;
                s.search.clear();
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
                    match a.config.set(&key, &toml_value, Target::Config) {
                        Ok(change) => a.on_config_change(change).await,
                        Err(e) => a.hud.show(&x_core::Feedback::warning("icon.warning", e.message())),
                    }
                }
            }
            SettingsIntent::ResetKey { key } => {
                if let Some(cmd) = key.strip_prefix("keymap.") {
                    let _ = remove_binding(a, cmd);
                    a.apply_keymap();
                } else if let Ok(change) = a.config.reset_key(&key, Target::Config) {
                    a.on_config_change(change).await;
                }
            }
            SettingsIntent::ResetSection { section } => {
                // 확인을 받아야 하므로 커맨드로 부른다. 확인 버튼은 HUD에 뜬다.
                let inv = x_core::Invocation::new("settings.config.reset", x_core::Origin::Settings)
                    .with_arg("section", x_core::ArgValue::Str(section));
                let _ = a.dispatcher.run(inv).await;
            }
            SettingsIntent::SetModuleEnabled { module, enabled } => {
                set_module_enabled(a, &module, enabled).await;
            }
            SettingsIntent::RevealConfig => {
                a.shell.request(ShellRequest::RevealFile {
                    path: a.config.file_path(x_config::ConfigFile::Config).display().to_string(),
                });
            }
            SettingsIntent::Close => {
                self.st.lock().visible = false;
                return;
            }
        }
        self.push(a);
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
                unit: String::new(),
            },
            (toml::Value::Float(f), _) => ControlVm::Number {
                value: *f,
                min: range.map(|r| r.0).unwrap_or(0.0),
                max: range.map(|r| r.1).unwrap_or(100_000.0),
                step: 0.1,
                unit: String::new(),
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
            },
            (other, _) => ControlVm::Info { value: other.to_string() },
        };
        let dk = format!("settings.desc.{key}");
        let d = a.localizer.text(&dk);
        SettingRowVm {
            key: key.to_string(),
            label: Self::label(a, key),
            description: if d == dk { String::new() } else { d },
            control,
            modified: source != Source::Default && default.as_ref() != Some(value),
            source: Self::source_text(a, explain.as_ref()),
            show_key: a.config.get("settings.show_config_keys").and_then(|v| v.as_bool()).unwrap_or(true),
            disabled_reason: None,
            pro: false,
        }
    }

    fn module_page(a: &Arc<Agent>, id: &str) -> SettingsPageVm {
        let title = a.localizer.render(&LocalizedText::new(format!("module.{id}.title")));
        if LATER.contains(&id) {
            return SettingsPageVm {
                id: id.into(),
                title,
                module_enabled: None,
                usage: String::new(),
                sections: vec![],
                availability: vec![AvailabilityVm {
                    status: a.localizer.text("settings.status.later"),
                    reason: a.localizer.text("settings.status.later_reason"),
                    remedy_label: None,
                    remedy_command: None,
                }],
                errors: vec![],
            };
        }
        let section_keys: Vec<&str> = match id {
            "general" => vec!["settings", "command"],
            "automation" => vec!["context"],
            other => vec![other],
        };
        let mut sections = Vec::new();
        for sk in &section_keys {
            let eff = a.config.effective(sk);
            let mut leaves = Vec::new();
            flatten(sk, &eff, &mut leaves);
            // 하위 표 단위로 구획을 나눈다.
            let mut groups: Vec<(String, Vec<SettingRowVm>)> = Vec::new();
            for (k, v) in leaves {
                if k == format!("{sk}.enabled") {
                    continue;
                }
                let rest = &k[sk.len() + 1..];
                let group =
                    if rest.contains('.') { rest.rsplit_once('.').unwrap().0.to_string() } else { String::new() };
                let row = Self::row(a, &k, &v);
                match groups.iter_mut().find(|(g, _)| *g == group) {
                    Some((_, rows)) => rows.push(row),
                    None => groups.push((group, vec![row])),
                }
            }
            for (g, rows) in groups {
                let key =
                    if g.is_empty() { format!("settings.section.{sk}") } else { format!("settings.section.{sk}.{g}") };
                let t = a.localizer.text(&key);
                let title = if t == key {
                    if g.is_empty() {
                        a.localizer.render(&LocalizedText::new(format!("module.{sk}.title")))
                    } else {
                        g.replace('.', " · ")
                    }
                } else {
                    t
                };
                sections.push(SettingSectionVm { title, rows });
            }
        }
        if id == "input" {
            sections.extend(crate::input_page::sections(a));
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
                        command: "archive.association.set".into(),
                    },
                    modified: false,
                    source: String::new(),
                    show_key: false,
                    disabled_reason: None,
                    pro: false,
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
        let state = a.manager.state(id);
        let usage = a.manager.env().accounting.get(id);
        let usage_line = state
            .map(|s| {
                a.localizer.render(
                    &LocalizedText::new("settings.usage")
                        .arg("state", a.localizer.text(&format!("settings.state.{}", s.as_str())))
                        .arg("calls", usage.invocations)
                        .arg("wakeups", usage.wakeups),
                )
            })
            .unwrap_or_default();
        let mut availability = Vec::new();
        if id == "window" {
            availability.push(cap_vm(a, a.manager.env().platform.windows.capabilities(), Permission::Accessibility));
        }
        if id == "capture" {
            let c = a.manager.env().platform.capture.capabilities();
            availability.push(cap_vm(a, c, Permission::ScreenRecording));
        }
        if id == "menubar" {
            availability = crate::menubar_host::availability(a);
        }
        if id == "input" {
            availability.push(cap_vm(a, a.input.capabilities(), Permission::InputMonitoring));
            if a.input.bypassed() {
                availability.push(AvailabilityVm {
                    status: a.localizer.text("input.bypass.badge"),
                    reason: a.localizer.text("input.bypass.hud"),
                    remedy_label: Some(a.localizer.text("input.bypass.resume")),
                    remedy_command: Some("input.transform.resume".into()),
                });
            }
        }
        if id == "automation" {
            let (rules, paused) = a.context.engine().map(|e| (e.rules().len(), e.is_paused())).unwrap_or_default();
            availability.push(AvailabilityVm {
                status: a.localizer.text(if paused { "context.engine.paused" } else { "settings.status.available" }),
                reason: a.localizer.render(&LocalizedText::new("context.settings.summary").arg("count", rules)),
                remedy_label: Some(a.localizer.text("context.settings.open")),
                remedy_command: Some("context.rule.edit".into()),
            });
        }
        let errors: Vec<String> = a
            .config
            .issues()
            .into_iter()
            .filter(|i| i.key.as_deref().is_some_and(|k| section_keys.iter().any(|s| k.starts_with(s))))
            .map(|i| {
                let mut s = a.localizer.render(&i.message);
                if let Some(l) = i.line {
                    s = format!("{s} ({}:{l})", i.key.clone().unwrap_or_default());
                }
                s
            })
            .collect();
        let is_module = !matches!(id, "general" | "automation");
        SettingsPageVm {
            id: id.into(),
            title,
            module_enabled: is_module.then(|| a.manager.is_enabled(id)),
            usage: usage_line,
            sections,
            availability,
            errors,
        }
    }

    fn keymap_page(a: &Arc<Agent>) -> SettingsPageVm {
        let os = a.manager.env().platform.os;
        let km = a.keymap.read();
        let reg = a.dispatcher.registry();
        let mut by_module: Vec<(String, Vec<SettingRowVm>)> = Vec::new();
        for e in reg.visible(os) {
            let id = &e.spec.id;
            let value =
                km.bindings.get(id).and_then(|c| c.first()).map(x_command::format_chord_config).unwrap_or_default();
            let conflict = km.bindings.get(id).and_then(|c| c.first()).and_then(|c| km.conflict(c, id)).map(|other| {
                a.localizer.render(&LocalizedText::new("settings.keymap.conflict").arg("command", other.as_str()))
            });
            let default = x_command::DEFAULT_BINDINGS.iter().find(|(c, _)| *c == id.as_str()).map(|(_, k)| *k);
            let row = SettingRowVm {
                key: format!("keymap.{id}"),
                label: a.localizer.render(&e.spec.title),
                description: km.display_for(id, os).unwrap_or_default(),
                control: ControlVm::Shortcut { value: value.clone(), conflict },
                modified: default.map(|d| x_command::parse_chord(d, os).map(|c| x_command::format_chord_config(&c)))
                    != Some(Some(value.clone()))
                    && !(default.is_none() && value.is_empty()),
                source: a.localizer.text("settings.source.keymap"),
                show_key: true,
                disabled_reason: None,
                pro: false,
            };
            let m = e.module.to_string();
            match by_module.iter_mut().find(|(k, _)| *k == m) {
                Some((_, v)) => v.push(row),
                None => by_module.push((m, vec![row])),
            }
        }
        let errors = km
            .issues
            .iter()
            .map(|i| match i {
                x_command::KeymapIssue::Duplicate { chord, commands } => a.localizer.render(
                    &LocalizedText::new("settings.keymap.duplicate")
                        .arg("chord", chord)
                        .arg("commands", commands.join(", ")),
                ),
                x_command::KeymapIssue::Unparsable { command, value } => a.localizer.render(
                    &LocalizedText::new("settings.keymap.unparsable").arg("command", command).arg("value", value),
                ),
                x_command::KeymapIssue::Reserved { command, value } => a.localizer.render(
                    &LocalizedText::new("settings.keymap.reserved").arg("command", command).arg("value", value),
                ),
            })
            .collect();
        SettingsPageVm {
            id: "keymap".into(),
            title: a.localizer.text("module.keymap.title"),
            module_enabled: None,
            usage: a.localizer.text("settings.keymap.emergency"),
            sections: by_module
                .into_iter()
                .map(|(m, rows)| SettingSectionVm {
                    title: a.localizer.render(&LocalizedText::new(format!("module.{m}.title"))),
                    rows,
                })
                .collect(),
            availability: vec![],
            errors,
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
                        modified: false,
                        source: a
                            .localizer
                            .render(&LocalizedText::new(format!("command.trust.kind.{kind}")).arg("source", who)),
                        show_key: false,
                        disabled_reason: None,
                        pro: false,
                    }
                })
                .collect();
        (!rows.is_empty()).then(|| SettingSectionVm { title: a.localizer.text("command.trust.section"), rows })
    }

    fn permissions_page(a: &Arc<Agent>) -> SettingsPageVm {
        let mut availability = Vec::new();
        if let Some(p) = &a.permissions {
            for perm in [Permission::Accessibility, Permission::InputMonitoring, Permission::Location] {
                let st = p.status(perm);
                availability.push(AvailabilityVm {
                    status: a.localizer.text(&format!("settings.permission.{}", perm.id())),
                    reason: a.localizer.text(match st {
                        PermissionState::Granted => "settings.permission.granted",
                        PermissionState::Denied => "settings.permission.denied",
                        PermissionState::NotDetermined => "settings.permission.not_determined",
                        PermissionState::Unknown => "settings.permission.unknown",
                    }),
                    remedy_label: (st != PermissionState::Granted)
                        .then(|| a.localizer.text("settings.permissions.open")),
                    remedy_command: (st != PermissionState::Granted).then(|| "settings.permissions.show".to_string()),
                });
            }
        }
        SettingsPageVm {
            id: "permissions".into(),
            title: a.localizer.text("module.permissions.title"),
            module_enabled: None,
            usage: String::new(),
            sections: Self::trust_section(a).into_iter().collect(),
            availability,
            errors: vec![],
        }
    }

    fn push(&self, a: &Arc<Agent>) {
        let (visible, page, search, focus) = {
            let s = self.st.lock();
            (s.visible, s.page.clone(), s.search.clone(), s.focus.clone())
        };
        let nav = NAV
            .iter()
            .map(|(id, icon, group)| NavItemVm {
                id: (*id).into(),
                title: a.localizer.render(&LocalizedText::new(format!("module.{id}.title"))),
                icon: (*icon).into(),
                badge: if LATER.contains(id) { a.localizer.text("settings.badge.later") } else { String::new() },
                group_start: *group,
            })
            .collect();
        let page_vm = match page.as_str() {
            "keymap" => Self::keymap_page(a),
            "permissions" => Self::permissions_page(a),
            other => Self::module_page(a, other),
        };
        let search_results = if search.trim().is_empty() { vec![] } else { self.search(a, &search) };
        a.shell.settings(SettingsVm { visible, nav, page: page_vm, search, search_results, focus });
    }

    /// 설정 검색 (FR-SET-051): 런처와 같은 한글 규칙.
    fn search(&self, a: &Arc<Agent>, q: &str) -> Vec<RowVm> {
        let forms = x_hangul::query_forms(q, true, true);
        let all = a.config.effective_all();
        let mut leaves = Vec::new();
        flatten("", &toml::Value::Table(all), &mut leaves);
        let mut out = Vec::new();
        for (k, _) in leaves {
            let label = Self::label(a, &k);
            let keys = [x_hangul::SearchKeys::new(&label), x_hangul::SearchKeys::new(&k)];
            let hit = forms.iter().any(|f| {
                keys.iter().any(|sk| {
                    let hay = match f.kind {
                        x_hangul::FormKind::Text => &sk.text,
                        x_hangul::FormKind::Jamo => &sk.jamo,
                        x_hangul::FormKind::Choseong => &sk.choseong,
                    };
                    !hay.is_empty() && hay.contains(&f.text)
                })
            });
            if hit {
                out.push(RowVm {
                    id: k.clone(),
                    title: label,
                    subtitle: k,
                    icon: "icon.settings".into(),
                    ..Default::default()
                });
            }
            if out.len() >= 30 {
                break;
            }
        }
        out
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

fn cap_vm(a: &Agent, cap: x_pal::Capability, _perm: Permission) -> AvailabilityVm {
    match cap {
        x_pal::Capability::Available(()) => AvailabilityVm {
            status: a.localizer.text("settings.status.available"),
            reason: String::new(),
            remedy_label: None,
            remedy_command: None,
        },
        x_pal::Capability::Blocked { reason, .. } => AvailabilityVm {
            status: a.localizer.text("settings.status.permission"),
            reason: a.localizer.render(&reason),
            remedy_label: Some(a.localizer.text("settings.permissions.open")),
            remedy_command: Some("settings.permissions.show".to_string()),
        },
        x_pal::Capability::Unsupported { reason } => AvailabilityVm {
            status: a.localizer.text("settings.status.unsupported"),
            reason: a.localizer.render(&reason),
            remedy_label: None,
            remedy_command: None,
        },
    }
}

pub async fn set_module_enabled(a: &Arc<Agent>, module: &str, enabled: bool) {
    let _ = a.config.set(&format!("{module}.enabled"), if enabled { "true" } else { "false" }, Target::Config);
    if let Err(e) = a.manager.set_enabled(module, enabled).await {
        a.hud.show(&x_core::Feedback::warning("icon.warning", e.message()));
    }
    a.apply_keymap();
    a.settings.refresh(a);
}

fn keymap_doc(a: &Agent) -> anyhow::Result<(std::path::PathBuf, toml_edit::DocumentMut)> {
    let path = a.config.file_path(x_config::ConfigFile::Keymap);
    let src = std::fs::read_to_string(&path).unwrap_or_else(|_| "schema = 1\n".into());
    Ok((path, src.parse::<toml_edit::DocumentMut>()?))
}

fn write_binding(a: &Agent, cmd: &str, chord: &str) -> anyhow::Result<()> {
    let os = a.manager.env().platform.os;
    if !chord.is_empty() {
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
    let (reason, suspect, reverted) = {
        let l = a.launch.lock();
        (l.reason.clone().unwrap_or_else(|| "safe_mode.reason.crashes".into()), l.suspect.clone(), l.reverted.clone())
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
    });
}
