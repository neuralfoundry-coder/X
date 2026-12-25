//! 온보딩 (specs/11 §4.1): 환영 → 모듈 선택 → 가져오기 → 권한 → 충돌 검사 → 완료.
//!
//! 단계와 고른 것은 state.db에 두어 창을 닫거나 종료돼도 이어진다. 해당 사항이 없는 단계는 건너뛴다.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use x_core::store::StateStore;
use x_core::{CommandId, Feedback};
use x_i18n::LocalizedText;
use x_viewmodel::*;

use crate::Agent;
use crate::core_views::button;
use crate::rows::{info, literal, row, section, toggle};
use crate::{conflicts, import, perms};

pub const SHEET: &str = "onboarding";
/// 어떤 프리셋에서도 켜는 모듈.
const ESSENTIAL: [&str; 2] = ["launcher", "window"];
/// 완료 화면의 치트시트에 먼저 넣는 커맨드.
const CHEATS: [&str; 8] = [
    "launcher.palette.toggle",
    "launcher.clipboard.show",
    "command.panel.toggle",
    "window.snap.left-half",
    "window.snap.right-half",
    "window.snap.maximize",
    "window.snap.restore",
    "command.keymap.show",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    #[default]
    Welcome,
    Modules,
    Import,
    Permissions,
    Conflicts,
    Done,
}

impl Step {
    const ALL: [Step; 6] = [Step::Welcome, Step::Modules, Step::Import, Step::Permissions, Step::Conflicts, Step::Done];
    fn parse(s: &str) -> Option<Step> {
        serde_json::from_value(json!(s)).ok()
    }
    fn id(self) -> &'static str {
        ["welcome", "modules", "import", "permissions", "conflicts", "done"][self as usize]
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Progress {
    step: Step,
    finished: bool,
    preset: String,
    modules: BTreeMap<String, bool>,
    imported: usize,
    /// 통계 항목을 이미 보여 줬다.
    asked_stats: bool,
    /// 실제로 보여 준 단계. 진행 표시에서 건너뛴 단계를 빼는 데 쓴다.
    visited: BTreeSet<Step>,
}

#[derive(Default)]
pub struct Setup {
    st: Mutex<Option<Progress>>,
}

fn load(a: &Agent) -> Option<Progress> {
    StateStore::get(a.db.as_ref(), "settings", "onboarding").and_then(|v| serde_json::from_value(v).ok())
}

fn save(a: &Agent, p: &Progress) {
    StateStore::set(a.db.as_ref(), "settings", "onboarding", json!(p));
}

pub fn finished(a: &Agent) -> bool {
    load(a).is_some_and(|p| p.finished)
}

/// 시작할 때 부른다. 처음이거나 멈춘 적이 있으면 연다 (FR-SET-001, 004, 005).
pub async fn on_boot(a: &Arc<Agent>, had_config: bool) {
    let p = match load(a) {
        Some(p) if p.finished => return,
        Some(p) => p,
        // 설정 파일이 이미 있으면 다른 기기에서 정한 것이므로 다시 묻지 않는다.
        None if had_config => Progress { step: Step::Permissions, ..Default::default() },
        None => Progress::default(),
    };
    enter(a, p, 1).await;
}

/// `settings.onboarding.start`. 지금 설정은 그대로 둔다 (FR-SET-009).
pub async fn start(a: &Arc<Agent>, step: Option<&str>) -> Result<(), LocalizedText> {
    let step = match step {
        Some(s) => Step::parse(s).ok_or_else(|| LocalizedText::new("setup.unknown_step"))?,
        None => Step::Welcome,
    };
    let old = load(a).unwrap_or_default();
    enter(a, Progress { step, asked_stats: old.asked_stats, ..Default::default() }, 1).await;
    Ok(())
}

fn applicable(a: &Agent, s: Step) -> bool {
    match s {
        Step::Import => import::found_any(a),
        Step::Permissions => !perms::missing(a).is_empty(),
        Step::Conflicts => !conflicts::sections(a).is_empty(),
        _ => true,
    }
}

/// 이 단계부터 `dir` 방향으로 해당하는 단계를 찾아 연다.
async fn enter(a: &Arc<Agent>, mut p: Progress, dir: isize) {
    if p.step == Step::Import || p.preset.is_empty() {
        let _ = import::begin(a, None, None).await;
    }
    if p.preset.is_empty() {
        let preset = if import::found_any(a) { "replace" } else { "essential" };
        choose_preset(a, &mut p, preset);
    }
    while !applicable(a, p.step) {
        let n = p.step as isize + dir;
        p.step = Step::ALL[n.clamp(0, 5) as usize];
    }
    p.visited.insert(p.step);
    save(a, &p);
    *a.setup.st.lock() = Some(p);
    refresh(a);
}

fn modules(a: &Agent) -> Vec<x_core::ModuleManifest> {
    a.manager.manifests().into_iter().filter(|m| !m.system).collect()
}

/// 프리셋이 켜는 모듈 (FR-SET-002).
fn choose_preset(a: &Agent, p: &mut Progress, preset: &str) {
    let found = import::detect(a);
    let on = |id: &str| match preset {
        "all" => true,
        "replace" => ESSENTIAL.contains(&id) || found.iter().any(|f| f.def.modules.iter().any(|m| m == id)),
        _ => ESSENTIAL.contains(&id),
    };
    p.modules = modules(a).iter().map(|m| (m.id.to_string(), on(m.id))).collect();
    p.preset = preset.into();
}

/// 고른 모듈을 켜고 끈다. 이미 그 상태인 것은 건드리지 않는다.
async fn apply_modules(a: &Arc<Agent>, p: &Progress) {
    for (m, on) in &p.modules {
        if a.manager.is_enabled(m) != *on {
            if *on {
                conflicts::settle_rivals(a, m);
            }
            crate::settings_ui::set_module_enabled(a, m, *on).await;
        }
    }
}

// ───────────────────────────── 화면 ─────────────────────────────

/// 모듈이 요구하는 권한과 이 OS에서의 제약 (FR-SET-003).
fn card(a: &Agent, m: &x_core::ModuleManifest) -> String {
    let os = a.manager.env().platform.os;
    let mut parts = vec![a.localizer.text(&format!("setup.module.{}", m.id))];
    if !m.permissions.is_empty() {
        let names: Vec<_> =
            m.permissions.iter().map(|p| a.localizer.text(&format!("settings.permission.{}", p.id()))).collect();
        parts.push(a.localizer.render(&LocalizedText::new("setup.needs").arg("names", names.join(", "))));
    }
    let limited = |g: x_core::Grade| m.commands.iter().filter(|c| c.availability.grade(os) == g).count();
    let (b, x) = (limited(x_core::Grade::B) + limited(x_core::Grade::C), limited(x_core::Grade::X));
    if b > 0 {
        parts.push(a.localizer.render(&LocalizedText::new("setup.limited").arg("n", b)));
    }
    if x > 0 {
        parts.push(a.localizer.render(&LocalizedText::new("setup.unsupported").arg("n", x)));
    }
    parts.join(" ")
}

fn module_sections(a: &Agent, p: &Progress) -> Vec<SettingSectionVm> {
    let presets = ["essential", "replace", "all"];
    let found = import::found_any(a);
    let options = presets
        .iter()
        .filter(|x| found || **x != "replace")
        .map(|x| (x.to_string(), a.localizer.text(&format!("setup.preset.{x}"))))
        .collect();
    let choice = ControlVm::Choice { value: p.preset.clone(), options };
    let mut out = vec![section("", vec![row("preset", a.localizer.text("setup.preset_title"), "", choice)])];
    let rows = modules(a)
        .iter()
        .map(|m| {
            let on = p.modules.get(m.id).copied().unwrap_or(false);
            toggle(format!("module.{}", m.id), a.localizer.render(&m.title), card(a, m), on)
        })
        .collect();
    out.push(section(a.localizer.text("setup.modules_title"), rows));
    // 켜면 같은 것을 두고 다툴 앱이 실행 중이면 여기서 먼저 고르게 한다 (FR-SET-047).
    let turning_on = p.modules.iter().filter(|(m, on)| **on && !a.manager.is_enabled(m));
    let rivals: Vec<_> = turning_on.flat_map(|(m, _)| conflicts::rival_rows(a, m)).collect();
    if !rivals.is_empty() {
        out.push(section(a.localizer.text("conflicts.apps"), rivals));
    }
    if p.modules.get("window").copied().unwrap_or(false) {
        out.push(section("", vec![set_row(a)]));
    }
    out
}

/// 창 관리 단축키 세트를 고르는 줄 (FR-SET-023). 지금 배정이 어느 세트와도 다르면 고른 것이 없다.
pub fn set_row(a: &Agent) -> SettingRowVm {
    set_row_with(a, &a.keymap.read())
}

pub fn set_row_with(a: &Agent, km: &x_command::Keymap) -> SettingRowVm {
    let os = a.manager.env().platform.os;
    let fits = |name: &str| {
        x_import::shortcut_set(name).is_some_and(|s| {
            s.iter().all(|(c, k)| {
                let want = x_command::parse_chord(k, os);
                want.is_some() && km.bindings.get(&CommandId::new(c)).and_then(|v| v.first()).copied() == want
            })
        })
    };
    let names = ["rectangle", "magnet"];
    let value = names.iter().find(|n| fits(n)).map_or(String::new(), |n| n.to_string());
    let options = names.iter().map(|n| (n.to_string(), a.localizer.text(&format!("setup.set.{n}")))).collect();
    row("shortcut-set", a.localizer.text("setup.set_title"), "", ControlVm::Choice { value, options })
}

/// 지금 실제로 유효한 주요 단축키.
fn cheats(a: &Agent) -> Vec<SettingRowVm> {
    let os = a.manager.env().platform.os;
    let km = a.keymap.read();
    let reg = a.dispatcher.registry();
    let first = CHEATS.iter().map(|c| CommandId::new(*c));
    let rest = km.bindings.keys().filter(|c| !CHEATS.contains(&c.as_str())).cloned();
    first
        .chain(rest)
        .filter(|c| a.dispatcher.availability(c).is_ok())
        .filter_map(|c| Some(info(a.localizer.render(&reg.get(&c)?.spec.title), km.display_for(&c, os)?)))
        .take(CHEATS.len())
        .collect()
}

fn flag(a: &Agent, key: &str, default: bool) -> bool {
    a.config.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn done_sections(a: &Agent, p: &Progress) -> Vec<SettingSectionVm> {
    let t = |k: &str| a.localizer.text(&format!("setup.{k}"));
    let on: Vec<_> =
        modules(a).iter().filter(|m| a.manager.is_enabled(m.id)).map(|m| a.localizer.render(&m.title)).collect();
    let mut summary = vec![info(t("done.modules"), on.join(", "))];
    if p.imported > 0 {
        summary.push(info(t("done.imported"), p.imported.to_string()));
    }
    let late: Vec<_> =
        perms::missing(a).iter().map(|x| a.localizer.text(&format!("settings.permission.{}", x.id()))).collect();
    if !late.is_empty() {
        summary.push(row("", t("done.deferred"), t("done.deferred_where"), ControlVm::Info { value: late.join(", ") }));
    }
    let combo = a.config.get("input.safety.bypass").and_then(|v| v.as_str().map(String::from));
    let combo = combo.filter(|c| c == "esc-x5").unwrap_or_else(|| "both-shift-esc".into());
    let combo = a.localizer.text(&format!("input.page.{combo}"));
    let mut cheat = cheats(a);
    // 입력이 잘못됐을 때 빠져나오는 조합은 처음부터 알아야 한다 (FR-INP-065).
    cheat.push(info(a.localizer.text("input.page.emergency"), combo));
    let mut options = vec![toggle("autostart", t("done.autostart"), "", flag(a, "settings.autostart", true))];
    if !p.asked_stats {
        for k in ["usage", "crash_reports"] {
            let on = flag(a, &format!("settings.telemetry.{k}"), false);
            options.push(toggle(format!("telemetry.{k}"), t(&format!("done.{k}")), t(&format!("done.{k}_desc")), on));
        }
    }
    vec![
        section(t("done.summary"), summary),
        section(a.localizer.text("module.keymap.title"), cheat),
        section(t("done.options"), options),
    ]
}

/// 열려 있으면 다시 그린다.
pub fn refresh(a: &Agent) {
    let Some(p) = a.setup.st.lock().clone() else { return };
    let mut error = None;
    let mut drop = false;
    let sections = match p.step {
        Step::Welcome => vec![],
        Step::Modules => module_sections(a, &p),
        Step::Import => {
            let (s, e) = import::sections(a);
            (error, drop) = (e, true);
            s
        }
        Step::Permissions => {
            let rows = perms::needed(a).iter().map(|(x, m)| perms::card(a, *x, m)).collect();
            vec![section("", rows)]
        }
        Step::Conflicts => conflicts::sections(a),
        Step::Done => done_sections(a, &p),
    };
    // 남은 단계 수는 건너뛸 단계를 빼고 센다. 지금 단계와 이미 본 단계는 그대로 센다.
    let steps: Vec<_> =
        Step::ALL.into_iter().filter(|s| p.visited.contains(s) || (*s > p.step && applicable(a, *s))).collect();
    let at = steps.iter().position(|s| *s == p.step).unwrap_or(0) as u32 + 1;
    let mut buttons = Vec::new();
    if p.step != Step::Welcome && p.step != Step::Done {
        buttons.push(button(a, "back", ButtonStyle::Normal));
        buttons.push(button(a, if p.step == Step::Permissions { "later" } else { "skip" }, ButtonStyle::Cancel));
    }
    let next = match p.step {
        Step::Import if !import::in_preview(a) => "read",
        Step::Import => "apply",
        Step::Done => "finish",
        _ => "next",
    };
    // 허용하지 않은 채 넘어가는 것은 "나중에"다.
    if p.step != Step::Permissions || perms::missing(a).is_empty() {
        buttons.push(button(a, next, ButtonStyle::Primary));
    }
    let key = if p.step == Step::Import && import::in_preview(a) {
        "import.preview_text".into()
    } else {
        format!("setup.{}.text", p.step.id())
    };
    a.views.show_sheet(
        a,
        SheetVm {
            id: SHEET.into(),
            visible: true,
            title: a.localizer.text(&format!("setup.{}.title", p.step.id())),
            text: a.localizer.text(&key),
            step: Some((at, steps.len() as u32)),
            sections,
            buttons,
            error,
            accepts_drop: drop,
            ..Default::default()
        },
    );
}

// ───────────────────────────── 의도 ─────────────────────────────

pub async fn set_value(a: &Arc<Agent>, key: &str, v: &str) {
    let Some(mut p) = a.setup.st.lock().clone() else { return };
    let on = v.trim() == "true";
    let text = literal(v).and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
    if key == "preset" {
        choose_preset(a, &mut p, &text);
    } else if let Some(m) = key.strip_prefix("module.") {
        p.modules.insert(m.into(), on);
    } else if key == "shortcut-set" {
        if let Err(e) = import::apply_set(a, &text).await {
            a.hud.show(&Feedback::warning("icon.warning", e.message()));
        }
        // 세트를 적용하며 비운 가져오기 상태를 다시 채운다.
        let _ = import::begin(a, None, None).await;
    } else if key == "autostart" || key.starts_with("telemetry.") {
        match a.config.set(&format!("settings.{key}"), if on { "true" } else { "false" }, x_config::Target::Config) {
            Ok(c) => a.on_config_change(c).await,
            Err(e) => a.hud.show(&Feedback::warning("icon.warning", e.message())),
        }
    } else if !conflicts::set_value(a, key, v) {
        import::set_value(a, key, v).await;
    }
    save(a, &p);
    *a.setup.st.lock() = Some(p);
    refresh(a);
}

pub async fn sheet_button(a: &Arc<Agent>, b: &str) {
    let Some(mut p) = a.setup.st.lock().clone() else { return };
    let go = |p: &mut Progress, d: isize| p.step = Step::ALL[(p.step as isize + d).clamp(0, 5) as usize];
    let mut dir = 1;
    match (p.step, b) {
        // 창을 닫으면 지금 단계를 기억하고 다음 실행 때 잇는다.
        (_, "close") => {
            a.setup.st.lock().take();
            a.views.close_sheet(a, SHEET);
            return;
        }
        (Step::Import, "read") => {
            import::read_chosen(a).await;
            return refresh(a);
        }
        (Step::Import, "back") if import::in_preview(a) => {
            import::back_to_pick(a);
            return refresh(a);
        }
        (Step::Done, "finish") => return finish(a, p),
        (_, "back") => {
            dir = -1;
            go(&mut p, -1);
        }
        (Step::Modules, "next") => {
            apply_modules(a, &p).await;
            go(&mut p, 1);
        }
        (Step::Import, "apply") => {
            p.imported += import::run_apply(a).await;
            go(&mut p, 1);
        }
        (Step::Conflicts, "next") => {
            conflicts::resolve(a);
            go(&mut p, 1);
        }
        (_, "next" | "skip" | "later") => go(&mut p, 1),
        _ => return,
    }
    enter(a, p, dir).await;
}

fn finish(a: &Arc<Agent>, mut p: Progress) {
    p.finished = true;
    p.asked_stats = true;
    save(a, &p);
    a.setup.st.lock().take();
    a.views.close_sheet(a, SHEET);
    a.sync_autostart();
}

impl Agent {
    /// 로그인 시 실행을 설정에 맞춘다 (FR-SET-007). 값이 바뀌었을 때만 등록하므로, 사용자가 시스템 설정에서
    /// 직접 끈 것을 다시 켜지 않는다.
    pub(crate) fn sync_autostart(&self) {
        if !finished(self) {
            return;
        }
        let want = flag(self, "settings.autostart", true);
        if StateStore::get(self.db.as_ref(), "settings", "autostart") == Some(json!(want)) {
            return;
        }
        match self.manager.env().platform.host.set_autostart(want) {
            Ok(()) => StateStore::set(self.db.as_ref(), "settings", "autostart", json!(want)),
            Err(e) => tracing::warn!(error = %e, "로그인 시 실행을 바꾸지 못함"),
        }
    }
}
