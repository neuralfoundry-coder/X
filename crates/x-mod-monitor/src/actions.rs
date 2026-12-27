//! 커맨드와 시트 의도 처리.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use x_core::sampler::Groups;
use x_core::{ArgValue, CmdResult, CommandError, Done, Feedback, Invocation, Origin, Undo};
use x_i18n::LocalizedText;
use x_pal::ProcessSample;
use x_viewmodel::sheet::SHEET_CLOSED;
use x_viewmodel::{ActionVm, HudKind, HudVm, WidgetStyle};

use crate::alerts::{self, AlertDef, DEFAULT_COOLDOWN_S, When, default_clear};
use crate::config::{Metric, Overlay};
use crate::history::{Range, export};
use crate::instance::{Inner, groups_of, metric_json, unavailable};
use crate::metrics::{Hub, ProcSort, killable};
use crate::sheets::{self, Confirm, Open, belongs};
use crate::widgets::Access;

/// 종료 요청을 무시하면 강제 종료를 제안하기까지.
const QUIT_GRACE: Duration = Duration::from_secs(5);

pub(crate) fn missing(name: &str) -> CommandError {
    CommandError::invalid(name, "error.arg.missing")
}

pub(crate) fn wrong(name: &str) -> CommandError {
    CommandError::invalid(name, "error.arg.type")
}

fn sort_of(s: Option<&str>) -> ProcSort {
    if s == Some("memory") { ProcSort::Memory } else { ProcSort::Cpu }
}

impl Inner {
    fn metric_arg(&self, inv: &Invocation) -> Result<Metric, CommandError> {
        let raw = inv.str_arg("metric").ok_or_else(|| missing("metric"))?;
        Metric::parse(raw).ok_or_else(|| wrong("metric"))
    }

    fn metrics_arg(&self, inv: &Invocation) -> Result<Option<Vec<Metric>>, CommandError> {
        let one = |s: Option<&str>| s.and_then(Metric::parse).ok_or_else(|| wrong("metrics"));
        Ok(match inv.args.get("metrics") {
            Some(ArgValue::List(l)) => Some(l.iter().map(|i| one(i.as_str())).collect::<Result<_, _>>()?),
            Some(ArgValue::Str(s)) => Some(vec![one(Some(s))?]),
            _ => None,
        })
    }

    fn range_arg(&self, inv: &Invocation) -> Result<Option<Range>, CommandError> {
        inv.str_arg("range").map(|r| Range::parse(r).ok_or_else(|| wrong("range"))).transpose()
    }

    async fn require(&self, m: Metric) -> Result<(), CommandError> {
        match self.ctx.blocking(move |p| unavailable(p, m)).await {
            None => Ok(()),
            Some(capability) => {
                let reason = match &capability {
                    x_pal::Capability::Blocked { reason, .. } | x_pal::Capability::Unsupported { reason } => {
                        reason.clone()
                    }
                    x_pal::Capability::Available(()) => return Ok(()),
                };
                Err(CommandError::Unavailable { reason, capability })
            }
        }
    }

    pub async fn change_overlay(&self, f: impl FnOnce(&mut Overlay), feedback: Feedback) -> CmdResult {
        let prev = {
            let mut s = self.s.lock();
            let prev = s.overlay.clone();
            f(&mut s.overlay);
            prev
        };
        self.persist_overlay();
        self.refresh_all().await;
        let me = self.arc();
        Ok(Done::ok().feedback(feedback).undo(Undo::new("monitor.undo.settings", move || async move {
            me.s.lock().overlay = prev;
            me.persist_overlay();
            me.refresh_all().await;
            Ok(())
        })))
    }

    /// 설정 파일의 값을 바꾼다. 바뀐 설정은 `on_config_changed`로 돌아온다. 잠금을 쥔 채 부르지 않는다.
    async fn write_config(&self, key: &str, value: toml::Value) -> Result<(), CommandError> {
        let inv = Invocation::new("settings.config.set", Origin::Internal)
            .with_arg("key", ArgValue::Str(key.into()))
            .with_arg("value", ArgValue::Str(value.to_string()));
        self.ctx.env.invoker.invoke(inv).await.map(|_| ())
    }

    async fn change_config(
        &self,
        key: String,
        old: impl Into<toml::Value>,
        new: impl Into<toml::Value>,
        feedback: Feedback,
    ) -> CmdResult {
        let old = old.into();
        self.write_config(&key, new.into()).await?;
        let me = self.arc();
        Ok(Done::ok()
            .feedback(feedback)
            .undo(Undo::new("monitor.undo.settings", move || async move { me.write_config(&key, old).await })))
    }

    pub async fn handle(&self, inv: Invocation) -> CmdResult {
        // 화면이 없는 호출(명령줄, 규칙)에는 창을 띄우지 않고 결과만 돌려준다.
        let shows = inv.origin.is_user_surface() || inv.origin == Origin::Internal;
        match inv.command.as_str() {
            "monitor.panel.toggle" => {
                let open = !self.s.lock().panel_open;
                self.set_panel(open).await;
                // 대시보드는 X 패널에 있다. 창을 열고 닫는 일은 코어 커맨드가 한다.
                let _ = self.ctx.env.invoker.invoke(Invocation::new("command.panel.toggle", Origin::Internal)).await;
                Ok(Done::ok().result(json!({ "open": open })))
            }
            "monitor.detail.show" => {
                let m = self.metric_arg(&inv)?;
                self.require(m).await?;
                if shows {
                    self.open_sheet(Open::Detail { metric: m, range: Range::default() }).await;
                }
                let s = self.current(groups_of(m).iter().copied().collect()).await;
                let mut detail = metric_json(m, &s);
                if matches!(m, Metric::Cpu | Metric::Memory) {
                    detail["top"] = json!(self.processes(sort_of(Some(m.id())), 5).await);
                }
                Ok(Done::ok().result(json!({ "metric": m, "detail": detail })))
            }
            "monitor.widget.toggle" => {
                let m = self.metric_arg(&inv)?;
                let now = !self.s.lock().cfg().widget(m).enabled;
                if now {
                    self.require(m).await?;
                    self.s.lock().access.insert(m, Access::Ok);
                }
                let key = if now { "monitor.feedback.widget_on" } else { "monitor.feedback.widget_off" };
                let name = self.ctx.env.localizer.text(&format!("monitor.metric.{}", m.id()));
                let f = Feedback::success("icon.monitor", LocalizedText::new(key).arg("metric", name));
                self.change_config(format!("monitor.widgets.{}.enabled", m.id()), !now, now, f).await
            }
            "monitor.widget.set-style" => {
                let m = self.metric_arg(&inv)?;
                let style = inv.str_arg("style").filter(|s| ["text", "bar", "sparkline"].contains(s));
                let style = style.ok_or_else(|| wrong("style"))?.to_string();
                let old = match self.s.lock().cfg().widget(m).style {
                    WidgetStyle::Text | WidgetStyle::Icon => "text",
                    WidgetStyle::Bar => "bar",
                    WidgetStyle::Sparkline => "sparkline",
                    WidgetStyle::Label => "text",
                };
                let f = Feedback::success("icon.monitor", "monitor.feedback.style_set");
                self.change_config(format!("monitor.widgets.{}.style", m.id()), old, style, f).await
            }
            "monitor.sampling.set-interval" => {
                let secs = inv.i64_arg("interval").ok_or_else(|| missing("interval"))?;
                if !(1..=3600).contains(&secs) {
                    return Err(CommandError::invalid("interval", "error.arg.range"));
                }
                let f = Feedback::success("icon.monitor", "monitor.feedback.interval_set");
                self.change_overlay(|o| o.interval_s = Some(secs as u64), f).await
            }
            "monitor.sampling.pause" => self.toggle_sampling(inv.i64_arg("duration").filter(|d| *d > 0)).await,
            "monitor.snapshot.get" => {
                let metrics = self.metrics_arg(&inv)?.unwrap_or_else(|| Metric::ALL.to_vec());
                let mut out = serde_json::Map::new();
                let mut readable = Vec::new();
                for m in metrics {
                    match self.ctx.blocking(move |p| unavailable(p, m)).await {
                        Some(cap) => {
                            out.insert(m.id().into(), json!({ "available": false, "capability": cap }));
                        }
                        None => readable.push(m),
                    }
                }
                let groups: Groups = readable.iter().flat_map(|m| groups_of(*m)).copied().collect();
                let h = if groups.is_empty() { Hub::default() } else { self.one_shot(groups).await };
                out.extend(readable.into_iter().map(|m| (m.id().to_string(), metric_json(m, &h))));
                Ok(Done::ok().result(Value::Object(out)))
            }
            "monitor.process.show" => {
                let sort = sort_of(inv.str_arg("sort"));
                if shows {
                    self.open_sheet(Open::Processes { sort, query: String::new() }).await;
                }
                let n = self.s.lock().cfg().top_processes;
                Ok(Done::ok().result(json!({ "processes": self.processes(sort, n).await })))
            }
            "monitor.process.quit" => self.quit_named(&inv, false, shows).await,
            "monitor.process.force-quit" => self.quit_named(&inv, true, shows).await,
            "monitor.history.show" => {
                let m = if inv.args.contains_key("metric") { self.metric_arg(&inv)? } else { Metric::Cpu };
                let range = self.range_arg(&inv)?.unwrap_or(Range::Hour1);
                if range.pro() && !self.ctx.env.pro() {
                    return Err(CommandError::ProRequired);
                }
                self.require(m).await?;
                if shows {
                    self.open_sheet(Open::Detail { metric: m, range }).await;
                }
                Ok(Done::ok().result(json!({ "metric": m, "range": range.id() })))
            }
            "monitor.history.export" => {
                let range = self.range_arg(&inv)?.ok_or_else(|| missing("range"))?;
                let csv = match inv.str_arg("format") {
                    Some("csv") => true,
                    Some("json") => false,
                    _ => return Err(wrong("format")),
                };
                let path = inv.str_arg("path").map(PathBuf::from);
                self.export(self.metrics_arg(&inv)?, range, csv, path, false).await
            }
            "monitor.history.clear" => self.clear_history().await,
            "monitor.alert.edit" => {
                self.open_sheet(Open::Alerts { editing: None }).await;
                Ok(Done::ok())
            }
            "monitor.alert.pause" => self.toggle_alerts(inv.i64_arg("duration").filter(|d| *d > 0)).await,
            "monitor.runner.toggle" => {
                let on = !self.s.lock().cfg().runner.enabled;
                let key = if on { "monitor.feedback.runner_on" } else { "monitor.feedback.runner_off" };
                let f = Feedback::success("icon.monitor.runner", key);
                self.change_config("monitor.runner.enabled".into(), !on, on, f).await
            }
            "monitor.receipt.show" => {
                self.open_sheet(Open::Receipt { hour: false }).await;
                let modules = self.ctx.env.accounting.snapshot();
                Ok(Done::ok().result(json!({ "modules": modules })))
            }
            "monitor.files.find" => self.find_files(&inv, shows).await,
            "monitor.files.trash" => self.trash_named(&inv).await,
            crate::browse::INTENT => {
                let id = inv.str_arg("id").unwrap_or_default().to_string();
                let value = inv.str_arg("value").unwrap_or_default().to_string();
                // 확인은 사람이 화면에서 누른 것만 받는다. 명령줄이나 규칙이 확인을 대신하지 못한다.
                if id == "confirm.ok" && !inv.origin.is_user_surface() {
                    return Err(CommandError::NeedsConfirmation);
                }
                self.files_intent(&id, &value).await
            }
            sheets::INTENT => {
                let id = inv.str_arg("id").unwrap_or_default().to_string();
                let value = inv.str_arg("value").unwrap_or_default().to_string();
                // 확인은 사람이 화면에서 누른 것만 받는다. 명령줄이나 규칙이 확인을 대신하지 못한다.
                if id == "confirm.ok" && !inv.origin.is_user_surface() {
                    return Err(CommandError::NeedsConfirmation);
                }
                self.intent(&id, &value).await
            }
            other => Err(CommandError::UnknownCommand(other.to_string())),
        }
    }

    async fn toggle_sampling(&self, duration: Option<i64>) -> CmdResult {
        let paused = {
            let mut s = self.s.lock();
            if let Some(id) = s.pause_timer.take() {
                self.ctx.env.scheduler.cancel(id);
            }
            s.paused = !s.paused;
            if s.paused
                && let Some(d) = duration
            {
                let weak = Arc::downgrade(&self.arc());
                let tasks = self.ctx.tasks.clone();
                s.pause_timer = Some(self.ctx.env.scheduler.after(
                    Duration::from_secs(d as u64),
                    Some(self.ctx.account.clone()),
                    Arc::new(move || {
                        if let Some(me) = weak.upgrade() {
                            tasks.spawn(async move {
                                {
                                    let mut s = me.s.lock();
                                    s.paused = false;
                                    s.pause_timer = None;
                                }
                                me.reschedule().await;
                            });
                        }
                    }),
                ));
            }
            s.paused
        };
        self.reschedule().await;
        let key = if paused { "monitor.feedback.paused" } else { "monitor.feedback.resumed" };
        Ok(Done::ok().feedback(Feedback::info("icon.monitor", key)).result(json!({ "paused": paused })))
    }

    async fn toggle_alerts(&self, duration: Option<i64>) -> CmdResult {
        let now = self.now();
        let paused = {
            let mut s = self.s.lock();
            let pause = !s.alerts_paused(now);
            s.overlay.alerts_paused_until = pause.then(|| duration.map_or(i64::MAX, |d| now.saturating_add(d)));
            // 멈추면 발동 중이던 알림도 내린다. 다시 켜면 지속 시간을 처음부터 센다.
            s.alerts = Default::default();
            pause
        };
        self.persist_overlay();
        self.arm_alert_timer();
        self.publish_alerts();
        self.reschedule().await;
        self.redraw();
        let key = if paused { "monitor.feedback.alerts_paused" } else { "monitor.feedback.alerts_resumed" };
        Ok(Done::ok().feedback(Feedback::info("icon.monitor.alert", key)).result(json!({ "paused": paused })))
    }

    // ───────────────────────────── 프로세스 ─────────────────────────────

    async fn quit_named(&self, inv: &Invocation, force: bool, shows: bool) -> CmdResult {
        let target = inv.str_arg("process").ok_or_else(|| missing("process"))?.to_string();
        // 팔레트 후보에서 고른 값: PID와 시작 시각.
        if let Some((pid, started)) = target.split_once('@').and_then(|(p, t)| Some((p.parse().ok()?, t.parse().ok()?)))
        {
            return self.terminate(pid, started, force).await;
        }
        let list = self.ctx.blocking(|p| p.processes.list()).await?;
        let mut found = named(&list, &target);
        if let Some(at) = inv.i64_arg("started") {
            // 확인을 물을 때의 바로 그 프로세스여야 한다. PID는 그 사이 재사용될 수 있다 (FR-MON-072).
            found.retain(|p| p.started_us as i64 == at);
        }
        match found.as_slice() {
            [] => Err(CommandError::failed("monitor.process.not_found")),
            [one] => self.terminate(one.pid, one.started_us, force).await,
            _ if shows => {
                // 여럿이면 목록에서 고르게 한다 (specs/05 §5).
                self.open_sheet(Open::Processes { sort: ProcSort::Cpu, query: target }).await;
                Ok(Done::ok().feedback(Feedback::info("icon.monitor.process", "monitor.process.choose")))
            }
            _ => Err(CommandError::invalid("process", "monitor.process.ambiguous")),
        }
    }

    /// 확인을 묻기 전에 대상 프로세스를 시작 시각으로 고정한다. PID로 받았으면 확인 문구에 보일 이름도 채운다.
    pub async fn pin_process(&self, inv: &mut Invocation) {
        let Some(target) = inv.str_arg("process").map(String::from) else { return };
        let Ok(list) = self.ctx.blocking(|p| p.processes.list()).await else { return };
        let (at, name) = match named(&list, &target).as_slice() {
            [one] => (one.started_us as i64, one.name.clone()),
            // 지금 없는 것을 확인받는 동안 생긴 다른 프로세스로 바꾸지 않는다.
            [] => (-1, target.clone()),
            // 여럿이면 실행할 때 목록에서 고른다.
            _ => return,
        };
        inv.args.insert("started".into(), ArgValue::Int(at));
        if target.parse::<i32>().is_ok() && !name.is_empty() && name.parse::<i32>().is_err() {
            inv.args.insert("process".into(), ArgValue::Str(name));
        }
    }

    /// 실행 직전에 PID와 시작 시각을 다시 확인한다. PID가 재사용됐으면 그만둔다 (FR-MON-072).
    async fn terminate(&self, pid: i32, started_us: u64, force: bool) -> CmdResult {
        let list = self.ctx.blocking(|p| p.processes.list()).await?;
        let Some(p) = list.iter().find(|p| p.pid == pid && p.started_us == started_us) else {
            return Err(CommandError::failed("monitor.process.not_found"));
        };
        if !killable(p) {
            return Err(CommandError::Denied { reason: LocalizedText::new("monitor.process.protected") });
        }
        let name = p.name.clone();
        self.ctx.blocking(move |p| p.processes.terminate(pid, force)).await?;
        if !force {
            self.offer_force(pid, started_us, name.clone());
        }
        let key = if force { "monitor.feedback.force_quit" } else { "monitor.feedback.quit" };
        Ok(Done::ok()
            .feedback(Feedback::success("icon.monitor.process", LocalizedText::new(key).arg("name", &name)))
            .result(json!({ "pid": pid, "name": name, "force": force })))
    }

    /// 종료 요청을 무시한 프로세스에는 5초 뒤 강제 종료를 제안한다 (specs/05 §11).
    fn offer_force(&self, pid: i32, started_us: u64, name: String) {
        let me = self.arc();
        self.ctx.tasks.spawn(async move {
            tokio::time::sleep(QUIT_GRACE).await;
            let list = me.ctx.blocking(|p| p.processes.list()).await.unwrap_or_default();
            if !list.iter().any(|p| p.pid == pid && p.started_us == started_us) {
                return;
            }
            let loc = &me.ctx.env.localizer;
            me.ctx.env.shell.hud(HudVm {
                kind: HudKind::Warning,
                icon: "icon.monitor.process".into(),
                text: loc.render(&LocalizedText::new("monitor.process.still_running").arg("name", &name)),
                action: Some(ActionVm {
                    label: loc.text("monitor.action.force"),
                    command: sheets::INTENT.into(),
                    args_json: json!({ "id": format!("force:{pid}:{started_us}") }).to_string(),
                }),
                secondary: None,
                duration_ms: 6000,
                progress: None,
            });
        });
    }

    // ───────────────────────────── 기록 ─────────────────────────────

    async fn export(
        &self,
        metrics: Option<Vec<Metric>>,
        range: Range,
        csv: bool,
        path: Option<PathBuf>,
        overwrite: bool,
    ) -> CmdResult {
        self.flush(true).await;
        let metrics = metrics.unwrap_or_else(|| Metric::ALL.to_vec());
        let db = self.ctx.env.state.clone();
        let mut names =
            self.ctx.blocking(move |_| db.metrics().and_then(|m| m.series().ok()).unwrap_or_default()).await;
        names.extend(self.s.lock().history.names().map(String::from));
        names.sort();
        names.dedup();
        names.retain(|n| metrics.iter().any(|m| belongs(*m, n)));
        let to = self.now();
        let data = self.load(names, range, to - range.seconds(), to).await;
        let points: usize = data.iter().map(|(_, p)| p.len()).sum();
        let text = export(&data, csv);
        let Some(path) = path else {
            let v = if csv { json!({ "csv": text }) } else { serde_json::from_str(&text).unwrap_or(Value::Null) };
            return Ok(Done::ok().result(v));
        };
        if !path.is_absolute() {
            return Err(CommandError::invalid("path", "monitor.history.path"));
        }
        let ok = self.ctx.blocking(move |_| write_file(&path, &text, overwrite)).await;
        ok.map_err(CommandError::failed)?;
        Ok(Done::ok()
            .feedback(Feedback::success("icon.monitor.history", "monitor.feedback.exported"))
            .result(json!({ "points": points })))
    }

    async fn clear_history(&self) -> CmdResult {
        self.s.lock().history.clear();
        let db = self.ctx.env.state.clone();
        let r = self.ctx.blocking(move |_| db.metrics().map_or(Ok(()), |m| m.clear())).await;
        r.map_err(|e| {
            tracing::warn!(error = %e, "기록 지우기 실패");
            CommandError::failed("monitor.history.clear_failed")
        })?;
        self.redraw();
        Ok(Done::ok().feedback(Feedback::success("icon.monitor.history", "monitor.feedback.cleared")))
    }

    // ───────────────────────────── 시트 의도 ─────────────────────────────

    async fn ask(&self, c: Confirm) -> CmdResult {
        let closed = {
            let mut s = self.s.lock();
            s.confirm = Some(c);
            s.open.is_none()
        };
        if closed {
            self.s.lock().open = Some(Open::Processes { sort: ProcSort::Cpu, query: String::new() });
            // 새로 연 목록도 갱신돼야 한다.
            self.reschedule().await;
        }
        self.redraw();
        Ok(Done::ok())
    }

    async fn intent(&self, id: &str, value: &str) -> CmdResult {
        let (verb, rest) = id.split_once(':').unwrap_or((id, ""));
        match verb {
            SHEET_CLOSED => self.close_sheet().await,
            "range" => {
                let r = Range::parse(rest).ok_or_else(|| wrong("id"))?;
                if r.pro() && !self.ctx.env.pro() {
                    return Err(CommandError::ProRequired);
                }
                if let Some(Open::Detail { range, .. }) = &mut self.s.lock().open {
                    *range = r;
                }
                self.redraw();
            }
            "sort" => {
                if let Some(Open::Processes { sort, .. }) = &mut self.s.lock().open {
                    *sort = sort_of(Some(rest));
                }
                self.redraw();
            }
            "search" => {
                if let Some(Open::Processes { query, .. }) = &mut self.s.lock().open {
                    *query = value.chars().take(100).collect();
                }
                self.redraw();
            }
            "scope" => {
                if let Some(Open::Receipt { hour }) = &mut self.s.lock().open {
                    *hour = rest == "hour";
                }
                self.redraw();
            }
            "quit" | "force" => {
                let (pid, started) = rest.split_once(':').ok_or_else(|| wrong("id"))?;
                let (pid, started_us) =
                    (pid.parse::<i32>().map_err(|_| wrong("id"))?, started.parse::<u64>().map_err(|_| wrong("id"))?);
                let list = self.ctx.blocking(|p| p.processes.list()).await?;
                let p = list
                    .into_iter()
                    .find(|p| p.pid == pid && p.started_us == started_us)
                    .ok_or_else(|| CommandError::failed("monitor.process.not_found"))?;
                return self
                    .ask(Confirm::Kill { pid, started_us, name: p.name, app: p.app_id, force: verb == "force" })
                    .await;
            }
            "volume" => return self.open_files(rest, Default::default()).await,
            "clear" => return self.ask(Confirm::ClearHistory).await,
            "disable" => return self.ask(Confirm::DisableModule(rest.to_string())).await,
            "confirm.cancel" => {
                self.s.lock().confirm = None;
                self.redraw();
            }
            "confirm.ok" => {
                let Some(c) = self.s.lock().confirm.take() else { return Ok(Done::ok()) };
                self.redraw();
                return match c {
                    Confirm::Kill { pid, started_us, force, .. } => self.terminate(pid, started_us, force).await,
                    Confirm::ClearHistory => self.clear_history().await,
                    Confirm::DisableModule(m) => self.disable_module(m),
                };
            }
            "export" => {
                if !self.ctx.env.pro() {
                    return Err(CommandError::ProRequired);
                }
                let Some(Open::Detail { metric, range }) = self.s.lock().open.clone() else {
                    return Err(CommandError::Ignored);
                };
                let csv = !value.ends_with(".json");
                // 저장 창이 덮어쓰기를 이미 확인했다.
                return self.export(Some(vec![metric]), range, csv, Some(PathBuf::from(value)), true).await;
            }
            v if v.starts_with("alert") => return self.alert_intent(v, rest, value).await,
            _ => return Err(wrong("id")),
        }
        Ok(Done::ok())
    }

    /// 모듈 끄기는 코어 커맨드가 한다. 모니터 자신을 끌 수도 있으므로 기다리지 않는다.
    fn disable_module(&self, m: String) -> CmdResult {
        let env = self.ctx.env.clone();
        let inv = Invocation::new("settings.module.disable", Origin::Panel).with_arg("module", ArgValue::Str(m));
        self.ctx.env.runtime.spawn(async move {
            let _ = env.invoker.invoke(inv).await;
        });
        Ok(Done::ok())
    }

    async fn alert_intent(&self, verb: &str, rest: &str, value: &str) -> CmdResult {
        if verb == "alert-pause" {
            return self.toggle_alerts(None).await;
        }
        if !self.ctx.env.pro() {
            return Err(CommandError::ProRequired);
        }
        let cfg = self.s.lock().cfg();
        let find = |n: &str| cfg.alerts.iter().find(|a| a.name == n).cloned().ok_or_else(|| wrong("id"));
        let edit = |name: Option<String>| {
            if let Some(Open::Alerts { editing }) = &mut self.s.lock().open {
                *editing = name;
            }
        };
        let mut change: Vec<(String, Option<AlertDef>)> = Vec::new();
        match verb {
            "alert-add" => {
                let name = (1..)
                    .map(|i| format!("alert-{i}"))
                    .find(|n| !cfg.alerts.iter().any(|a| a.name == *n))
                    .expect("끝없는 번호");
                let def = AlertDef {
                    name: name.clone(),
                    metric: "cpu".into(),
                    when: When::Above,
                    threshold: 90.0,
                    clear: default_clear(When::Above, 90.0),
                    for_s: 60,
                    cooldown_s: DEFAULT_COOLDOWN_S,
                    enabled: false,
                };
                edit(Some(name.clone()));
                change.push((name, Some(def)));
            }
            "alert-edit" => {
                find(rest)?;
                let open =
                    matches!(&self.s.lock().open, Some(Open::Alerts { editing }) if editing.as_deref() == Some(rest));
                edit((!open).then(|| rest.to_string()));
            }
            "alert-remove" => {
                find(rest)?;
                edit(None);
                change.push((rest.to_string(), None));
            }
            "alert" => {
                let mut a = find(rest)?;
                a.enabled = value == "true";
                change.push((a.name.clone(), Some(a)));
            }
            "alert-set" => {
                // 이름에 `:`이 있을 수 있어 뒤에서 자른다.
                let (name, field) = rest.rsplit_once(':').ok_or_else(|| wrong("id"))?;
                let old = find(name)?;
                let new = set_field(&old, field, value, |n| cfg.alerts.iter().any(|a| a.name == n))
                    .ok_or_else(|| wrong("value"))?;
                if new.name != old.name {
                    edit(Some(new.name.clone()));
                    change.push((old.name, None));
                }
                change.push((new.name.clone(), Some(new)));
            }
            _ => return Err(wrong("id")),
        }
        if !change.is_empty() {
            self.s.lock().overlay.alerts.extend(change);
            self.persist_overlay();
            self.reschedule().await;
        }
        self.redraw();
        Ok(Done::ok())
    }
}

/// PID, 이름, 앱 식별자로 찾은 프로세스.
fn named<'a>(list: &'a [ProcessSample], target: &str) -> Vec<&'a ProcessSample> {
    match target.parse::<i32>() {
        Ok(pid) => list.iter().filter(|p| p.pid == pid).collect(),
        Err(_) => {
            list.iter().filter(|p| p.name.eq_ignore_ascii_case(target) || p.app_id.as_deref() == Some(target)).collect()
        }
    }
}

/// 알림의 한 칸을 바꾼다. 말이 안 되는 값이면 `None`이고, 해제 임계값은 늘 임계값 안쪽에 둔다.
fn set_field(a: &AlertDef, field: &str, value: &str, taken: impl Fn(&str) -> bool) -> Option<AlertDef> {
    let mut a = a.clone();
    let num = || value.trim().parse::<f64>().ok().filter(|v| v.is_finite());
    let secs = || num().filter(|v| (0.0..=86_400.0).contains(v)).map(|v| v as u64);
    match field {
        "name" => {
            let v = value.trim();
            if v.is_empty() || v.len() > 64 || (v != a.name && taken(v)) {
                return None;
            }
            a.name = v.to_string();
        }
        "metric" => {
            a.metric = alerts::known(value).then(|| value.to_string())?;
        }
        "when" => {
            a.when = match value {
                "above" => When::Above,
                "below" => When::Below,
                _ => return None,
            };
            a.clear = default_clear(a.when, a.threshold);
        }
        "threshold" => {
            a.threshold = num()?;
            a.clear = default_clear(a.when, a.threshold);
        }
        "clear" => {
            let v = num()?;
            a.clear = if a.when == When::Above { v.min(a.threshold) } else { v.max(a.threshold) };
        }
        "for" => a.for_s = secs()?,
        "cooldown" => a.cooldown_s = secs()?,
        _ => return None,
    }
    // 압박은 단계 값이라 여유를 두지 않는다.
    if a.metric == "memory.pressure" {
        a.clear = a.threshold;
    }
    Some(a)
}

/// 새 파일에 쓴다. 오류는 사전 키로 돌려준다(경로를 로그에 남기지 않는다).
fn write_file(path: &Path, text: &str, overwrite: bool) -> Result<(), &'static str> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true);
    if overwrite {
        o.create(true).truncate(true)
    } else {
        o.create_new(true)
    };
    let r = o.open(path).and_then(|mut f| f.write_all(text.as_bytes()));
    r.map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => "monitor.history.exists",
        _ => "monitor.history.write_failed",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_mon_061_editor_keeps_clear_inside() {
        let a = alerts::templates().remove(0);
        let set = |a: &AlertDef, f: &str, v: &str| set_field(a, f, v, |n| n == "used");
        let b = set(&a, "threshold", "80").unwrap();
        assert_eq!((b.threshold, b.clear), (80.0, 76.0));
        assert_eq!(set(&b, "clear", "95").unwrap().clear, 80.0);
        let c = set(&b, "when", "below").unwrap();
        assert_eq!(c.clear, 84.0);
        assert!(set(&a, "threshold", "NaN").is_none());
        assert!(set(&a, "for", "-1").is_none());
        assert!(set(&a, "metric", "nope").is_none());
        assert!(set(&a, "name", "used").is_none());
        assert!(set(&a, "name", " ").is_none());
        assert_eq!(set(&a, "for", "120").unwrap().for_s, 120);
    }

    #[test]
    fn export_does_not_overwrite_unless_asked() {
        let p = std::env::temp_dir().join(format!("x-mon-export-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        assert!(write_file(&p, "a", false).is_ok());
        assert_eq!(write_file(&p, "b", false), Err("monitor.history.exists"));
        assert!(write_file(&p, "b", true).is_ok());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "b");
        std::fs::remove_file(&p).unwrap();
    }
}
