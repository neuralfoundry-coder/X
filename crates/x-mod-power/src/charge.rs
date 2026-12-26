//! 충전 상한 적용 (specs/06 §4.3–4.5). 정책 결정은 `policy.rs`가 하고 여기서는 상태를 들고 OS에 반영한다.
//!
//! 헬퍼 없이 돈다: PAL의 `ChargeControl`이 문서화된 OS 경로로만 쓴다. 바꾸기 전에 원래 값을 장부에 적는다.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use x_core::scheduler::TimerId;
use x_core::store::Ledger;
use x_core::{CmdResult, CommandError, Done, Feedback, Invocation, Origin, RecoveryContext, Undo};
use x_i18n::LocalizedText;
use x_pal::{BatteryState, Capability, ChargeCaps, HelperState, Notification, PalError, Platform, Remedy};
use x_viewmodel::HudKind;

use crate::config::ChargeConfig;
use crate::policy::{self, Effective, Inputs, RateTracker, Source, Window};
use crate::{Inner, MODULE_ID};

/// 상태 저장소 키: 재시작해도 이어질 충전 정책 상태.
pub const CHARGE_KEY: &str = "charge";
/// 80% 미만 상한에 동의했는가 (§7.3).
pub const CONSENT_KEY: &str = "charge_consent";
/// 복구 장부 종류: X가 처음 쓰기 전의 상한.
pub const LEDGER_LIMIT: &str = "charge_limit";

/// OS 값을 다시 읽는 간격. 바뀜을 알리는 공개 알림이 없다.
const REREAD_S: i64 = 120;
/// 이 안에 외부에서 두 번 바뀌면 충돌이다 (FR-PWR-055).
const CONFLICT_S: i64 = 600;
/// 이만큼 이어지면 상한을 풀어 준다 (FR-PWR-057).
const STARVING_S: i64 = 600;
/// 분당 쓰기 수 (§8.5).
const WRITES_PER_MIN: usize = 6;

/// 알려진 충전 제한 도구 이름 (FR-PWR-055). 이름이 같은 것만 찾는다.
const TOOLS: [&str; 7] = ["AlDente", "AlDente Pro", "BatFi", "Battery Toolkit", "batt", "bclm", "Charge Limiter"];

/// 지금 돌고 있는 다른 충전 도구. 이름과 프로세스 번호 (FR-PWR-055).
fn running_tools(p: &Platform) -> Vec<(String, Vec<i32>)> {
    let apps = p.apps.list().unwrap_or_default();
    let procs = p.processes.list().unwrap_or_default();
    TOOLS
        .iter()
        .filter_map(|t| {
            let pids: Vec<i32> = procs.iter().filter(|x| x.name.eq_ignore_ascii_case(t)).map(|x| x.pid).collect();
            let app = apps.iter().any(|a| a.running && a.name.eq_ignore_ascii_case(t));
            (app || !pids.is_empty()).then(|| (t.to_string(), pids))
        })
        .collect()
}

fn names(found: &[(String, Vec<i32>)]) -> Vec<String> {
    found.iter().map(|t| t.0.clone()).collect()
}

/// 저장하는 부분.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    /// 커맨드나 OS 설정으로 바꾼 기본 상한과, 그때의 설정 값. 설정이 바뀌면 버린다.
    base: Option<(u8, u8)>,
    /// 지금 완충의 마감.
    top_up: Option<i64>,
    /// 방전 목표와 마감 (FR-PWR-061).
    #[serde(default)]
    discharge: Option<(u8, i64)>,
    /// 진행 중인 예약 완충.
    window: Option<Window>,
    /// 끝낸 예약의 끝 시각.
    skip: Option<i64>,
    /// X가 마지막으로 적용한 값.
    applied: Option<u8>,
    /// OS 기본 상태로 되돌려 두었다. 사용자가 다시 상한을 정할 때까지 쓰지 않는다.
    released: bool,
}

#[derive(Default)]
pub(crate) struct Charge {
    saved: Saved,
    stored: Saved,
    cap: Option<Capability<ChargeCaps>>,
    helper: HelperState,
    actual: Option<u8>,
    read_at: Option<i64>,
    rules: Vec<(String, u8, i32)>,
    heat: Option<f32>,
    /// 사용자가 열 보호 중에 직접 바꿨다. 식을 때까지 다시 낮추지 않는다.
    heat_yield: bool,
    timer: Option<(TimerId, i64)>,
    failure: Option<(u8, LocalizedText)>,
    external: Vec<i64>,
    conflict: bool,
    tools: Vec<String>,
    /// 상한을 낮췄을 때 잔량이 이미 위에 있었다.
    above: bool,
    overshoot: bool,
    /// 상한보다 훨씬 낮은데 충전하지 않는 상태를 처음 본 시각.
    starving: Option<i64>,
    writes: Vec<i64>,
    tracker: RateTracker,
    rates: Vec<f64>,
}

/// 화면과 신호가 쓰는 요약.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ChargeView {
    pub cap: Option<Capability<ChargeCaps>>,
    /// 유효 상한. 관리하지 않으면 `None`.
    pub effective: Option<(u8, Source)>,
    pub base: u8,
    pub actual: Option<u8>,
    pub until: Option<i64>,
    pub next: Option<Window>,
    pub released: bool,
    pub overshoot: bool,
    pub above: bool,
    pub conflict: bool,
    pub tools: Vec<String>,
    pub failure: Option<LocalizedText>,
    pub rates: Vec<f64>,
    pub consent_needed: bool,
    pub helper: HelperState,
}

impl ChargeView {
    /// OS에 지금 걸려 있는 상한. 읽을 수 없으면 X가 정한 값이다.
    pub fn limit(&self) -> Option<u8> {
        self.actual.or(self.effective.as_ref().map(|e| e.0))
    }
    pub fn full_run(&self) -> bool {
        matches!(self.effective, Some((_, Source::TopUp | Source::Schedule)))
    }
}

impl Charge {
    fn base(&self, cfg: &ChargeConfig) -> u8 {
        self.saved.base.filter(|(_, was)| *was == cfg.limit).map_or(cfg.limit, |(v, _)| v)
    }

    fn allowed(&self, extended: bool) -> Vec<u8> {
        let Some(Capability::Available(c)) = &self.cap else { return Vec::new() };
        let mut v = c.limits.clone();
        if extended {
            v.extend(&c.extended);
            v.sort_unstable();
            v.dedup();
        }
        v
    }

    /// 사용자나 다른 도구가 값을 정했다. X의 임시 상한은 모두 물러난다.
    fn yield_all(&mut self) {
        self.rules.clear();
        self.saved.top_up = None;
        self.saved.discharge = None;
        if let Some(w) = self.saved.window.take() {
            self.saved.skip = Some(w.end);
        }
        self.heat_yield = self.heat.take().is_some() || self.heat_yield;
    }

    fn clear_transient(&mut self) {
        self.rules.clear();
        self.saved = Saved { base: self.saved.base, released: self.saved.released, ..Saved::default() };
        self.heat = None;
        self.failure = None;
        self.conflict = false;
        self.external.clear();
        self.above = false;
        self.overshoot = false;
        self.starving = None;
    }
}

/// 쓰고, 다시 읽어 확인하고, 다르면 한 번 더 쓴다 (FR-PWR-050). 읽을 수 없으면 `Ok(None)`.
fn write_verified(p: &Platform, v: u8) -> Result<Option<u8>, (Option<u8>, PalError)> {
    let mut seen = None;
    for _ in 0..2 {
        p.charge.set_limit(v).map_err(|e| (seen, e))?;
        match p.charge.read().ok().and_then(|s| s.limit) {
            Some(a) if a != v => seen = Some(a),
            a => return Ok(a),
        }
    }
    Err((seen, PalError::Rejected { reason: LocalizedText::new("power.charge.ignored") }))
}

/// 되돌리기의 결과.
enum Back {
    /// 바꾼 적이 없다.
    Nothing,
    To(u8),
    /// 원래 값을 읽지 못한 채 바꿨다. 지금 값을 그대로 둔다.
    Unknown,
    Failed,
}

/// 장부에 적힌 원래 상한. 안쪽이 `None`이면 바꿀 때 읽지 못했다.
fn owed(ledger: &dyn Ledger) -> Option<Option<u8>> {
    let e = ledger.entries(MODULE_ID).into_iter().find(|e| e.kind == LEDGER_LIMIT)?;
    Some(e.original.as_u64().and_then(|v| u8::try_from(v).ok()))
}

/// 모듈 없이 원래 상한으로 되돌린다 (끄기, 제거, 안전 모드). 원래 값을 모르면 짐작해 쓰지 않고 그대로 둔다.
pub(crate) fn recover_limit(ctx: &RecoveryContext) -> Result<(), String> {
    let owed = owed(&*ctx.ledger);
    if owed.is_some() && !running_tools(&ctx.platform).is_empty() {
        // 다른 도구가 충전을 맡고 있다. 그 값을 덮어쓰지 않는다 (FR-PWR-055).
        ctx.ledger.clear(MODULE_ID, LEDGER_LIMIT);
        return Ok(());
    }
    match owed {
        None => return Ok(()),
        Some(Some(v)) => drop(write_verified(&ctx.platform, v).map_err(|(_, e)| e.to_string())?),
        Some(None) => tracing::warn!("원래 충전 상한을 몰라 지금 값을 그대로 둔다"),
    }
    ctx.ledger.clear(MODULE_ID, LEDGER_LIMIT);
    Ok(())
}

fn wrong(name: &str) -> CommandError {
    CommandError::invalid(name, "error.arg.type")
}

impl Inner {
    fn consented(&self) -> bool {
        self.ctx.env.state.get(MODULE_ID, CONSENT_KEY) == Some(json!(true))
    }

    fn extended(&self, cfg: &ChargeConfig) -> bool {
        cfg.allow_below_80 && self.consented()
    }

    /// 저장된 상태를 읽는다.
    pub(crate) async fn load_charge(self: &Arc<Self>) {
        let mut ch = self.ch.lock().await;
        ch.saved = self
            .ctx
            .env
            .state
            .get(MODULE_ID, CHARGE_KEY)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        ch.stored = ch.saved.clone();
        let db = self.ctx.env.state.clone();
        ch.rates =
            self.ctx.blocking(move |_| db.metrics().and_then(|m| m.charge_rates().ok()).unwrap_or_default()).await;
    }

    /// 충전 정책을 다시 계산하고 필요하면 쓴다. 표본, 설정, 전원 변화, 타이머마다 부른다.
    pub(crate) async fn tick_charge(self: &Arc<Self>, reread: bool) {
        let mut ch = self.ch.lock().await;
        self.evaluate(&mut ch, reread, false).await;
        drop(ch);
        self.after_charge().await;
    }

    /// 수요, 신호, 타일, 시트를 새 상태에 맞춘다. `ch`와 `st`를 잡지 않고 부른다.
    pub(crate) async fn after_charge(self: &Arc<Self>) {
        self.resample().await;
        self.republish().await;
        self.redraw();
    }

    async fn reread(&self, ch: &mut Charge, now: i64) {
        let (cap, state, helper) =
            self.ctx.blocking(|p| (p.charge.capabilities(), p.charge.read(), p.charge.helper())).await;
        ch.cap = Some(cap);
        ch.helper = helper;
        ch.actual = state.ok().and_then(|s| s.limit);
        ch.read_at = Some(now);
    }

    /// `force`면 값이 같아도, 전에 실패했어도 쓴다.
    async fn evaluate(self: &Arc<Self>, ch: &mut Charge, reread: bool, force: bool) {
        let now = self.clock.now();
        let cfg = self.cfg.read().charge.clone();
        let (battery, on_ac, sheet) = {
            let v = self.view.lock();
            (v.battery.clone().filter(|b| b.present), v.on_ac(), v.sheet_battery())
        };
        let managed = cfg.enabled && battery.is_some();
        let owes = owed(&*self.ctx.env.ledger).is_some();
        // 관리하지 않으면 화면에 보일 때만 읽는다.
        if (managed || sheet || owes) && battery.is_some() {
            if reread || force || ch.read_at.is_none_or(|t| now - t >= REREAD_S) {
                self.reread(ch, now).await;
            }
        } else {
            ch.actual = None;
        }
        if let Some(b) = &battery
            && let Some(r) = ch.tracker.push(now, b)
        {
            ch.rates.push(r);
            let extra = ch.rates.len().saturating_sub(30);
            ch.rates.drain(..extra);
            let db = self.ctx.env.state.clone();
            let _ = self.ctx.blocking(move |_| db.metrics().map(|m| m.add_charge_rate(now, r))).await;
        }
        let effective = if !ch.tools.is_empty() {
            // 다른 도구가 도는 동안에는 쓰지도, 그 도구가 바꾼 값을 받아들이지도 않는다 (FR-PWR-055).
            ch.saved.applied = None;
            ch.failure = None;
            ch.external.clear();
            ch.conflict = false;
            ch.overshoot = false;
            None
        } else if managed && !ch.saved.released {
            self.apply(ch, &cfg, battery.as_ref().expect("관리 중이면 배터리가 있다"), on_ac, now, force).await
        } else {
            if !cfg.enabled {
                // 충전 관리를 껐다. X가 바꾼 값을 남기지 않는다. 실패하면 되풀이하지 않고 화면에 보인다.
                if owes
                    && ch.failure.as_ref().is_none_or(|(v, _)| *v != 0)
                    && let Back::Unknown = self.give_back(ch).await
                {
                    let text = LocalizedText::new("power.charge.kept");
                    self.notify("kept", "power.charge.kept_title", text).await;
                }
                if ch.failure.as_ref().is_none_or(|(v, _)| *v != 0) {
                    ch.saved.released = false;
                    ch.clear_transient();
                }
            }
            None
        };
        let next = if managed && self.ctx.env.pro() {
            let eta = policy::eta(battery.as_ref().and_then(|b| b.percent), &ch.rates);
            ch.saved.window.or_else(|| policy::next_window(&cfg.schedule, now, eta, ch.saved.skip))
        } else {
            None
        };
        self.arm(ch, next.filter(|_| effective.is_some()), on_ac, now);
        if ch.saved != ch.stored {
            ch.stored = ch.saved.clone();
            self.ctx.env.state.set(MODULE_ID, CHARGE_KEY, json!(ch.saved));
        }
        let has_extended = matches!(&ch.cap, Some(Capability::Available(c)) if !c.extended.is_empty());
        self.view.lock().charge = ChargeView {
            cap: ch.cap.clone(),
            until: match effective.as_ref().map(|e| &e.source) {
                Some(Source::TopUp) => ch.saved.top_up,
                Some(Source::Schedule) => ch.saved.window.map(|w| w.end),
                Some(Source::Discharge) => ch.saved.discharge.map(|d| d.1),
                _ => None,
            },
            effective: effective.map(|e| (e.limit, e.source)),
            base: ch.base(&cfg),
            actual: ch.actual,
            next,
            released: ch.saved.released,
            overshoot: ch.overshoot,
            above: ch.above,
            conflict: ch.conflict,
            tools: ch.tools.clone(),
            failure: ch.failure.as_ref().map(|f| f.1.clone()),
            rates: ch.rates.clone(),
            helper: ch.helper,
            consent_needed: cfg.allow_below_80 && has_extended && !self.consented(),
        };
    }

    async fn apply(
        self: &Arc<Self>,
        ch: &mut Charge,
        cfg: &ChargeConfig,
        b: &BatteryState,
        on_ac: bool,
        now: i64,
        force: bool,
    ) -> Option<Effective> {
        let allowed = ch.allowed(self.extended(cfg));
        if allowed.is_empty() {
            return None;
        }
        self.detect_external(ch, cfg, now);

        // 임시 상한이 끝났는가 (FR-PWR-043, 044).
        let full = b.percent.is_some_and(|p| p >= 99.5);
        if ch.saved.top_up.is_some_and(|t| t <= now) || !on_ac || full {
            ch.saved.top_up = None;
        }
        // 목표에 닿은 뒤에도 그 잔량에 머문다. 어댑터를 빼거나 시간이 지나거나 사용자가 멈추면 원래 상한이다.
        if ch.saved.discharge.is_some_and(|d| d.1 <= now) || !on_ac {
            ch.saved.discharge = None;
        }
        let pro = self.ctx.env.pro();
        if let Some(w) = ch.saved.window
            && (w.end <= now || !on_ac || !pro)
        {
            if w.end <= now || now >= w.target {
                ch.saved.skip = Some(w.end);
            }
            ch.saved.window = None;
        }
        if pro && on_ac && ch.saved.window.is_none() {
            let eta = policy::eta(b.percent, &ch.rates);
            ch.saved.window = policy::next_window(&cfg.schedule, now, eta, ch.saved.skip).filter(|w| w.start <= now);
        }
        let hot = policy::heat_step(ch.heat.is_some() || ch.heat_yield, b.temperature_c, cfg.heat) && pro;
        if !hot {
            ch.heat = None;
            ch.heat_yield = false;
        } else if ch.heat.is_none() && !ch.heat_yield {
            ch.heat = b.percent;
        } else if let (Some(h), Some(p)) = (ch.heat, b.percent) {
            // 뜨거운 동안 내려간 잔량을 도로 채우지 않는다.
            ch.heat = Some(h.min(p));
        }

        let eff = policy::decide(
            &Inputs {
                base: ch.base(cfg),
                rules: ch.rules.clone(),
                top_up: ch.saved.top_up.is_some(),
                schedule: ch.saved.window.is_some(),
                discharge: ch.saved.discharge.map(|d| d.0),
                heat: ch.heat,
            },
            &allowed,
        );

        // 과충전 감시 (FR-PWR-051). 완충 중과 방금 낮춘 상한은 뺀다.
        let filling = matches!(eff.source, Source::TopUp | Source::Schedule);
        let changed = ch.saved.applied != Some(eff.limit);
        if changed {
            ch.above = b.percent.is_some_and(|p| p > f32::from(eff.limit));
            ch.overshoot = false;
        } else if b.percent.is_some_and(|p| p <= f32::from(eff.limit)) {
            ch.above = false;
        }
        let over = !filling && !ch.above && policy::overshoots(b, eff.limit, cfg.overshoot_margin);
        let again = over && !ch.overshoot;
        ch.overshoot = over;
        if again {
            let text = LocalizedText::new("power.charge.overshoot_body")
                .arg("percent", b.percent.unwrap_or(0.0).round() as i64)
                .arg("limit", eff.limit);
            self.notify("overshoot", "power.charge.overshoot_title", text).await;
        }

        // 상한에 묶인 채 배터리가 비는 일이 없게 한다. OS의 공식 값으로 물러나고 사용자가 다시 정할 때까지 손대지 않는다.
        if policy::starving(b, eff.limit) && !changed {
            if now - *ch.starving.get_or_insert(now) >= STARVING_S {
                ch.clear_transient();
                ch.saved.released = true;
                let text = LocalizedText::new("power.charge.starving_body").arg("limit", eff.limit);
                if let Back::Nothing = self.give_back(ch).await {
                    // 되돌릴 값이 없으면 상한을 끈다.
                    self.write(ch, 100, &allowed, now).await;
                }
                self.notify("starving", "power.charge.starving_title", text).await;
                return None;
            }
        } else {
            ch.starving = None;
        }

        let retry = force || again || ch.failure.as_ref().is_none_or(|(v, _)| *v != eff.limit);
        if !ch.conflict && retry && (changed || again || force) {
            self.write(ch, eff.limit, &allowed, now).await;
        }
        Some(eff)
    }

    /// 다른 경로로 바뀐 값은 기본 상한으로 받아들인다 (FR-PWR-047). 되풀이되면 물러난다 (FR-PWR-055).
    fn detect_external(self: &Arc<Self>, ch: &mut Charge, cfg: &ChargeConfig, now: i64) {
        let (Some(actual), Some(applied)) = (ch.actual, ch.saved.applied) else { return };
        if actual == applied {
            return;
        }
        ch.external.retain(|t| now - t < CONFLICT_S);
        ch.external.push(now);
        ch.yield_all();
        ch.saved.base = Some((actual, cfg.limit));
        ch.saved.applied = Some(actual);
        ch.failure = None;
        ch.conflict = ch.external.len() >= 2;
        let me = self.clone();
        let text =
            LocalizedText::new(if ch.conflict { "power.charge.conflict_body" } else { "power.charge.adopted_body" })
                .arg("limit", actual);
        let title = if ch.conflict { "power.charge.conflict_title" } else { "power.charge.adopted_title" };
        self.ctx.tasks.spawn(async move { me.notify("external", title, text).await });
    }

    async fn write(self: &Arc<Self>, ch: &mut Charge, limit: u8, allowed: &[u8], now: i64) {
        if ch.actual == Some(limit) && ch.saved.applied != Some(limit) {
            // 이미 그 값이다. 쓰지 않는다.
            ch.saved.applied = Some(limit);
            ch.failure = None;
            return;
        }
        ch.writes.retain(|t| now - t < 60);
        if ch.writes.len() >= WRITES_PER_MIN {
            ch.failure = None;
            return;
        }
        // 쓰기 바로 전에 한 번 더 본다. 앱이 막 켜졌으면 알림이 아직 안 왔을 수 있다.
        let found = names(&self.ctx.blocking(running_tools).await);
        if !found.is_empty() {
            ch.tools = found;
            ch.saved.applied = None;
            return;
        }
        let ledger = &self.ctx.env.ledger;
        let before = owed(&**ledger);
        // 다른 도구가 남긴 79% 같은 값은 OS가 받지 않는다. 되돌릴 때는 그보다 높은 가장 가까운 값을 쓴다.
        let original =
            before.unwrap_or(ch.actual.map(|a| allowed.iter().copied().filter(|v| *v >= a).min().unwrap_or(a)));
        let mut failed = |reason: LocalizedText| {
            let fresh = ch.failure.as_ref().is_none_or(|(v, _)| *v != limit);
            ch.failure = Some((limit, reason));
            ch.saved.applied = None;
            fresh
        };
        // 원래 값으로 돌아갈 수 없는 상태를 만들지 않는다.
        if let Some(original) = original.filter(|v| !allowed.contains(v)) {
            failed(LocalizedText::new("power.charge.no_way_back").arg("limit", original));
            return;
        }
        if let Err(e) = ledger.record(MODULE_ID, LEDGER_LIMIT, json!(original)) {
            tracing::warn!(error = %e, "충전 상한의 원래 값을 적지 못해 바꾸지 않는다");
            failed(LocalizedText::new("power.charge.no_ledger"));
            return;
        }
        match self.ctx.blocking(move |p| write_verified(p, limit)).await {
            Ok(actual) => {
                ch.writes.push(now);
                ch.actual = actual;
                ch.saved.applied = Some(limit);
                ch.failure = None;
                if before.is_none() && original.is_none() {
                    // 모듈이 내려간 뒤에는 알릴 수 없으므로 바꾼 때에 미리 알린다.
                    let text = LocalizedText::new("power.charge.original_unknown").arg("limit", limit);
                    self.notify("original", "power.charge.original_unknown_title", text).await;
                }
            }
            Err((actual, e)) => {
                tracing::warn!(error = %e, "충전 상한을 적용하지 못했다");
                let shown = actual.or(ch.actual);
                let text = LocalizedText::new("power.charge.not_applied")
                    .arg("actual", shown.map_or_else(|| "—".to_string(), |v| format!("{v}%")));
                let fresh = failed(text.clone());
                ch.writes.push(now);
                ch.actual = shown;
                if fresh {
                    self.notify("failed", "power.charge.failed_title", text).await;
                }
            }
        }
    }

    /// 장부의 원래 값으로 되돌린다.
    async fn give_back(self: &Arc<Self>, ch: &mut Charge) -> Back {
        let rc = RecoveryContext {
            module: MODULE_ID,
            platform: self.ctx.env.platform.clone(),
            ledger: self.ctx.env.ledger.clone(),
            state: self.ctx.env.state.clone(),
        };
        let Some(original) = owed(&*rc.ledger) else { return Back::Nothing };
        let r = self.ctx.blocking(move |_| recover_limit(&rc)).await;
        ch.saved.applied = None;
        match r {
            Ok(()) => {
                ch.failure = None;
                let Some(v) = original else { return Back::Unknown };
                ch.actual = Some(v);
                Back::To(v)
            }
            Err(e) => {
                tracing::warn!(error = %e, "충전 상한을 되돌리지 못했다");
                ch.failure = Some((0, LocalizedText::new("power.charge.restore_failed")));
                Back::Failed
            }
        }
    }

    /// 다음에 다시 계산할 때를 일회성 타이머 하나로 맞춘다.
    fn arm(self: &Arc<Self>, ch: &mut Charge, next: Option<Window>, on_ac: bool, now: i64) {
        ch.writes.retain(|t| now - t < 60);
        let window = next.filter(|_| on_ac).map(|w| if w.start > now { w.start } else { w.end });
        let limited = (ch.writes.len() >= WRITES_PER_MIN).then(|| now + 60);
        let discharge = ch.saved.discharge.map(|d| d.1);
        let at = [ch.saved.top_up, discharge, window, limited].into_iter().flatten().min();
        if ch.timer.map(|t| t.1) == at {
            return;
        }
        if let Some((t, _)) = ch.timer.take() {
            self.ctx.env.scheduler.cancel(t);
        }
        if let Some(at) = at {
            let f = self.timer_fn(|i| {
                Box::pin(async move {
                    i.ch.lock().await.timer = None;
                    i.tick_charge(true).await;
                })
            });
            let delay = Duration::from_secs((at - now).max(1) as u64);
            ch.timer = Some((self.ctx.env.scheduler.after(delay, Some(self.ctx.account.clone()), f), at));
        }
    }

    /// 잠들기 직전: 곧 시작할 예약 완충을 미리 건다 (§11).
    pub(crate) async fn before_sleep(self: &Arc<Self>) {
        let mut ch = self.ch.lock().await;
        let now = self.clock.now();
        let cfg = self.cfg.read().charge.clone();
        let (percent, on_ac) = {
            let v = self.view.lock();
            (v.battery.as_ref().and_then(|b| b.percent), v.on_ac())
        };
        if !cfg.enabled || !on_ac || !self.ctx.env.pro() || ch.saved.released || ch.saved.window.is_some() {
            return;
        }
        let w = policy::next_window(&cfg.schedule, now, policy::eta(percent, &ch.rates), ch.saved.skip);
        if let Some(w) = w.filter(|w| w.early && w.start - now <= policy::EARLY_S) {
            ch.saved.window = Some(w);
            self.evaluate(&mut ch, false, false).await;
        }
    }

    /// 다른 충전 제한 도구를 찾는다 (FR-PWR-055).
    pub(crate) async fn scan_tools(self: &Arc<Self>) {
        let cfg = self.cfg.read().charge.clone();
        let found = names(&self.ctx.blocking(running_tools).await);
        let (fresh, gone) = {
            let mut ch = self.ch.lock().await;
            let fresh = found.iter().any(|t| !ch.tools.contains(t));
            let gone = found.is_empty() && !ch.tools.is_empty();
            ch.tools = found.clone();
            if gone {
                // 그 도구가 남긴 값을 밖에서 바뀐 것으로 보지 않는다.
                ch.saved.applied = None;
                ch.read_at = None;
            }
            (fresh, gone)
        };
        // 멈춤 자체는 끌 수 없다. 이 설정은 알림만 끈다.
        if !cfg.warn_conflicts || !cfg.enabled {
            return;
        }
        if gone {
            self.hud_text(HudKind::Info, "icon.power.charge-limit", self.tr_text("power.charge.tool_gone"));
        }
        if fresh {
            let text = LocalizedText::new("power.charge.tool_body").arg("tools", found.join(", "));
            self.notify("tool", "power.charge.conflict_title", text).await;
        }
    }

    /// 알림 센터로 알린다. 보낼 수 없으면 HUD로 보인다.
    pub(crate) async fn notify(&self, id: &str, title: &str, body: LocalizedText) {
        let n = Notification {
            id: format!("power.{id}"),
            title: self.render(&LocalizedText::new(title)),
            body: self.render(&body),
            command: "power.battery.show".into(),
            args_json: String::new(),
        };
        let text = format!("{} — {}", n.title, n.body);
        if self.ctx.blocking(move |p| p.notifications.post(&n)).await.is_err() {
            self.hud_text(HudKind::Warning, "icon.power.battery", text);
        }
    }

    /// 다른 도구를 끄고 X가 이어받는다. 사용자가 화면의 단추를 눌렀을 때만 부른다.
    pub(crate) async fn take_over(self: &Arc<Self>) -> CmdResult {
        let found = self.ctx.blocking(running_tools).await;
        self.ctx
            .blocking(move |p| {
                for pid in found.iter().flat_map(|t| &t.1) {
                    let _ = p.processes.terminate(*pid, false);
                }
            })
            .await;
        for _ in 0..20 {
            if self.ctx.blocking(running_tools).await.is_empty() {
                self.scan_tools().await;
                self.set_managed(true).await?;
                return Ok(Done::ok()
                    .feedback(Feedback::success("icon.power.charge-limit", LocalizedText::new("power.charge.taken"))));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        self.scan_tools().await;
        Err(CommandError::failed("power.charge.take_failed"))
    }

    /// 충전 관리를 켜고 끈다. 끄면 원래 상한으로 되돌린다.
    pub(crate) async fn set_managed(self: &Arc<Self>, on: bool) -> Result<(), CommandError> {
        if self.cfg.read().charge.enabled != on {
            self.write_config("power.charge.enabled", on.into()).await?;
            // 설정이 돌아오기를 기다리지 않는다. 이어지는 커맨드가 곧바로 새 값을 본다.
            self.cfg.write().charge.enabled = on;
        }
        self.tick_charge(true).await;
        Ok(())
    }

    /// 설정 파일에 쓴다. 모듈은 설정 저장소를 모르므로 코어 커맨드로 부탁한다.
    pub(crate) async fn write_config(&self, key: &str, value: toml::Value) -> Result<(), CommandError> {
        let inv = Invocation::new("settings.config.set", Origin::Internal)
            .with_arg("key", x_core::ArgValue::Str(key.into()))
            .with_arg("value", x_core::ArgValue::Str(value.to_string()));
        self.ctx.env.invoker.invoke(inv).await.map(|_| ())
    }

    fn tr_text(&self, key: &str) -> String {
        self.render(&LocalizedText::new(key))
    }

    // ───────────── 커맨드 ─────────────

    /// 충전을 바꿀 수 있는 상태인가. 아니면 이유와 해결 방법을 돌려준다.
    async fn ready(self: &Arc<Self>, ch: &mut Charge) -> Result<Vec<u8>, CommandError> {
        if !self.view.lock().battery.as_ref().is_some_and(|b| b.present) {
            return Err(crate::no_battery());
        }
        ch.tools = names(&self.ctx.blocking(running_tools).await);
        if !ch.tools.is_empty() {
            let reason = LocalizedText::new("power.charge.tool_running").arg("tools", ch.tools.join(", "));
            return Err(CommandError::Unavailable {
                reason: reason.clone(),
                capability: Capability::Blocked {
                    reason,
                    remedy: Remedy::Manual(LocalizedText::new("power.charge.tools_hint")),
                },
            });
        }
        if ch.cap.as_ref().is_none_or(|c| !c.is_available()) {
            self.reread(ch, self.clock.now()).await;
        }
        let cfg = self.cfg.read().charge.clone();
        match ch.cap.clone() {
            Some(Capability::Available(_)) => {}
            Some(Capability::Blocked { reason, remedy }) => {
                return Err(CommandError::Unavailable {
                    reason: reason.clone(),
                    capability: Capability::Blocked { reason, remedy },
                });
            }
            Some(Capability::Unsupported { reason }) => {
                return Err(CommandError::Unavailable {
                    reason: reason.clone(),
                    capability: Capability::Unsupported { reason },
                });
            }
            None => return Err(CommandError::failed("power.charge.unavailable")),
        }
        if !cfg.enabled {
            return Err(CommandError::Unavailable {
                reason: LocalizedText::new("power.charge.disabled"),
                capability: Capability::Blocked {
                    reason: LocalizedText::new("power.charge.disabled"),
                    remedy: Remedy::Manual(LocalizedText::new("power.charge.enable_howto")),
                },
            });
        }
        Ok(ch.allowed(self.extended(&cfg)))
    }

    /// 쓰기가 실패했으면 커맨드도 실패다. 정한 값은 남아 화면에 "적용되지 않음"으로 보인다.
    fn outcome(ch: &Charge) -> Result<(), CommandError> {
        match &ch.failure {
            Some((_, reason)) => Err(CommandError::Failed { reason: reason.clone() }),
            None => Ok(()),
        }
    }

    pub(crate) async fn set_limit_cmd(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let want = inv.i64_arg("limit").and_then(|v| u8::try_from(v).ok()).filter(|v| *v <= 100);
        let want = want.ok_or_else(|| wrong("limit"))?;
        let mut ch = self.ch.lock().await;
        let allowed = self.ready(&mut ch).await?;
        let limit = policy::snap(want, &allowed);
        let cfg_limit = self.cfg.read().charge.limit;
        ch.saved.released = false;
        let me = self.clone();
        let undo = if let Origin::Rule(id) = &inv.origin {
            // 규칙 소유 상한 (FR-PWR-045). 되돌리면 그 규칙의 것만 사라진다.
            ch.rules.retain(|r| r.0 != *id);
            ch.rules.push((id.clone(), limit, inv.context.rule_priority));
            let id = id.clone();
            Undo::new(LocalizedText::new("power.undo.limit"), move || async move {
                me.ch.lock().await.rules.retain(|r| r.0 != id);
                me.tick_charge(false).await;
                Ok(())
            })
        } else {
            let was = ch.saved.base;
            ch.yield_all();
            ch.conflict = false;
            ch.external.clear();
            ch.saved.base = Some((limit, cfg_limit));
            Undo::new(LocalizedText::new("power.undo.limit"), move || async move {
                me.ch.lock().await.saved.base = was;
                me.tick_charge(false).await;
                Ok(())
            })
        };
        let retry = ch.failure.is_some();
        self.evaluate(&mut ch, true, retry).await;
        let r = Self::outcome(&ch);
        let result = json!({ "requested": want, "limit": limit, "actual": ch.actual });
        let above = ch.above;
        drop(ch);
        self.after_charge().await;
        r?;
        let text = if limit != want {
            let list = allowed.iter().filter(|v| **v % 5 == 0).map(u8::to_string).collect::<Vec<_>>().join(" / ");
            LocalizedText::new("power.charge.snapped").arg("limit", limit).arg("list", list)
        } else if above {
            LocalizedText::new("power.charge.set_above").arg("limit", limit)
        } else {
            LocalizedText::new("power.charge.set").arg("limit", limit)
        };
        Ok(Done::ok().result(result).feedback(Feedback::success("icon.power.charge-limit", text)).undo(undo))
    }

    pub(crate) async fn top_up_cmd(self: &Arc<Self>) -> CmdResult {
        let mut ch = self.ch.lock().await;
        let allowed = self.ready(&mut ch).await?;
        if !allowed.contains(&100) {
            return Err(CommandError::failed("power.charge.no_full"));
        }
        if !self.view.lock().on_ac() {
            return Err(CommandError::failed("power.charge.not_plugged"));
        }
        let was = ch.saved.released;
        ch.saved.released = false;
        ch.conflict = false;
        ch.external.clear();
        ch.saved.discharge = None;
        ch.saved.top_up = Some(self.clock.now() + self.cfg.read().charge.top_up_timeout_s);
        let retry = ch.failure.is_some();
        self.evaluate(&mut ch, true, retry).await;
        let r = Self::outcome(&ch);
        let full = ch.saved.top_up.is_none();
        let base = ch.base(&self.cfg.read().charge);
        if r.is_err() {
            ch.saved.top_up = None;
            ch.saved.released = was;
        }
        drop(ch);
        self.after_charge().await;
        r?;
        if full {
            return Ok(Done::ok()
                .feedback(Feedback::info("icon.power.charge-full", LocalizedText::new("power.charge.already_full"))));
        }
        let me = self.clone();
        Ok(Done::ok()
            .result(json!({ "limit": 100, "returns_to": base }))
            .feedback(Feedback::success(
                "icon.power.charge-full",
                LocalizedText::new("power.charge.top_up_on").arg("limit", base),
            ))
            .undo(Undo::new(LocalizedText::new("power.undo.top_up"), move || async move {
                me.end_full_run().await;
                Ok(())
            })))
    }

    async fn end_full_run(self: &Arc<Self>) {
        let mut ch = self.ch.lock().await;
        ch.saved.top_up = None;
        ch.saved.discharge = None;
        if let Some(w) = ch.saved.window.take() {
            ch.saved.skip = Some(w.end);
        }
        self.evaluate(&mut ch, false, false).await;
        drop(ch);
        self.after_charge().await;
    }

    /// 완충을 취소하고, 멈춰 있던 재적용도 다시 시작한다.
    pub(crate) async fn resume_cmd(self: &Arc<Self>) -> CmdResult {
        {
            let mut ch = self.ch.lock().await;
            self.ready(&mut ch).await?;
            ch.saved.released = false;
            ch.conflict = false;
            ch.external.clear();
            ch.failure = None;
        }
        self.end_full_run().await;
        let ch = self.ch.lock().await;
        Self::outcome(&ch)?;
        let limit = self.view.lock().charge.limit().unwrap_or(100);
        Ok(Done::ok().result(json!({ "limit": limit })).feedback(Feedback::success(
            "icon.power.charge-limit",
            LocalizedText::new("power.charge.set").arg("limit", limit),
        )))
    }

    /// X가 처음 쓰기 전의 값으로 되돌리고, 다시 정할 때까지 쓰지 않는다.
    pub(crate) async fn restore_cmd(self: &Arc<Self>) -> CmdResult {
        let mut ch = self.ch.lock().await;
        let done = self.give_back(&mut ch).await;
        if let Back::Failed = done {
            let r = Self::outcome(&ch);
            drop(ch);
            self.after_charge().await;
            r?;
            return Err(CommandError::failed("power.charge.restore_failed"));
        }
        ch.clear_transient();
        ch.saved.released = true;
        self.evaluate(&mut ch, false, false).await;
        drop(ch);
        self.after_charge().await;
        let (limit, text) = match done {
            Back::To(v) => (Some(v), LocalizedText::new("power.charge.restored").arg("limit", v)),
            Back::Unknown => (None, LocalizedText::new("power.charge.kept")),
            _ => (None, LocalizedText::new("power.charge.untouched")),
        };
        Ok(Done::ok().result(json!({ "limit": limit })).feedback(Feedback::info("icon.power.charge-reset", text)))
    }

    /// 꽂은 채 지정 잔량까지 배터리를 쓴다 (FR-PWR-061). 상한을 목표로 낮추면 OS가 배터리로 돌리고, 닿으면 멈춘다.
    /// 어댑터를 끊지 않으므로 목표 밑으로 비지 않는다.
    pub(crate) async fn discharge_cmd(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let to = inv.i64_arg("to").and_then(|v| u8::try_from(v).ok()).filter(|v| *v <= 100);
        let to = to.ok_or_else(|| wrong("to"))?;
        let mut ch = self.ch.lock().await;
        let allowed = self.ready(&mut ch).await?;
        let to = policy::snap(to, &allowed);
        let (percent, on_ac) = {
            let v = self.view.lock();
            (v.battery.as_ref().and_then(|b| b.percent), v.on_ac())
        };
        if !on_ac {
            return Err(CommandError::failed("power.charge.not_plugged"));
        }
        if percent.is_none_or(|p| p <= f32::from(to)) {
            return Err(CommandError::Failed {
                reason: LocalizedText::new("power.charge.discharge_below").arg("limit", to),
            });
        }
        let was = ch.saved.released;
        ch.yield_all();
        ch.saved.released = false;
        ch.conflict = false;
        ch.external.clear();
        ch.saved.discharge = Some((to, self.clock.now() + self.cfg.read().charge.top_up_timeout_s));
        let retry = ch.failure.is_some();
        self.evaluate(&mut ch, true, retry).await;
        let r = Self::outcome(&ch);
        let base = ch.base(&self.cfg.read().charge);
        if r.is_err() {
            ch.saved.discharge = None;
            ch.saved.released = was;
        }
        drop(ch);
        self.after_charge().await;
        r?;
        let me = self.clone();
        Ok(Done::ok()
            .result(json!({ "to": to, "returns_to": base }))
            .feedback(Feedback::success(
                "icon.power.discharge",
                LocalizedText::new("power.charge.discharge_on").arg("limit", to),
            ))
            .undo(Undo::new(LocalizedText::new("power.undo.discharge"), move || async move {
                me.end_full_run().await;
                Ok(())
            })))
    }

    /// 80% 미만 상한을 켜고 끈다. 켤 때 헬퍼가 없으면 등록하고 승인 화면을 연다 (§7.3).
    pub(crate) async fn set_below_80(self: &Arc<Self>, on: bool) -> CmdResult {
        if self.cfg.read().charge.allow_below_80 != on {
            self.write_config("power.charge.allow_below_80", on.into()).await?;
            self.cfg.write().charge.allow_below_80 = on;
        }
        if !on {
            self.tick_charge(true).await;
            return Ok(Done::ok());
        }
        self.ctx.env.state.set(MODULE_ID, CONSENT_KEY, json!(true));
        let r = match self.ctx.blocking(|p| p.charge.helper()).await {
            HelperState::None | HelperState::Ready => Ok(HelperState::Ready),
            _ => self.ctx.blocking(|p| p.charge.install_helper()).await,
        };
        self.tick_charge(true).await;
        match r.map_err(CommandError::from)? {
            HelperState::Ready => Ok(Done::ok()),
            _ => {
                Ok(Done::ok().feedback(Feedback::info("icon.lock", LocalizedText::new("power.charge.helper_approve"))))
            }
        }
    }

    /// 80% 미만 상한 동의 (§7.3).
    pub(crate) async fn consent(self: &Arc<Self>) {
        self.ctx.env.state.set(MODULE_ID, CONSENT_KEY, json!(true));
        self.tick_charge(true).await;
    }

    pub(crate) async fn stop_charge(&self) {
        let mut ch = self.ch.lock().await;
        if let Some((t, _)) = ch.timer.take() {
            self.ctx.env.scheduler.cancel(t);
        }
    }
}
