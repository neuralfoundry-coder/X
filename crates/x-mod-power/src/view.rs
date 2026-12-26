//! 배터리 화면, 잠자기 방지 화면, 타일과 신호 (specs/06 §7, §9).

use std::sync::Arc;

use serde_json::{Value, json};
use x_core::{ArgValue, CmdResult, CommandError, Done, Invocation, Origin};
use x_i18n::LocalizedText;
use x_pal::{BatteryCondition, Capability, EnergyMode, HelperState, Remedy};
use x_viewmodel::sheet::{
    ACTIONS_KIND, ActionVm, ActionsVm, ChartSeriesVm, ChartVm, SHEET_KIND, SheetButtonVm, SheetRowVm, SheetSectionVm,
    SheetTabVm, SheetVm,
};
use x_viewmodel::{ControlVm, Level, ShellRequest, TileMetricVm, TileState, TileUpdate};

use crate::policy::{Source, minutes_to};
use crate::session::{conditions, describe, duration_text, local_hhmm, remaining_text};
use crate::{Inner, View};

/// 시트의 의도를 받는 숨은 커맨드.
pub const INTENT: &str = "power.view.intent";
pub(crate) const BATTERY_SHEET: &str = "power.battery";
const AWAKE_SHEET: &str = "power.awake";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Open {
    Battery,
    Awake,
}

impl Open {
    fn id(self) -> &'static str {
        match self {
            Open::Battery => BATTERY_SHEET,
            Open::Awake => AWAKE_SHEET,
        }
    }
}

/// "더 보기"에서 고른 값. 이번에 시작하는 세션에만 쓴다 (§7.1).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Draft {
    pub display: Option<bool>,
    pub charging: bool,
    pub until_limit: bool,
    pub lid: bool,
    pub battery: Option<i64>,
    pub until: String,
    pub app: String,
    /// 실행 중인 앱 이름. 화면을 열 때 읽는다.
    pub apps: Vec<String>,
}

fn dash() -> String {
    "—".into()
}

impl Inner {
    fn tr(&self, key: &str) -> String {
        self.ctx.env.localizer.text(key)
    }

    // ───────────── 신호와 타일 ─────────────

    pub(crate) fn publish_charge(&self) {
        let bus = &self.ctx.env.bus;
        let v = self.view.lock();
        let c = &v.charge;
        // 관리하지 않으면 값이 없다. 실패했거나 물러나 있으면 실제 값을 낸다.
        let limit = c.effective.as_ref().map(|e| c.actual.unwrap_or(e.0));
        let temp = v.battery.as_ref().and_then(|b| b.temperature_c).map(|t| json!((t * 10.0).round() / 10.0));
        let status = match &v.battery {
            Some(b) if b.present => json!(v.status()),
            _ => Value::Null,
        };
        let (full, over) = (c.full_run(), c.overshoot);
        drop(v);
        bus.set("power.charge.limit", json!(limit));
        bus.set("power.charge.status", status);
        bus.set("power.charge.top-up", json!(full));
        bus.set("power.charge.overshoot", json!(over));
        bus.set("power.battery.temperature", temp.unwrap_or(Value::Null));
    }

    pub(crate) fn battery_summary(&self) -> LocalizedText {
        summary(&self.view.lock())
    }

    pub(crate) fn battery_tile(&self) -> Option<TileUpdate> {
        let v = self.view.lock();
        v.battery.as_ref().filter(|b| b.present)?;
        let warn = trouble(&v);
        let mut subtitle = vec![self.render(&summary(&v))];
        if let Some((_, s)) = v.charge.effective.as_ref().filter(|(_, s)| *s != Source::Base) {
            subtitle.push(self.render(&source_text(s)));
        }
        subtitle.extend(warn.as_ref().map(|w| self.render(w)));
        let state = if warn.is_some() { TileState::Attention } else { TileState::On };
        let percent = v.battery.as_ref().and_then(|b| b.percent);
        let line = self.render(&summary(&v));
        let metric = percent.map(|p| TileMetricVm {
            value: format!("{}%", p.round() as i64),
            // 요약은 "배터리 n% · 상태"다. 숫자는 크게 따로 보이므로 상태만 남긴다.
            note: line.split_once(" · ").map(|(_, s)| s.to_string()).unwrap_or_default(),
            fraction: Some((p / 100.0).clamp(0.0, 1.0)),
            series: Vec::new(),
            accent: 2,
        });
        Some(TileUpdate { metric, ..TileUpdate::new(BATTERY_SHEET, subtitle.join(" · "), state) })
    }

    /// 잠자기 방지 타일의 빠른 선택과 상태 항목의 보조 클릭 메뉴 (FR-PWR-015).
    pub(crate) fn publish_actions(&self) {
        let presets = self.cfg.read().awake.presets_s.clone();
        // 다른 표면(팔레트의 기간 인자 후보)도 같은 목록을 쓴다.
        self.ctx.env.bus.set("power.awake.presets", json!(presets));
        let candidates: Vec<_> = presets
            .iter()
            .map(|s| json!({ "value": format!("{s}s"), "label": self.render(&duration_text(*s)), "detail": "" }))
            .collect();
        self.ctx.env.bus.set(crate::ARGS_SIGNAL, json!(candidates));
        let mut items: Vec<ActionVm> = presets
            .iter()
            .map(|s| ActionVm {
                label: self.render(&duration_text(*s)),
                command: "power.awake.start".into(),
                args_json: json!({ "duration": s }).to_string(),
                selected: false,
            })
            .collect();
        items.push(ActionVm {
            label: self.tr("power.action.more"),
            command: INTENT.into(),
            args_json: json!({ "sheet": AWAKE_SHEET, "id": "open" }).to_string(),
            selected: false,
        });
        let vm = ActionsVm { target: AWAKE_SHEET.into(), on_tile: true, items, groups: Vec::new() };
        self.ctx.env.shell.view(ACTIONS_KIND, serde_json::to_value(vm).unwrap_or(Value::Null));
    }

    // ───────────── 시트 ─────────────

    pub(crate) async fn open_sheet(self: &Arc<Self>, open: Open) {
        if let Some(old) = self.view.lock().open.replace(open).filter(|o| *o != open) {
            self.hide(old);
        }
        match open {
            Open::Battery => {
                let db = self.ctx.env.state.clone();
                let health =
                    self.ctx.blocking(move |_| db.metrics().and_then(|m| m.health().ok()).unwrap_or_default()).await;
                self.view.lock().health = health;
                self.scan_tools().await;
                self.read_energy().await;
                self.measure_apps().await;
                self.tick_charge(true).await;
            }
            Open::Awake => {
                let mut apps: Vec<String> = self
                    .running_apps()
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|a| a.running)
                    .map(|a| a.name)
                    .collect();
                apps.sort();
                apps.dedup();
                self.view.lock().draft = Draft { apps, ..Draft::default() };
            }
        }
        let mut st = self.st.lock().await;
        self.reconcile(&mut st).await;
    }

    fn hide(&self, open: Open) {
        self.show(SheetVm::hidden(open.id()));
    }

    fn show(&self, vm: SheetVm) {
        self.ctx.env.shell.view(SHEET_KIND, serde_json::to_value(vm).unwrap_or(Value::Null));
    }

    /// `only`가 있으면 그 시트가 열려 있을 때만 닫는다.
    pub(crate) fn close_sheet(&self, only: Option<&str>) {
        let was = {
            let mut v = self.view.lock();
            if only.is_some_and(|id| v.open.is_some_and(|o| o.id() != id)) {
                return;
            }
            v.open.take()
        };
        if let Some(o) = was {
            self.hide(o);
        }
    }

    /// 열려 있는 시트를 다시 그린다.
    pub(crate) fn redraw(self: &Arc<Self>) {
        let open = self.view.lock().open;
        match open {
            Some(Open::Battery) => {
                let vm = self.battery_sheet();
                self.show(vm);
            }
            Some(Open::Awake) => {
                // 세션 상태를 잡고 있는 쪽에서도 부르므로 따로 그린다.
                let me = self.clone();
                self.ctx.tasks.spawn(async move {
                    let vm = me.awake_sheet().await;
                    if me.view.lock().open == Some(Open::Awake) {
                        me.show(vm);
                    }
                });
            }
            None => {}
        }
    }

    fn sheet(&self, open: Open, icon: &str, title: &str) -> SheetVm {
        let mut vm = SheetVm::new(open.id(), INTENT);
        vm.icon = icon.into();
        vm.title = self.tr(title);
        let v = self.view.lock();
        vm.anchor = if open == Open::Battery && v.from_item {
            BATTERY_SHEET.into()
        } else if v.panel {
            "panel".into()
        } else {
            String::new()
        };
        drop(v);
        vm
    }

    fn battery_sheet(&self) -> SheetVm {
        let mut vm = self.sheet(Open::Battery, "icon.power.battery", "power.sheet.battery");
        let pro = self.ctx.env.pro();
        let (cfg, cfg_item) = {
            let c = self.cfg.read();
            (c.charge.clone(), c.menubar_item)
        };
        let v = self.view.lock();
        let Some(b) = v.battery.as_ref().filter(|b| b.present) else {
            vm.note = self.tr("power.battery.none");
            return vm;
        };
        let c = &v.charge;
        let row = |id: &str, value: String| SheetRowVm::new(id, self.tr(&format!("power.row.{id}")), value);
        let watts = |w: Option<f32>| w.map_or_else(dash, |w| format!("{w:.1} W"));
        vm.value = b.percent.map_or_else(dash, |p| format!("{}%", p.round() as i64));
        vm.subtitle = self.render(&summary(&v));

        let minutes = match v.status() {
            "charging" => minutes_to(b, c.limit(), &c.rates),
            "discharging" => b.time_to_empty_min,
            _ => None,
        };
        let time_key = if v.status() == "charging" { "time_to_limit" } else { "time_left" };
        vm.sections.push(SheetSectionVm {
            title: self.tr("power.section.now"),
            rows: vec![
                row("source", self.tr(if v.on_ac() { "power.row.source_ac" } else { "power.row.source_battery" })),
                row(time_key, minutes.map_or_else(dash, |m| self.render(&duration_text(i64::from(m) * 60)))),
                row("power", watts(b.power_watts)),
                row("adapter", watts(b.adapter_watts)),
                row("hardware", b.raw_percent.map_or_else(dash, |p| format!("{}%", p.round() as i64))),
                row("temperature", b.temperature_c.map_or_else(dash, |t| format!("{t:.1}°C"))),
            ],
        });
        let condition = match b.condition {
            Some(BatteryCondition::Normal) => self.tr("power.condition.normal"),
            Some(BatteryCondition::ServiceRecommended) => self.tr("power.condition.service"),
            None => dash(),
        };
        let mut condition = row("condition", condition);
        if b.condition == Some(BatteryCondition::ServiceRecommended) {
            condition.level = Level::Warning;
        }
        let mut max = row("health", b.health_percent.map_or_else(dash, |h| format!("{}%", h.round() as i64)));
        max.fraction = b.health_percent.map(|h| (h / 100.0).clamp(0.0, 1.0));
        vm.sections.push(SheetSectionVm {
            title: self.tr("power.section.health"),
            rows: vec![max, row("cycles", b.cycle_count.map_or_else(dash, |n| n.to_string())), condition],
        });
        if pro {
            let points: Vec<(i64, f64)> = v.health.iter().map(|h| (h.day, h.percent)).collect();
            vm.chart = self.health_chart(&points);
        }

        // 충전 정책 (FR-PWR-046, §7.2).
        let mut rows = Vec::new();
        let mut notes = Vec::new();
        let held = !c.tools.is_empty();
        let toggle = |id: &str, on: bool| {
            let mut r = row(id, String::new());
            r.control = Some(ControlVm::Toggle { on });
            r
        };
        // 직접 고르는 자리를 맨 위에 둔다. 다른 도구가 맡고 있으면 아무것도 바꿀 수 없다 (FR-PWR-055).
        if !held && let Some(Capability::Available(caps)) = &c.cap {
            let mut manage = toggle("manage", cfg.enabled);
            manage.subtitle = self.tr("power.row.manage_hint");
            rows.push(manage);
            let mut base = row("limit", String::new());
            let options = caps.choices(cfg.allow_below_80 && !c.consent_needed);
            base.control = Some(ControlVm::Choice {
                value: c.base.to_string(),
                options: options.iter().map(|l| (l.to_string(), format!("{l}%"))).collect(),
            });
            rows.push(base);
            // 80% 미만과 방전 (FR-PWR-042, 061). 켜면 필요한 헬퍼를 등록하고 시스템 설정의 승인 자리를 연다.
            if c.helper != HelperState::None || !caps.extended.is_empty() {
                let mut below = toggle("below-80", cfg.allow_below_80 && !c.consent_needed);
                let waiting = cfg.allow_below_80 && caps.extended.is_empty();
                below.subtitle =
                    self.tr(if waiting { "power.charge.helper_waiting" } else { "power.row.below-80_hint" });
                if waiting {
                    below.level = Level::Warning;
                    vm.buttons.push(SheetButtonVm::new("approve", self.tr("power.action.approve")));
                }
                rows.push(below);
            }
        }
        match &c.cap {
            _ if held => {
                rows.push(row("limit_now", c.actual.map_or_else(dash, |l| format!("{l}%"))));
                notes.push(
                    self.render(&LocalizedText::new("power.charge.tool_running").arg("tools", c.tools.join(", "))),
                );
                vm.buttons.push(SheetButtonVm::new(
                    "take-over",
                    self.render(&LocalizedText::new("power.action.take_over").arg("tools", &c.tools[0])),
                ));
            }
            Some(Capability::Available(caps)) if cfg.enabled => {
                let shown = c.actual.or(c.effective.as_ref().map(|e| e.0));
                let mut now = row("limit_now", shown.map_or_else(dash, |l| format!("{l}%")));
                now.subtitle = match (&c.effective, c.released) {
                    (_, true) => self.tr("power.charge.released"),
                    (Some((_, s)), _) => self.render(&source_text(s)),
                    _ => String::new(),
                };
                if let Some(until) = c.until {
                    let back =
                        LocalizedText::new("power.charge.back_at").arg("limit", c.base).arg("time", local_hhmm(until));
                    now.subtitle = format!("{} · {}", now.subtitle, self.render(&back));
                }
                rows.push(now);
                if let Some(w) = c.next.filter(|w| w.start > 0) {
                    let text = LocalizedText::new("power.charge.next")
                        .arg("start", local_hhmm(w.start))
                        .arg("target", local_hhmm(w.target));
                    rows.push(row("schedule", self.render(&text)));
                } else if !pro && !cfg.schedule.is_empty() {
                    rows.push(row("schedule", self.tr("power.pro_only")));
                }
                {
                    let mut heat =
                        if pro { toggle("heat", cfg.heat.enabled) } else { row("heat", self.tr("power.pro_only")) };
                    heat.subtitle = self.render(
                        &LocalizedText::new("power.charge.heat_hint").arg("temp", cfg.heat.pause_above.round() as i64),
                    );
                    if caps.extended.is_empty() || !cfg.allow_below_80 {
                        heat.subtitle = self.tr("power.charge.heat_limit");
                    }
                    if b.temperature_c.is_none() {
                        heat.subtitle = self.tr("power.charge.heat_no_sensor");
                    }
                    rows.push(heat);
                }
                let lowering = matches!(c.effective, Some((_, Source::Discharge)));
                if c.full_run() || lowering || c.conflict || c.failure.is_some() || c.released {
                    vm.buttons.push(SheetButtonVm::new("resume", self.tr("power.action.resume")));
                } else if v.on_ac() {
                    vm.buttons.push(SheetButtonVm::new("top-up", self.tr("cmd.power.charge.top-up.title")));
                    let lowest = caps.choices(cfg.allow_below_80 && !c.consent_needed).first().copied();
                    if let Some(to) =
                        lowest.filter(|l| *l < c.base && b.percent.is_some_and(|p| p > f32::from(*l) + 1.0))
                    {
                        let text = LocalizedText::new("power.action.discharge").arg("limit", to);
                        vm.buttons.push(SheetButtonVm::new(format!("discharge:{to}"), self.render(&text)));
                    }
                }
                if !c.released {
                    vm.buttons.push(SheetButtonVm::new("restore", self.tr("power.action.restore")));
                }
            }
            Some(Capability::Available(_)) => {
                let mut r = row("limit_now", c.actual.map_or_else(dash, |l| format!("{l}%")));
                r.subtitle = self.tr("power.charge.disabled");
                rows.push(r);
            }
            Some(Capability::Blocked { reason, remedy }) => {
                let mut r = row("limit_now", c.actual.map_or_else(dash, |l| format!("{l}%")));
                r.subtitle = self.render(reason);
                rows.push(r);
                match remedy {
                    Remedy::Manual(t) => notes.push(self.render(t)),
                    Remedy::UpgradeOs { min } => {
                        notes.push(self.render(&LocalizedText::new("power.charge.upgrade").arg("min", min)));
                    }
                    _ => {}
                }
            }
            Some(Capability::Unsupported { reason }) => {
                let mut r = row("limit_now", self.tr("power.charge.unavailable"));
                r.subtitle = self.render(reason);
                rows.push(r);
            }
            None => {}
        }
        if let Some(t) = trouble(&v) {
            let mut r = SheetRowVm::new("trouble", self.render(&t), "");
            r.level = Level::Warning;
            rows.insert(0, r);
            vm.level = Level::Warning;
        }
        if c.above {
            notes.push(self.tr("power.charge.above"));
        }
        if !c.tools.is_empty() {
            let mut r = row("tools", c.tools.join(", "));
            r.subtitle = self.tr("power.charge.tools_hint");
            r.level = Level::Warning;
            rows.push(r);
        }
        if c.consent_needed {
            notes.push(self.tr("power.charge.consent_text"));
            vm.buttons.push(SheetButtonVm::new("consent", self.tr("power.action.consent")));
        }
        if !rows.is_empty() {
            vm.sections.insert(0, SheetSectionVm { title: self.tr("power.section.charge"), rows });
        }
        // OS의 배터리 메뉴에서 가장 자주 쓰는 것이라 맨 위에 둔다 (§4.7).
        if let Some(mode) = v.energy.mode.filter(|_| !v.energy.modes.is_empty()) {
            let mut r = row("energy", String::new());
            let name = |m: &EnergyMode| (m.id().to_string(), self.tr(&format!("power.energy.{}", m.id())));
            let options = v.energy.modes.iter().map(name).collect();
            r.control = Some(ControlVm::Choice { value: mode.id().into(), options });
            vm.sections.insert(0, SheetSectionVm { title: String::new(), rows: vec![r] });
        }
        if let Some(apps) = &v.energy.hungry {
            let rows = match &apps[..] {
                [] => vec![SheetRowVm::new("hungry", self.tr("power.hungry.none"), "")],
                l => l
                    .iter()
                    .map(|a| SheetRowVm {
                        icon: format!("app:{}", a.path),
                        ..SheetRowVm::new(format!("app:{}", a.path), &a.name, format!("CPU {:.0}%", a.percent))
                    })
                    .collect(),
            };
            let at = vm.sections.len().min(1);
            vm.sections.insert(at, SheetSectionVm { title: self.tr("power.section.hungry"), rows });
        }
        let mut item = toggle("menubar", cfg_item);
        item.subtitle = self.tr("power.row.menubar_hint");
        let mut rows = vec![item];
        if self.ctx.env.platform.charge.menu_icon_url().is_some() {
            let mut hide = row("hide_os", String::new());
            hide.control = Some(ControlVm::Button {
                label: self.tr("power.action.hide_os"),
                command: None,
                args_json: String::new(),
                destructive: false,
            });
            hide.id = "hide-os-icon".into();
            rows.push(hide);
        }
        vm.sections.push(SheetSectionVm { title: self.tr("power.section.menubar"), rows });
        if self.ctx.env.platform.charge.settings_url().is_some() {
            vm.buttons.push(SheetButtonVm::new("os-settings", self.tr("power.action.os_settings")));
        }
        if !pro {
            notes.push(self.tr("power.health.pro"));
        } else if v.health.len() < 2 {
            notes.push(self.tr("power.health.collecting"));
        }
        vm.note = notes.join("\n");
        vm
    }

    /// 최대 용량 추이 (FR-PWR-035). 이틀 이상 모여야 그린다. 기록이 빠진 날은 선을 끊지 않는다.
    fn health_chart(&self, p: &[(i64, f64)]) -> Option<ChartVm> {
        let (first, last) = (p.first()?, p.last()?);
        let days = last.0 - first.0;
        if days < 1 {
            return None;
        }
        let lo = p.iter().map(|x| x.1).fold(f64::MAX, f64::min);
        let floor = ((lo - 5.0) / 10.0).floor().clamp(0.0, 9.0) * 10.0;
        let top = p.iter().map(|x| x.1).fold(100.0, f64::max);
        let line = p
            .iter()
            .map(|(d, v)| (((d - first.0) as f64 / days as f64) as f32, ((v - floor) / (top - floor)) as f32))
            .collect();
        let date = |d: i64| {
            chrono::DateTime::from_timestamp(d * 86_400, 0)
                .map(|t| t.format("%Y-%m-%d").to_string())
                .unwrap_or_default()
        };
        let label = self.tr("power.row.health");
        Some(ChartVm {
            summary: format!("{label}: {} {:.0}% → {} {:.0}%", date(first.0), first.1, date(last.0), last.1),
            series: vec![ChartSeriesVm { label, color: 1, faint: false, segments: vec![line] }],
            top: format!("{top:.0}%"),
            bottom: format!("{floor:.0}%"),
            start: date(first.0),
            end: date(last.0),
        })
    }

    async fn awake_sheet(&self) -> SheetVm {
        let mut vm = self.sheet(Open::Awake, "icon.power.awake", "power.tile.awake");
        let cfg = self.cfg.read().awake.clone();
        let now = self.clock.now();
        let (user, lines) = {
            let st = self.st.lock().await;
            let lines: Vec<(u64, LocalizedText, Vec<LocalizedText>)> =
                st.requests.values().map(|r| (r.id, describe(r, now), conditions(r, now))).collect();
            (st.requests.values().find(|r| r.is_user()).cloned(), lines)
        };
        vm.value = match &user {
            Some(u) => {
                u.remaining(now).map_or_else(|| self.tr("power.awake.on_state"), |l| self.render(&remaining_text(l)))
            }
            None if lines.is_empty() => self.tr("power.awake.off_state"),
            None => self.tr("power.awake.on_state"),
        };
        for s in std::iter::once(0).chain(cfg.presets_s.iter().copied()) {
            vm.tabs.push(SheetTabVm {
                id: format!("preset:{s}"),
                group: "preset".into(),
                label: if s == 0 { self.tr("power.desc.indefinite") } else { self.render(&duration_text(s)) },
                selected: user.as_ref().is_some_and(|u| u.deadline.map_or(0, |d| d - u.started) == s),
                locked: false,
            });
        }
        if !lines.is_empty() {
            let rows = lines.iter().map(|(id, d, c)| {
                let mut r = SheetRowVm::new(format!("session:{id}"), self.render(d), "");
                r.subtitle = c.iter().map(|t| self.render(t)).collect::<Vec<_>>().join(" · ");
                r
            });
            vm.sections.push(SheetSectionVm { title: self.tr("power.section.sessions"), rows: rows.collect() });
        }
        let d = self.view.lock().draft.clone();
        let opt = |id: &str, key: &str, control: ControlVm| {
            let mut r = SheetRowVm::new(format!("opt:{id}"), self.tr(key), "");
            r.control = Some(control);
            r
        };
        let mut apps = vec![(String::new(), "—".to_string())];
        apps.extend(d.apps.iter().map(|a| (a.clone(), a.clone())));
        let mut rows = vec![
            opt("until", "arg.until", ControlVm::Text { value: d.until.clone() }),
            opt("app", "arg.while-app", ControlVm::Choice { value: d.app.clone(), options: apps }),
            opt("charging", "arg.while-charging", ControlVm::Toggle { on: d.charging }),
            opt("limit", "arg.until-limit", ControlVm::Toggle { on: d.until_limit }),
            opt(
                "display",
                "arg.awake-display",
                ControlVm::Toggle { on: d.display.unwrap_or(!cfg.allow_display_sleep) },
            ),
            opt(
                "battery",
                "arg.min-battery",
                ControlVm::Number {
                    value: d.battery.unwrap_or(i64::from(cfg.end_below_battery)) as f64,
                    min: 0.0,
                    max: 100.0,
                    step: 5.0,
                    unit: "%".into(),
                },
            ),
        ];
        if cfg.closed_lid_allowed {
            let mut r = opt("lid", "arg.closed-lid", ControlVm::Toggle { on: d.lid });
            if let Capability::Blocked { reason, .. } | Capability::Unsupported { reason } =
                self.ctx.blocking(|p| p.charge.lid_capabilities()).await
            {
                r.subtitle = self.render(&reason);
            }
            rows.push(r);
        }
        vm.sections.push(SheetSectionVm { title: self.tr("power.section.options"), rows });
        vm.buttons.push(SheetButtonVm::new("start", self.tr("power.action.start")));
        if user.as_ref().is_some_and(|u| u.deadline.is_some()) {
            for m in [-15i64, 15] {
                let t = self.render(&duration_text(m.abs() * 60));
                let sign = if m < 0 { "−" } else { "+" };
                vm.buttons.push(SheetButtonVm::new(format!("extend:{}", m * 60), format!("{sign}{t}")));
            }
        }
        if !lines.is_empty() {
            vm.buttons.push(SheetButtonVm::new("stop", self.tr("cmd.power.awake.stop.title")));
        }
        vm
    }

    // ───────────── 의도 ─────────────

    /// 이 기기의 권한 규칙을 그대로 거치도록 디스패처를 통해 실행한다. 답을 기다리지 않는다.
    fn dispatch(&self, inv: Invocation) -> CmdResult {
        let env = self.ctx.env.clone();
        self.ctx.env.runtime.spawn(async move {
            let _ = env.invoker.invoke(inv).await;
        });
        Ok(Done::ok())
    }

    pub(crate) async fn intent(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        // 화면에서 온 의도만 받는다. 동의(§7.3)를 명령줄이나 URL로 대신할 수 없다.
        if !inv.origin.is_user_surface() {
            return Err(CommandError::invalid("id", "error.arg.type"));
        }
        let bad = |name: &str| CommandError::invalid(name, "error.arg.type");
        let id = inv.str_arg("id").ok_or_else(|| bad("id"))?;
        let value = inv.str_arg("value").unwrap_or_default().to_string();
        let sheet = inv.str_arg("sheet").unwrap_or_default().to_string();
        let (verb, rest) = id.split_once(':').unwrap_or((id, ""));
        let call = |c: &str| Invocation::new(c, Origin::Panel);
        match verb {
            "open" => {
                self.view.lock().from_item = value == "menubar";
                self.open_sheet(if sheet == BATTERY_SHEET { Open::Battery } else { Open::Awake }).await;
            }
            "close" => {
                self.close_sheet((!sheet.is_empty()).then_some(sheet.as_str()));
                let mut st = self.st.lock().await;
                self.reconcile(&mut st).await;
            }
            "limit" => {
                let v: i64 = value.parse().map_err(|_| bad("value"))?;
                // 상한을 고른 것은 X에게 맡긴다는 뜻이다.
                if !self.cfg.read().charge.enabled {
                    self.set_managed(true).await?;
                }
                return self.dispatch(call("power.charge.set-limit").with_arg("limit", ArgValue::Int(v)));
            }
            "manage" => self.set_managed(value == "true").await?,
            "heat" => {
                let on = value == "true";
                self.write_config("power.charge.heat.enabled", on.into()).await?;
                self.cfg.write().charge.heat.enabled = on;
                self.tick_charge(true).await;
            }
            "energy" => {
                return self.dispatch(call("power.energy.set").with_arg("mode", ArgValue::Str(value)));
            }
            "menubar" => {
                let on = value == "true";
                self.write_config("power.battery.menubar_item", on.into()).await?;
                self.cfg.write().menubar_item = on;
                self.after_charge().await;
            }
            "hide-os-icon" => {
                if let Some(url) = self.ctx.env.platform.charge.menu_icon_url() {
                    self.ctx.env.shell.request(ShellRequest::OpenUrl { url });
                }
            }
            "below-80" => return self.set_below_80(value == "true").await,
            "approve" => return self.set_below_80(true).await,
            "discharge" => {
                let to: i64 = rest.parse().map_err(|_| bad("id"))?;
                return self.dispatch(call("power.charge.discharge").with_arg("to", ArgValue::Int(to)));
            }
            "take-over" => return self.take_over().await,
            "top-up" => return self.dispatch(call("power.charge.top-up")),
            "resume" => return self.dispatch(call("power.charge.resume-limit")),
            "restore" => return self.dispatch(call("power.charge.restore-default")),
            "consent" => self.consent().await,
            "os-settings" => {
                if let Some(url) = self.ctx.env.platform.charge.settings_url() {
                    self.ctx.env.shell.request(ShellRequest::OpenUrl { url });
                }
            }
            "opt" => {
                {
                    let d = &mut self.view.lock().draft;
                    let on = value == "true";
                    match rest {
                        "display" => d.display = Some(on),
                        "charging" => d.charging = on,
                        "limit" => d.until_limit = on,
                        "lid" => d.lid = on,
                        "until" => d.until = value.trim().to_string(),
                        "app" => d.app = value,
                        "battery" => {
                            let n: f64 = value.parse().map_err(|_| bad("value"))?;
                            d.battery = Some(n.clamp(0.0, 100.0) as i64);
                        }
                        _ => return Err(bad("id")),
                    }
                }
                self.redraw();
            }
            "start" | "preset" => {
                let secs = match verb {
                    "preset" => Some(rest.parse::<i64>().map_err(|_| bad("id"))?).filter(|s| *s > 0),
                    _ => None,
                };
                let d = self.view.lock().draft.clone();
                let mut s = call("power.awake.start");
                if let Some(v) = secs {
                    s = s.with_arg("duration", ArgValue::Int(v));
                }
                if let Some(v) = d.display {
                    s = s.with_arg("display", ArgValue::Bool(v));
                }
                if let Some(v) = d.battery {
                    s = s.with_arg("min-battery", ArgValue::Int(v));
                }
                if d.charging {
                    s = s.with_arg("while-charging", ArgValue::Bool(true));
                }
                if d.until_limit {
                    s = s.with_arg("until-limit", ArgValue::Bool(true));
                }
                if d.lid {
                    s = s.with_arg("closed-lid", ArgValue::Bool(true));
                }
                if !d.until.is_empty() {
                    s = s.with_arg("until", ArgValue::Str(d.until));
                }
                if !d.app.is_empty() {
                    s = s.with_arg("while-app", ArgValue::List(vec![ArgValue::Str(d.app)]));
                }
                return self.start_cmd(&s).await;
            }
            "stop" => return self.stop_cmd().await,
            "extend" => {
                let v: i64 = rest.parse().map_err(|_| bad("id"))?;
                return self.extend_cmd(&call("power.awake.extend").with_arg("duration", ArgValue::Int(v))).await;
            }
            _ => return Err(bad("id")),
        }
        Ok(Done::ok())
    }
}

/// 유효 상한을 정한 주체.
fn source_text(s: &Source) -> LocalizedText {
    match s {
        Source::Heat => LocalizedText::new("power.source.heat"),
        Source::TopUp => LocalizedText::new("power.source.top_up"),
        Source::Schedule => LocalizedText::new("power.source.schedule"),
        Source::Discharge => LocalizedText::new("power.source.discharge"),
        Source::Rule(r) => LocalizedText::new("power.desc.rule").arg("rule", r),
        Source::Base => LocalizedText::new("power.source.base"),
    }
}

/// 알려야 할 문제. 급한 것부터 하나만.
fn trouble(v: &View) -> Option<LocalizedText> {
    let c = &v.charge;
    if c.conflict {
        return Some(LocalizedText::new("power.charge.conflict"));
    }
    if let Some(f) = &c.failure {
        return Some(f.clone());
    }
    c.overshoot.then(|| LocalizedText::new("power.charge.overshoot"))
}

pub(crate) fn summary(v: &View) -> LocalizedText {
    let Some(b) = &v.battery else { return LocalizedText::new("power.battery.none") };
    let pct = b.percent.map_or_else(dash, |p| (p.round() as i64).to_string());
    let status = match v.status() {
        "unknown" if v.on_ac() => "ac",
        s => s,
    };
    LocalizedText::new(format!("power.battery.summary.{status}"))
        .arg("percent", pct)
        .arg("limit", v.charge.limit().unwrap_or(100))
}
