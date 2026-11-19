//! 전원 모듈 (specs/06). M1 범위: 잠자기 방지 세션 전체(P0)와 배터리 정보.
//! 충전 정책 커맨드는 선언만 하고 헬퍼(SP-03)가 준비될 때까지 `Unavailable`을 돌려준다.
//!
//! 세션 관리자 (§8.1):
//! - 요청 = 사용자 세션 1개 + 규칙 소유 요청(규칙당 1개). 유효 상태는 합집합이다 (FR-PWR-013).
//! - 합집합을 PAL 전원 어서션 **하나**로 반영한다. 요청이 없으면 어서션도 타이머도 없다.
//! - 만료는 스케줄러의 일회성 타이머 하나로 본다. 시각은 벽시계 기준이라 잠든 시간도 경과로 친다.
//!
//! 복구: 전원 어서션은 프로세스가 끝나면 OS가 놓으므로 복구 장부에 적지 않는다.
//! `stop()`이 어서션을 놓고, `recover()`는 모듈을 끄거나 지울 때 저장된 세션만 지운다.
//! 덮개 닫힘 모드(헬퍼가 시스템 설정을 바꾸는 경로)가 생기면 그때 장부 기록이 필요하다.
#![forbid(unsafe_code)]
// `CommandError`(x-core)의 `Unavailable`이 `Capability`를 그대로 담아 커서 생기는 경고다.
// 코어 타입을 바꾸기 전까지 이 크레이트에서는 허용한다.
#![allow(clippy::result_large_err)]

pub mod config;
pub mod session;

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::RwLock;
use serde_json::json;
use x_core::scheduler::TimerId;
use x_core::{
    ArgKind, ArgSpec, ArgValue, Availability, CmdResult, CommandError, CommandSpec, Done, Feedback,
    Grade, Invocation, LoadPolicy, ModuleContext, ModuleError, ModuleFactory, ModuleInstance,
    ModuleManifest, Origin, RecoveryContext, RecoveryReason, Risk, Tier, Undo,
};
use x_i18n::LocalizedText;
use x_pal::{AssertionId, AwakeKind, BatteryState, Capability, Companion, Remedy, SystemEvent};
use x_viewmodel::{HudKind, HudVm, Level, StatusItemVm, TileState, TileVm, WidgetStyle};

use crate::config::PowerConfig;
use crate::session::{
    Owner, Request, app_matches, describe, duration_text, next_local_time, reason_detail,
};

pub const MODULE_ID: &str = "power";
/// 상태 저장소 키: 진행 중인 사용자 세션 (FR-PWR-018).
pub const SESSION_KEY: &str = "session";
/// 앱 세션 확인 주기.
pub const APP_CHECK: Duration = Duration::from_secs(10);
/// 배터리 하한 확인 주기 (배터리 전원일 때만).
pub const BATTERY_CHECK: Duration = Duration::from_secs(60);

/// 전원 모듈 팩토리.
#[derive(Debug, Default, Clone, Copy)]
pub struct PowerModule;

fn commands() -> Vec<CommandSpec> {
    let charge_avail = Availability {
        macos: Grade::B,
        windows: Grade::C,
        linux: Grade::C,
    };
    let charge_x = Availability {
        macos: Grade::X,
        windows: Grade::X,
        linux: Grade::C,
    };
    let charge = |id: &str, icon: &str| {
        CommandSpec::new(id, icon)
            .risk(Risk::Privileged)
            .availability(charge_avail)
            .keywords(&["충전", "배터리", "charge", "battery"])
    };
    vec![
        CommandSpec::new("power.awake.toggle", "icon.power.awake")
            .concurrency(x_core::Concurrency::Ignore)
            .signals(&["power.awake.active", "power.awake.display"])
            .keywords(&[
                "잠자기 방지",
                "깨어 있기",
                "카페인",
                "awake",
                "caffeine",
                "keep awake",
                "sleep",
                "amphetamine",
            ]),
        CommandSpec::new("power.awake.start", "icon.power.awake")
            .undoable()
            .arg(ArgSpec::new("duration", ArgKind::Duration))
            .arg(ArgSpec::new("until", ArgKind::Time))
            .arg(ArgSpec::new(
                "while-app",
                ArgKind::List {
                    item: Box::new(ArgKind::String),
                },
            ))
            .arg(ArgSpec::new("while-charging", ArgKind::Bool))
            .arg(ArgSpec {
                // window 모듈의 `arg.display`(디스플레이 선택)와 뜻이 달라 키를 나눈다.
                label: LocalizedText::new("arg.awake-display"),
                ..ArgSpec::new("display", ArgKind::Bool)
            })
            .arg(ArgSpec::new("closed-lid", ArgKind::Bool))
            .arg(ArgSpec::new("min-battery", ArgKind::Percent))
            .signals(&[
                "power.awake.active",
                "power.awake.display",
                "power.awake.closed-lid",
            ])
            .keywords(&[
                "잠자기 방지 시작",
                "깨어 있기",
                "awake",
                "keep awake",
                "caffeine",
                "until",
            ]),
        CommandSpec::new("power.awake.stop", "icon.power.awake-off")
            .signals(&["power.awake.active", "power.awake.display"])
            .keywords(&[
                "잠자기 방지 끄기",
                "끝내기",
                "awake off",
                "stop",
                "allow sleep",
            ]),
        CommandSpec::new("power.awake.extend", "icon.power.awake")
            .undoable()
            .arg(ArgSpec::new("duration", ArgKind::Duration).required())
            .keywords(&["연장", "단축", "더", "extend", "shorten", "awake"]),
        charge("power.charge.set-limit", "icon.power.charge-limit")
            .undoable()
            .arg(ArgSpec::new("limit", ArgKind::Percent).required())
            .keywords(&["충전 상한", "limit", "80%"]),
        charge("power.charge.top-up", "icon.power.charge-full")
            .undoable()
            .keywords(&["지금 완충", "top up", "100%"]),
        charge("power.charge.resume-limit", "icon.power.charge-limit")
            .keywords(&["상한 복귀", "resume limit"]),
        charge("power.charge.restore-default", "icon.power.charge-reset")
            .keywords(&["기본 상태", "restore default"]),
        charge("power.charge.discharge", "icon.power.discharge")
            .availability(charge_x)
            .tier(Tier::Pro)
            .undoable()
            .arg(ArgSpec::new("to", ArgKind::Percent).required())
            .keywords(&["방전", "discharge"]),
        charge("power.charge.calibrate", "icon.power.calibrate")
            .availability(charge_x)
            .tier(Tier::Pro)
            .undoable()
            .keywords(&["보정", "calibrate"]),
        CommandSpec::new("power.battery.show", "icon.power.battery").keywords(&[
            "배터리",
            "잔량",
            "건강",
            "사이클",
            "battery",
            "health",
            "cycle",
        ]),
    ]
}

#[async_trait]
impl ModuleFactory for PowerModule {
    fn manifest(&self) -> ModuleManifest {
        let mut m = ModuleManifest::new(MODULE_ID, "icon.module.power");
        m.commands = commands();
        m.signals = vec![
            "power.awake.active",
            "power.awake.display",
            "power.awake.closed-lid",
        ];
        // 저장된 세션을 시작 시 복구해야 하므로 즉시 로드한다 (FR-PWR-018).
        // 요청이 없으면 타이머·어서션이 없어 유휴 비용은 0이다.
        m.load = LoadPolicy::Eager;
        m
    }

    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        let cfg = PowerConfig::from_toml(&ctx.config);
        let on_ac = ctx
            .blocking(|p| p.system_state.on_ac_power().ok().flatten())
            .await;
        let inner = Arc::new(Inner {
            cfg: RwLock::new(cfg),
            clock: Clock::new(),
            st: tokio::sync::Mutex::new(Awake {
                on_ac,
                next_id: 1,
                ..Default::default()
            }),
            ctx,
        });
        let weak = Arc::downgrade(&inner);
        let tasks = inner.ctx.tasks.clone();
        inner
            .ctx
            .env
            .platform
            .system_state
            .watch(Box::new(move |ev| {
                if let Some(i) = weak.upgrade() {
                    tasks.spawn(async move { i.on_system(ev).await });
                }
            }));
        inner.restore().await;
        Ok(Arc::new(PowerInstance(inner)))
    }

    async fn recover(
        &self,
        ctx: RecoveryContext,
        reason: RecoveryReason,
    ) -> Result<(), ModuleError> {
        // 어서션은 OS가 프로세스 종료 시 놓는다. 끄거나 지우는 경우에만 저장된 세션을 버린다.
        if matches!(
            reason,
            RecoveryReason::Disabled | RecoveryReason::Uninstall | RecoveryReason::SafeMode
        ) {
            ctx.state.remove(MODULE_ID, SESSION_KEY);
        }
        Ok(())
    }
}

/// 벽시계와 단조 시계를 합친 시계. 벽시계(잠든 시간 포함)를 쓰되 뒤로 가지 않도록 단조 시계로 바닥을 받친다.
struct Clock {
    wall0: i64,
    mono0: tokio::time::Instant,
}

impl Clock {
    fn new() -> Self {
        Self {
            wall0: x_core::unix_now(),
            mono0: tokio::time::Instant::now(),
        }
    }
    fn now(&self) -> i64 {
        x_core::unix_now().max(self.wall0 + self.mono0.elapsed().as_secs() as i64)
    }
}

/// 왜 끝났는가 (FR-PWR-017). 사용자가 직접 끈 경우는 `None`.
#[derive(Clone, Debug, PartialEq)]
enum EndReason {
    Expired,
    AppsQuit,
    Unplugged,
    OnBattery,
    BatteryLow(u8),
    LidClosed,
}

impl EndReason {
    fn text(&self) -> LocalizedText {
        match self {
            EndReason::Expired => LocalizedText::new("power.ended.expired"),
            EndReason::AppsQuit => LocalizedText::new("power.ended.apps_quit"),
            EndReason::Unplugged => LocalizedText::new("power.ended.unplugged"),
            EndReason::OnBattery => LocalizedText::new("power.ended.on_battery"),
            EndReason::BatteryLow(p) => {
                LocalizedText::new("power.ended.battery_low").arg("percent", p)
            }
            EndReason::LidClosed => LocalizedText::new("power.ended.lid_closed"),
        }
    }
}

#[derive(Default)]
struct Awake {
    requests: BTreeMap<u64, Request>,
    next_id: u64,
    /// 지금 잡고 있는 어서션 (id, 종류, 사유).
    assertion: Option<(AssertionId, AwakeKind, String)>,
    /// 만료 타이머와 그 마감.
    expiry: Option<(TimerId, i64)>,
    /// 조건 확인 주기 타이머와 주기.
    watch: Option<(TimerId, Duration)>,
    on_ac: Option<bool>,
    /// 배터리 하한 미만이라 규칙 소유 요청을 보류 중 (FR-PWR-006).
    battery_low: bool,
}

struct Inner {
    ctx: ModuleContext,
    cfg: RwLock<PowerConfig>,
    clock: Clock,
    st: tokio::sync::Mutex<Awake>,
}

struct PowerInstance(Arc<Inner>);

fn charge_pending() -> CommandError {
    let reason = LocalizedText::new("power.charge.pending");
    CommandError::Unavailable {
        capability: Capability::Blocked {
            reason: reason.clone(),
            remedy: Remedy::InstallCompanion(Companion::PrivilegedHelper),
        },
        reason,
    }
}

impl Inner {
    fn render(&self, t: &LocalizedText) -> String {
        self.ctx.env.localizer.render(t)
    }

    fn weak(self: &Arc<Self>) -> Weak<Self> {
        Arc::downgrade(self)
    }

    /// 스케줄러 콜백에서 비동기 작업을 띄우는 손잡이.
    fn timer_fn(
        self: &Arc<Self>,
        f: fn(Arc<Inner>) -> futures_lite::BoxFut,
    ) -> x_core::scheduler::TimerFn {
        let weak = self.weak();
        let tasks = self.ctx.tasks.clone();
        Arc::new(move || {
            if let Some(i) = weak.upgrade() {
                tasks.spawn(f(i));
            }
        })
    }

    // ───────────── 합집합 반영 ─────────────

    /// 요청 목록을 OS 어서션·타이머·신호·화면에 반영한다. 모든 변경 뒤에 부른다.
    /// 타이머 콜백이 다시 이 함수를 부르므로(순환) 반환 타입을 박스로 못박는다.
    fn reconcile<'a>(self: &'a Arc<Self>, st: &'a mut Awake) -> futures_lite::BoxFutRef<'a> {
        Box::pin(self.reconcile_inner(st))
    }

    async fn reconcile_inner(self: &Arc<Self>, st: &mut Awake) {
        let now = self.clock.now();
        let effective: Vec<&Request> = st
            .requests
            .values()
            .filter(|r| r.is_user() || !st.battery_low)
            .collect();
        let desired = if effective.is_empty() {
            None
        } else {
            let kind = AwakeKind {
                system: true,
                display: effective.iter().any(|r| r.display),
            };
            let primary = effective
                .iter()
                .find(|r| r.is_user())
                .copied()
                .unwrap_or(effective[0]);
            let reason = self.render(
                &LocalizedText::new("power.reason")
                    .arg("detail", self.render(&reason_detail(primary))),
            );
            Some((kind, reason))
        };
        let current = st.assertion.as_ref().map(|(_, k, r)| (*k, r.clone()));
        if desired != current {
            // 새 어서션을 먼저 잡고 옛것을 놓는다(틈이 생기지 않게).
            let mut new = None;
            if let Some((kind, reason)) = desired.clone() {
                let r2 = reason.clone();
                match self.ctx.blocking(move |p| p.power.acquire(kind, &r2)).await {
                    Ok(id) => new = Some((id, kind, reason)),
                    Err(e) => tracing::warn!(error = %e, "전원 어서션을 잡지 못했다"),
                }
            }
            // 새 어서션을 잡지 못했으면 옛것이라도 유지한다(다음 반영 때 다시 시도).
            let acquire_failed = desired.is_some() && new.is_none();
            if !acquire_failed {
                if let Some((old, _, _)) = st.assertion.take()
                    && let Err(e) = self.ctx.blocking(move |p| p.power.release(old)).await
                {
                    tracing::warn!(error = %e, "전원 어서션을 놓지 못했다");
                }
                st.assertion = new;
            }
        }

        // 만료 타이머: 가장 이른 마감 하나.
        let earliest = st.requests.values().filter_map(|r| r.deadline).min();
        if st.expiry.map(|(_, d)| d) != earliest {
            if let Some((t, _)) = st.expiry.take() {
                self.ctx.env.scheduler.cancel(t);
            }
            if let Some(d) = earliest {
                let delay = Duration::from_secs((d - now).max(0) as u64);
                let f = self.timer_fn(|i| Box::pin(async move { i.on_expiry().await }));
                let id = self
                    .ctx
                    .env
                    .scheduler
                    .after(delay, Some(self.ctx.account.clone()), f);
                st.expiry = Some((id, d));
            }
        }

        // 조건 확인 타이머: 앱 세션이 있으면 10초, 배터리 전원에서 하한이 있으면 60초. 없으면 끈다.
        let apps = st.requests.values().any(|r| !r.while_apps.is_empty());
        let battery = st.on_ac != Some(true) && st.requests.values().any(|r| r.min_battery > 0);
        let want = if apps {
            Some(APP_CHECK)
        } else if battery {
            Some(BATTERY_CHECK)
        } else {
            None
        };
        if st.watch.map(|(_, p)| p) != want {
            if let Some((t, _)) = st.watch.take() {
                self.ctx.env.scheduler.cancel(t);
            }
            if let Some(p) = want {
                let f = self.timer_fn(|i| Box::pin(async move { i.check_conditions().await }));
                let id = self
                    .ctx
                    .env
                    .scheduler
                    .every(p, Some(self.ctx.account.clone()), f);
                st.watch = Some((id, p));
            }
        }

        // 저장: 사용자 세션만 (규칙 소유 요청은 엔진이 다시 만든다).
        match st.requests.values().find(|r| r.is_user()) {
            Some(r) => self.ctx.env.state.set(MODULE_ID, SESSION_KEY, json!(r)),
            None => self.ctx.env.state.remove(MODULE_ID, SESSION_KEY),
        }
        self.publish(st, now).await;
    }

    /// 신호, 패널 타일, 상태 항목 (FR-PWR-016, §9).
    async fn publish(&self, st: &Awake, now: i64) {
        let bus = &self.ctx.env.bus;
        let active = st.assertion.is_some();
        bus.set("power.awake.active", json!(active));
        bus.set(
            "power.awake.display",
            json!(st.assertion.as_ref().is_some_and(|(_, k, _)| k.display)),
        );
        bus.set("power.awake.closed-lid", json!(false));

        let user = st.requests.values().find(|r| r.is_user());
        let subtitle = match (user, st.requests.values().next()) {
            (Some(u), _) => describe(u, now),
            (None, Some(r)) if active => describe(r, now),
            (None, Some(_)) => LocalizedText::new("power.awake.held"),
            (None, None) => LocalizedText::new("power.awake.off_state"),
        };
        let mut tiles = vec![TileVm {
            id: "power.awake".into(),
            title: self.render(&LocalizedText::new("power.tile.awake")),
            subtitle: self.render(&subtitle),
            icon: if active {
                "icon.power.awake".into()
            } else {
                "icon.power.awake-off".into()
            },
            state: if active {
                TileState::On
            } else {
                TileState::Off
            },
            command: "power.awake.toggle".into(),
            cols: 2,
            rows: 1,
        }];
        let battery = self.ctx.blocking(|p| p.battery.read().ok()).await;
        if let Some(b) = battery.filter(|b| b.present) {
            tiles.push(TileVm {
                id: "power.battery".into(),
                title: self.render(&LocalizedText::new("power.tile.battery")),
                subtitle: self.render(&battery_summary(&b)),
                icon: "icon.power.battery".into(),
                state: TileState::On,
                command: "power.battery.show".into(),
                cols: 1,
                rows: 1,
            });
        }
        bus.set(
            "ui.tiles.power",
            serde_json::to_value(&tiles).unwrap_or_default(),
        );

        let mut items = Vec::new();
        if active {
            let text = match user.and_then(|u| u.remaining(now)) {
                Some(left) if self.cfg.read().awake.show_remaining => {
                    self.render(&duration_text(left))
                }
                _ => String::new(),
            };
            items.push(StatusItemVm {
                id: "power.awake".into(),
                style: if text.is_empty() {
                    WidgetStyle::Icon
                } else {
                    WidgetStyle::Text
                },
                icon: "icon.power.awake".into(),
                text,
                text2: String::new(),
                fraction: None,
                series: Vec::new(),
                level: Level::Normal,
                tooltip: self.render(
                    &LocalizedText::new("power.status.tooltip")
                        .arg("detail", self.render(&subtitle)),
                ),
                command: "power.awake.toggle".into(),
            });
        }
        bus.set(
            "ui.status.power",
            serde_json::to_value(&items).unwrap_or_default(),
        );
    }

    fn hud(&self, reason: &EndReason) {
        self.ctx.env.shell.hud(HudVm {
            kind: HudKind::Info,
            icon: "icon.power.awake-off".into(),
            text: self.render(&reason.text()),
            action: None,
            duration_ms: 4000,
            progress: None,
        });
    }

    /// 요청을 끝낸다. 사유가 있으면 알린다 (FR-PWR-017).
    async fn end(self: &Arc<Self>, st: &mut Awake, ids: &[u64], reason: Option<EndReason>) {
        let mut any = false;
        for id in ids {
            any |= st.requests.remove(id).is_some();
        }
        if !any {
            return;
        }
        self.reconcile(st).await;
        if let Some(r) = reason {
            self.hud(&r);
        }
    }

    // ───────────── 이벤트 ─────────────

    async fn on_expiry(self: Arc<Self>) {
        let mut st = self.st.lock().await;
        // 이 타이머가 노린 마감은 단조 시간으로 이미 지났다. 벽시계로 지난 것도 함께 끝낸다.
        let target = st.expiry.take().map(|(_, d)| d).unwrap_or(i64::MIN);
        let now = self.clock.now().max(target);
        let due: Vec<u64> = st
            .requests
            .values()
            .filter(|r| r.deadline.is_some_and(|d| d <= now))
            .map(|r| r.id)
            .collect();
        if due.is_empty() {
            self.reconcile(&mut st).await;
        } else {
            self.end(&mut st, &due, Some(EndReason::Expired)).await;
        }
    }

    /// 깨어난 뒤 등 벽시계 기준으로 마감을 다시 판정한다.
    async fn recheck_deadlines(self: &Arc<Self>, st: &mut Awake) {
        let now = self.clock.now();
        let due: Vec<u64> = st
            .requests
            .values()
            .filter(|r| r.deadline.is_some_and(|d| d <= now))
            .map(|r| r.id)
            .collect();
        if !due.is_empty() {
            self.end(st, &due, Some(EndReason::Expired)).await;
        } else if let Some((t, _)) = st.expiry.take() {
            // 잠든 동안 단조 타이머가 멈췄을 수 있으니 남은 시간으로 다시 건다.
            self.ctx.env.scheduler.cancel(t);
            self.reconcile(st).await;
        }
    }

    async fn check_conditions(self: Arc<Self>) {
        let mut st = self.st.lock().await;
        self.check_apps(&mut st).await;
        self.check_battery(&mut st).await;
    }

    async fn check_apps(self: &Arc<Self>, st: &mut Awake) {
        if !st.requests.values().any(|r| !r.while_apps.is_empty()) {
            return;
        }
        let Ok(apps) = self.ctx.blocking(|p| p.apps.list()).await else {
            return;
        };
        let gone: Vec<u64> = st
            .requests
            .values()
            .filter(|r| !r.while_apps.is_empty())
            .filter(|r| {
                !r.while_apps
                    .iter()
                    .any(|w| apps.iter().any(|a| a.running && app_matches(w, a)))
            })
            .map(|r| r.id)
            .collect();
        self.end(st, &gone, Some(EndReason::AppsQuit)).await;
    }

    async fn check_battery(self: &Arc<Self>, st: &mut Awake) {
        let Some(b) = self.ctx.blocking(|p| p.battery.read().ok()).await else {
            return;
        };
        let on_battery = st.on_ac == Some(false) || (st.on_ac.is_none() && b.on_ac == Some(false));
        let pct = match b.percent {
            Some(p) if b.present && on_battery => p,
            _ => {
                if st.battery_low {
                    st.battery_low = false;
                    self.reconcile(st).await;
                }
                return;
            }
        };
        let below = |r: &Request| r.min_battery > 0 && pct < r.min_battery as f32;
        let users: Vec<u64> = st
            .requests
            .values()
            .filter(|r| r.is_user() && below(r))
            .map(|r| r.id)
            .collect();
        let low = st.requests.values().any(|r| !r.is_user() && below(r));
        let changed = low != st.battery_low;
        st.battery_low = low;
        if !users.is_empty() {
            self.end(st, &users, Some(EndReason::BatteryLow(pct.round() as u8)))
                .await;
        } else if changed {
            self.reconcile(st).await;
        }
    }

    async fn on_system(self: Arc<Self>, ev: SystemEvent) {
        let mut st = self.st.lock().await;
        let cfg = self.cfg.read().awake.clone();
        match ev {
            SystemEvent::PowerSourceChanged { on_ac } => {
                st.on_ac = Some(on_ac);
                if !on_ac {
                    let unplugged: Vec<u64> = st
                        .requests
                        .values()
                        .filter(|r| r.while_charging)
                        .map(|r| r.id)
                        .collect();
                    self.end(&mut st, &unplugged, Some(EndReason::Unplugged))
                        .await;
                    if cfg.end_on_battery {
                        let all: Vec<u64> = st.requests.keys().copied().collect();
                        self.end(&mut st, &all, Some(EndReason::OnBattery)).await;
                    }
                }
                self.check_battery(&mut st).await;
                self.reconcile(&mut st).await;
            }
            SystemEvent::LidChanged { closed: true } if cfg.end_on_lid_close => {
                // 덮개 닫힘 모드는 M1에 없으므로 모든 요청이 대상이다 (FR-PWR-008).
                let all: Vec<u64> = st.requests.keys().copied().collect();
                self.end(&mut st, &all, Some(EndReason::LidClosed)).await;
            }
            SystemEvent::DidWake => {
                self.recheck_deadlines(&mut st).await;
                self.check_apps(&mut st).await;
                self.check_battery(&mut st).await;
            }
            _ => {}
        }
    }

    // ───────────── 커맨드 ─────────────

    fn owner_of(origin: &Origin) -> Owner {
        match origin {
            Origin::Rule(id) => Owner::Rule(id.clone()),
            _ => Owner::User,
        }
    }

    async fn running_apps(&self) -> Result<Vec<x_pal::AppEntry>, CommandError> {
        Ok(self.ctx.blocking(|p| p.apps.list()).await?)
    }

    /// 인자로 요청을 만든다. 시작할 수 없으면 이유를 돌려준다 (FR-PWR-004, 005).
    async fn build_request(
        &self,
        inv: &Invocation,
        st: &Awake,
        notes: &mut Vec<LocalizedText>,
    ) -> Result<Request, CommandError> {
        let cfg = self.cfg.read().awake.clone();
        let now = self.clock.now();
        let mut deadline: Option<i64> = None;
        let mut until = None;
        if let Some(d) = inv.i64_arg("duration") {
            if d < 0 {
                return Err(CommandError::invalid(
                    "duration",
                    "power.awake.negative_duration",
                ));
            }
            if d > 0 {
                deadline = Some(now + d);
            }
        }
        if let Some(t) = inv.str_arg("until") {
            let ts = next_local_time(now, t)
                .ok_or_else(|| CommandError::invalid("until", "error.arg.type"))?;
            if deadline.is_none_or(|d| ts < d) {
                deadline = Some(ts);
                until = Some(t.to_string());
            }
        }
        let while_apps: Vec<String> = match inv.args.get("while-app") {
            Some(ArgValue::List(v)) => v
                .iter()
                .filter_map(|a| a.as_str().map(str::to_string))
                .collect(),
            Some(ArgValue::Str(s)) => s
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            _ => Vec::new(),
        };
        if !while_apps.is_empty() {
            let apps = self.running_apps().await?;
            if !while_apps
                .iter()
                .any(|w| apps.iter().any(|a| a.running && app_matches(w, a)))
            {
                return Err(CommandError::Failed {
                    reason: LocalizedText::new("power.awake.app_not_running")
                        .arg("apps", while_apps.join(", ")),
                });
            }
        }
        let while_charging = inv.bool_arg("while-charging").unwrap_or(false);
        if while_charging && st.on_ac == Some(false) {
            return Err(CommandError::failed("power.awake.not_charging"));
        }
        if inv.bool_arg("closed-lid") == Some(true) {
            // 덮개 닫힘 모드는 헬퍼가 필요하다. 그 옵션 없이 시작하고 결과에 적는다 (§5).
            notes.push(LocalizedText::new(if cfg.closed_lid_allowed {
                "power.awake.closed_lid_unavailable"
            } else {
                "power.awake.closed_lid_not_allowed"
            }));
        }
        let min_battery = inv
            .i64_arg("min-battery")
            .map(|v| v.clamp(0, 100) as u8)
            .unwrap_or(cfg.end_below_battery);
        Ok(Request {
            id: 0,
            owner: Self::owner_of(&inv.origin),
            started: now,
            deadline,
            until,
            while_apps,
            while_charging,
            display: inv.bool_arg("display").unwrap_or(!cfg.allow_display_sleep),
            min_battery,
        })
    }

    /// 요청을 넣는다. 같은 소유자의 이전 요청을 대체한다 (FR-PWR-013).
    async fn insert(self: &Arc<Self>, st: &mut Awake, mut req: Request) -> u64 {
        let id = st.next_id;
        st.next_id += 1;
        req.id = id;
        st.requests.retain(|_, r| r.owner != req.owner);
        st.requests.insert(id, req);
        self.reconcile(st).await;
        // 시작 직후 배터리 하한을 한 번 판정한다.
        self.check_battery(st).await;
        id
    }

    fn started_feedback(&self, req: &Request, now: i64, notes: &[LocalizedText]) -> Feedback {
        let mut text =
            LocalizedText::new("power.awake.on").arg("detail", self.render(&describe(req, now)));
        if let Some(n) = notes.first() {
            text = LocalizedText::new("power.awake.on_note")
                .arg("detail", self.render(&describe(req, now)))
                .arg("note", self.render(n));
        }
        Feedback::success("icon.power.awake", text)
    }

    async fn start_cmd(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let mut st = self.st.lock().await;
        let mut notes = Vec::new();
        let req = self.build_request(inv, &st, &mut notes).await?;
        let now = self.clock.now();
        let fb = self.started_feedback(&req, now, &notes);
        let result = json!({
            "deadline": req.deadline,
            "display": req.display,
            "closed_lid": false,
            "notes": notes.iter().map(|n| n.key.clone()).collect::<Vec<_>>(),
        });
        let id = self.insert(&mut st, req).await;
        let me = self.clone();
        Ok(Done::ok().result(result).feedback(fb).undo(Undo::new(
            LocalizedText::new("power.undo.start"),
            move || async move {
                // 이 호출이 만든 요청만 끝낸다 (소유자 단위 되돌리기).
                let mut st = me.st.lock().await;
                me.end(&mut st, &[id], None).await;
                Ok(())
            },
        )))
    }

    async fn toggle_cmd(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let mut st = self.st.lock().await;
        if !st.requests.is_empty() {
            let all: Vec<u64> = st.requests.keys().copied().collect();
            self.end(&mut st, &all, None).await;
            return Ok(Done::ok()
                .result(json!({ "active": false }))
                .feedback(Feedback::info(
                    "icon.power.awake-off",
                    LocalizedText::new("power.awake.off"),
                )));
        }
        let d = self.cfg.read().awake.default_duration_s;
        let mut start = Invocation::new("power.awake.start", inv.origin.clone());
        if d > 0 {
            start = start.with_arg("duration", ArgValue::Int(d));
        }
        let mut notes = Vec::new();
        let req = self.build_request(&start, &st, &mut notes).await?;
        let fb = self.started_feedback(&req, self.clock.now(), &notes);
        self.insert(&mut st, req).await;
        Ok(Done::ok().result(json!({ "active": true })).feedback(fb))
    }

    async fn stop_cmd(self: &Arc<Self>) -> CmdResult {
        let mut st = self.st.lock().await;
        let all: Vec<u64> = st.requests.keys().copied().collect();
        self.end(&mut st, &all, None).await;
        Ok(Done::ok().feedback(Feedback::info(
            "icon.power.awake-off",
            LocalizedText::new("power.awake.off"),
        )))
    }

    async fn extend_cmd(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let delta = inv
            .i64_arg("duration")
            .ok_or_else(|| CommandError::invalid("duration", "error.arg.missing"))?;
        let mut st = self.st.lock().await;
        let now = self.clock.now();
        let Some(user) = st.requests.values().find(|r| r.is_user()).cloned() else {
            return Err(CommandError::failed("power.awake.no_session"));
        };
        let base = match user.deadline {
            Some(d) => d,
            None if delta > 0 => now,
            None => {
                return Err(CommandError::invalid(
                    "duration",
                    "power.awake.extend_indefinite",
                ));
            }
        };
        let new_deadline = base + delta;
        let id = user.id;
        let prev = (user.deadline, user.until.clone());
        let me = self.clone();
        let undo = Undo::new(
            LocalizedText::new("power.undo.extend"),
            move || async move {
                let mut st = me.st.lock().await;
                if let Some(r) = st.requests.get_mut(&id) {
                    r.deadline = prev.0;
                    r.until = prev.1;
                    me.reconcile(&mut st).await;
                }
                Ok(())
            },
        );
        if new_deadline <= now {
            self.end(&mut st, &[id], None).await;
            return Ok(Done::ok()
                .result(json!({ "active": false }))
                .feedback(Feedback::info(
                    "icon.power.awake-off",
                    LocalizedText::new("power.awake.off"),
                )));
        }
        let r = st.requests.get_mut(&id).expect("방금 찾은 요청");
        r.deadline = Some(new_deadline);
        r.until = None;
        let fb = Feedback::success(
            "icon.power.awake",
            LocalizedText::new("power.awake.extended")
                .arg("detail", self.render(&describe(r, now))),
        );
        self.reconcile(&mut st).await;
        Ok(Done::ok()
            .result(json!({ "deadline": new_deadline }))
            .feedback(fb)
            .undo(undo))
    }

    async fn battery_cmd(self: &Arc<Self>) -> CmdResult {
        let b = self.ctx.blocking(|p| p.battery.read()).await?;
        if !b.present {
            return Err(CommandError::Unavailable {
                reason: LocalizedText::new("power.battery.none"),
                capability: Capability::unsupported("power.battery.none"),
            });
        }
        let mut v = serde_json::to_value(&b).unwrap_or_default();
        v["status"] = json!(battery_status(&b));
        Ok(Done::ok()
            .result(v)
            .feedback(Feedback::info("icon.power.battery", battery_summary(&b))))
    }

    /// 저장된 사용자 세션을 남은 조건 그대로 복구한다 (FR-PWR-018).
    async fn restore(self: &Arc<Self>) {
        let Some(saved) = self.ctx.env.state.get(MODULE_ID, SESSION_KEY) else {
            return;
        };
        let mut st = self.st.lock().await;
        let req: Request = match serde_json::from_value(saved) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "저장된 잠자기 방지 세션을 읽지 못했다");
                self.ctx.env.state.remove(MODULE_ID, SESSION_KEY);
                return;
            }
        };
        let now = self.clock.now();
        let expired = req.deadline.is_some_and(|d| d <= now);
        let unplugged = req.while_charging && st.on_ac == Some(false);
        let apps_gone = !req.while_apps.is_empty()
            && match self.running_apps().await {
                Ok(apps) => !req
                    .while_apps
                    .iter()
                    .any(|w| apps.iter().any(|a| a.running && app_matches(w, a))),
                Err(_) => false,
            };
        if expired || unplugged || apps_gone || req.owner != Owner::User {
            self.ctx.env.state.remove(MODULE_ID, SESSION_KEY);
            return;
        }
        self.insert(&mut st, req).await;
    }

    async fn shutdown(&self) {
        let mut st = self.st.lock().await;
        if let Some((t, _)) = st.expiry.take() {
            self.ctx.env.scheduler.cancel(t);
        }
        if let Some((t, _)) = st.watch.take() {
            self.ctx.env.scheduler.cancel(t);
        }
        if let Some((id, _, _)) = st.assertion.take() {
            let _ = self.ctx.blocking(move |p| p.power.release(id)).await;
        }
        // 세션 기록은 남긴다: 재시작하면 복구한다 (FR-PWR-018).
        st.requests.clear();
    }
}

fn battery_status(b: &BatteryState) -> &'static str {
    match (b.charging, b.on_ac, b.percent) {
        (Some(true), _, _) => "charging",
        (_, Some(true), Some(p)) if p >= 99.5 => "full",
        (_, Some(true), _) => "ac",
        (_, Some(false), _) => "discharging",
        _ => "unknown",
    }
}

fn battery_summary(b: &BatteryState) -> LocalizedText {
    let pct = b
        .percent
        .map(|p| format!("{}", p.round() as i64))
        .unwrap_or_else(|| "—".into());
    LocalizedText::new(format!("power.battery.summary.{}", battery_status(b))).arg("percent", pct)
}

/// 아주 작은 박스 퓨처 별칭 (외부 크레이트 없이).
mod futures_lite {
    pub type BoxFut = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>>;
    pub type BoxFutRef<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;
}

#[async_trait]
impl ModuleInstance for PowerInstance {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        let i = &self.0;
        match inv.command.as_str() {
            "power.awake.toggle" => i.toggle_cmd(&inv).await,
            "power.awake.start" => i.start_cmd(&inv).await,
            "power.awake.stop" => i.stop_cmd().await,
            "power.awake.extend" => i.extend_cmd(&inv).await,
            "power.battery.show" => i.battery_cmd().await,
            c if c.starts_with("power.charge.") => Err(charge_pending()),
            c => Err(CommandError::UnknownCommand(c.to_string())),
        }
    }

    async fn on_config_changed(&self, config: &toml::Value) -> Result<(), ModuleError> {
        *self.0.cfg.write() = PowerConfig::from_toml(config);
        let mut st = self.0.st.lock().await;
        self.0.reconcile(&mut st).await;
        Ok(())
    }

    async fn stop(&self) {
        self.0.shutdown().await;
    }

    fn status(&self) -> serde_json::Value {
        match self.0.st.try_lock() {
            Ok(st) => json!({
                "requests": st.requests.len(),
                "user_session": st.requests.values().any(|r| r.is_user()),
                "assertion": st.assertion.is_some(),
                "timers": st.expiry.is_some() as u8 + st.watch.is_some() as u8,
            }),
            Err(_) => json!({ "busy": true }),
        }
    }
}
