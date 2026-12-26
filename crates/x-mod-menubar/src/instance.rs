//! 동작 중인 모듈: 백엔드 상태, 드러내기 정책(§4.4), 커맨드, 화면.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::RwLock;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;
use x_core::bus::CoreEvent;
use x_core::scheduler::TimerId;
use x_core::{
    CmdResult, CommandError, Done, Feedback, Invocation, ModuleContext, ModuleError, ModuleInstance, Origin, Undo,
};
use x_i18n::LocalizedText;
use x_pal::{
    Backend, BarArea, BarEvent, BarItem, BarPlan, BarPointer, BarSnapshot, Capability, ClickButton, ClickMods, ItemKey,
    PalError, Permission, Platform, Remedy, WindowEvent, Zone,
};
use x_viewmodel::menubar::*;
use x_viewmodel::{HudKind, HudVm, RowVm, ShellRequest, TileState, TileUpdate};

use crate::compat::{self, CompatTable};
use crate::config::{Assignment, BarUse, Config, Mode, Modifier, items_toml, zone_from, zone_id};
use crate::guard::{self, ApplyError};
use crate::model::{self, Inputs, Resolved, Revealed};
use crate::{CANDIDATES_SIGNAL, MODULE_ID, STATE_SIGNAL, appearance};

/// 항목 변화를 모으는 시간. 앱이 켜질 때 항목이 여러 번 바뀐다 (FR-MNB-027: 500 ms 안에 재적용).
const COALESCE: Duration = Duration::from_millis(80);
/// 앱이 켜진 뒤 항목을 늦게 만드는 경우를 위해 한 번 더 본다.
const LATE_ITEMS: Duration = Duration::from_secs(3);
/// 클릭했는데 메뉴가 열리지 않으면(단순 동작 항목) 이만큼 뒤에 돌려놓는다.
const NO_MENU: Duration = Duration::from_millis(1500);
/// 메뉴가 닫혔다는 소식을 놓쳐도 영영 드러나 있지 않게 한다.
const MENU_MAX: Duration = Duration::from_secs(300);
const MAX_RESULTS: usize = 8;
const ICON: &str = "icon.menubar";

const CONSENT_MANAGE: &str = "consent_manage";
const CONSENT_BUILD: &str = "consent_unverified_build";
const TOLD_CLIPPED: &str = "told_clipped";
const TOLD_DIVIDER: &str = "told_divider";

/// 함께 돌면 서로의 구분선을 숨길 수 있는 메뉴바 관리 앱 (§11).
const OTHER_MANAGERS: &[&str] = &[
    "com.surteesstudios.Bartender",
    "com.jordanbaird.Ice",
    "com.stonerl.Thaw",
    "com.dwarvesv.minimalbar",
    "net.matthewpalmer.Vanilla",
    "com.mortennn.Dozer",
];

#[derive(Clone, Debug, PartialEq)]
enum BackendState {
    Active,
    Limited,
    Unverified,
    Paused(&'static str),
    Off(Capability),
}

impl BackendState {
    fn id(&self) -> &'static str {
        match self {
            BackendState::Active => "active",
            BackendState::Limited => "limited",
            BackendState::Unverified => "unverified",
            BackendState::Paused(_) => "paused",
            BackendState::Off(_) => "off",
        }
    }

    fn running(&self) -> bool {
        matches!(self, BackendState::Active | BackendState::Limited)
    }

    fn detail(&self) -> LocalizedText {
        match self {
            BackendState::Off(Capability::Unsupported { reason } | Capability::Blocked { reason, .. }) => {
                reason.clone()
            }
            BackendState::Paused(why) => LocalizedText::new(format!("menubar.paused.{why}")),
            s => LocalizedText::new(format!("menubar.detail.{}", s.id())),
        }
    }
}

fn off(key: &str) -> BackendState {
    BackendState::Off(Capability::unsupported(key))
}

/// 다시 숨김 타이머. 바쁜 동안(포인터가 메뉴바 위, 메뉴 열림)은 멈춘다 (FR-MNB-035).
#[derive(Default)]
struct Rehide {
    left: Option<Duration>,
    running: Option<(TimerId, Instant)>,
}

struct Override {
    show: bool,
    timer: Option<TimerId>,
}

#[derive(Default)]
struct Search {
    visible: bool,
    query: String,
    rows: Vec<RowVm>,
    selected: usize,
}

struct St {
    state: BackendState,
    backend: Backend,
    snap: BarSnapshot,
    resolved: Resolved,
    /// 마지막으로 적용한 모습. 되돌렸으면 없다.
    applied: Option<BarPlan>,
    /// 검증 실패로 이 세션 동안 멈췄다 (FR-MNB-083).
    failed: bool,
    revealed: Revealed,
    overrides: BTreeMap<ItemKey, Override>,
    home: BTreeMap<ItemKey, Zone>,
    order: Option<Vec<ItemKey>>,
    temp: Option<(ItemKey, TimerId)>,
    rehide: Rehide,
    on_bar: bool,
    menu_open: bool,
    hover: Option<TimerId>,
    bar_visible: bool,
    bar_always: bool,
    search: Search,
    editor: bool,
    images: BTreeMap<ItemKey, Vec<u8>>,
    areas: Vec<BarArea>,
}

pub struct Inner {
    me: Weak<Inner>,
    ctx: ModuleContext,
    cfg: RwLock<Config>,
    compat: RwLock<CompatTable>,
    st: tokio::sync::Mutex<St>,
}

pub struct Instance(Arc<Inner>);

enum Ev {
    Bar(BarEvent),
    App,
    Compat(Value),
    Pro(bool),
}

pub async fn start(ctx: ModuleContext) -> Arc<Instance> {
    let cfg = Config::parse(&ctx.config);
    let table = ctx.env.bus.get(compat::SIGNAL).and_then(|v| serde_json::from_value(v).ok());
    let inner = Arc::new_cyclic(|me| Inner {
        me: me.clone(),
        cfg: RwLock::new(cfg),
        compat: RwLock::new(table.unwrap_or_else(CompatTable::builtin)),
        st: tokio::sync::Mutex::new(St {
            state: off("menubar.off.disabled"),
            backend: Backend::none("menubar.off.disabled"),
            snap: BarSnapshot::default(),
            resolved: Resolved::default(),
            applied: None,
            failed: false,
            revealed: Revealed::default(),
            overrides: BTreeMap::new(),
            home: BTreeMap::new(),
            order: None,
            temp: None,
            rehide: Rehide::default(),
            on_bar: false,
            menu_open: false,
            hover: None,
            bar_visible: false,
            bar_always: false,
            search: Search::default(),
            editor: false,
            images: BTreeMap::new(),
            areas: Vec::new(),
        }),
        ctx,
    });
    inner.subscribe();
    {
        let mut st = inner.st.lock().await;
        // 시작 순서 (FR-MNB-086): 남은 장부를 먼저 되돌린다. 크래시 뒤에는 관리자가 이미 했으므로 할 일이 없다.
        inner.restore(&mut st).await;
        inner.evaluate(&mut st, false).await;
        inner.refresh_areas(&mut st).await;
        inner.spacing().await;
    }
    Arc::new(Instance(inner))
}

fn secs(inv: &Invocation) -> Result<Option<Duration>, CommandError> {
    match inv.i64_arg("duration") {
        None => Ok(None),
        Some(s) if s > 0 => Ok(Some(Duration::from_secs(s as u64))),
        Some(_) => Err(CommandError::invalid("duration", "menubar.error.duration")),
    }
}

fn button_from(s: &str) -> ClickButton {
    match s {
        "right" => ClickButton::Right,
        "alt-left" => ClickButton::AltLeft,
        _ => ClickButton::Left,
    }
}

impl Inner {
    fn text(&self, key: &str) -> String {
        self.ctx.env.localizer.text(key)
    }

    fn render(&self, t: &LocalizedText) -> String {
        self.ctx.env.localizer.render(t)
    }

    fn cfg(&self) -> Config {
        self.cfg.read().clone()
    }

    fn told(&self, key: &str) -> bool {
        let s = &self.ctx.env.state;
        let before = s.get(MODULE_ID, key).is_some();
        s.set(MODULE_ID, key, json!(true));
        before
    }

    fn warn(&self, key: &str, action: Option<(&str, &str)>) {
        self.ctx.env.shell.hud(HudVm {
            kind: HudKind::Warning,
            icon: ICON.into(),
            text: self.text(key),
            action: action.map(|(label, cmd)| x_viewmodel::ActionVm {
                label: self.text(label),
                command: cmd.into(),
                args_json: "{}".into(),
            }),
            secondary: None,
            duration_ms: 6000,
            progress: None,
        });
    }

    fn view<T: serde::Serialize>(&self, kind: &str, vm: &T) {
        self.ctx.env.shell.view(kind, serde_json::to_value(vm).unwrap_or_default());
    }

    /// 설정 파일에 쓴다. 상태 잠금을 쥔 채 부르면 안 된다 (설정 변경이 다시 이 모듈로 온다).
    async fn write(&self, key: &str, toml_value: String) -> Result<(), CommandError> {
        let inv = Invocation::new("settings.config.set", Origin::Internal)
            .with_arg("key", x_core::ArgValue::Str(key.into()))
            .with_arg("value", x_core::ArgValue::Str(toml_value));
        self.ctx.env.invoker.invoke(inv).await.map(|_| ())
    }

    fn after<F, Fut>(&self, d: Duration, f: F) -> TimerId
    where
        F: Fn(Arc<Inner>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let me = self.me.clone();
        self.ctx.env.scheduler.after(
            d,
            Some(self.ctx.account.clone()),
            Arc::new(move || {
                if let Some(i) = me.upgrade() {
                    let fut = f(i.clone());
                    i.ctx.tasks.spawn(fut);
                }
            }),
        )
    }

    fn cancel(&self, t: Option<TimerId>) {
        if let Some(t) = t {
            self.ctx.env.scheduler.cancel(t);
        }
    }

    // ───────────── 이벤트 ─────────────

    fn subscribe(self: &Arc<Self>) {
        let (tx, mut rx) = mpsc::unbounded_channel::<Ev>();
        let p = &self.ctx.env.platform;
        let t = tx.clone();
        p.menubar.watch(Box::new(move |e| {
            let _ = t.send(Ev::Bar(e));
        }));
        let t = tx.clone();
        p.displays.watch(Box::new(move |_| {
            let _ = t.send(Ev::Bar(BarEvent::AreasChanged));
        }));
        let t = tx.clone();
        p.windows.watch(Box::new(move |e| {
            if matches!(e, WindowEvent::AppActivated(_)) {
                let _ = t.send(Ev::App);
            }
        }));
        let (mut bus, latest) = (self.ctx.env.bus.subscribe(), self.ctx.env.bus.clone());
        self.ctx.tasks.spawn(async move {
            loop {
                match bus.recv().await {
                    Ok(CoreEvent::Signal { id, value }) if id == compat::SIGNAL => {
                        let _ = tx.send(Ev::Compat(value));
                    }
                    Ok(CoreEvent::Signal { id, value }) if id == x_core::module::SIGNAL_PRO => {
                        let _ = tx.send(Ev::Pro(value.as_bool().unwrap_or(false)));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    // 밀려서 놓친 신호가 있으면 지금 값을 다시 읽는다. 범위에서 빠진 백엔드가 계속 돌면 안 된다.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(v) = latest.get(compat::SIGNAL) {
                            let _ = tx.send(Ev::Compat(v));
                        }
                        if let Some(v) = latest.get(x_core::module::SIGNAL_PRO) {
                            let _ = tx.send(Ev::Pro(v.as_bool().unwrap_or(false)));
                        }
                    }
                    Ok(_) => {}
                }
            }
        });
        let me = self.me.clone();
        self.ctx.tasks.spawn(async move {
            let mut due: Option<Instant> = None;
            loop {
                let wait = async {
                    match due {
                        Some(t) => tokio::time::sleep_until(t).await,
                        None => std::future::pending().await,
                    }
                };
                let ev = tokio::select! {
                    ev = rx.recv() => match ev { Some(ev) => Some(ev), None => break },
                    _ = wait => None,
                };
                let Some(i) = me.upgrade() else { break };
                match ev {
                    Some(Ev::Bar(BarEvent::ItemsChanged)) => {
                        due.get_or_insert_with(|| Instant::now() + COALESCE);
                    }
                    Some(ev) => i.on_event(ev).await,
                    None => {
                        due = None;
                        let mut st = i.st.lock().await;
                        if st.state.running() {
                            i.sync(&mut st).await;
                            i.after(LATE_ITEMS, |i| async move {
                                let mut st = i.st.lock().await;
                                if st.state.running() {
                                    i.sync(&mut st).await;
                                }
                            });
                        }
                    }
                }
            }
        });
    }

    async fn on_event(&self, ev: Ev) {
        let cfg = self.cfg();
        let mut st = self.st.lock().await;
        match ev {
            Ev::Compat(v) => match serde_json::from_value::<CompatTable>(v) {
                Ok(t) => {
                    *self.compat.write() = t;
                    self.evaluate(&mut st, false).await;
                }
                Err(_) => tracing::warn!("호환 표 해석 실패. 이전 표를 유지한다"),
            },
            Ev::Pro(false) => {
                // Pro가 끝나면 임시 덮어쓰기만 푼다. 구역 배정은 남는다 (§11).
                self.clear_overrides(&mut st, None);
                self.sync_if_running(&mut st).await;
            }
            Ev::Pro(true) => {}
            Ev::App => {
                if cfg.reveal.rehide_on_app_switch && !st.menu_open && self.is_revealed(&st) {
                    self.conceal(&mut st).await;
                }
                // 앱 메뉴 폭이 달라지는 분할 모양만 다시 계산한다.
                if cfg.appearance.enabled && cfg.appearance.shape == crate::config::Shape::Split {
                    self.refresh_areas(&mut st).await;
                }
            }
            Ev::Bar(BarEvent::AreasChanged) => self.refresh_areas(&mut st).await,
            Ev::Bar(BarEvent::CapabilityChanged) => self.evaluate(&mut st, false).await,
            Ev::Bar(ev) if st.state.running() => self.on_bar_event(&mut st, &cfg, ev).await,
            Ev::Bar(_) => {}
        }
    }

    async fn on_bar_event(&self, st: &mut St, cfg: &Config, ev: BarEvent) {
        match ev {
            BarEvent::DividerClicked(m) => self.toggle(st, wants_always(cfg, m)).await,
            BarEvent::DividerRemoved => {
                st.applied = None;
                self.sync(st).await;
                if !self.told(TOLD_DIVIDER) {
                    self.warn("menubar.hud.divider", None);
                }
            }
            BarEvent::MenuOpened(k) => {
                st.menu_open = true;
                self.pause_rehide(st);
                if let Some((key, t)) = st.temp.take_if(|(key, _)| *key == k) {
                    self.cancel(Some(t));
                    let t = self.after(MENU_MAX, |i| async move { i.end_temp().await });
                    st.temp = Some((key, t));
                }
            }
            BarEvent::MenuClosed(k) => {
                st.menu_open = false;
                if st.temp.as_ref().is_some_and(|(key, _)| *key == k) {
                    self.drop_temp(st).await;
                }
                self.resume_rehide(st);
            }
            BarEvent::Pointer(p) => self.on_pointer(st, cfg, p).await,
            BarEvent::ItemsChanged | BarEvent::AreasChanged | BarEvent::CapabilityChanged => {}
        }
    }

    async fn on_pointer(&self, st: &mut St, cfg: &Config, p: BarPointer) {
        // 전체 화면이나 자동 숨김으로 메뉴바가 없으면 포인터로 드러내지 않는다 (§11).
        if !st.backend.caps.pointer.is_available() || !st.areas.iter().any(|a| a.visible) {
            return;
        }
        match p {
            BarPointer::Enter { empty } => {
                st.on_bar = true;
                self.pause_rehide(st);
                self.cancel(st.hover.take());
                if cfg.reveal.on_hover && empty && !self.is_revealed(st) {
                    st.hover = Some(self.after(cfg.reveal.hover_delay, |i| async move {
                        let mut st = i.st.lock().await;
                        if st.hover.take().is_some() && st.on_bar && st.state.running() && !i.is_revealed(&st) {
                            i.reveal(&mut st, false, None).await;
                        }
                    }));
                }
            }
            BarPointer::Leave => {
                st.on_bar = false;
                self.cancel(st.hover.take());
                self.resume_rehide(st);
            }
            BarPointer::Click(m) if cfg.reveal.on_click => self.toggle(st, wants_always(cfg, m)).await,
            BarPointer::Scroll(d) if cfg.reveal.on_scroll && d != 0.0 => {
                if d > 0.0 && !self.is_revealed(st) {
                    self.reveal(st, false, None).await;
                } else if d < 0.0 && self.is_revealed(st) {
                    self.conceal(st).await;
                }
            }
            _ => {}
        }
    }

    // ───────────── 백엔드 상태 ─────────────

    /// 지금 어떤 상태여야 하는지 다시 판단하고 옮긴다. 멈추는 쪽이면 먼저 되돌린다.
    async fn evaluate(&self, st: &mut St, ask: bool) {
        let cfg = self.cfg();
        st.backend = self.ctx.blocking(|p| p.menubar.backend()).await;
        let consented = |key: &str| self.ctx.env.state.get(MODULE_ID, key);
        let b = &st.backend;
        let next = if !cfg.manage_others {
            off("menubar.off.disabled")
        } else if !b.caps.enumerate.is_available() && !b.caps.hide.is_available() {
            BackendState::Off(b.caps.enumerate.clone())
        } else if consented(CONSENT_MANAGE).is_none() {
            if ask {
                self.ask("manage", st).await;
            }
            off("menubar.off.consent")
        } else if !self.compat.read().verified(&b.id, b.os_version, &b.os_build)
            && !(cfg.allow_unverified && consented(CONSENT_BUILD) == Some(json!(b.os_build)))
        {
            if ask && cfg.allow_unverified {
                self.ask("unverified", st).await;
            }
            BackendState::Unverified
        } else if let Some(why) = consented(guard::HOLD) {
            BackendState::Paused(if why == "crash" { "crash" } else { "user" })
        } else if st.failed {
            BackendState::Paused("failed")
        } else {
            let c = &b.caps;
            let all = c.hide.is_available()
                && c.enumerate.is_available()
                && c.activate.is_available()
                && (c.reorder.is_available() || b.per_item);
            if all { BackendState::Active } else { BackendState::Limited }
        };
        if !next.running() {
            self.quiet(st);
            self.restore(st).await;
        }
        if st.state != next {
            tracing::info!(state = next.id(), backend = %st.backend.id, "메뉴바 백엔드 상태");
        }
        st.state = next;
        if st.state.running() {
            self.sync(st).await;
        } else {
            st.snap = BarSnapshot::default();
            st.resolved = Resolved::default();
            self.publish(st).await;
        }
    }

    /// 드러낸 것과 임시 상태를 모두 접는다.
    fn quiet(&self, st: &mut St) {
        self.cancel(st.rehide.running.take().map(|r| r.0));
        self.cancel(st.hover.take());
        self.cancel(st.temp.take().map(|t| t.1));
        st.rehide = Rehide::default();
        st.revealed = Revealed::default();
        st.bar_visible = false;
        st.bar_always = false;
        st.menu_open = false;
        st.search.visible = false;
        self.clear_overrides(st, None);
    }

    async fn restore(&self, st: &mut St) {
        st.applied = None;
        let (l, s) = (self.ctx.env.ledger.clone(), self.ctx.env.state.clone());
        let r = self.ctx.blocking(move |p| guard::restore(p.menubar.as_ref(), l.as_ref(), s.as_ref())).await;
        if let Err(e) = r {
            tracing::error!(error = %e, "메뉴바 복원 실패");
            self.warn("menubar.hud.restore_failed", None);
        }
    }

    async fn sync_if_running(&self, st: &mut St) {
        if st.state.running() {
            self.sync(st).await;
        }
    }

    fn resolve(&self, st: &St, cfg: &Config) -> Resolved {
        let overrides = st.overrides.iter().map(|(k, o)| (k.clone(), o.show)).collect();
        model::resolve(&Inputs {
            snap: &st.snap,
            cfg,
            overrides: &overrides,
            home: &st.home,
            revealed: st.revealed,
            temp: st.temp.as_ref().map(|t| &t.0),
            reorder: st.backend.caps.reorder.is_available() && st.backend.caps.hide.is_available(),
            per_item: st.backend.per_item,
            order: st.order.as_deref(),
        })
    }

    /// 항목을 다시 읽고 필요하면 적용한다.
    async fn sync(&self, st: &mut St) {
        let cfg = self.cfg();
        let before: BTreeSet<ItemKey> = st.snap.items.iter().map(|i| i.key.clone()).collect();
        match self.ctx.blocking(|p| p.menubar.snapshot()).await {
            Ok(s) => st.snap = s,
            Err(e) => {
                // 권한 철회 등: 멈추고 되돌린다 (§11). 다시 되면 백엔드가 알려 준다.
                self.quiet(st);
                self.restore(st).await;
                st.state = BackendState::Off(match e {
                    PalError::Blocked { reason, remedy } => Capability::Blocked { reason, remedy },
                    _ => Capability::unsupported("menubar.off.read_failed"),
                });
                st.snap = BarSnapshot::default();
                return self.publish(st).await;
            }
        }
        if before != st.snap.items.iter().map(|i| i.key.clone()).collect() {
            st.images.clear();
        }
        let r = self.resolve(st, &cfg);
        let writes = st.backend.caps.hide.is_available();
        if writes && (st.applied.as_ref() != Some(&strip(&r.plan)) || !model::satisfied(&st.snap, &r.plan)) {
            let (l, s, b) = (self.ctx.env.ledger.clone(), self.ctx.env.state.clone(), st.backend.clone());
            let (snap, plan) = (st.snap.clone(), r.plan.clone());
            let out = self
                .ctx
                .blocking(move |p| guard::apply(p.menubar.as_ref(), l.as_ref(), s.as_ref(), &b, &snap, &plan))
                .await;
            match out {
                Ok(after) => {
                    st.snap = after;
                    st.applied = Some(strip(&r.plan));
                    let kept = &st.overrides;
                    st.home.retain(|k, _| kept.contains_key(k));
                    st.order = None;
                }
                Err(e) => return self.on_apply_failed(st, e).await,
            }
        }
        st.resolved = Resolved { zones: r.zones, plan: strip(&r.plan) };
        self.publish(st).await;
    }

    async fn on_apply_failed(&self, st: &mut St, e: ApplyError) {
        let kind = match &e {
            ApplyError::Journal => "journal",
            ApplyError::Pal(_) => "backend",
            ApplyError::Verify(v) => match v {
                guard::VerifyError::ItemCount => "item-count",
                guard::VerifyError::Divider => "divider",
                guard::VerifyError::ShownItemMissing => "shown-missing",
            },
        };
        tracing::warn!(kind, items = st.snap.items.len(), "메뉴바 적용 실패. 되돌리고 멈춘다");
        st.failed = true;
        self.quiet(st);
        self.restore(st).await;
        st.state = BackendState::Paused("failed");
        st.resolved = Resolved::default();
        self.publish(st).await;
        self.warn("menubar.hud.verify_failed", Some(("menubar.action.resume", "menubar.items.apply")));
    }

    fn require_running(&self, st: &St) -> Result<(), CommandError> {
        if st.state.running() {
            return Ok(());
        }
        let reason = st.state.detail();
        let capability = match &st.state {
            BackendState::Off(c) => c.clone(),
            _ => Capability::Unsupported { reason: reason.clone() },
        };
        Err(CommandError::Unavailable { reason, capability })
    }

    fn require(&self, st: &St, c: &Capability) -> Result<(), CommandError> {
        self.require_running(st)?;
        c.clone().require().map_err(CommandError::from)
    }

    /// 구역을 바꿀 수 있어야 한다: 숨길 수 있고, 옮기거나 항목마다 숨길 수 있다.
    fn require_assign(&self, st: &St) -> Result<(), CommandError> {
        self.require(st, &st.backend.caps.hide)?;
        if st.backend.per_item { Ok(()) } else { self.require(st, &st.backend.caps.reorder) }
    }

    fn find(&self, st: &St, raw: &str) -> Result<BarItem, CommandError> {
        let key = ItemKey::parse(raw).ok_or_else(|| CommandError::invalid("item", "menubar.error.item_format"))?;
        st.snap.items.iter().find(|i| i.key == key).cloned().ok_or_else(|| CommandError::failed("menubar.error.gone"))
    }

    fn find_movable(&self, st: &St, raw: &str) -> Result<BarItem, CommandError> {
        let i = self.find(st, raw)?;
        if i.locked { Err(CommandError::invalid("item", "menubar.error.locked")) } else { Ok(i) }
    }

    // ───────────── 드러내기 ─────────────

    fn is_revealed(&self, st: &St) -> bool {
        st.revealed.hidden || st.revealed.always || st.bar_visible
    }

    /// 보조 바로 보여줄 때인가 (FR-MNB-038, 042).
    fn prefers_bar(&self, st: &St, cfg: &Config) -> bool {
        let area = pointer_area(&st.areas);
        let width: i32 = st
            .snap
            .items
            .iter()
            .filter(|i| st.resolved.zones.get(&i.key) == Some(&Zone::Hidden))
            .map(|i| i.frame.w)
            .sum();
        match cfg.bar_use {
            BarUse::Never => false,
            BarUse::Always => true,
            BarUse::Notch => {
                area.is_some_and(|a| a.notch.is_some() || !a.visible || a.free_width.is_some_and(|free| width > free))
            }
        }
    }

    async fn reveal(&self, st: &mut St, always: bool, duration: Option<Duration>) {
        let cfg = self.cfg();
        if self.prefers_bar(st, &cfg) || !st.backend.caps.hide.is_available() {
            st.bar_visible = true;
            st.bar_always |= always;
            self.publish(st).await;
        } else {
            st.revealed.hidden = true;
            st.revealed.always |= always;
            self.sync(st).await;
        }
        if self.is_revealed(st) {
            self.arm_rehide(st, duration.or(cfg.reveal.rehide_after));
        }
    }

    async fn conceal(&self, st: &mut St) {
        self.arm_rehide(st, None);
        self.cancel(st.hover.take());
        st.revealed = Revealed::default();
        st.bar_visible = false;
        st.bar_always = false;
        self.sync(st).await;
    }

    async fn toggle(&self, st: &mut St, always: bool) {
        let always_on = st.revealed.always || st.bar_always;
        if self.is_revealed(st) && (!always || always_on) {
            self.conceal(st).await;
        } else {
            self.reveal(st, always, None).await;
        }
    }

    fn arm_rehide(&self, st: &mut St, d: Option<Duration>) {
        self.cancel(st.rehide.running.take().map(|r| r.0));
        st.rehide.left = d;
        self.resume_rehide(st);
    }

    fn pause_rehide(&self, st: &mut St) {
        if let Some((t, since)) = st.rehide.running.take() {
            self.cancel(Some(t));
            st.rehide.left = st.rehide.left.map(|l| l.saturating_sub(since.elapsed()));
        }
    }

    fn resume_rehide(&self, st: &mut St) {
        if st.on_bar || st.menu_open || st.rehide.running.is_some() {
            return;
        }
        let Some(left) = st.rehide.left else { return };
        let t = self.after(left, |i| async move {
            let mut st = i.st.lock().await;
            // 잠금을 기다리는 사이에 멈췄거나 다시 걸렸으면 그쪽이 맡는다.
            if st.rehide.running.is_some_and(|(_, since)| since.elapsed() >= st.rehide.left.unwrap_or_default()) {
                i.conceal(&mut st).await;
            }
        });
        st.rehide.running = Some((t, Instant::now()));
    }

    // ───────────── 임시 덮어쓰기 ─────────────

    fn clear_overrides(&self, st: &mut St, only: Option<&ItemKey>) {
        let keys: Vec<ItemKey> = st.overrides.keys().filter(|k| only.is_none_or(|o| o == *k)).cloned().collect();
        for k in keys {
            if let Some(o) = st.overrides.remove(&k) {
                self.cancel(o.timer);
            }
        }
    }

    async fn set_override(&self, inv: &Invocation, show: bool) -> CmdResult {
        let d = secs(inv)?;
        let mut st = self.st.lock().await;
        self.require_assign(&st)?;
        let item = self.find_movable(&st, inv.str_arg("item").unwrap_or_default())?;
        let key = item.key.clone();
        self.clear_overrides(&mut st, Some(&key));
        st.home.entry(key.clone()).or_insert(item.zone);
        let timer = d.map(|d| {
            let k = key.clone();
            self.after(d, move |i| {
                let k = k.clone();
                async move {
                    let mut st = i.st.lock().await;
                    i.clear_overrides(&mut st, Some(&k));
                    i.sync_if_running(&mut st).await;
                }
            })
        });
        st.overrides.insert(key, Override { show, timer });
        self.sync(&mut st).await;
        self.require_running(&st)?;
        Ok(Done::ok())
    }

    // ───────────── 구역 배정 ─────────────

    /// 배정을 바꾼다. `None`이면 배정을 지운다(되돌리기). 이전 배정을 돌려준다.
    async fn assign(&self, key: &ItemKey, zone: Option<Zone>) -> Result<Option<Zone>, CommandError> {
        let cfg = self.cfg();
        if cfg.mode == Mode::Simple {
            // 단순 모드의 배치는 OS가 기억하므로 설정에 쓰지 않고 자리만 옮긴다 (§6).
            let mut st = self.st.lock().await;
            let old = st.snap.items.iter().find(|i| i.key == *key).map(|i| i.zone);
            st.home.insert(key.clone(), zone.unwrap_or_default());
            self.sync(&mut st).await;
            self.require_running(&st)?;
            return Ok(old);
        }
        let mut items = cfg.items.clone();
        let old = items.iter().find(|a| a.key == *key).map(|a| a.zone);
        items.retain(|a| a.key != *key);
        if let Some(zone) = zone {
            items.push(Assignment { key: key.clone(), zone, position: None });
        }
        self.write("menubar.items", items_toml(&items)).await?;
        Ok(old)
    }

    async fn set_section(&self, inv: &Invocation) -> CmdResult {
        let zone = zone_from(inv.str_arg("section").unwrap_or_default())
            .ok_or_else(|| CommandError::invalid("section", "menubar.error.section"))?;
        let key = {
            let st = self.st.lock().await;
            self.require_assign(&st)?;
            if zone == Zone::AlwaysHidden && self.cfg().mode == Mode::Simple {
                return Err(CommandError::invalid("section", "menubar.error.simple_mode"));
            }
            self.find_movable(&st, inv.str_arg("item").unwrap_or_default())?.key
        };
        let old = self.assign(&key, Some(zone)).await?;
        let me = self.me.clone();
        Ok(Done::ok().result(json!({ "section": zone_id(zone) })).undo(Undo::new(
            "menubar.undo.section",
            move || async move {
                match me.upgrade() {
                    Some(i) => i.assign(&key, old).await.map(|_| ()),
                    None => Err(CommandError::failed("menubar.off.disabled")),
                }
            },
        )))
    }

    /// 편집기에서 끌어 놓기: 구역과 순서를 함께 바꾼다 (FR-MNB-023, 056).
    async fn place(&self, id: &str, section: &str, index: usize) -> Result<(), CommandError> {
        let zone = zone_from(section).ok_or_else(|| CommandError::invalid("section", "menubar.error.section"))?;
        let cfg = self.cfg();
        let written = {
            let mut st = self.st.lock().await;
            self.require_assign(&st)?;
            if zone == Zone::AlwaysHidden && cfg.mode == Mode::Simple {
                return Err(CommandError::invalid("section", "menubar.error.simple_mode"));
            }
            let key = self.find_movable(&st, id)?.key;
            self.clear_overrides(&mut st, Some(&key));
            let in_zone = |z: Zone| -> Vec<ItemKey> {
                let zones = &st.resolved.zones;
                st.snap
                    .items
                    .iter()
                    .filter(|i| !i.locked && i.key != key && zones.get(&i.key) == Some(&z))
                    .map(|i| i.key.clone())
                    .collect()
            };
            let mut order = Vec::new();
            let mut placed = Vec::new();
            for z in [Zone::AlwaysHidden, Zone::Hidden, Zone::Shown] {
                let list = if z == zone { model::place(&in_zone(z), &key, index) } else { in_zone(z) };
                if z == zone {
                    placed = list.clone();
                }
                order.extend(list);
            }
            st.order = Some(order);
            if cfg.mode == Mode::Simple {
                st.home.insert(key, zone);
                self.sync(&mut st).await;
                return self.require_running(&st);
            }
            let mut items = cfg.items.clone();
            items.retain(|a| a.key != key);
            items.push(Assignment { key, zone, position: None });
            for (n, k) in placed.iter().enumerate() {
                match items.iter_mut().find(|a| a.key == *k) {
                    Some(a) => a.position = Some(n as u32),
                    None => items.push(Assignment { key: k.clone(), zone, position: Some(n as u32) }),
                }
            }
            items
        };
        if written == cfg.items {
            let mut st = self.st.lock().await;
            self.sync(&mut st).await;
            return Ok(());
        }
        self.write("menubar.items", items_toml(&written)).await
    }

    // ───────────── 클릭 대행 ─────────────

    async fn activate(&self, raw: &str, button: ClickButton) -> CmdResult {
        let mut st = self.st.lock().await;
        self.require_running(&st)?;
        match &st.backend.caps.activate {
            Capability::Available(b) if b.contains(&button) => {}
            Capability::Available(_) => {
                return Err(CommandError::from(PalError::unsupported("menubar.error.button")));
            }
            c => {
                c.status().require()?;
            }
        }
        let item = match self.find(&st, raw) {
            Ok(i) => i,
            Err(e) => {
                // 그사이에 켜진 앱일 수 있다. 한 번 새로 읽는다.
                self.sync(&mut st).await;
                self.find(&st, raw).map_err(|_| e)?
            }
        };
        st.bar_visible = false;
        st.search.visible = false;
        if let Some((_, t)) = st.temp.take() {
            self.cancel(Some(t));
        }
        // 숨긴 항목은 잠시 드러냈다가 메뉴가 닫히면 돌려놓는다 (FR-MNB-051).
        if st.resolved.plan.hide.contains(&item.key) {
            let t = self.after(NO_MENU, |i| async move { i.end_temp().await });
            st.temp = Some((item.key.clone(), t));
        }
        self.sync(&mut st).await;
        self.require_running(&st)?;
        let key = item.key.clone();
        if let Err(e) = self.ctx.blocking(move |p| p.menubar.activate(&key, button)).await {
            self.drop_temp(&mut st).await;
            return Err(match e {
                PalError::NotFound => CommandError::failed("menubar.error.gone"),
                e => e.into(),
            });
        }
        Ok(Done::ok())
    }

    async fn drop_temp(&self, st: &mut St) {
        if let Some((_, t)) = st.temp.take() {
            self.cancel(Some(t));
        }
        self.sync_if_running(st).await;
    }

    async fn end_temp(&self) {
        let mut st = self.st.lock().await;
        st.menu_open = false;
        self.drop_temp(&mut st).await;
        self.resume_rehide(&mut st);
    }

    // ───────────── 검색 ─────────────

    fn search_rows(&self, st: &St) -> Vec<RowVm> {
        let forms = x_hangul::query_forms(&st.search.query, true, true);
        let mut hits: Vec<(f32, RowVm)> = st
            .snap
            .items
            .iter()
            .filter(|i| !i.locked)
            .filter_map(|i| {
                let title = self.title(i);
                let score = if forms.is_empty() {
                    0.1
                } else {
                    [title.as_str(), i.app_name.as_str()]
                        .iter()
                        .flat_map(|n| {
                            let k = x_hangul::SearchKeys::new(n);
                            forms.iter().map(move |f| {
                                let hay = match f.kind {
                                    x_hangul::FormKind::Text => &k.text,
                                    x_hangul::FormKind::Jamo => &k.jamo,
                                    x_hangul::FormKind::Choseong => &k.choseong,
                                };
                                let base = if hay.starts_with(&f.text) {
                                    1.0
                                } else if hay.contains(&f.text) {
                                    0.6
                                } else {
                                    0.0
                                };
                                base * f.multiplier
                            })
                        })
                        .fold(0.0f32, f32::max)
                };
                (score > 0.0).then(|| {
                    let zone = st.resolved.zones.get(&i.key).copied().unwrap_or_default();
                    let row = RowVm {
                        id: i.key.to_string(),
                        icon: ICON.into(),
                        subtitle: i.app_name.clone(),
                        source: self.text(&format!("menubar.zone.{}", zone_id(zone))),
                        title,
                        ..Default::default()
                    };
                    (score, row)
                })
            })
            .collect();
        hits.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.title.cmp(&b.1.title)));
        hits.into_iter().take(MAX_RESULTS).map(|(_, r)| r).collect()
    }

    fn title(&self, i: &BarItem) -> String {
        match (&i.title, i.app_name.is_empty()) {
            (Some(t), _) if !t.trim().is_empty() => t.clone(),
            (_, false) => i.app_name.clone(),
            _ => self.text("menubar.item.unknown"),
        }
    }

    fn push_search(&self, st: &mut St) {
        st.search.rows = if st.search.visible { self.search_rows(st) } else { Vec::new() };
        st.search.selected = st.search.selected.min(st.search.rows.len().saturating_sub(1));
        self.view(
            VIEW_SEARCH,
            &ItemSearchVm {
                visible: st.search.visible,
                query: st.search.query.clone(),
                placeholder: self.text("menubar.search.placeholder"),
                message: if st.search.rows.is_empty() { self.text("menubar.search.empty") } else { String::new() },
                rows: st.search.rows.clone(),
                selected: st.search.selected as u32,
                hint: self.text("menubar.search.hint"),
            },
        );
    }

    // ───────────── 화면과 신호 ─────────────

    fn clipped(&self, st: &St) -> Vec<ItemKey> {
        st.snap
            .items
            .iter()
            .filter(|i| !i.visible && !i.locked && !st.resolved.plan.hide.contains(&i.key))
            .map(|i| i.key.clone())
            .collect()
    }

    async fn refresh_areas(&self, st: &mut St) {
        st.areas = self.ctx.blocking(|p| p.menubar.areas()).await.unwrap_or_default();
        self.push_appearance(st);
        if st.state.running() {
            self.publish(st).await;
        }
    }

    fn push_appearance(&self, st: &St) {
        let cfg = self.cfg();
        let can = st.backend.caps.decorate.is_available();
        let vm = if can {
            appearance::layers(&cfg.appearance, &st.areas, |a| {
                let inside = |x: i32| x >= a.frame.x && x < a.frame.x + a.frame.w;
                st.snap.items.iter().filter(|i| i.visible && inside(i.frame.x)).map(|i| i.frame.x).min()
            })
        } else {
            AppearanceVm::default()
        };
        self.view(VIEW_APPEARANCE, &vm);
    }

    async fn spacing(&self) {
        let want = self.cfg().appearance.item_spacing;
        let l = self.ctx.env.ledger.clone();
        match self.ctx.blocking(move |p| guard::set_spacing(p.menubar.as_ref(), l.as_ref(), want)).await {
            Ok(true) => self.warn("menubar.hud.spacing", None),
            Ok(false) => {}
            Err(ApplyError::Pal(PalError::Unsupported { reason })) => {
                tracing::info!(reason = %reason.key, "항목 간격을 바꿀 수 없음")
            }
            Err(_) => self.warn("menubar.hud.spacing_failed", None),
        }
    }

    async fn publish(&self, st: &mut St) {
        let cfg = self.cfg();
        let bus = &self.ctx.env.bus;
        let running = st.state.running();
        let clipped = self.clipped(st);
        let hidden = st.resolved.plan.hide.len();
        let count = st.snap.items.iter().filter(|i| !i.locked).count();
        bus.set("menubar.backend.state", json!(st.state.id()));
        bus.set("menubar.hidden.revealed", json!(self.is_revealed(st)));
        bus.set("menubar.items.count", json!(count));
        bus.set("menubar.items.hidden-count", json!(hidden));
        bus.set("menubar.items.clipped", json!(!clipped.is_empty()));
        let label = self.text(&format!("menubar.state.{}", st.state.id()));
        let detail = self.render(&st.state.detail());
        // 드러낼 것이 있을 때만 단축키를 가로채게 한다.
        let reveals = running && (st.backend.caps.hide.is_available() || !clipped.is_empty() || st.bar_visible);
        bus.set(STATE_SIGNAL, json!({ "label": label, "detail": detail, "reveals": reveals }));
        let candidates: Vec<Value> = if running && st.backend.caps.activate.is_available() {
            st.snap
                .items
                .iter()
                .filter(|i| !i.locked)
                .map(|i| json!({ "value": i.key.to_string(), "label": self.title(i), "detail": i.app_name }))
                .collect()
        } else {
            Vec::new()
        };
        bus.set(CANDIDATES_SIGNAL, json!(candidates));
        bus.set("ui.tiles.menubar", json!(self.tiles(st, &cfg, &label, hidden)));
        if running && !clipped.is_empty() && !self.told(TOLD_CLIPPED) {
            self.warn("menubar.hud.clipped", Some(("menubar.action.bar", "menubar.bar.toggle")));
        }
        if running && cfg.show_images && st.backend.caps.image.is_available() && (st.bar_visible || st.editor) {
            self.load_images(st).await;
        } else if !st.bar_visible && !st.editor {
            // 그림은 보여줄 때만 들고 있는다 (§8.6).
            st.images.clear();
        }
        self.push_bar(st, &clipped);
        self.push_editor(st, &cfg, &label, &detail);
        self.push_search(st);
    }

    fn tiles(&self, st: &St, cfg: &Config, label: &str, hidden: usize) -> Vec<TileUpdate> {
        if !cfg.manage_others {
            return Vec::new();
        }
        let running = st.state.running();
        let hides = running && st.backend.caps.hide.is_available();
        let subtitle = if hides && hidden > 0 {
            self.render(&LocalizedText::new("menubar.tile.hidden").arg("count", hidden))
        } else {
            label.to_string()
        };
        let state = match &st.state {
            BackendState::Off(_) => TileState::Unavailable,
            BackendState::Unverified | BackendState::Paused(_) => TileState::Attention,
            _ => TileState::On,
        };
        let command = match &st.state {
            BackendState::Paused(_) => "menubar.items.apply",
            _ if hides => "menubar.hidden.toggle",
            _ => "menubar.layout.edit",
        };
        vec![TileUpdate { command: Some(command.into()), ..TileUpdate::new("menubar.state", subtitle, state) }]
    }

    async fn load_images(&self, st: &mut St) {
        let missing: Vec<ItemKey> =
            st.snap.items.iter().map(|i| &i.key).filter(|k| !st.images.contains_key(*k)).cloned().collect();
        if missing.is_empty() {
            return;
        }
        let got = self
            .ctx
            .blocking(move |p| {
                missing.into_iter().filter_map(|k| p.menubar.image(&k).ok().map(|i| (k, i))).collect::<Vec<_>>()
            })
            .await;
        st.images.extend(got);
    }

    fn push_bar(&self, st: &St, clipped: &[ItemKey]) {
        let items = if st.bar_visible {
            st.snap
                .items
                .iter()
                .filter(|i| {
                    clipped.contains(&i.key)
                        || match st.resolved.zones.get(&i.key) {
                            Some(Zone::Hidden) => true,
                            Some(Zone::AlwaysHidden) => st.bar_always,
                            _ => false,
                        }
                })
                .map(|i| BarItemVm {
                    id: i.key.to_string(),
                    title: self.title(i),
                    app_name: i.app_name.clone(),
                    app_id: i.key.app.clone(),
                    image_png: st.images.get(&i.key).cloned(),
                })
                .collect()
        } else {
            Vec::new()
        };
        self.view(
            VIEW_BAR,
            &SecondaryBarVm {
                visible: st.bar_visible,
                anchor: pointer_area(&st.areas).map(|a| appearance::frame(a.frame)).unwrap_or_default(),
                items,
                empty: self.text("menubar.bar.empty"),
            },
        );
    }

    fn push_editor(&self, st: &St, cfg: &Config, label: &str, detail: &str) {
        let editable = self.require_assign(st).is_ok();
        let mut zones = vec![Zone::Hidden, Zone::Shown];
        if cfg.mode == Mode::Sections {
            zones.insert(0, Zone::AlwaysHidden);
        }
        let action = match &st.state {
            BackendState::Paused(_) => Some(("menubar.action.resume", "menubar.items.apply")),
            BackendState::Off(Capability::Blocked { remedy: Remedy::GrantPermission(_), .. }) => {
                Some(("settings.permissions.open", "settings.permissions.show"))
            }
            BackendState::Off(_) | BackendState::Unverified => {
                Some(("menubar.action.os_settings", "menubar.system.open-settings"))
            }
            _ => None,
        };
        let note = if !st.state.running() {
            ""
        } else if editable {
            "menubar.editor.note_drag"
        } else if st.backend.caps.hide.is_available() {
            "menubar.editor.note_cmd_drag"
        } else {
            "menubar.editor.note_read_only"
        };
        let show = st.editor && st.state.running();
        let zones = zones
            .into_iter()
            .filter(|_| show)
            .map(|z| EditorZoneVm {
                id: zone_id(z).into(),
                title: self.text(&format!("menubar.zone.{}", zone_id(z))),
                empty: self.text("menubar.editor.empty"),
                items: st
                    .snap
                    .items
                    .iter()
                    .filter(|i| st.resolved.zones.get(&i.key) == Some(&z))
                    .map(|i| EditorItemVm {
                        id: i.key.to_string(),
                        title: self.title(i),
                        app_name: i.app_name.clone(),
                        app_id: i.key.app.clone(),
                        image_png: st.images.get(&i.key).cloned(),
                        locked: i.locked,
                        note: if i.locked {
                            self.text("menubar.editor.locked")
                        } else if !i.stable {
                            self.text("menubar.editor.unstable")
                        } else {
                            String::new()
                        },
                    })
                    // X 아이콘도 메뉴바의 항목이다. 백엔드는 자기 앱을 세지 않으므로 여기서 더한다 (FR-MNB-026).
                    .chain((z == Zone::Shown).then(|| EditorItemVm {
                        id: "x".into(),
                        title: "X".into(),
                        app_name: "X".into(),
                        locked: true,
                        note: self.text("menubar.editor.locked"),
                        ..Default::default()
                    }))
                    .collect(),
            })
            .collect();
        self.view(
            VIEW_EDITOR,
            &EditorVm {
                visible: st.editor,
                title: self.text("menubar.editor.title"),
                state: label.into(),
                detail: detail.into(),
                action: action.map(|(l, c)| (self.text(l), c.to_string())),
                zones,
                editable,
                note: if note.is_empty() { String::new() } else { self.text(note) },
                shortcut_label: self.text("menubar.editor.shortcut"),
            },
        );
    }

    /// 켜기 전에 묻는다 (FR-MNB-013, 084). 답은 `consent` 의도로 온다.
    async fn ask(&self, kind: &str, st: &St) {
        let mut body = vec![self.text(&format!("menubar.consent.{kind}.body"))];
        if kind == "manage" {
            body.push(self.text("menubar.consent.manage.os_first"));
            if st.backend.private_api {
                body.push(self.text("menubar.consent.private_api"));
            }
            let other = self
                .ctx
                .blocking(|p| {
                    p.processes.list().is_ok_and(|l| {
                        l.iter().any(|x| x.app_id.as_deref().is_some_and(|a| OTHER_MANAGERS.contains(&a)))
                    })
                })
                .await;
            if other {
                body.push(self.text("menubar.consent.other_manager"));
            }
        }
        self.view(
            VIEW_CONSENT,
            &ConsentVm {
                visible: true,
                kind: kind.into(),
                title: self.text(&format!("menubar.consent.{kind}.title")),
                body,
                accept: self.text(&format!("menubar.consent.{kind}.accept")),
                decline: self.text("menubar.consent.decline"),
                os_settings: self.text("menubar.action.os_settings"),
            },
        );
    }

    async fn on_consent(&self, kind: &str, accept: bool) {
        self.view(VIEW_CONSENT, &ConsentVm::default());
        let key = if kind == "unverified" { "menubar.allow_unverified_os" } else { "menubar.manage_others" };
        if !accept {
            if let Err(e) = self.write(key, "false".into()).await {
                tracing::warn!(error = %e, "설정 저장 실패");
            }
            return;
        }
        let mut st = self.st.lock().await;
        let s = &self.ctx.env.state;
        if kind == "unverified" {
            s.set(MODULE_ID, CONSENT_BUILD, json!(st.backend.os_build));
        } else {
            s.set(MODULE_ID, CONSENT_MANAGE, json!(true));
        }
        self.evaluate(&mut st, true).await;
    }

    // ───────────── 커맨드 ─────────────

    async fn run(&self, inv: Invocation) -> CmdResult {
        match inv.command.as_str() {
            "menubar.widgets.toggle" => {
                let on = !self.cfg.read().own_collapsed;
                self.write("menubar.own.collapsed", on.to_string()).await?;
                Ok(Done::ok().result(json!({ "collapsed": on })))
            }
            "menubar.system.open-settings" => {
                self.ctx.blocking(|p: &Platform| p.menubar.open_os_settings()).await?;
                Ok(Done::ok())
            }
            "menubar.appearance.toggle" => {
                let on = !self.cfg.read().appearance.enabled;
                if on {
                    self.st.lock().await.backend.caps.decorate.clone().require()?;
                }
                self.write("menubar.appearance.enabled", on.to_string()).await?;
                Ok(Done::ok().result(json!({ "enabled": on })))
            }
            "menubar.items.show-all" => {
                let mut st = self.st.lock().await;
                self.quiet(&mut st);
                st.applied = None;
                let (l, s) = (self.ctx.env.ledger.clone(), self.ctx.env.state.clone());
                self.ctx
                    .blocking(move |p| guard::show_all(p.menubar.as_ref(), l.as_ref(), s.as_ref()))
                    .await
                    .map_err(|_| CommandError::failed("menubar.hud.restore_failed"))?;
                self.evaluate(&mut st, false).await;
                Ok(Done::ok().feedback(
                    Feedback::success(ICON, "menubar.hud.shown_all")
                        .with_action("menubar.action.resume", "menubar.items.apply"),
                ))
            }
            "menubar.items.apply" => {
                let mut st = self.st.lock().await;
                self.ctx.env.state.remove(MODULE_ID, guard::HOLD);
                st.failed = false;
                st.applied = None;
                self.evaluate(&mut st, false).await;
                self.require_running(&st)?;
                Ok(Done::ok().feedback(Feedback::success(ICON, "menubar.hud.applied")))
            }
            "menubar.layout.edit" => {
                let mut st = self.st.lock().await;
                st.editor = true;
                if st.state.running() {
                    self.sync(&mut st).await
                } else {
                    self.publish(&mut st).await
                }
                Ok(Done::ok())
            }
            "menubar.hidden.toggle" | "menubar.hidden.show" | "menubar.hidden.hide" => {
                let d = secs(&inv)?;
                let mut st = self.st.lock().await;
                self.require_running(&st)?;
                // 숨기지 못하는 백엔드라도 OS가 가린 항목은 보조 바로 볼 수 있다.
                if self.clipped(&st).is_empty() && !st.bar_visible {
                    st.backend.caps.hide.clone().require()?;
                }
                match inv.command.as_str() {
                    "menubar.hidden.toggle" => self.toggle(&mut st, false).await,
                    "menubar.hidden.show" => self.reveal(&mut st, false, d).await,
                    _ => self.conceal(&mut st).await,
                }
                self.require_running(&st)?;
                Ok(Done::ok().result(json!({ "revealed": self.is_revealed(&st) })))
            }
            "menubar.always-hidden.toggle" => {
                let mut st = self.st.lock().await;
                let hide = st.backend.caps.hide.clone();
                self.require(&st, &hide)?;
                if self.cfg().mode == Mode::Simple {
                    return Err(CommandError::failed("menubar.error.simple_mode"));
                }
                self.toggle(&mut st, true).await;
                Ok(Done::ok().result(json!({ "revealed": self.is_revealed(&st) })))
            }
            "menubar.bar.toggle" => {
                let mut st = self.st.lock().await;
                self.require_running(&st)?;
                st.bar_visible = !st.bar_visible;
                st.bar_always &= st.bar_visible;
                // 메뉴바에서 이미 펼쳤으면 두 곳에 겹쳐 보이지 않게 접는다.
                st.revealed = Revealed::default();
                let d = if st.bar_visible { self.cfg().reveal.rehide_after } else { None };
                self.sync(&mut st).await;
                self.arm_rehide(&mut st, d);
                Ok(Done::ok().result(json!({ "visible": st.bar_visible })))
            }
            "menubar.items.search" => {
                let mut st = self.st.lock().await;
                self.require_running(&st)?;
                st.backend.caps.activate.status().require()?;
                st.search = Search {
                    visible: true,
                    query: inv.str_arg("query").unwrap_or_default().into(),
                    ..Default::default()
                };
                self.sync(&mut st).await;
                Ok(Done::ok().result(json!({ "count": st.search.rows.len() })))
            }
            "menubar.item.activate" => {
                let b = button_from(inv.str_arg("button").unwrap_or_default());
                self.activate(inv.str_arg("item").unwrap_or_default(), b).await
            }
            "menubar.item.set-section" => self.set_section(&inv).await,
            "menubar.item.show" => self.set_override(&inv, true).await,
            "menubar.item.hide" => self.set_override(&inv, false).await,
            "menubar.item.reset" => {
                let mut st = self.st.lock().await;
                let only = match inv.str_arg("item") {
                    Some(raw) => Some(
                        ItemKey::parse(raw)
                            .ok_or_else(|| CommandError::invalid("item", "menubar.error.item_format"))?,
                    ),
                    None => None,
                };
                self.clear_overrides(&mut st, only.as_ref());
                self.sync_if_running(&mut st).await;
                Ok(Done::ok())
            }
            other => Err(CommandError::UnknownCommand(other.into())),
        }
    }

    async fn intent(&self, surface: &str, intent: MenubarIntent) -> Result<(), CommandError> {
        match intent {
            MenubarIntent::Close => {
                let mut st = self.st.lock().await;
                match surface {
                    VIEW_BAR if st.bar_visible => self.conceal_or_close_bar(&mut st).await,
                    VIEW_SEARCH => {
                        st.search.visible = false;
                        self.push_search(&mut st);
                    }
                    VIEW_EDITOR => {
                        st.editor = false;
                        if !st.bar_visible {
                            st.images.clear();
                        }
                    }
                    _ => {}
                }
                Ok(())
            }
            MenubarIntent::Hover { on } => {
                let mut st = self.st.lock().await;
                st.on_bar = on;
                if on {
                    self.pause_rehide(&mut st)
                } else {
                    self.resume_rehide(&mut st)
                }
                Ok(())
            }
            MenubarIntent::Activate { id, button } => self.activate(&id, button_from(&button)).await.map(|_| ()),
            MenubarIntent::Query { text } => {
                let mut st = self.st.lock().await;
                st.search.query = text;
                st.search.selected = 0;
                self.push_search(&mut st);
                Ok(())
            }
            MenubarIntent::Move { delta } => {
                let mut st = self.st.lock().await;
                let n = st.search.rows.len().max(1) as i64;
                st.search.selected = (st.search.selected as i64 + i64::from(delta)).rem_euclid(n) as usize;
                self.push_search(&mut st);
                Ok(())
            }
            MenubarIntent::Submit { button } => {
                let id = {
                    let st = self.st.lock().await;
                    st.search.rows.get(st.search.selected).map(|r| r.id.clone())
                };
                match id {
                    Some(id) => self.activate(&id, button_from(&button)).await.map(|_| ()),
                    None => Ok(()),
                }
            }
            MenubarIntent::Place { id, section, index } => self.place(&id, &section, index as usize).await,
            MenubarIntent::Shortcut { id, chord } => self.shortcut(&id, &chord).await,
            MenubarIntent::Consent { kind, accept } => {
                self.on_consent(&kind, accept).await;
                Ok(())
            }
        }
    }

    async fn conceal_or_close_bar(&self, st: &mut St) {
        st.on_bar = false;
        if st.state.running() {
            self.conceal(st).await;
        } else {
            st.bar_visible = false;
            self.publish(st).await;
        }
    }

    /// 항목을 인자로 채운 프리셋에 단축키를 배정한다 (FR-MNB-054).
    async fn shortcut(&self, id: &str, chord: &str) -> Result<(), CommandError> {
        let (key, title) = {
            let st = self.st.lock().await;
            let i = self.find(&st, id)?;
            // 제목은 바뀌거나 개인 정보일 수 있어 설정 파일에는 앱 이름만 남긴다.
            (i.key.clone(), if i.app_name.is_empty() { i.key.app.clone() } else { i.app_name.clone() })
        };
        let title = self.render(&LocalizedText::new("menubar.preset.title").arg("app", title));
        let mut inv = Invocation::new("settings.preset.bind", Origin::Internal)
            .with_arg("name", x_core::ArgValue::Str(preset_name(&key)))
            .with_arg("title", x_core::ArgValue::Str(title))
            .with_arg("command", x_core::ArgValue::Str("menubar.item.activate".into()))
            .with_arg("args", x_core::ArgValue::Str(json!({ "item": key.to_string() }).to_string()));
        // 비어 있으면 넘기지 않는다: 프리셋과 단축키를 지우라는 뜻이다.
        if !chord.trim().is_empty() {
            inv = inv.with_arg("chord", x_core::ArgValue::Str(chord.trim().into()));
        }
        self.ctx.env.invoker.invoke(inv).await.map(|_| ())
    }
}

/// 항목마다 하나인 프리셋 이름. 커맨드 ID에 쓸 수 있는 글자만 남기고, 겹치지 않게 해시를 붙인다.
pub fn preset_name(key: &ItemKey) -> String {
    let full = key.to_string();
    let slug: String = full.to_ascii_lowercase().chars().filter(char::is_ascii_alphanumeric).collect();
    let tail = &slug[slug.len().saturating_sub(24)..];
    // FNV-1a: 실행마다 같은 값이어야 파일에 적을 수 있다.
    let hash = full.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("menubar-{tail}-{:08x}", hash as u32)
}

fn strip(p: &BarPlan) -> BarPlan {
    BarPlan { layout: None, ..p.clone() }
}

fn wants_always(cfg: &Config, m: ClickMods) -> bool {
    cfg.mode == Mode::Sections
        && match cfg.reveal.always_modifier {
            Modifier::Alt => m.alt,
            Modifier::Shift => m.shift,
            Modifier::None => false,
        }
}

fn pointer_area(areas: &[BarArea]) -> Option<&BarArea> {
    areas.iter().find(|a| a.pointer).or_else(|| areas.first())
}

#[async_trait]
impl ModuleInstance for Instance {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        self.0.run(inv).await
    }

    async fn on_config_changed(&self, config: &toml::Value) -> Result<(), ModuleError> {
        let i = &self.0;
        let new = Config::parse(config);
        let old = std::mem::replace(&mut *i.cfg.write(), new.clone());
        let mut st = i.st.lock().await;
        if new.manage_others && new.show_images && !old.show_images {
            // 그림을 켤 때만 화면 기록 권한을 묻는다 (FR-MNB-088).
            let image = i.ctx.blocking(|p| p.menubar.backend().caps.image).await;
            if let Capability::Blocked { remedy: Remedy::GrantPermission(Permission::ScreenRecording), .. } = image {
                i.ctx
                    .env
                    .shell
                    .request(ShellRequest::RequestPermission { permission: Permission::ScreenRecording.id().into() });
            }
        }
        i.evaluate(&mut st, new.manage_others != old.manage_others || new.allow_unverified != old.allow_unverified)
            .await;
        if new.appearance != old.appearance {
            i.refresh_areas(&mut st).await;
            i.spacing().await;
        }
        Ok(())
    }

    async fn on_intent(&self, surface: &str, intent: Value) {
        let Ok(parsed) = serde_json::from_value::<MenubarIntent>(intent) else {
            tracing::warn!(surface, "메뉴바 의도 해석 실패");
            return;
        };
        if let Err(e) = self.0.intent(surface, parsed).await {
            let i = &self.0;
            i.ctx.env.shell.hud(HudVm {
                kind: HudKind::Error,
                icon: "icon.error".into(),
                text: i.render(&e.message()),
                action: None,
                secondary: None,
                duration_ms: 3000,
                progress: None,
            });
        }
    }

    async fn stop(&self) {
        let i = &self.0;
        let mut st = i.st.lock().await;
        i.quiet(&mut st);
        st.editor = false;
        i.restore(&mut st).await;
        st.state = off("menubar.off.disabled");
        st.snap = BarSnapshot::default();
        st.resolved = Resolved::default();
        i.publish(&mut st).await;
        i.view(VIEW_APPEARANCE, &AppearanceVm::default());
        i.view(VIEW_CONSENT, &ConsentVm::default());
    }

    fn status(&self) -> Value {
        // 제목과 앱 이름은 넣지 않는다 (§12).
        let bus = &self.0.ctx.env.bus;
        json!({
            "state": bus.get("menubar.backend.state"),
            "items": bus.get("menubar.items.count"),
            "hidden": bus.get("menubar.items.hidden-count"),
        })
    }
}
