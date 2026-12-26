//! 전원 모듈 (specs/06): 잠자기 방지 세션, 배터리 정보, 충전 정책.
//!
//! 세션 관리자 (§8.1):
//! - 요청 = 사용자 세션 1개 + 규칙 소유 요청(규칙당 1개). 유효 상태는 합집합이다 (FR-PWR-013).
//! - 합집합을 PAL 전원 어서션 **하나**로 반영한다. 요청이 없으면 어서션도 타이머도 없다.
//! - 만료는 스케줄러의 일회성 타이머 하나로 본다. 시각은 벽시계 기준이라 잠든 시간도 경과로 친다.
//!
//! 배터리는 공유 샘플러의 표본만 본다(`FR-PWR-033`). 충전 정책은 `policy.rs`(계산)와 `charge.rs`(반영)에 있다.
//!
//! 복구: 전원 어서션은 프로세스가 끝나면 OS가 놓으므로 장부에 적지 않는다. 충전 상한과 덮개 닫힘 모드는
//! 시스템 설정이라 바꾸기 전에 원래 값을 장부에 적고, 모듈을 끄거나 지울 때 `recover()`가 되돌린다.
#![forbid(unsafe_code)]
// `CommandError`(x-core)의 `Unavailable`이 `Capability`를 그대로 담아 커서 생기는 경고다.
// 코어 타입을 바꾸기 전까지 이 크레이트에서는 허용한다.
#![allow(clippy::result_large_err)]

mod charge;
pub mod config;
mod energy;
pub mod policy;
pub mod session;
mod view;

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use serde_json::json;
use x_core::metrics::HealthPoint;
use x_core::module::{SIGNAL_ABSENT, SIGNAL_PRO};
use x_core::sampler::{Demand, Group, SharedSampler, SubscriptionId};
use x_core::scheduler::TimerId;
use x_core::{
    ArgKind, ArgSpec, ArgValue, Availability, CmdResult, CommandError, CommandSpec, Done, Feedback, Grade, Invocation,
    LoadPolicy, ModuleContext, ModuleError, ModuleFactory, ModuleInstance, ModuleManifest, Origin, RecoveryContext,
    RecoveryReason, Risk, TileSpec, Undo,
};
use x_i18n::LocalizedText;
use x_pal::{AssertionId, AwakeKind, BatteryState, Capability, Notification, SystemEvent};
use x_viewmodel::{ActionVm, HudKind, HudVm, Level, StatusItemVm, TileState, TileUpdate, WidgetStyle};

pub use crate::charge::{CHARGE_KEY, CONSENT_KEY, LEDGER_LIMIT};
use crate::charge::{Charge, ChargeView};
use crate::config::PowerConfig;
use crate::session::{
    Owner, Request, app_matches, conditions, describe, duration_text, next_local_time, reason_detail,
};
use crate::view::{Draft, Open};

pub const MODULE_ID: &str = "power";
/// 팔레트의 기간 인자 후보 (FR-PWR-015).
pub const ARGS_SIGNAL: &str = "ui.args.power.duration";
/// 내보내는 신호 (§9).
pub const SIGNALS: [&str; 8] = [
    "power.awake.active",
    "power.awake.display",
    "power.awake.closed-lid",
    "power.charge.limit",
    "power.charge.status",
    "power.charge.top-up",
    "power.charge.overshoot",
    "power.battery.temperature",
];
const SIGNAL_PANEL: &str = "ui.panel.visible";
/// 규칙이 구독한 신호 ID 목록 (컨텍스트 엔진이 올린다).
const SIGNAL_WANTED: &str = "context.signals.wanted";
/// 상태 저장소 키: 진행 중인 사용자 세션 (FR-PWR-018).
pub const SESSION_KEY: &str = "session";
/// 앱 세션 확인 주기.
pub const APP_CHECK: Duration = Duration::from_secs(10);
/// 배터리 표본 요청 주기 (FR-PWR-034): 평상시, 충전 감시 중, 배터리 화면이 보이는 동안.
pub const BATTERY_IDLE: Duration = Duration::from_secs(60);
pub const BATTERY_CHARGING: Duration = Duration::from_secs(30);
pub const BATTERY_SCREEN: Duration = Duration::from_secs(5);
/// 복구 장부 종류: 덮개 닫힘 모드.
pub const LEDGER_LID: &str = "lid_awake";
const DAY: Duration = Duration::from_secs(86_400);

/// 전원 모듈 팩토리.
#[derive(Debug, Default, Clone, Copy)]
pub struct PowerModule;

fn energy_modes() -> ArgKind {
    ArgKind::Enum { values: x_pal::EnergyMode::ALL.iter().map(|m| m.id().to_string()).collect() }
}

fn commands() -> Vec<CommandSpec> {
    let charge_avail = Availability { macos: Grade::B, windows: Grade::C, linux: Grade::C };
    let charge_x = Availability { macos: Grade::X, windows: Grade::X, linux: Grade::C };
    let charge = |id: &str, icon: &str| {
        CommandSpec::new(id, icon).risk(Risk::Privileged).availability(charge_avail).keywords(&[
            "충전",
            "배터리",
            "charge",
            "battery",
        ])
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
            .arg(ArgSpec::new("while-app", ArgKind::List { item: Box::new(ArgKind::String) }))
            .arg(ArgSpec::new("while-charging", ArgKind::Bool))
            .arg(ArgSpec::new("until-limit", ArgKind::Bool))
            .arg(ArgSpec {
                // window 모듈의 `arg.display`(디스플레이 선택)와 뜻이 달라 키를 나눈다.
                label: LocalizedText::new("arg.awake-display"),
                ..ArgSpec::new("display", ArgKind::Bool)
            })
            .arg(ArgSpec::new("closed-lid", ArgKind::Bool))
            .arg(ArgSpec::new("min-battery", ArgKind::Percent))
            .signals(&["power.awake.active", "power.awake.display", "power.awake.closed-lid"])
            .keywords(&["잠자기 방지 시작", "깨어 있기", "awake", "keep awake", "caffeine", "until"]),
        CommandSpec::new("power.awake.stop", "icon.power.awake-off")
            .signals(&["power.awake.active", "power.awake.display"])
            .keywords(&["잠자기 방지 끄기", "끝내기", "awake off", "stop", "allow sleep"]),
        CommandSpec::new("power.awake.extend", "icon.power.awake")
            .undoable()
            .arg(ArgSpec::new("duration", ArgKind::Duration).required())
            .keywords(&["연장", "단축", "더", "extend", "shorten", "awake"]),
        charge("power.charge.set-limit", "icon.power.charge-limit")
            .undoable()
            .arg(ArgSpec::new("limit", ArgKind::Percent).required())
            .keywords(&["충전 상한", "limit", "80%"]),
        charge("power.charge.top-up", "icon.power.charge-full").undoable().keywords(&["지금 완충", "top up", "100%"]),
        charge("power.charge.resume-limit", "icon.power.charge-limit").keywords(&["상한 복귀", "resume limit"]),
        charge("power.charge.restore-default", "icon.power.charge-reset").keywords(&["기본 상태", "restore default"]),
        charge("power.charge.discharge", "icon.power.discharge")
            .undoable()
            .arg(ArgSpec { label: "arg.discharge_to".into(), ..ArgSpec::new("to", ArgKind::Percent).required() })
            .keywords(&["방전", "discharge"]),
        charge("power.charge.calibrate", "icon.power.calibrate")
            .availability(charge_x)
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
        CommandSpec::new("power.energy.set", "icon.power.energy")
            .availability(Availability { macos: Grade::C, windows: Grade::X, linux: Grade::X })
            .undoable()
            .arg(ArgSpec { label: "arg.energy_mode".into(), ..ArgSpec::new("mode", energy_modes()).required() })
            .keywords(&["에너지 모드", "저전력", "고성능", "energy mode", "low power", "high power"]),
        CommandSpec::new(view::INTENT, "icon.module.power")
            .arg(ArgSpec::new("sheet", ArgKind::String))
            .arg(ArgSpec::new("id", ArgKind::String).required())
            .arg(ArgSpec::new("value", ArgKind::String))
            .hidden(),
    ]
}

/// 배터리가 없는 기기에서 숨길 커맨드 (FR-PWR-036).
pub fn battery_commands() -> Vec<String> {
    let ids = commands().into_iter().map(|c| c.id.0);
    ids.filter(|c| c.starts_with("power.charge.") || c.starts_with("power.battery.") || c.starts_with("power.energy."))
        .collect()
}

#[async_trait]
impl ModuleFactory for PowerModule {
    fn manifest(&self) -> ModuleManifest {
        let mut m = ModuleManifest::new(MODULE_ID, "icon.module.power");
        m.commands = commands();
        m.signals = SIGNALS.to_vec();
        // 저장된 세션을 시작 시 복구해야 하므로 즉시 로드한다 (FR-PWR-018).
        // 요청이 없으면 타이머·어서션이 없어 유휴 비용은 0이다.
        m.load = LoadPolicy::Eager;
        m.tiles = vec![
            TileSpec::new("power.awake", "power.tile.awake", "icon.power.awake-off", "power.awake.toggle").size(2, 1),
            TileSpec::new(view::BATTERY_SHEET, "power.tile.battery", "icon.power.battery", "power.battery.show")
                .with_detail(),
        ];
        m
    }

    async fn start(&self, ctx: ModuleContext) -> Result<Arc<dyn ModuleInstance>, ModuleError> {
        let cfg = PowerConfig::from_toml(&ctx.config);
        let on_ac = ctx.blocking(|p| p.system_state.on_ac_power().ok().flatten()).await;
        let sampler = ctx.env.sampler();
        let first = sampler.read_once([Group::Battery].into()).await;
        let battery = first.battery.as_ref().and_then(|b| b.as_ref().ok()).cloned();
        let present = battery.as_ref().is_some_and(|b| b.present);
        let bus = ctx.env.bus.clone();
        bus.set(&format!("{SIGNAL_ABSENT}{MODULE_ID}"), json!(if present { Vec::new() } else { battery_commands() }));
        let view = View {
            battery,
            ac: on_ac,
            panel: bus.get("ui.panel.visible") == Some(json!(true)),
            wanted: bus.get(SIGNAL_WANTED).is_some_and(|v| wants_battery(&v)),
            ..Default::default()
        };
        let inner = Arc::new(Inner {
            cfg: RwLock::new(cfg),
            clock: Clock::new(),
            st: tokio::sync::Mutex::new(Awake { on_ac, next_id: 1, ..Default::default() }),
            ch: tokio::sync::Mutex::default(),
            view: Mutex::new(view),
            sampler,
            sub: Mutex::new(None),
            health_timer: Mutex::new(None),
            ctx,
        });
        let weak = Arc::downgrade(&inner);
        let id = inner.sampler.subscribe(
            inner.ctx.tasks.clone(),
            inner.ctx.account.clone(),
            Arc::new(move |b| {
                if let Some(i) = weak.upgrade()
                    && let Some(Ok(b)) = &b.battery
                {
                    i.view.lock().battery = Some(b.clone());
                    let tasks = i.ctx.tasks.clone();
                    tasks.spawn(async move { i.on_battery().await });
                }
            }),
        );
        *inner.sub.lock() = Some(id);
        // OS 알림은 받은 순서대로 하나씩 처리한다.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        inner.ctx.env.platform.system_state.watch(Box::new(move |ev| {
            let _ = tx.send(ev);
        }));
        let weak = Arc::downgrade(&inner);
        inner.ctx.tasks.spawn(async move {
            while let Some(ev) = rx.recv().await {
                let Some(i) = weak.upgrade() else { break };
                i.on_system(ev).await;
            }
        });
        let mut sub = bus.subscribe();
        let weak = Arc::downgrade(&inner);
        inner.ctx.tasks.spawn(async move {
            loop {
                match sub.recv().await {
                    Ok(x_core::bus::CoreEvent::Signal { id, value }) => {
                        if ![SIGNAL_PANEL, SIGNAL_WANTED, SIGNAL_PRO].contains(&id.as_str()) {
                            continue;
                        }
                        let Some(i) = weak.upgrade() else { break };
                        i.on_signal(&id, &value).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    _ => {}
                }
            }
        });
        // 충전 도구가 켜지거나 꺼지면 곧바로 물러나거나 이어받는다 (FR-PWR-055).
        let (weak, tasks) = (Arc::downgrade(&inner), inner.ctx.tasks.clone());
        inner.ctx.env.platform.processes.watch_apps(Box::new(move |()| {
            let Some(i) = weak.upgrade().filter(|i| i.cfg.read().charge.enabled || i.view.lock().sheet_battery())
            else {
                return;
            };
            tasks.spawn(async move {
                i.scan_tools().await;
                i.tick_charge(true).await;
            });
        }));
        inner.restore().await;
        inner.publish_actions();
        inner.load_charge().await;
        let owes = !inner.ctx.env.ledger.entries(MODULE_ID).is_empty();
        let shown = inner.cfg.read().menubar_item;
        if inner.cfg.read().charge.enabled || owes || shown {
            // OS 도구를 부르므로 시작을 붙잡지 않는다.
            let i = inner.clone();
            inner.ctx.tasks.spawn(async move {
                i.scan_tools().await;
                i.tick_charge(true).await;
            });
        }
        inner.note_health().await;
        inner.arm_health();
        Ok(Arc::new(PowerInstance(inner)))
    }

    async fn recover(&self, ctx: RecoveryContext, reason: RecoveryReason) -> Result<(), ModuleError> {
        // 어서션은 OS가 프로세스 종료 시 놓는다. 끄거나 지우는 경우에만 저장된 세션을 버린다.
        if matches!(reason, RecoveryReason::Disabled | RecoveryReason::Uninstall | RecoveryReason::SafeMode) {
            ctx.state.remove(MODULE_ID, SESSION_KEY);
        }
        if ctx.ledger.entries(MODULE_ID).iter().any(|e| e.kind == LEDGER_LID) {
            ctx.platform.charge.set_lid_awake(false).map_err(|e| ModuleError::Other(e.to_string()))?;
            ctx.ledger.clear(MODULE_ID, LEDGER_LID);
        }
        // 비정상 종료 뒤에는 곧 다시 떠서 정책을 이어 간다. 상한을 풀었다 다시 거는 쓰기를 만들지 않는다.
        if reason != RecoveryReason::CrashRestart {
            let r = tokio::task::spawn_blocking(move || charge::recover_limit(&ctx)).await;
            r.map_err(|e| ModuleError::Other(e.to_string()))?.map_err(ModuleError::Other)?;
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
        Self { wall0: x_core::unix_now(), mono0: tokio::time::Instant::now() }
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
    LimitReached,
}

impl EndReason {
    fn text(&self) -> LocalizedText {
        match self {
            EndReason::Expired => LocalizedText::new("power.ended.expired"),
            EndReason::AppsQuit => LocalizedText::new("power.ended.apps_quit"),
            EndReason::Unplugged => LocalizedText::new("power.ended.unplugged"),
            EndReason::OnBattery => LocalizedText::new("power.ended.on_battery"),
            EndReason::BatteryLow(p) => LocalizedText::new("power.ended.battery_low").arg("percent", p),
            EndReason::LidClosed => LocalizedText::new("power.ended.lid_closed"),
            EndReason::LimitReached => LocalizedText::new("power.ended.limit_reached"),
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
    /// 앱 세션 확인 타이머.
    watch: Option<TimerId>,
    /// 포인터 미세 이동 타이머와 주기 (FR-PWR-019).
    nudge: Option<(TimerId, u64)>,
    /// 덮개 닫힘 모드를 적용해 두었는가.
    lid: bool,
    /// 남은 시간 글자를 갱신하는 타이머. 보이는 동안만 돈다 (§10).
    refresh: Option<TimerId>,
    on_ac: Option<bool>,
    /// 배터리로 도는 중이면 잔량. 하한은 요청마다 따로 본다 (FR-PWR-006).
    level: Option<f32>,
    /// 포인터를 움직이지 못한다고 알렸다. 세션마다 한 번만 알린다.
    nudge_warned: bool,
}

impl Awake {
    fn below(&self, r: &Request) -> bool {
        r.min_battery > 0 && self.level.is_some_and(|p| p < f32::from(r.min_battery))
    }

    /// 하한 미만이라 보류 중인 규칙 소유 요청인가.
    fn held(&self, r: &Request) -> bool {
        !r.is_user() && self.below(r)
    }

    fn held_ids(&self) -> Vec<u64> {
        self.requests.values().filter(|r| self.held(r)).map(|r| r.id).collect()
    }
}

/// 화면과 수요 계산이 보는 최신 값. 짧게만 잡는다.
#[derive(Default)]
struct View {
    battery: Option<BatteryState>,
    ac: Option<bool>,
    panel: bool,
    displays_asleep: bool,
    /// 규칙이 배터리 신호를 구독했다.
    wanted: bool,
    /// 배터리 하한을 지켜봐야 하는 세션이 있다.
    session: bool,
    charge: ChargeView,
    open: Option<Open>,
    draft: Draft,
    energy: energy::Energy,
    /// 배터리 화면을 메뉴바의 배터리 아이콘에서 열었다.
    from_item: bool,
    health: Vec<HealthPoint>,
    health_day: Option<i64>,
}

impl View {
    fn on_ac(&self) -> bool {
        self.ac.or(self.battery.as_ref().and_then(|b| b.on_ac)) == Some(true)
    }
    fn sheet_battery(&self) -> bool {
        self.open == Some(Open::Battery)
    }
    fn status(&self) -> &'static str {
        self.battery.as_ref().map_or("unknown", |b| policy::status(b, self.charge.limit()))
    }
}

/// 잠금 순서: `ch`를 잡은 채 `st`를 잡을 수 있지만 거꾸로는 안 된다.
struct Inner {
    ctx: ModuleContext,
    cfg: RwLock<PowerConfig>,
    clock: Clock,
    st: tokio::sync::Mutex<Awake>,
    ch: tokio::sync::Mutex<Charge>,
    view: Mutex<View>,
    sampler: SharedSampler,
    sub: Mutex<Option<SubscriptionId>>,
    health_timer: Mutex<Option<TimerId>>,
}

struct PowerInstance(Arc<Inner>);

fn no_battery() -> CommandError {
    CommandError::Unavailable {
        reason: LocalizedText::new("power.battery.none"),
        capability: Capability::unsupported("power.battery.none"),
    }
}

fn wants_battery(v: &serde_json::Value) -> bool {
    v.as_array().is_some_and(|a| {
        a.iter().filter_map(|s| s.as_str()).any(|s| s.starts_with("power.charge.") || s.starts_with("power.battery."))
    })
}

impl Inner {
    fn render(&self, t: &LocalizedText) -> String {
        self.ctx.env.localizer.render(t)
    }

    fn weak(self: &Arc<Self>) -> Weak<Self> {
        Arc::downgrade(self)
    }

    /// 스케줄러 콜백에서 비동기 작업을 띄우는 손잡이.
    fn timer_fn(self: &Arc<Self>, f: fn(Arc<Inner>) -> futures_lite::BoxFut) -> x_core::scheduler::TimerFn {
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
        let effective: Vec<&Request> = st.requests.values().filter(|r| !st.held(r)).collect();
        let desired = if effective.is_empty() {
            None
        } else {
            let display = effective.iter().any(|r| r.display);
            // 화면 보호기는 디스플레이를 켜 두는 동안에만 뜻이 있다 (FR-PWR-010).
            let screensaver = display && self.cfg.read().awake.prevent_screensaver;
            let kind = AwakeKind { system: true, display, screensaver };
            let primary = effective.iter().find(|r| r.is_user()).copied().unwrap_or(effective[0]);
            let reason =
                self.render(&LocalizedText::new("power.reason").arg("detail", self.render(&reason_detail(primary))));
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

        let cfg = self.cfg.read().awake.clone();
        let want_lid = cfg.closed_lid_allowed
            && (st.on_ac != Some(false) || cfg.closed_lid_on_battery)
            && st.requests.values().any(|r| r.closed_lid && !st.held(r));
        if want_lid != st.lid {
            self.set_lid(st, want_lid).await;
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
                let id = self.ctx.env.scheduler.after(delay, Some(self.ctx.account.clone()), f);
                st.expiry = Some((id, d));
            }
        }

        // 앱 세션이 있을 때만 앱 목록을 확인한다. 배터리 하한은 공유 샘플러의 표본으로 본다 (FR-PWR-033).
        let apps = st.requests.values().any(|r| !r.while_apps.is_empty());
        if apps != st.watch.is_some() {
            if let Some(t) = st.watch.take() {
                self.ctx.env.scheduler.cancel(t);
            }
            if apps {
                let f = self.timer_fn(|i| {
                    Box::pin(async move {
                        let mut st = i.st.lock().await;
                        i.check_apps(&mut st).await;
                    })
                });
                st.watch = Some(self.ctx.env.scheduler.every(APP_CHECK, Some(self.ctx.account.clone()), f));
            }
        }
        let nudge = (cfg.keep_active && st.assertion.is_some()).then_some(cfg.keep_active_s);
        if st.nudge.map(|(_, p)| p) != nudge {
            if let Some((t, _)) = st.nudge.take() {
                self.ctx.env.scheduler.cancel(t);
            }
            st.nudge_warned = false;
            if let Some(p) = nudge {
                let f = self.timer_fn(|i| Box::pin(async move { i.keep_active().await }));
                let period = Duration::from_secs(p);
                st.nudge = Some((self.ctx.env.scheduler.every(period, Some(self.ctx.account.clone()), f), p));
            }
        }
        let session = st.on_ac != Some(true) && st.requests.values().any(|r| r.min_battery > 0);
        self.view.lock().session = session;
        self.resample().await;

        let shown = {
            let v = self.view.lock();
            !v.displays_asleep && (v.panel || cfg.show_remaining || v.open == Some(Open::Awake))
        };
        let ticking = st.expiry.is_some() && shown;
        if ticking != st.refresh.is_some() {
            if let Some(t) = st.refresh.take() {
                self.ctx.env.scheduler.cancel(t);
            }
            if ticking {
                let f = self.timer_fn(|i| {
                    Box::pin(async move {
                        i.republish().await;
                        i.redraw();
                    })
                });
                let period = Duration::from_secs(60);
                st.refresh = Some(self.ctx.env.scheduler.every(period, Some(self.ctx.account.clone()), f));
            }
        }

        // 저장: 사용자 세션만 (규칙 소유 요청은 엔진이 다시 만든다).
        match st.requests.values().find(|r| r.is_user()) {
            Some(r) => self.ctx.env.state.set(MODULE_ID, SESSION_KEY, json!(r)),
            None => self.ctx.env.state.remove(MODULE_ID, SESSION_KEY),
        }
        self.publish(st, now);
        self.redraw();
    }

    async fn set_lid(&self, st: &mut Awake, on: bool) {
        if on && let Err(e) = self.ctx.env.ledger.record(MODULE_ID, LEDGER_LID, json!(false)) {
            tracing::warn!(error = %e, "덮개 설정의 원래 값을 적지 못해 바꾸지 않는다");
            return;
        }
        match self.ctx.blocking(move |p| p.charge.set_lid_awake(on)).await {
            Ok(()) => st.lid = on,
            Err(e) => tracing::warn!(error = %e, "덮개 닫힘 모드를 바꾸지 못했다"),
        }
        if !st.lid {
            self.ctx.env.ledger.clear(MODULE_ID, LEDGER_LID);
        }
    }

    /// 사용자가 쉬고 있을 때만 포인터를 1픽셀 움직였다 되돌린다 (FR-PWR-019).
    async fn keep_active(self: Arc<Self>) {
        // 합성한 이동도 유휴 시간을 되돌리므로 간격의 절반을 기준으로 본다.
        let quiet = self.cfg.read().awake.keep_active_s as f64 / 2.0;
        let r = self
            .ctx
            .blocking(move |p| {
                if p.system_state.idle_seconds()? < quiet {
                    return Ok(());
                }
                p.system_state.nudge_pointer()
            })
            .await;
        let Err(e) = r else { return };
        tracing::debug!(error = %e, "포인터를 움직이지 못했다");
        // 켜 둔 기능이 돌지 않는 것을 숨기지 않는다. 권한이 없으면 세션마다 한 번 알린다.
        if let x_pal::PalError::Blocked { reason, remedy } = e
            && !std::mem::replace(&mut self.st.lock().await.nudge_warned, true)
        {
            let action = match remedy {
                x_pal::Remedy::GrantPermission(p) => Some(ActionVm {
                    label: self.render(&LocalizedText::new("settings.permissions.open")),
                    command: "settings.permissions.show".into(),
                    args_json: json!({ "permission": p.id() }).to_string(),
                }),
                _ => None,
            };
            self.ctx.env.shell.hud(HudVm {
                kind: HudKind::Warning,
                icon: "icon.warning".into(),
                text: self.render(&reason),
                action,
                secondary: None,
                duration_ms: 6000,
                progress: None,
            });
        }
    }

    // ───────────── 배터리 표본 ─────────────

    /// 공유 샘플러에 요청할 주기 (FR-PWR-034). 볼 이유가 없으면 요청하지 않는다.
    fn demand(&self) -> Demand {
        let (enabled, item) = {
            let c = self.cfg.read();
            (c.charge.enabled, c.menubar_item)
        };
        let v = self.view.lock();
        if !v.battery.as_ref().is_some_and(|b| b.present) {
            return Demand::new();
        }
        let screen = !v.displays_asleep;
        let managed = enabled && v.charge.cap.as_ref().is_some_and(|c| c.is_available());
        [
            (v.session || v.wanted || managed || ((v.panel || item) && screen)).then_some(BATTERY_IDLE),
            (managed && v.on_ac()).then_some(BATTERY_CHARGING),
            (v.sheet_battery() && screen).then_some(BATTERY_SCREEN),
        ]
        .into_iter()
        .flatten()
        .min()
        .map(|p| (Group::Battery, p))
        .into_iter()
        .collect()
    }

    /// 수요를 맞춘다. 곧바로 읽은 표본은 다음 계산이 쓰도록 둔다.
    async fn resample(&self) {
        let Some(id) = *self.sub.lock() else { return };
        if let Some(b) = self.sampler.set_demand(id, self.demand()).await
            && let Some(Ok(b)) = &b.battery
        {
            self.view.lock().battery = Some(b.clone());
        }
    }

    async fn on_battery(self: Arc<Self>) {
        {
            let mut st = self.st.lock().await;
            self.check_battery(&mut st).await;
        }
        self.note_health().await;
        if self.view.lock().sheet_battery() {
            self.read_energy().await;
            self.measure_apps().await;
        }
        self.tick_charge(false).await;
    }

    /// 하루 한 번 최대 용량과 사이클 수를 남긴다 (FR-PWR-035, Pro).
    async fn note_health(&self) {
        let day = self.clock.now().div_euclid(86_400);
        let point = {
            let v = self.view.lock();
            let Some(b) = v.battery.as_ref().filter(|b| b.present) else { return };
            let Some(percent) = b.health_percent.filter(|_| v.health_day != Some(day)) else { return };
            HealthPoint { day, percent: f64::from(percent), cycles: b.cycle_count }
        };
        if !self.ctx.env.pro() {
            return;
        }
        let db = self.ctx.env.state.clone();
        let r = self.ctx.blocking(move |_| db.metrics().map(|m| m.add_health(point))).await;
        match r {
            Some(Err(e)) => tracing::warn!(error = %e, "배터리 건강을 기록하지 못했다"),
            _ => self.view.lock().health_day = Some(day),
        }
    }

    /// 계속 켜 두는 기기에서도 하루 한 번은 읽는다.
    fn arm_health(self: &Arc<Self>) {
        let want = self.ctx.env.pro() && self.view.lock().battery.as_ref().is_some_and(|b| b.present);
        let mut t = self.health_timer.lock();
        if want == t.is_some() {
            return;
        }
        if let Some(id) = t.take() {
            self.ctx.env.scheduler.cancel(id);
        }
        if want {
            let f = self.timer_fn(|i| {
                Box::pin(async move {
                    let b = i.sampler.read_once([Group::Battery].into()).await;
                    if let Some(Ok(b)) = &b.battery {
                        i.view.lock().battery = Some(b.clone());
                    }
                    i.note_health().await;
                })
            });
            *t = Some(self.ctx.env.scheduler.every(DAY, Some(self.ctx.account.clone()), f));
        }
    }

    async fn on_signal(self: &Arc<Self>, id: &str, value: &serde_json::Value) {
        match id {
            SIGNAL_PANEL => {
                let open = *value == json!(true);
                self.view.lock().panel = open;
                if !open {
                    // 패널 안에 펼친 시트도 함께 닫힌다.
                    self.close_sheet(None);
                }
                let mut st = self.st.lock().await;
                self.reconcile(&mut st).await;
            }
            SIGNAL_WANTED => {
                self.view.lock().wanted = wants_battery(value);
                self.tick_charge(false).await;
            }
            _ => {
                self.arm_health();
                self.note_health().await;
                self.tick_charge(false).await;
            }
        }
    }

    pub(crate) async fn republish(&self) {
        let st = self.st.lock().await;
        self.publish(&st, self.clock.now());
    }

    /// 신호, 패널 타일, 상태 항목 (FR-PWR-016, §9).
    fn publish(&self, st: &Awake, now: i64) {
        let bus = &self.ctx.env.bus;
        let active = st.assertion.is_some();
        bus.set("power.awake.active", json!(active));
        bus.set("power.awake.display", json!(st.assertion.as_ref().is_some_and(|(_, k, _)| k.display)));
        bus.set("power.awake.closed-lid", json!(st.lid));
        self.publish_charge();

        let user = st.requests.values().find(|r| r.is_user());
        // 규칙이 여럿이면 보류 중이 아닌 것을 보인다.
        let rule = st.requests.values().find(|r| !st.held(r)).or_else(|| st.requests.values().next());
        let main = match (user, rule) {
            (Some(u), _) => describe(u, now),
            (None, Some(r)) if active => describe(r, now),
            (None, Some(_)) => LocalizedText::new("power.awake.held"),
            (None, None) => LocalizedText::new("power.awake.off_state"),
        };
        // 종류·남은 시간 뒤에 나머지 종료 조건을 붙인다.
        let shown = user.or(rule).filter(|_| active);
        let mut parts = vec![self.render(&main)];
        parts.extend(shown.map(|r| conditions(r, now)).unwrap_or_default().iter().map(|t| self.render(t)));
        let subtitle = parts.join(" · ");
        let state = if active { TileState::On } else { TileState::Off };
        let mut tiles = vec![TileUpdate {
            icon: active.then(|| "icon.power.awake".into()),
            ..TileUpdate::new("power.awake", subtitle.clone(), state)
        }];
        tiles.extend(self.battery_tile());
        bus.set("ui.tiles.power", serde_json::to_value(&tiles).unwrap_or_default());

        // 켜짐 여부는 X 아이콘이 보인다 (FR-PWR-016, FR-MNB-001). 남은 시간을 글자로 보일 때만 항목을 더한다.
        let left = user.and_then(|u| u.remaining(now)).filter(|_| active && self.cfg.read().awake.show_remaining);
        let items: Vec<StatusItemVm> = left
            .map(|left| StatusItemVm {
                id: "power.awake".into(),
                style: WidgetStyle::Text,
                icon: "icon.power.awake".into(),
                text: self.render(&duration_text(left)),
                text2: String::new(),
                fraction: None,
                series: Vec::new(),
                level: Level::Normal,
                tooltip: self.render(&LocalizedText::new("power.status.tooltip").arg("detail", subtitle)),
                command: "power.awake.toggle".into(),
                args_json: String::new(),
            })
            .into_iter()
            .chain(self.battery_item())
            .collect();
        // X 아이콘에 도는 정보: 끝나는 시각, 정한 끝이 없으면 ∞ (FR-MNB-007).
        let cycle: Vec<x_viewmodel::CycleVm> = shown
            .map(|r| x_viewmodel::CycleVm {
                icon: "icon.power.awake".into(),
                text: r.deadline.map_or_else(|| "∞".to_string(), session::local_hhmm),
                name: self.render(&LocalizedText::new("power.awake.badge")),
                tone: "indigo".into(),
            })
            .into_iter()
            .collect();
        bus.set("ui.cycle.power", serde_json::to_value(&cycle).unwrap_or_default());
        bus.set("ui.status.power", serde_json::to_value(&items).unwrap_or_default());
    }

    pub(crate) fn hud_text(&self, kind: HudKind, icon: &str, text: String) {
        self.ctx.env.shell.hud(HudVm {
            kind,
            icon: icon.into(),
            text,
            action: None,
            secondary: None,
            duration_ms: 4000,
            progress: None,
        });
    }

    /// 끝난 사유를 알린다. 화면이 꺼져 있었으면 나중에 볼 수 있게 알림 센터로 보낸다 (FR-PWR-017).
    async fn announce(&self, reason: &EndReason) {
        let text = self.render(&reason.text());
        if self.view.lock().displays_asleep {
            let n = Notification {
                id: "power.awake.ended".into(),
                title: self.render(&LocalizedText::new("power.tile.awake")),
                body: text.clone(),
                command: String::new(),
                args_json: String::new(),
            };
            if self.ctx.blocking(move |p| p.notifications.post(&n)).await.is_ok() {
                return;
            }
        }
        self.hud_text(HudKind::Info, "icon.power.awake-off", text);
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
            self.announce(&r).await;
        }
    }

    // ───────────── 이벤트 ─────────────

    async fn on_expiry(self: Arc<Self>) {
        let mut st = self.st.lock().await;
        // 이 타이머가 노린 마감은 단조 시간으로 이미 지났다. 벽시계로 지난 것도 함께 끝낸다.
        let target = st.expiry.take().map(|(_, d)| d).unwrap_or(i64::MIN);
        let now = self.clock.now().max(target);
        let due: Vec<u64> =
            st.requests.values().filter(|r| r.deadline.is_some_and(|d| d <= now)).map(|r| r.id).collect();
        if due.is_empty() {
            self.reconcile(&mut st).await;
        } else {
            self.end(&mut st, &due, Some(EndReason::Expired)).await;
        }
    }

    /// 깨어난 뒤 등 벽시계 기준으로 마감을 다시 판정한다.
    async fn recheck_deadlines(self: &Arc<Self>, st: &mut Awake) {
        let now = self.clock.now();
        let due: Vec<u64> =
            st.requests.values().filter(|r| r.deadline.is_some_and(|d| d <= now)).map(|r| r.id).collect();
        if !due.is_empty() {
            self.end(st, &due, Some(EndReason::Expired)).await;
        } else if let Some((t, _)) = st.expiry.take() {
            // 잠든 동안 단조 타이머가 멈췄을 수 있으니 남은 시간으로 다시 건다.
            self.ctx.env.scheduler.cancel(t);
            self.reconcile(st).await;
        }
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
            .filter(|r| !r.while_apps.iter().any(|w| apps.iter().any(|a| a.running && app_matches(w, a))))
            .map(|r| r.id)
            .collect();
        self.end(st, &gone, Some(EndReason::AppsQuit)).await;
    }

    async fn check_battery(self: &Arc<Self>, st: &mut Awake) {
        // 상한까지 깨어 있기: 잔량이 지금 상한에 닿으면 끝낸다 (FR-PWR-020).
        let reached = {
            let v = self.view.lock();
            let limit = f32::from(v.charge.limit().unwrap_or(100));
            v.battery.as_ref().and_then(|b| b.percent).is_some_and(|p| p.round() >= limit)
        };
        let done: Vec<u64> = st.requests.values().filter(|r| r.until_limit && reached).map(|r| r.id).collect();
        if !done.is_empty() {
            self.end(st, &done, Some(EndReason::LimitReached)).await;
        }
        let Some(level) = self.battery_level(st) else { return };
        let was = st.held_ids();
        st.level = level;
        let users: Vec<u64> = st.requests.values().filter(|r| r.is_user() && st.below(r)).map(|r| r.id).collect();
        if !users.is_empty() {
            let pct = level.unwrap_or_default().round() as u8;
            self.end(st, &users, Some(EndReason::BatteryLow(pct))).await;
        } else if st.held_ids() != was {
            self.reconcile(st).await;
        }
    }

    /// 배터리로 도는 중이면 잔량, 아니면 안쪽이 `None`. 배터리를 아직 읽지 못했으면 바깥이 `None`이다.
    fn battery_level(&self, st: &Awake) -> Option<Option<f32>> {
        let v = self.view.lock();
        let b = v.battery.as_ref()?;
        let on_battery = st.on_ac == Some(false) || (st.on_ac.is_none() && b.on_ac == Some(false));
        Some(b.percent.filter(|_| b.present && on_battery))
    }

    async fn on_system(self: &Arc<Self>, ev: SystemEvent) {
        let cfg = self.cfg.read().awake.clone();
        match ev {
            SystemEvent::PowerSourceChanged { on_ac } => {
                {
                    let mut v = self.view.lock();
                    v.ac = Some(on_ac);
                    if let Some(b) = v.battery.as_mut() {
                        b.on_ac = Some(on_ac);
                        b.charging = if on_ac { b.charging } else { Some(false) };
                    }
                }
                {
                    let mut st = self.st.lock().await;
                    st.on_ac = Some(on_ac);
                    if !on_ac {
                        let unplugged: Vec<u64> =
                            st.requests.values().filter(|r| r.while_charging || r.until_limit).map(|r| r.id).collect();
                        self.end(&mut st, &unplugged, Some(EndReason::Unplugged)).await;
                        if cfg.end_on_battery {
                            let all: Vec<u64> = st.requests.keys().copied().collect();
                            self.end(&mut st, &all, Some(EndReason::OnBattery)).await;
                        }
                    }
                    self.check_battery(&mut st).await;
                    self.reconcile(&mut st).await;
                }
                self.tick_charge(true).await;
                // 주기를 기다리지 않고 새 충·방전 값을 받는다 (FR-PWR-034).
                self.sampler.refresh(Group::Battery).await;
            }
            SystemEvent::LidChanged { closed: true } if cfg.end_on_lid_close => {
                let mut st = self.st.lock().await;
                let lid = st.lid;
                let ids: Vec<u64> = st.requests.values().filter(|r| !(lid && r.closed_lid)).map(|r| r.id).collect();
                self.end(&mut st, &ids, Some(EndReason::LidClosed)).await;
            }
            SystemEvent::DisplaysAsleep(v) => {
                self.view.lock().displays_asleep = v;
                let mut st = self.st.lock().await;
                self.reconcile(&mut st).await;
            }
            SystemEvent::WillSleep => self.before_sleep().await,
            SystemEvent::DidWake => {
                {
                    let mut st = self.st.lock().await;
                    self.recheck_deadlines(&mut st).await;
                    self.check_apps(&mut st).await;
                    self.check_battery(&mut st).await;
                }
                self.sampler.refresh(Group::Battery).await;
                self.tick_charge(true).await;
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
                return Err(CommandError::invalid("duration", "power.awake.negative_duration"));
            }
            if d > 0 {
                deadline = Some(now + d);
            }
        }
        if let Some(t) = inv.str_arg("until") {
            let ts = next_local_time(now, t).ok_or_else(|| CommandError::invalid("until", "error.arg.type"))?;
            if deadline.is_none_or(|d| ts < d) {
                deadline = Some(ts);
                until = Some(t.to_string());
            }
        }
        let while_apps: Vec<String> = match inv.args.get("while-app") {
            Some(ArgValue::List(v)) => v.iter().filter_map(|a| a.as_str().map(str::to_string)).collect(),
            Some(ArgValue::Str(s)) => s.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            _ => Vec::new(),
        };
        if !while_apps.is_empty() {
            let apps = self.running_apps().await?;
            if !while_apps.iter().any(|w| apps.iter().any(|a| a.running && app_matches(w, a))) {
                return Err(CommandError::Failed {
                    reason: LocalizedText::new("power.awake.app_not_running").arg("apps", while_apps.join(", ")),
                });
            }
        }
        let while_charging = inv.bool_arg("while-charging").unwrap_or(false);
        if while_charging && st.on_ac == Some(false) {
            return Err(CommandError::failed("power.awake.not_charging"));
        }
        let until_limit = inv.bool_arg("until-limit").unwrap_or(false);
        if until_limit && st.on_ac == Some(false) {
            return Err(CommandError::failed("power.awake.not_charging"));
        }
        let mut closed_lid = inv.bool_arg("closed-lid") == Some(true);
        if closed_lid {
            // 쓸 수 없으면 그 옵션 없이 시작하고 결과에 적는다 (§5).
            let note = if !cfg.closed_lid_allowed {
                Some(LocalizedText::new("power.awake.closed_lid_not_allowed"))
            } else {
                match self.ctx.blocking(|p| p.charge.lid_capabilities()).await {
                    Capability::Available(()) => None,
                    Capability::Blocked { .. } => Some(LocalizedText::new("power.awake.closed_lid_unavailable")),
                    Capability::Unsupported { reason } => Some(reason),
                }
            };
            closed_lid = note.is_none();
            notes.extend(note);
        }
        let min_battery = inv.i64_arg("min-battery").map(|v| v.clamp(0, 100) as u8).unwrap_or(cfg.end_below_battery);
        Ok(Request {
            id: 0,
            owner: Self::owner_of(&inv.origin),
            started: now,
            deadline,
            until,
            while_apps,
            while_charging,
            until_limit,
            display: inv.bool_arg("display").unwrap_or(!cfg.allow_display_sleep),
            min_battery,
            closed_lid,
        })
    }

    /// 요청을 넣는다. 사용자 세션은 하나뿐이고, 규칙은 액션마다 하나다: 같은 조건의 이전 요청만 대체한다 (FR-PWR-013).
    async fn insert(self: &Arc<Self>, st: &mut Awake, mut req: Request) -> u64 {
        let id = st.next_id;
        st.next_id += 1;
        req.id = id;
        st.requests.retain(|_, r| r.owner != req.owner || (!r.is_user() && !r.same_terms(&req)));
        st.requests.insert(id, req);
        self.reconcile(st).await;
        // 시작 직후 배터리 하한을 한 번 판정한다.
        self.check_battery(st).await;
        id
    }

    /// 요청을 넣고 OS가 받아들였는지 확인한다. 거절하면 요청을 거두고 실패를 돌려준다:
    /// 켜지지 않은 것을 켜졌다고 알리지 않는다 (FR-PWR-012).
    async fn insert_checked(self: &Arc<Self>, st: &mut Awake, req: Request) -> Result<u64, CommandError> {
        // 시작하자마자 끝날 세션을 켜졌다고 알리지 않는다.
        if let Some(level) = self.battery_level(st) {
            st.level = level;
        }
        if req.is_user() && st.below(&req) {
            return Err(CommandError::Failed {
                reason: LocalizedText::new("power.awake.battery_low")
                    .arg("percent", st.level.unwrap_or_default().round() as i64)
                    .arg("min", i64::from(req.min_battery)),
            });
        }
        let id = self.insert(st, req).await;
        let held = st.requests.get(&id).is_some_and(|r| st.held(r));
        if st.assertion.is_none() && !held && st.requests.contains_key(&id) {
            self.end(st, &[id], None).await;
            return Err(CommandError::failed("power.awake.refused"));
        }
        Ok(id)
    }

    fn started_feedback(&self, req: &Request, now: i64, notes: &[LocalizedText]) -> Feedback {
        let mut text = LocalizedText::new("power.awake.on").arg("detail", self.render(&describe(req, now)));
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
            "closed_lid": req.closed_lid,
            "notes": notes.iter().map(|n| n.key.clone()).collect::<Vec<_>>(),
        });
        let id = self.insert_checked(&mut st, req).await?;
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
                .feedback(Feedback::info("icon.power.awake-off", LocalizedText::new("power.awake.off"))));
        }
        let d = self.cfg.read().awake.default_duration_s;
        let mut start = Invocation::new("power.awake.start", inv.origin.clone());
        if d > 0 {
            start = start.with_arg("duration", ArgValue::Int(d));
        }
        let mut notes = Vec::new();
        let req = self.build_request(&start, &st, &mut notes).await?;
        let fb = self.started_feedback(&req, self.clock.now(), &notes);
        self.insert_checked(&mut st, req).await?;
        Ok(Done::ok().result(json!({ "active": true })).feedback(fb))
    }

    async fn stop_cmd(self: &Arc<Self>) -> CmdResult {
        let mut st = self.st.lock().await;
        let all: Vec<u64> = st.requests.keys().copied().collect();
        self.end(&mut st, &all, None).await;
        Ok(Done::ok().feedback(Feedback::info("icon.power.awake-off", LocalizedText::new("power.awake.off"))))
    }

    async fn extend_cmd(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let delta = inv.i64_arg("duration").ok_or_else(|| CommandError::invalid("duration", "error.arg.missing"))?;
        let mut st = self.st.lock().await;
        let now = self.clock.now();
        let Some(user) = st.requests.values().find(|r| r.is_user()).cloned() else {
            return Err(CommandError::failed("power.awake.no_session"));
        };
        let base = match user.deadline {
            Some(d) => d,
            None if delta > 0 => now,
            None => {
                return Err(CommandError::invalid("duration", "power.awake.extend_indefinite"));
            }
        };
        let new_deadline = base + delta;
        let id = user.id;
        let prev = (user.deadline, user.until.clone());
        let me = self.clone();
        let undo = Undo::new(LocalizedText::new("power.undo.extend"), move || async move {
            let mut st = me.st.lock().await;
            if let Some(r) = st.requests.get_mut(&id) {
                r.deadline = prev.0;
                r.until = prev.1;
                me.reconcile(&mut st).await;
            }
            Ok(())
        });
        if new_deadline <= now {
            self.end(&mut st, &[id], None).await;
            return Ok(Done::ok()
                .result(json!({ "active": false }))
                .feedback(Feedback::info("icon.power.awake-off", LocalizedText::new("power.awake.off"))));
        }
        let r = st.requests.get_mut(&id).expect("방금 찾은 요청");
        r.deadline = Some(new_deadline);
        r.until = None;
        let fb = Feedback::success(
            "icon.power.awake",
            LocalizedText::new("power.awake.extended").arg("detail", self.render(&describe(r, now))),
        );
        self.reconcile(&mut st).await;
        Ok(Done::ok().result(json!({ "deadline": new_deadline })).feedback(fb).undo(undo))
    }

    async fn battery_cmd(self: &Arc<Self>, inv: &Invocation) -> CmdResult {
        let batch = self.sampler.read_once([Group::Battery].into()).await;
        let b = match batch.battery.clone() {
            Some(Ok(b)) if b.present => b,
            Some(Err(e)) => return Err(e.into()),
            _ => return Err(no_battery()),
        };
        self.view.lock().battery = Some(b.clone());
        let done = if inv.origin.is_user_surface() {
            self.view.lock().from_item = false;
            self.open_sheet(Open::Battery).await;
            Done::ok()
        } else {
            Done::ok().feedback(Feedback::info("icon.power.battery", self.battery_summary()))
        };
        let mut v = serde_json::to_value(&b).unwrap_or_default();
        {
            let view = self.view.lock();
            v["status"] = json!(view.status());
            v["limit"] = json!(view.charge.limit());
        }
        Ok(done.result(v))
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
        let unplugged = (req.while_charging || req.until_limit) && st.on_ac == Some(false);
        let apps_gone = !req.while_apps.is_empty()
            && match self.running_apps().await {
                Ok(apps) => !req.while_apps.iter().any(|w| apps.iter().any(|a| a.running && app_matches(w, a))),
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
        let timers = [st.watch.take(), st.nudge.take().map(|n| n.0), self.health_timer.lock().take()];
        for t in timers.into_iter().flatten() {
            self.ctx.env.scheduler.cancel(t);
        }
        if let Some(id) = self.sub.lock().take() {
            self.sampler.unsubscribe(id);
        }
        if st.lid {
            self.set_lid(&mut st, false).await;
        }
        if let Some(t) = st.refresh.take() {
            self.ctx.env.scheduler.cancel(t);
        }
        if let Some((id, _, _)) = st.assertion.take() {
            let _ = self.ctx.blocking(move |p| p.power.release(id)).await;
        }
        // 세션 기록은 남긴다: 재시작하면 복구한다 (FR-PWR-018).
        st.requests.clear();
        // 모듈이 내려간 뒤 메뉴바와 규칙이 "깨어 있음"으로 남지 않게 한다.
        let bus = &self.ctx.env.bus;
        bus.set("power.awake.active", json!(false));
        bus.set("power.awake.closed-lid", json!(false));
        bus.set("ui.status.power", json!([]));
        bus.set("ui.cycle.power", json!([]));
        bus.set("ui.tiles.power", json!([]));
        bus.set(ARGS_SIGNAL, json!([]));
        drop(st);
        self.stop_charge().await;
        self.close_sheet(None);
    }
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
            "power.battery.show" => i.battery_cmd(&inv).await,
            "power.energy.set" => i.energy_cmd(&inv).await,
            view::INTENT => i.intent(&inv).await,
            "power.charge.set-limit" => i.set_limit_cmd(&inv).await,
            "power.charge.top-up" => i.top_up_cmd().await,
            "power.charge.resume-limit" => i.resume_cmd().await,
            "power.charge.restore-default" => i.restore_cmd().await,
            // 어느 macOS에서도 만들지 않는다 (ADR-012).
            "power.charge.discharge" => i.discharge_cmd(&inv).await,
            "power.charge.calibrate" => Err(CommandError::Unavailable {
                reason: LocalizedText::new("power.charge.no_discharge"),
                capability: Capability::unsupported("power.charge.no_discharge"),
            }),
            c => Err(CommandError::UnknownCommand(c.to_string())),
        }
    }

    async fn on_config_changed(&self, config: &toml::Value) -> Result<(), ModuleError> {
        *self.0.cfg.write() = PowerConfig::from_toml(config);
        {
            let mut st = self.0.st.lock().await;
            self.0.reconcile(&mut st).await;
        }
        self.0.publish_actions();
        self.0.scan_tools().await;
        self.0.tick_charge(true).await;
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
                "timers": st.expiry.is_some() as u8 + st.watch.is_some() as u8 + st.nudge.is_some() as u8,
            }),
            Err(_) => json!({ "busy": true }),
        }
    }
}
