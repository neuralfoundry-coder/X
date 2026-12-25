//! 자동화 창 (specs/09 §7): 규칙·프로필·활동 기록·시뮬레이터·갤러리. 고른 탭과 편집 중인 초안을 갖고,
//! 셸이 보낸 `op`을 처리해 뷰 모델을 다시 보낸다.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::Value as Json;
use x_config::{ConfigFile, Source, Target};
use x_context::edit::{self, DraftAction, EditError};
use x_context::engine::Engine;
use x_context::host::Record;
use x_context::ui::{self, EditorState, Text, choice};
use x_context::{cards, gallery, value::Value};
use x_core::command::ArgKind;
use x_core::{CommandEntry, CommandId, Feedback, Localizer};
use x_i18n::LocalizedText;
use x_pal::ClipContent;
use x_viewmodel::{ContextVm, OverrideVm, RuleLogVm};

use crate::{Agent, context};

const TABS: &[&str] = &["rules", "profiles", "log", "simulator", "gallery"];
const LOG_ROWS: usize = 200;
/// 가져올 파일의 최대 크기.
const IMPORT_MAX: u64 = 1024 * 1024;
/// 신호가 잇달아 바뀔 때 다시 그리는 간격.
const COALESCE: Duration = Duration::from_millis(16);

/// 셸이 보내는 의도. 쓰는 칸은 `op`마다 다르다.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Op {
    op: String,
    id: String,
    key: String,
    index: usize,
    value: String,
}

#[derive(Default)]
struct St {
    visible: bool,
    tab: String,
    editor: Option<EditorState>,
    message: Option<String>,
    log_rule: String,
    log_event: String,
    /// 시뮬레이터에 적은 글자.
    typed: BTreeMap<String, String>,
    /// 갤러리의 빈칸 (`템플릿/칸`).
    filled: BTreeMap<String, String>,
    observing: bool,
}

#[derive(Default)]
pub struct ContextUi {
    st: Mutex<St>,
    dirty: AtomicBool,
}

struct Loc<'a>(&'a Localizer);

impl Text for Loc<'_> {
    fn render(&self, t: &LocalizedText) -> String {
        self.0.render(t)
    }
}

fn on(v: &str) -> bool {
    v == "true"
}

fn opt(v: &str) -> Option<String> {
    let v = v.trim();
    (!v.is_empty()).then(|| v.to_string())
}

/// 이름에서 ID를 만든다. 영문이 없으면 번호를 쓴다.
fn slug(name: &str, prefix: &str, taken: impl Fn(&str) -> bool) -> String {
    let s: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    let base = if s.is_empty() { prefix.to_string() } else { s };
    if !taken(&base) {
        return base;
    }
    (2..).map(|n| format!("{base}-{n}")).find(|s| !taken(s)).unwrap_or(base)
}

/// 입력란의 글자를 인자 종류에 맞는 값으로.
fn arg_value(kind: Option<&ArgKind>, text: &str) -> Json {
    let text = text.trim();
    match kind {
        Some(ArgKind::Bool) => Json::Bool(on(text)),
        Some(ArgKind::Int { .. } | ArgKind::Float { .. }) => {
            serde_json::from_str::<serde_json::Number>(text).map_or_else(|_| Json::String(text.into()), Json::Number)
        }
        Some(ArgKind::List { item }) => Json::Array(
            text.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| arg_value(Some(item), s)).collect(),
        ),
        _ => Json::String(text.into()),
    }
}

impl ContextUi {
    pub fn open_tab(&self, a: &Arc<Agent>, tab: &str) {
        {
            let mut s = self.st.lock();
            s.visible = true;
            s.tab = tab.into();
            s.message = None;
        }
        self.push(a);
    }

    /// 규칙 목록을 연다. `id`가 있으면 그 규칙의 편집기를 연다.
    pub fn open_rules(&self, a: &Arc<Agent>, id: Option<&str>) {
        if let Some(e) = a.context.engine()
            && let Some(r) = id.and_then(|id| e.rule(id))
        {
            self.st.lock().editor =
                Some(EditorState { original: Some(r.id.clone()), draft: ui::draft_of(&r), ..Default::default() });
        }
        self.open_tab(a, "rules");
    }

    pub fn open_log(&self, a: &Arc<Agent>, rule: Option<&str>) {
        {
            let mut s = self.st.lock();
            s.log_rule = rule.unwrap_or_default().into();
            s.log_event.clear();
        }
        self.open_tab(a, "log");
    }

    /// 창이 열려 있으면 곧 다시 그린다. 잇단 변화는 한 번으로 묶는다.
    pub fn refresh(&self, a: &Arc<Agent>) {
        if !self.st.lock().visible || self.dirty.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = Arc::downgrade(a);
        a.handle.spawn(async move {
            tokio::time::sleep(COALESCE).await;
            if let Some(a) = me.upgrade() {
                a.context.ui.dirty.store(false, Ordering::SeqCst);
                if a.context.ui.st.lock().visible {
                    a.context.ui.push(&a);
                }
            }
        });
    }

    /// 프로필이 정한 설정을 바꾸려 하면 세 선택지를 묻는다 (FR-CTX-047). 물었으면 참.
    pub fn ask_override(&self, a: &Arc<Agent>, key: &str, toml_value: &str) -> bool {
        let Some(e) = a.config.get_explain(key) else { return false };
        let pinned = a.context.pins.lock().contains_key(key);
        if e.source != Source::Profile && !(pinned && e.source == Source::Session) {
            return false;
        }
        let Some((_, name)) = e.layers.iter().rev().find_map(|l| l.profile.clone()) else { return false };
        let x = Loc(&a.localizer);
        let label = |k: &str| x.render(&LocalizedText::new(format!("context.override.{k}")).arg("profile", &name));
        let vm = OverrideVm {
            title: label("title"),
            message: label("message"),
            key: key.into(),
            toml_value: toml_value.into(),
            choices: ["profile", "session", "config"].iter().map(|k| choice(*k, label(k))).collect(),
            cancel_label: x.t("context.button.cancel"),
        };
        a.shell.view("context_override", serde_json::to_value(vm).unwrap_or_default());
        true
    }

    async fn apply_override(&self, a: &Arc<Agent>, op: &Op) -> Result<(), LocalizedText> {
        let v = x_config::parse_value_str(&op.value);
        let profile = a
            .config
            .get_explain(&op.key)
            .and_then(|e| e.layers.iter().rev().find_map(|l| l.profile.clone()))
            .map(|(id, _)| id);
        match (op.id.as_str(), profile) {
            ("profile", Some(id)) => {
                a.config.check_value(&op.key, &v).map_err(|e| e.message())?;
                // 고정해 둔 값이 남아 있으면 바꾼 값이 가려진다.
                if a.context.pins.lock().remove(&op.key).is_some() {
                    let change = a.config.session_clear(&op.key);
                    a.on_config_change(change).await;
                }
                self.profiles_file(a, |d| edit::set_profile_value(d, &id, &op.key, Some(&v))).await
            }
            ("session", Some(id)) => {
                let change = a.config.session_set(&op.key, v).map_err(|e| e.message())?;
                a.context.pins.lock().insert(op.key.clone(), id);
                a.on_config_change(change).await;
                Ok(())
            }
            ("config", _) => {
                let change = a.config.set(&op.key, &op.value, Target::Config).map_err(|e| e.message())?;
                a.on_config_change(change).await;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn rules_file(
        &self,
        a: &Arc<Agent>,
        f: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<(), EditError>,
    ) -> Result<(), LocalizedText> {
        context::edit_file(a, ConfigFile::Rules, f).await
    }

    async fn profiles_file(
        &self,
        a: &Arc<Agent>,
        f: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<(), EditError>,
    ) -> Result<(), LocalizedText> {
        context::edit_file(a, ConfigFile::Profiles, f).await
    }

    pub async fn intent(&self, a: &Arc<Agent>, json: Json) {
        let Ok(op) = serde_json::from_value::<Op>(json) else { return };
        let Some(e) = a.context.engine().cloned() else { return };
        self.st.lock().message = None;
        let res = if op.op == "override" {
            self.apply_override(a, &op).await
        } else if op.op.starts_with("ed_") {
            self.editor_op(a, &e, &op).await
        } else {
            self.list_op(a, &e, &op).await
        };
        match res {
            Ok(()) => {}
            Err(t) => {
                let text = a.localizer.render(&t);
                if self.st.lock().visible {
                    self.st.lock().message = Some(text);
                } else {
                    a.hud.show(&Feedback::warning("icon.warning", t));
                }
            }
        }
        if self.st.lock().visible {
            self.push(a);
        }
        a.settings.refresh(a);
    }

    fn say(&self, a: &Agent, t: LocalizedText) {
        let text = a.localizer.render(&t);
        self.st.lock().message = Some(text);
    }

    async fn list_op(&self, a: &Arc<Agent>, e: &Arc<Engine>, op: &Op) -> Result<(), LocalizedText> {
        let id = op.id.as_str();
        let fail = |e: x_core::CommandError| e.message();
        match op.op.as_str() {
            "close" => {
                let mut s = self.st.lock();
                s.visible = false;
                s.editor = None;
                s.typed.clear();
                if std::mem::take(&mut s.observing) {
                    e.observe_all(false);
                }
                a.shell.view("context", serde_json::json!({ "visible": false }));
            }
            "tab" => {
                let mut s = self.st.lock();
                s.tab = op.value.clone();
                s.editor = None;
            }
            "new_rule" => {
                let mut ed = EditorState::default();
                ed.draft.kind = "state".into();
                ed.draft.enabled = true;
                ed.draft.id = slug("", "rule", |s| e.rule(s).is_some());
                self.st.lock().editor = Some(ed);
            }
            "edit" => self.open_rules(a, Some(id)),
            "run" => {
                let done = context::run_rule(e, id).await.map_err(fail)?;
                if let Some(f) = done.feedback {
                    self.say(a, f.text);
                }
                if let Some(u) = done.undo {
                    a.dispatcher.push_undo(CommandId::new("context.rule.run"), u);
                }
            }
            "show_log" => self.open_log(a, Some(id)),
            "set_rule" | "enable_rule" => {
                let want = op.op == "enable_rule" || on(&op.value);
                context::set_rule_enabled(a, e, id, want, None, false).await.map_err(|err| match err {
                    x_core::CommandError::ProRequired => {
                        LocalizedText::new("context.block.limit").arg("count", x_context::engine::FREE_RULES)
                    }
                    err => err.message(),
                })?;
            }
            "delete_rule" => {
                self.rules_file(a, |d| edit::remove(d, "rule", id)).await?;
                context::forget_approvals(a, id);
            }
            "approve" => {
                let r = e.rule(id).ok_or_else(|| LocalizedText::new("context.rule.not_found").arg("name", id))?;
                context::approve(a, &r);
            }
            "enable_module" => crate::settings_ui::set_module_enabled(a, id, true).await,
            "grant_permission" => {
                let args = serde_json::json!({ "permission": id });
                let _ = a.invoke_async("settings.permissions.show", args, x_core::Origin::Settings, false).await;
                e.recheck();
            }
            "upgrade" => a.settings.open(a, Some("general")),
            "pause" => {
                e.toggle_pause(None);
            }
            "dry_run" => {
                let change = a.config.set("context.dry_run", &op.value, Target::Config).map_err(|e| e.message())?;
                a.on_config_change(change).await;
            }
            // ── 프로필 ──
            "toggle_profile" => {
                let args = serde_json::json!({ "name": id });
                a.invoke_async("context.profile.toggle", args, x_core::Origin::Settings, false).await.map_err(fail)?;
            }
            "new_profile" => {
                let name = opt(&op.value).ok_or_else(|| LocalizedText::new("context.edit.value"))?;
                let all = e.profiles();
                let new = slug(&name, "profile", |s| all.iter().any(|p| p.id == s));
                self.profiles_file(a, |d| edit::save_profile(d, None, &new, &name, 0, None)).await?;
            }
            // `monitor.interval = "10s"`. 값을 비우면 그 설정을 뺀다.
            "profile_set" => {
                let (key, v) = op.value.split_once('=').ok_or_else(|| LocalizedText::new("context.edit.value"))?;
                let (key, v) = (key.trim(), opt(v).map(|v| x_config::parse_value_str(&v)));
                if let Some(v) = &v {
                    a.config.check_value(key, v).map_err(|e| e.message())?;
                }
                self.profiles_file(a, |d| edit::set_profile_value(d, id, key, v.as_ref())).await?;
            }
            "delete_profile" => self.profiles_file(a, |d| edit::remove(d, "profile", id)).await?,
            // ── 주고받기 (FR-CTX-059) ──
            "copy_rule" => self.copy(a, &[id.to_string()], &[])?,
            "copy_profile" => self.copy(a, &[], &[id.to_string()])?,
            "export_file" => {
                let rules: Vec<String> = e.rules().iter().map(|r| r.id.clone()).collect();
                let profiles: Vec<String> = e.profiles().iter().map(|p| p.id.clone()).collect();
                let text = fragment(a, &rules, &profiles);
                std::fs::write(&op.value, text).map_err(io)?;
                self.say(a, LocalizedText::new("context.edit.exported"));
            }
            "paste" => {
                let clip =
                    a.manager.env().platform.clipboard.read().map_err(|e| x_core::CommandError::from(e).message())?;
                self.import(a, &clip.text.unwrap_or_default()).await?;
            }
            "import_file" => {
                if std::fs::metadata(&op.value).map_err(io)?.len() > IMPORT_MAX {
                    return Err(LocalizedText::new("context.edit.not_toml"));
                }
                let text = std::fs::read_to_string(&op.value).map_err(io)?;
                self.import(a, &text).await?;
            }
            // ── 기록 ──
            "log_rule" => self.st.lock().log_rule = op.value.clone(),
            "log_event" => self.st.lock().log_event = op.value.clone(),
            // ── 시뮬레이터 ──
            "sim_value" => {
                let mut s = self.st.lock();
                match opt(&op.value) {
                    Some(v) => {
                        s.typed.insert(id.into(), v);
                    }
                    None => {
                        s.typed.remove(id);
                    }
                }
            }
            "sim_reset" => self.st.lock().typed.clear(),
            // ── 갤러리 ──
            "fill" => {
                self.st.lock().filled.insert(op.key.clone(), op.value.clone());
            }
            "add_template" => self.add_template(a, e, id).await?,
            _ => {}
        }
        Ok(())
    }

    fn copy(&self, a: &Agent, rules: &[String], profiles: &[String]) -> Result<(), LocalizedText> {
        let content = ClipContent { text: Some(fragment(a, rules, profiles)), from_self: true, ..Default::default() };
        let clip = &a.manager.env().platform.clipboard;
        clip.write(&content).map_err(|e| x_core::CommandError::from(e).message())?;
        self.say(a, LocalizedText::new("context.edit.copied"));
        Ok(())
    }

    async fn import(&self, a: &Arc<Agent>, text: &str) -> Result<(), LocalizedText> {
        let mut rules = a.config.document(ConfigFile::Rules);
        let mut profiles = a.config.document(ConfigFile::Profiles);
        let done = edit::import(&mut rules, &mut profiles, text).map_err(LocalizedText::new)?;
        // 두 파일을 다 고칠 수 있을 때만 쓴다. 쓰는 것은 같은 조각을 다시 붙이는 일이다.
        if !done.profiles.is_empty() {
            self.profiles_file(a, |d| {
                *d = profiles;
                Ok(())
            })
            .await?;
        }
        if !done.rules.is_empty() || rules.get("alias").is_some() {
            self.rules_file(a, |d| {
                *d = rules;
                Ok(())
            })
            .await?;
        }
        let key = if done.kept_aliases.is_empty() { "context.edit.imported" } else { "context.edit.imported_kept" };
        let t = LocalizedText::new(key)
            .arg("rules", done.rules.len())
            .arg("profiles", done.profiles.len())
            .arg("aliases", done.kept_aliases.join(", "));
        self.say(a, t);
        Ok(())
    }

    async fn add_template(&self, a: &Arc<Agent>, e: &Arc<Engine>, id: &str) -> Result<(), LocalizedText> {
        let all = context::templates();
        let Some(t) = all.iter().find(|t| t.id == id) else { return Ok(()) };
        let prefix = format!("{id}/");
        let values: BTreeMap<String, String> = {
            let s = self.st.lock();
            let mine = s.filled.iter().filter_map(|(k, v)| Some((k.strip_prefix(&prefix)?.to_string(), v.clone())));
            mine.collect()
        };
        let name = a.localizer.render(&t.title(&values));
        let mut f = gallery::fill(t, name, &values).map_err(|slot| {
            let label = a.localizer.text(&format!("context.gallery.slot.{slot}"));
            LocalizedText::new("context.gallery.fill_first").arg("slot", label)
        })?;
        f.draft.id = slug(&f.draft.id, "rule", |s| e.rule(s).is_some());
        // 한도를 넘으면 꺼진 채로 넣는다 (FR-CTX-036).
        let on = e.rules().iter().filter(|r| r.enabled).count();
        f.draft.enabled = a.dispatcher.policy().pro || on < x_context::engine::FREE_RULES;
        let os = a.manager.env().platform.os.config_key();
        // 다른 규칙이 쓰는 별칭의 값은 바꾸지 않는다. 값이 다르면 새 이름을 붙인다.
        let known = e.rule_set().aliases;
        for (k, v) in &mut f.aliases {
            let same = |old: &Option<Value>| *old == Some(Value::str(v.as_str()));
            if known.get(k).is_some_and(|old| !same(old)) {
                let new = slug(k, "alias", |s| known.contains_key(s));
                for x in [&mut f.draft.on, &mut f.draft.guard, &mut f.draft.hold].into_iter().flatten() {
                    *x = x.replace(&format!("@{k}"), &format!("@{new}"));
                }
                *k = new;
            }
        }
        self.rules_file(a, |d| {
            for (k, v) in &f.aliases {
                edit::set_alias(d, os, k, Some(v))?;
            }
            edit::save_rule(d, None, &f.draft)
        })
        .await?;
        self.open_tab(a, "rules");
        self.say(a, LocalizedText::new("context.gallery.added").arg("rule", f.draft.name.unwrap_or_default()));
        Ok(())
    }

    // ───────────────────────────── 편집기 ─────────────────────────────

    async fn editor_op(&self, a: &Arc<Agent>, e: &Arc<Engine>, op: &Op) -> Result<(), LocalizedText> {
        // 초안을 꺼내 고치고 되돌려 놓는다. 의도는 한 태스크가 차례로 처리하므로 겹치지 않는다.
        let Some(mut s) = self.st.lock().editor.clone() else { return Ok(()) };
        match op.op.as_str() {
            "ed_cancel" => {
                self.st.lock().editor = None;
                return Ok(());
            }
            "ed_save" => return self.save(a, e, s).await,
            "ed_name_layout" => {
                let v = match e.read_signal("env.display.layout") {
                    Ok(Some(Value::Str(v))) => v,
                    _ => return Err(LocalizedText::new("context.signal.read_failed")),
                };
                let os = a.manager.env().platform.os.config_key();
                return self.rules_file(a, |d| edit::set_alias(d, os, op.value.trim(), Some(&v))).await;
            }
            _ => edit_draft(e, a, &mut s, op),
        }
        self.st.lock().editor = Some(s);
        Ok(())
    }

    async fn save(&self, a: &Arc<Agent>, e: &Arc<Engine>, mut s: EditorState) -> Result<(), LocalizedText> {
        // 이름만 적은 새 규칙에는 이름으로 ID를 만들어 준다.
        if s.draft.id.trim().is_empty() {
            let name = s.draft.name.clone().unwrap_or_default();
            s.draft.id = slug(&name, "rule", |x| e.rule(x).is_some());
        }
        let (_, errors) = ui::check_draft(e, &s.draft, s.original.as_deref());
        if let Some(t) = errors.into_iter().next() {
            return Err(t);
        }
        let new_on = s.draft.enabled && s.original.as_deref().and_then(|o| e.rule(o)).is_none_or(|r| !r.enabled);
        let count = e.rules().iter().filter(|r| r.enabled).count();
        let limited = new_on && !a.dispatcher.policy().pro && count >= x_context::engine::FREE_RULES;
        if limited {
            s.draft.enabled = false;
        }
        self.rules_file(a, |d| edit::save_rule(d, s.original.as_deref(), &s.draft)).await?;
        if let Some(o) = s.original.as_deref().filter(|o| *o != s.draft.id) {
            context::forget_approvals(a, o);
        }
        self.st.lock().editor = None;
        if limited {
            self.say(a, LocalizedText::new("context.block.limit").arg("count", x_context::engine::FREE_RULES));
        }
        Ok(())
    }

    // ───────────────────────────── 그리기 ─────────────────────────────

    fn push(&self, a: &Arc<Agent>) {
        let Some(e) = a.context.engine() else { return };
        let x = Loc(&a.localizer);
        let commands: Vec<CommandEntry> = a.manager.env().commands.entries();
        let mut s = self.st.lock();
        if !TABS.contains(&s.tab.as_str()) {
            s.tab = "rules".into();
        }
        // 시뮬레이터와 편집기는 지금 값을 보인다. 그동안만 모든 신호를 본다.
        let observe = s.tab == "simulator" || s.editor.is_some();
        if observe != s.observing {
            s.observing = observe;
            e.observe_all(observe);
        }
        let button = |key: &str, op: &str| ui::button(&x, key, op, "");
        let mut vm = ContextVm {
            visible: true,
            title: x.t("module.automation.title"),
            tabs: TABS.iter().map(|t| choice(*t, x.t(&format!("context.tab.{t}")))).collect(),
            tab: s.tab.clone(),
            message: s.message.clone(),
            cancel_label: x.t("context.button.cancel"),
            ..Default::default()
        };
        let dry = a.config.get("context.dry_run").and_then(|v| v.as_bool()).unwrap_or(false);
        vm.banner = if a.safe_mode.load(Ordering::SeqCst) {
            Some(x.t("context.banner.safe_mode"))
        } else if e.is_paused() {
            Some(x.t("context.engine.paused"))
        } else if dry {
            Some(x.t("context.banner.dry_run"))
        } else {
            None
        };
        match s.tab.as_str() {
            "rules" => {
                if let Some(ed) = &s.editor {
                    vm.editor = Some(ui::editor(e, &x, &commands, ed));
                } else {
                    vm.rules = ui::rule_rows(e, &x, &commands);
                    vm.empty = vm.rules.is_empty().then(|| x.t("context.empty.rules"));
                    let pause = if e.is_paused() { "context.button.resume" } else { "context.button.pause" };
                    vm.buttons = vec![
                        button("context.button.new_rule", "new_rule"),
                        button("context.button.paste", "paste"),
                        button("context.button.import", "import_file"),
                        button("context.button.export", "export_file"),
                        button(pause, "pause"),
                    ];
                }
            }
            "profiles" => {
                let pro = a.dispatcher.policy().pro;
                vm.profiles = ui::profile_rows(e, &x, &|k| a.config.is_protected(k), pro);
                vm.empty = vm.profiles.is_empty().then(|| x.t("context.empty.profiles"));
                vm.buttons =
                    vec![button("context.button.new_profile", "new_profile"), button("context.button.paste", "paste")];
            }
            "log" => {
                let rows = a.db.rule_activity(opt(&s.log_rule).as_deref(), opt(&s.log_event).as_deref(), LOG_ROWS);
                let mut rules = vec![choice("", x.t("context.log.all"))];
                rules.extend(e.rules().iter().map(|r| choice(&r.id, &r.name)));
                let items: Vec<_> = rows
                    .into_iter()
                    .filter_map(|r| {
                        let rec = serde_json::from_value::<Record>(r.detail).ok()?;
                        Some(ui::log_item(&x, &commands, r.id, &rec))
                    })
                    .collect();
                vm.empty = items.is_empty().then(|| x.t("context.empty.log"));
                vm.log = Some(RuleLogVm {
                    rule: s.log_rule.clone(),
                    rules,
                    event: s.log_event.clone(),
                    events: ui::log_events(&x),
                    items,
                });
            }
            "simulator" => {
                let over: BTreeMap<String, Value> =
                    s.typed.iter().filter_map(|(k, v)| Some((k.clone(), Engine::parse_virtual(k, v)?))).collect();
                if !s.typed.is_empty() {
                    vm.banner = Some(x.t("context.banner.virtual"));
                    vm.buttons = vec![button("context.button.sim_reset", "sim_reset")];
                }
                vm.simulator = Some(ui::simulator(e, &x, &over, &s.typed));
            }
            _ => {
                let pro = a.dispatcher.policy().pro;
                vm.gallery = ui::gallery(e, &x, &commands, &context::templates(), pro, &s.filled);
            }
        }
        drop(s);
        a.shell.view("context", serde_json::to_value(vm).unwrap_or_default());
    }
}

fn io(e: std::io::Error) -> LocalizedText {
    LocalizedText::new("context.edit.io").arg("detail", e.kind())
}

fn fragment(a: &Agent, rules: &[String], profiles: &[String]) -> String {
    let doc = |f| a.config.document(f);
    edit::export(&doc(ConfigFile::Rules), rules, &doc(ConfigFile::Profiles), profiles)
}

/// 초안 하나를 고친다. `key`는 조건(`on` `while` `if`)이나 액션 목록(`do` `exit`), `index`는 그 안의 차례다.
fn edit_draft(e: &Engine, a: &Agent, s: &mut EditorState, op: &Op) {
    let d = &mut s.draft;
    let v = op.value.as_str();
    match op.op.as_str() {
        "ed_field" => match op.key.as_str() {
            "name" => d.name = opt(v),
            "id" => d.id = v.trim().into(),
            "kind" if v != d.kind => {
                // 종류마다 쓰는 키가 다르다. 조건은 옮기고 맞지 않는 것은 버린다.
                d.kind = v.into();
                if v == "event" {
                    d.on = d.hold.take();
                    d.exit.clear();
                    d.actions.iter_mut().for_each(|x| x.on_exit = None);
                } else {
                    d.hold = d.on.take();
                    (d.guard, d.on_change, d.cooldown, d.at_startup) = (None, None, None, false);
                }
            }
            "settle" => d.settle = opt(v),
            "cooldown" => d.cooldown = opt(v),
            "priority" => d.priority = v.trim().parse().unwrap_or(d.priority),
            "notify" => d.notify = on(v),
            "at_startup" => d.at_startup = on(v),
            "dry_run" => d.dry_run = on(v),
            "on_error" => d.on_error = opt(v),
            "on_change" => {
                d.on_change = opt(v);
                if d.on_change.is_some() {
                    d.on = None;
                }
            }
            _ => {}
        },
        "ed_toggle_text" => {
            if !s.text_mode.remove(&op.key) {
                s.text_mode.insert(op.key.clone());
            }
        }
        "ed_text" | "ed_join" | "ed_add_card" | "ed_remove_card" | "ed_card_signal" | "ed_card_op"
        | "ed_card_value" | "ed_card_negate" => {
            let slot = match op.key.as_str() {
                "on" => &mut d.on,
                "while" => &mut d.hold,
                "if" => &mut d.guard,
                _ => return,
            };
            if op.op == "ed_text" {
                *slot = opt(v);
                return;
            }
            let fresh = |id: &str| cards::suggest(id, e.read_signal(id).ok().flatten().as_ref());
            let new = ui::edit_cards(slot.as_deref().unwrap_or(""), |c| {
                let i = op.index;
                match op.op.as_str() {
                    "ed_join" => c.join = if v == "or" { cards::Join::Or } else { cards::Join::And },
                    "ed_add_card" => c.items.extend(fresh(v)),
                    "ed_remove_card" if i < c.items.len() => {
                        c.items.remove(i);
                    }
                    "ed_card_signal" => {
                        if let (Some(x), Some(n)) = (c.items.get_mut(i), fresh(v)) {
                            *x = n;
                        }
                    }
                    "ed_card_op" => {
                        if let Some(x) = c.items.get_mut(i) {
                            // 목록을 받는 연산자로 바꾸면 값의 모양도 맞춘다.
                            let list = v.ends_with("in");
                            let was = x.value.starts_with('[') || x.value.contains("..");
                            if list && !was {
                                x.value = format!("[{}]", x.value);
                            } else if !list && was {
                                let first = x.value.trim_matches(['[', ']']).split([',']).next().unwrap_or_default();
                                x.value = first.split("..").next().unwrap_or_default().trim().to_string();
                            }
                            x.op = v.into();
                        }
                    }
                    "ed_card_value" => {
                        if let Some(x) = c.items.get_mut(i) {
                            x.value = v.trim().into();
                        }
                    }
                    "ed_card_negate" => {
                        if let Some(x) = c.items.get_mut(i) {
                            x.negated = !x.negated;
                        }
                    }
                    _ => {}
                }
            });
            if let Some(t) = new {
                // 값 칸의 오타로 식이 깨지면 카드로 되돌릴 수 없으므로 글 편집으로 넘긴다.
                *slot = opt(&t);
            }
        }
        "ed_add_action" | "ed_remove_action" | "ed_move_action" | "ed_action_arg" | "ed_action_exit" => {
            let list = if op.key == "exit" { &mut d.exit } else { &mut d.actions };
            let i = op.index;
            match op.op.as_str() {
                "ed_add_action" => list.push(DraftAction { run: v.into(), ..Default::default() }),
                "ed_remove_action" if i < list.len() => {
                    list.remove(i);
                }
                "ed_move_action" if v == "up" && i > 0 && i < list.len() => list.swap(i, i - 1),
                "ed_move_action" if v == "down" && i + 1 < list.len() => list.swap(i, i + 1),
                "ed_action_arg" => {
                    let Some(x) = list.get_mut(i) else { return };
                    let reg = a.dispatcher.registry();
                    let spec = reg.get(&CommandId::new(&x.run)).map(|c| c.spec.args.clone()).unwrap_or_default();
                    let kind = spec.iter().find(|s| s.name == op.id).map(|s| &s.kind);
                    match opt(v) {
                        Some(v) => {
                            x.args.insert(op.id.clone(), arg_value(kind, &v));
                        }
                        None => {
                            x.args.remove(&op.id);
                        }
                    }
                }
                "ed_action_exit" => {
                    if let Some(x) = list.get_mut(i) {
                        x.on_exit = opt(v).filter(|v| v != "revert");
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_valid_and_unique() {
        assert_eq!(slug("Work Hours!", "rule", |_| false), "work-hours");
        assert_eq!(slug("데스크", "rule", |s| s == "rule"), "rule-2");
    }

    #[test]
    fn arguments_follow_the_schema() {
        assert_eq!(arg_value(Some(&ArgKind::Bool), "true"), Json::Bool(true));
        assert_eq!(arg_value(Some(&ArgKind::Int { min: None, max: None }), "3"), serde_json::json!(3));
        assert_eq!(arg_value(Some(&ArgKind::Percent), "80%"), serde_json::json!("80%"));
        let list = ArgKind::List { item: Box::new(ArgKind::String) };
        assert_eq!(arg_value(Some(&list), "a, b"), serde_json::json!(["a", "b"]));
    }
}
