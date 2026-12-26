//! 컨텍스트 엔진 조립: 디스패처·설정·저장소 연결과 `context.*` 커맨드 (specs/09).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, Weak};

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value as Json, json};
use tokio::sync::mpsc;
use toml_edit::DocumentMut;
use x_command::{CoreHandler, rule_trust_source};
use x_config::{ConfigFile, ProfileLayer};
use x_context::clock::SystemClock;
use x_context::edit;
use x_context::engine::{Engine, Saved, Settings};
use x_context::gallery::{self, Slot, Template};
use x_context::host::{CommandInfo, Host, Layer, Notice, Record};
use x_context::profiles::{Active, Owner, parse_profiles};
use x_context::rules::{Rule, parse_rules};
use x_core::*;
use x_i18n::LocalizedText;
use x_pal::Permission;
use x_store::RuleActivity;

use crate::Agent;
use crate::context_ui::ContextUi;

/// 코어가 직접 맡아 늘 켜져 있는 모듈.
const SYSTEM: &[&str] = &["command", "settings", "context"];
/// 한 번에 묶어 쓰는 기록 수.
const LOG_BATCH: usize = 64;
/// 규칙이 기간 없이 다른 규칙을 끌 때의 길이. 규칙은 사용자 파일을 고치지 않는다 (specs/09 §9).
const RULE_OFF: i64 = 10 * 365 * 86_400;

pub struct ContextHub {
    engine: OnceLock<Arc<Engine>>,
    pub ui: ContextUi,
    /// "지금만 바꾸기"로 고정한 키 → 그때 그 키를 정하던 프로필 (FR-CTX-047).
    pub pins: Mutex<HashMap<String, String>>,
}

impl Default for ContextHub {
    fn default() -> Self {
        Self { engine: OnceLock::new(), ui: ContextUi::default(), pins: Mutex::default() }
    }
}

impl ContextHub {
    pub fn engine(&self) -> Option<&Arc<Engine>> {
        self.engine.get()
    }
}

/// 갤러리의 템플릿: 앱과 함께 온 것과 모듈이 내놓는 것 (FR-CTX-038, FR-MNB-073).
pub fn templates() -> Vec<Template> {
    let mut all = gallery::templates();
    let more = x_mod_menubar::rule_templates();
    all.extend(more.as_array().into_iter().flatten().filter_map(module_template));
    all
}

/// 모듈의 템플릿을 갤러리의 모양으로. 이름을 받는 칸은 별칭으로 바꿔 식에 글자가 섞이지 않게 한다.
fn module_template(v: &Json) -> Option<Template> {
    let mut rule: edit::Draft = serde_json::from_value(v["rule"].clone()).ok()?;
    if let Some(exit) = v.get("exit").filter(|e| !e.is_null()) {
        // 되돌리는 커맨드가 따로 있으므로 자동 되돌리기와 겹치지 않게 한다.
        rule.actions.iter_mut().for_each(|a| a.on_exit = Some("keep".into()));
        rule.exit.push(serde_json::from_value(exit.clone()).ok()?);
    }
    let params = v["params"].as_array()?.iter().filter_map(Json::as_str);
    let slot = params
        .map(|p| {
            let quoted = format!("'{{{p}}}'");
            let mut alias = false;
            for c in [&mut rule.on, &mut rule.guard, &mut rule.hold].into_iter().flatten() {
                if c.contains(&quoted) {
                    *c = c.replace(&quoted, &format!("@{p}"));
                    alias = true;
                }
            }
            let signal = (p == "app").then(|| "env.app.running".to_string());
            let default = (p == "percent").then(|| "20".to_string());
            Slot { id: p.to_string(), signal, default, alias }
        })
        .collect();
    Some(Template {
        id: format!("menubar-{}", v["id"].as_str()?),
        title: v["title"].as_str().map(String::from),
        pro: v["tier"] == "pro",
        slot,
        rule,
    })
}

pub fn manifest() -> ModuleManifest {
    let mut m = ModuleManifest::new("context", "icon.command");
    m.system = true;
    m.load = LoadPolicy::Eager;
    m.signals = vec!["context.profile.active", "context.engine.paused"];
    let text = |n: &str| ArgSpec::new(n, ArgKind::String);
    let duration = || ArgSpec::new("duration", ArgKind::Duration);
    let active: &[&'static str] = &["context.profile.active"];
    m.commands = vec![
        CommandSpec::new("context.profile.activate", "icon.context.profile")
            .arg(text("name").required())
            .arg(duration())
            .undoable()
            .signals(active)
            .keywords(&["profile", "프로필"]),
        CommandSpec::new("context.profile.deactivate", "icon.context.profile")
            .arg(text("name"))
            .undoable()
            .signals(active)
            .keywords(&["profile", "프로필"]),
        CommandSpec::new("context.profile.toggle", "icon.context.profile")
            .arg(text("name").required())
            .signals(active)
            .keywords(&["profile", "프로필"]),
        CommandSpec::new("context.rule.enable", "icon.context.rule").arg(text("id").required()).undoable(),
        CommandSpec::new("context.rule.disable", "icon.context.rule")
            .arg(text("id").required())
            .arg(duration())
            .undoable(),
        // 규칙의 액션을 대신 부르므로 바깥에서는 허용을 받아야 한다.
        CommandSpec {
            uses_os_grants: true,
            ..CommandSpec::new("context.rule.run", "icon.context.rule").arg(text("id").required()).undoable()
        },
        // 다른 프로그램이 읽어도 되는지 묻는 자리. 허용은 프로그램마다 따로 남는다 (specs/10 §8.8).
        CommandSpec {
            hidden: true,
            uses_os_grants: true,
            ..CommandSpec::new(crate::hud::READ_PRIVATE, "icon.context.log")
        },
        CommandSpec::new("context.rule.edit", "icon.context.rule").arg(text("id")).keywords(&[
            "rules",
            "automation",
            "규칙",
            "자동화",
        ]),
        CommandSpec::new("context.engine.pause", "icon.context.rule")
            .arg(duration())
            .signals(&["context.engine.paused"])
            .keywords(&["pause rules", "규칙 멈춤"]),
        CommandSpec::new("context.log.show", "icon.context.log").arg(text("rule")).keywords(&["activity", "규칙 기록"]),
        CommandSpec::new("context.simulator.show", "icon.context.simulator").keywords(&["simulate", "모의"]),
        CommandSpec::new("context.gallery.show", "icon.context.gallery").keywords(&["templates", "추천 규칙"]),
    ];
    m
}

// ───────────────────────────── 엔진이 바깥에 바라는 것 ─────────────────────────────

/// 디스패처가 맡아 둔 되돌리기 하나. 쓰지 않고 버리면 맡긴 것도 지운다.
struct HeldUndo {
    dispatcher: Arc<x_command::Dispatcher>,
    token: u64,
}

impl Drop for HeldUndo {
    fn drop(&mut self) {
        self.dispatcher.forget_undo(self.token);
    }
}

struct AgentHost {
    agent: Weak<Agent>,
    log: mpsc::UnboundedSender<RuleActivity>,
}

#[async_trait]
impl Host for AgentHost {
    async fn run(&self, inv: Invocation) -> Result<Option<Undo>, CommandError> {
        let d = self.agent.upgrade().ok_or(CommandError::Cancelled)?.dispatcher.clone();
        let label = LocalizedText::new(format!("cmd.{}.title", inv.command));
        let out = d.run(inv).await?;
        // 되돌리기는 디스패처가 맡아 둔다. 사용자가 그 뒤에 손으로 바꾼 값은 덮어쓰지 않는다 (FR-CMD-039).
        Ok(out.undo_token.map(|token| {
            let held = Arc::new(HeldUndo { dispatcher: d, token });
            Undo::new(label, move || async move {
                // 그 사이 사용자가 바꾼 값이라 건드리지 않았다. 되돌렸다고 기록하지 않게 알린다.
                match held.dispatcher.undo_rule(held.token).await? {
                    true => Ok(()),
                    false => Err(CommandError::Ignored),
                }
            })
        }))
    }

    fn command(&self, id: &str) -> Option<CommandInfo> {
        let a = self.agent.upgrade()?;
        let id = CommandId::new(id);
        let spec = a.dispatcher.registry().get(&id)?.spec.clone();
        let by_hand = crate::manifests::BY_HAND.contains(&id.as_str());
        let error = by_hand.then(|| CommandError::Denied { reason: "error.command.by_hand".into() });
        Some(CommandInfo { spec, error: error.or_else(|| a.dispatcher.availability(&id).err()) })
    }

    fn unapproved(&self, rule: &str, run: &str, args: &ArgValues) -> Vec<String> {
        let Some(a) = self.agent.upgrade() else { return vec![] };
        let targets = a.dispatcher.targets_with_args(&CommandId::new(run), args);
        targets
            .into_iter()
            .filter(|(id, args, risk)| {
                *risk != Risk::Safe && !a.db.trusted("rule", &rule_trust_source(rule, args), id.as_str())
            })
            .map(|(id, ..)| id.to_string())
            .collect()
    }

    fn module_available(&self, module: &str) -> bool {
        SYSTEM.contains(&module) || self.agent.upgrade().is_some_and(|a| a.manager.is_available(module))
    }

    fn pro(&self) -> bool {
        self.agent.upgrade().is_some_and(|a| a.dispatcher.policy().pro)
    }

    fn apply_profiles(&self, layers: Vec<Layer>) {
        let Some(a) = self.agent.upgrade() else { return };
        let pro = self.pro();
        let layers: Vec<ProfileLayer> = layers
            .into_iter()
            .map(|mut l| {
                // 메뉴바 덮어쓰기는 Pro다 (FR-CTX-048).
                if !pro {
                    l.set.remove("menubar");
                }
                ProfileLayer { id: l.id, name: l.name, set: l.set }
            })
            .collect();
        let gone: Vec<String> = {
            let mut pins = a.context.pins.lock();
            let gone: Vec<_> =
                pins.iter().filter(|(_, p)| !layers.iter().any(|l| l.id == **p)).map(|(k, _)| k.clone()).collect();
            gone.iter().for_each(|k| {
                pins.remove(k);
            });
            gone
        };
        let mut change = a.config.set_profiles(layers);
        for k in gone {
            change.sections.extend(a.config.session_clear(&k).sections);
        }
        change.sections.sort();
        change.sections.dedup();
        if !change.sections.is_empty() {
            let me = a.clone();
            a.handle.spawn(async move { me.on_config_change(change).await });
        }
    }

    fn log(&self, r: Record) {
        let event = serde_json::to_value(r.event).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        let row = RuleActivity {
            id: 0,
            ts: r.ts,
            rule: r.rule.clone(),
            event,
            failed: r.failed(),
            detail: serde_json::to_value(&r).unwrap_or(Json::Null),
        };
        let _ = self.log.send(row);
        self.changed();
    }

    fn notify(&self, n: Notice) {
        let Some(a) = self.agent.upgrade() else { return };
        let failed_rule = match &n {
            Notice::Failed { rule, .. } => Some(rule.clone()),
            _ => None,
        };
        let f = match n {
            Notice::Ran { name } => {
                Feedback::info("icon.context.rule", LocalizedText::new("context.notice.ran").arg("rule", name))
            }
            Notice::Failed { name, reason, .. } => Feedback::warning(
                "icon.warning",
                LocalizedText::new("context.notice.failed")
                    .arg("rule", name)
                    .arg("reason", a.localizer.render(&reason)),
            )
            .with_action(LocalizedText::new("context.button.log"), "context.log.show"),
            Notice::LoopPaused { names } => Feedback::warning(
                "icon.warning",
                LocalizedText::new("context.notice.loop").arg("rules", names.join(", ")),
            )
            .with_action(LocalizedText::new("context.button.show"), "context.rule.edit"),
            Notice::NeedsApproval { name, .. } => {
                Feedback::warning("icon.warning", LocalizedText::new("context.notice.approval").arg("rule", name))
                    .with_action(LocalizedText::new("context.button.show"), "context.rule.edit")
            }
        };
        let Some(id) = failed_rule else { return a.hud.show(&f) };
        // 자리를 비웠을 때도 남도록 알림 센터로 보낸다. 보내지 못하면 HUD로 알린다 (FR-CTX-075).
        let note = x_pal::Notification {
            id: format!("context.rule.failed:{id}"),
            title: a.localizer.text("module.automation.title"),
            body: a.localizer.render(&f.text),
            command: "context.log.show".into(),
            args_json: String::new(),
        };
        let h = a.handle.clone();
        h.spawn_blocking(move || {
            if a.manager.env().platform.notifications.post(&note).is_err() {
                a.hud.show(&f);
            }
        });
    }

    fn save(&self, key: &str, value: Json) {
        if let Some(a) = self.agent.upgrade()
            && let Err(e) = a.db.context_set(key, &value)
        {
            tracing::warn!(error = %e, key, "규칙 상태 저장 실패");
        }
    }

    fn request_permission(&self, p: Permission, rule_name: &str) {
        let Some(a) = self.agent.upgrade() else { return };
        let text = LocalizedText::new("context.notice.permission")
            .arg("rule", rule_name)
            .arg("permission", a.localizer.text(&format!("settings.permission.{}", p.id())));
        a.hud.show(&Feedback::info("icon.warning", text));
        if let Some(perms) = &a.permissions {
            perms.request(p);
        }
    }

    fn changed(&self) {
        if let Some(a) = self.agent.upgrade() {
            a.context.ui.refresh(&a);
            a.status.publish(&a);
        }
    }
}

/// 기록을 묶어 쓴다. 평가는 기다리지 않는다 (specs/09 §10).
fn spawn_log_writer(a: &Arc<Agent>, mut rx: mpsc::UnboundedReceiver<RuleActivity>) {
    let db = a.db.clone();
    a.handle.spawn(async move {
        let mut rows = Vec::new();
        while rx.recv_many(&mut rows, LOG_BATCH).await > 0 {
            let (db, batch) = (db.clone(), std::mem::take(&mut rows));
            let done = tokio::task::spawn_blocking(move || db.rule_activity_add(&batch)).await;
            if let Ok(Err(e)) = done {
                tracing::warn!(error = %e, "규칙 활동 기록 실패");
            }
        }
    });
}

/// 엔진을 만든다. 시작은 모듈이 올라온 뒤 [`start`]가 한다.
pub fn build(a: &Arc<Agent>, safe_mode: bool) {
    let (log, rx) = mpsc::unbounded_channel();
    spawn_log_writer(a, rx);
    let env = a.manager.env();
    let engine = Engine::new(
        Arc::new(AgentHost { agent: Arc::downgrade(a), log }),
        env.platform.clone(),
        env.bus.clone(),
        Arc::new(SystemClock),
        a.handle.clone(),
        &Saved(a.db.context_all()),
        safe_mode,
    );
    let _ = a.context.engine.set(engine);
}

pub fn start(a: &Arc<Agent>) {
    let Some(e) = a.context.engine() else { return };
    apply_settings(a);
    reload_profiles(a);
    reload_rules(a);
    e.seed_last_run(&a.db.rule_last_runs());
    e.start();
}

pub fn apply_settings(a: &Agent) {
    if let Some(e) = a.context.engine() {
        e.set_settings(Settings::from_toml(&a.config.effective("context")));
    }
}

pub fn reload_rules(a: &Agent) {
    if let Some(e) = a.context.engine() {
        e.set_rules(parse_rules(&a.config.rules(), a.manager.env().platform.os));
    }
}

pub fn reload_profiles(a: &Agent) {
    if let Some(e) = a.context.engine() {
        e.set_profiles(parse_profiles(&a.config.profiles()));
    }
}

/// `rules.toml`이나 `profiles.toml`을 고치고 바로 반영한다.
pub async fn edit_file(
    a: &Arc<Agent>,
    file: ConfigFile,
    f: impl FnOnce(&mut DocumentMut) -> Result<(), edit::EditError>,
) -> Result<(), LocalizedText> {
    let mut why = None;
    let done = a.config.edit(file, |d| {
        f(d).map(|()| true).map_err(|k| {
            why = Some(k);
            k.to_string()
        })
    });
    match done {
        Ok(change) => {
            a.on_config_change(change).await;
            Ok(())
        }
        Err(e) => Err(why.map(LocalizedText::new).unwrap_or_else(|| e.message())),
    }
}

// ───────────────────────────── 승인 ─────────────────────────────

/// 이 규칙의 위험한 액션을 지금 인자 그대로 승인한다 (FR-CTX-024). 화면의 승인 버튼만 부른다.
pub fn approve(a: &Agent, r: &Rule) {
    forget_approvals(a, &r.id);
    for act in r.actions.iter().chain(&r.exits) {
        for (id, args, risk) in a.dispatcher.targets_with_args(&CommandId::new(&act.run), &act.args) {
            if risk != Risk::Safe
                && !crate::manifests::BY_HAND.contains(&id.as_str())
                && let Err(e) = a.db.trust_add("rule", &rule_trust_source(&r.id, &args), id.as_str())
            {
                tracing::warn!(error = %e, "승인 기록 실패");
            }
        }
    }
    if let Some(e) = a.context.engine() {
        e.recheck();
    }
}

/// 규칙을 지우거나 다시 승인할 때 옛 승인을 없앤다.
pub fn forget_approvals(a: &Agent, rule: &str) {
    for (kind, source, command) in a.db.trust_list() {
        if kind == "rule" && source.rsplit_once('#').is_some_and(|(r, _)| r == rule) {
            a.db.trust_remove(&kind, &source, &command);
        }
    }
}

// ───────────────────────────── 커맨드 ─────────────────────────────

pub struct ContextHandler(pub Weak<Agent>);

fn failed(key: &str, name: &str) -> CommandError {
    CommandError::Failed { reason: LocalizedText::new(key).arg("name", name) }
}

fn profile_feedback(key: &str, name: &str) -> Feedback {
    Feedback::success("icon.context.profile", LocalizedText::new(key).arg("name", name))
}

/// 이름이나 ID로 켜진 프로필을 찾는다.
fn find_active(e: &Engine, name: &str) -> Option<Active> {
    e.active_profiles().into_iter().find(|p| p.id == name || p.name == name)
}

fn activate(e: &Arc<Engine>, name: &str, owner: Owner, secs: Option<i64>) -> CmdResult {
    // 같은 사람이 이미 켜 두었으면 되돌릴 때 그 상태로 돌아간다.
    let id = e.profiles().into_iter().find(|p| p.id == name || p.name == name).map(|p| p.id);
    let before = e.activations().into_iter().find(|x| Some(&x.profile) == id.as_ref() && x.owner == owner);
    let act = e.activate_profile(name, owner, secs).ok_or_else(|| failed("context.profile.not_found", name))?;
    let shown = e.profiles().into_iter().find(|p| p.id == act.profile).map_or(act.profile, |p| p.name);
    let me = e.clone();
    let seq = act.seq;
    Ok(Done::ok().feedback(profile_feedback("context.profile.activated", &shown)).undo(Undo::new(
        "cmd.context.profile.activate.title",
        move || async move {
            me.deactivate(|x| x.seq == seq);
            me.restore_activations(before.into_iter().collect());
            Ok(())
        },
    )))
}

fn deactivate(e: &Arc<Engine>, name: Option<&str>) -> CmdResult {
    let (gone, shown) = match name {
        Some(n) => {
            let p = find_active(e, n).ok_or_else(|| failed("context.profile.not_active", n))?;
            (e.deactivate(|x| x.profile == p.id), p.name)
        }
        None => {
            let names: Vec<String> = e.active_profiles().into_iter().filter(|p| p.manual).map(|p| p.name).collect();
            (e.deactivate(|x| x.owner == Owner::Manual), names.join(", "))
        }
    };
    if gone.is_empty() {
        return Ok(Done::ok().feedback(Feedback::info("icon.context.profile", "context.profile.none_active")));
    }
    let me = e.clone();
    Ok(Done::ok().feedback(profile_feedback("context.profile.deactivated", &shown)).undo(Undo::new(
        "cmd.context.profile.deactivate.title",
        move || async move {
            me.restore_activations(gone);
            Ok(())
        },
    )))
}

/// 파일의 `enabled`를 바꾼다.
async fn write_enabled(a: &Arc<Agent>, id: &str, on: bool) -> Result<(), CommandError> {
    let res = edit_file(a, ConfigFile::Rules, |d| edit::set_enabled(d, id, on)).await;
    res.map_err(|reason| CommandError::Failed { reason })
}

pub async fn set_rule_enabled(
    a: &Arc<Agent>,
    e: &Arc<Engine>,
    id: &str,
    on: bool,
    secs: Option<i64>,
    by_rule: bool,
) -> CmdResult {
    let r = e.rule(id).ok_or_else(|| failed("context.rule.not_found", id))?;
    let in_file = r.enabled;
    if on {
        if !in_file {
            if by_rule {
                return Err(failed("context.rule.off_in_file", &r.name));
            }
            if e.over_limit_if_enabled(id) {
                return Err(CommandError::ProRequired);
            }
            write_enabled(a, id, true).await?;
        }
        e.resume_rule(id);
    } else if by_rule || secs.is_some() {
        e.disable_rule_for(id, secs.unwrap_or(RULE_OFF));
    } else {
        write_enabled(a, id, false).await?;
    }
    let (agent, engine, rule) = (Arc::downgrade(a), e.clone(), id.to_string());
    let temporary = !on && (by_rule || secs.is_some());
    let key = if on { "context.rule.enabled" } else { "context.rule.disabled" };
    Ok(Done::ok().feedback(Feedback::success("icon.context.rule", LocalizedText::new(key).arg("name", &r.name))).undo(
        Undo::new(
            if on { "cmd.context.rule.enable.title" } else { "cmd.context.rule.disable.title" },
            move || async move {
                if temporary {
                    engine.resume_rule(&rule);
                } else if let Some(a) = agent.upgrade() {
                    write_enabled(&a, &rule, in_file).await?;
                }
                Ok(())
            },
        ),
    ))
}

pub async fn run_rule(e: &Arc<Engine>, id: &str) -> CmdResult {
    let r = e.rule(id).ok_or_else(|| failed("context.rule.not_found", id))?;
    let status = e.status(id);
    if let Some(reason) = status.reason.filter(|_| !r.issues.is_empty()) {
        return Err(CommandError::Failed { reason });
    }
    if let Some(reason) = e.run_blocked(id) {
        return Err(CommandError::Failed { reason });
    }
    let (record, undos) = e.run_now(id).await.ok_or(CommandError::Cancelled)?;
    let bad = record.actions.iter().find(|x| x.result == x_context::host::ActionResult::Failed);
    let feedback = match bad {
        Some(x) => {
            let reason = x.detail.clone().unwrap_or_else(|| LocalizedText::new("context.skip.failed"));
            Feedback::warning("icon.warning", reason)
        }
        None => Feedback::success("icon.context.rule", LocalizedText::new("context.notice.ran").arg("rule", &r.name)),
    };
    let done = Done::ok().result(serde_json::to_value(&record).unwrap_or_default()).feedback(feedback);
    if undos.is_empty() {
        return Ok(done);
    }
    let undos = Arc::new(tokio::sync::Mutex::new(undos));
    Ok(done.undo(Undo::new("cmd.context.rule.run.title", move || async move {
        let mut left = undos.lock().await;
        let mut failed = Vec::new();
        let mut first = Ok(());
        while let Some(u) = left.pop() {
            let run = (u.run)();
            // 사용자가 그 사이 바꾼 값은 그대로 두는 것이 맞다. 다시 시도할 것도 없다.
            let res = run.await.or_else(|e| if e == CommandError::Ignored { Ok(()) } else { Err(e) });
            if res.is_err() {
                failed.push(u);
            }
            first = first.and(res);
        }
        // 권한을 다시 주면 남은 것부터 되돌릴 수 있다.
        failed.reverse();
        *left = failed;
        first
    })))
}

#[async_trait]
impl CoreHandler for ContextHandler {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        let not_ready = || CommandError::failed("error.command.not_ready");
        let a = self.0.upgrade().ok_or_else(not_ready)?;
        let e = a.context.engine().cloned().ok_or_else(not_ready)?;
        let secs = inv.i64_arg("duration").filter(|s| *s > 0);
        let name = inv.str_arg("name").filter(|s| !s.is_empty()).map(String::from);
        let id = inv.str_arg("id").unwrap_or_default().to_string();
        let rule = match &inv.origin {
            Origin::Rule(r) => Some(r.clone()),
            _ => None,
        };
        let owner = rule.clone().map_or(Owner::Manual, Owner::Rule);
        match inv.command.as_str() {
            "context.profile.activate" => activate(&e, &name.unwrap_or_default(), owner, secs),
            "context.profile.deactivate" => deactivate(&e, name.as_deref()),
            "context.profile.toggle" => {
                let name = name.unwrap_or_default();
                match find_active(&e, &name) {
                    Some(_) => deactivate(&e, Some(&name)),
                    None => activate(&e, &name, owner, None),
                }
                .map(|mut d| {
                    d.undo = None;
                    d
                })
            }
            "context.rule.enable" => set_rule_enabled(&a, &e, &id, true, None, rule.is_some()).await,
            "context.rule.disable" => set_rule_enabled(&a, &e, &id, false, secs, rule.is_some()).await,
            "context.rule.run" => {
                // 규칙이 규칙을 직접 부르면 루프 보호의 사슬이 끊긴다.
                if rule.is_some() {
                    return Err(CommandError::Denied { reason: "context.rule.run_by_rule".into() });
                }
                run_rule(&e, &id).await
            }
            crate::hud::READ_PRIVATE => Ok(Done::ok()),
            "context.rule.edit" => {
                if !id.is_empty() && e.rule(&id).is_none() {
                    return Err(failed("context.rule.not_found", &id));
                }
                a.context.ui.open_rules(&a, (!id.is_empty()).then_some(id.as_str()));
                Ok(Done::ok())
            }
            "context.engine.pause" => {
                let paused = e.toggle_pause(secs);
                let key = if paused { "context.engine.paused" } else { "context.engine.resumed" };
                Ok(Done::ok()
                    .result(json!({ "paused": paused }))
                    .feedback(Feedback::info("icon.context.rule", LocalizedText::new(key))))
            }
            "context.log.show" => {
                a.context.ui.open_log(&a, inv.str_arg("rule"));
                Ok(Done::ok())
            }
            "context.simulator.show" => {
                a.context.ui.open_tab(&a, "simulator");
                Ok(Done::ok())
            }
            "context.gallery.show" => {
                a.context.ui.open_tab(&a, "gallery");
                Ok(Done::ok())
            }
            other => Err(CommandError::UnknownCommand(other.to_string())),
        }
    }
}

// ───────────────────────────── 제어 API (FR-CTX-076) ─────────────────────────────

pub fn rule_list(a: &Agent) -> Json {
    let Some(e) = a.context.engine() else { return json!([]) };
    let items = e.rules().into_iter().map(|r| {
        let s = e.status(&r.id);
        json!({
            "id": r.id,
            "name": r.name,
            "kind": x_context::ui::kind_id(r.kind),
            "enabled": r.enabled,
            "priority": r.priority,
            "state": s.state,
            "reason": s.reason.map(|t| a.localizer.render(&t)),
            "last_run": e.last_run(&r.id),
        })
    });
    Json::Array(items.collect())
}

pub fn rule_log(a: &Agent, rule: Option<&str>, event: Option<&str>, limit: usize) -> Json {
    let rows = a.db.rule_activity(rule, event, limit.clamp(1, 1000));
    Json::Array(
        rows.into_iter()
            .map(|r| {
                let mut d = r.detail;
                // 사전 키 대신 읽을 수 있는 문장으로 준다.
                if let Ok(t) = serde_json::from_value::<LocalizedText>(d["reason"].clone()) {
                    d["reason"] = json!(a.localizer.render(&t));
                }
                for x in d["actions"].as_array_mut().into_iter().flatten() {
                    if let Ok(t) = serde_json::from_value::<LocalizedText>(x["detail"].clone()) {
                        x["detail"] = json!(a.localizer.render(&t));
                    }
                }
                d["id"] = json!(r.id);
                d["failed"] = json!(r.failed);
                d
            })
            .collect(),
    )
}

/// 신호 하나의 지금 값과 쓸 수 있는지 (FR-CTX-009).
pub fn signal(a: &Agent, id: &str) -> Option<Json> {
    let e = a.context.engine()?;
    x_context::catalog::find(id)?;
    e.read_signal(id).ok().flatten().map(|v| v.to_json())
}
