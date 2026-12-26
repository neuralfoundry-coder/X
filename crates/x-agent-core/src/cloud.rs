//! 라이선스, 업데이트, 동기화의 연결 (specs/11 §4.6, 4.7). 통신은 `x-cloud`, 서명 확인은 `x-license`가 한다.
//!
//! 서버 주소와 공개 키는 빌드할 때 넣는다. 없으면 모두 "서버가 아직 없습니다"로 답하고 아무 데도 연결하지 않는다.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use x_cloud::license::Device;
use x_cloud::sync::{Client, Identity, Peer, SyncState};
use x_cloud::update::{self, Release};
use x_cloud::{NetError, Service};
use x_config::{MergeConflict, PlanItem};
use x_core::store::StateStore;
use x_core::*;
use x_i18n::LocalizedText;
use x_license::{Claims, State, Verifier, effective_now};
use x_viewmodel::*;

use crate::Agent;
use crate::core_views::button;
use crate::rows::{info, literal, press, row, section, toggle};

/// 비밀 저장소의 이름.
pub const TOKEN: &str = "settings.license-token";
pub const IDENTITY: &str = "settings.sync-identity";

pub const UPDATE: &str = "update";
pub const RECOVERY: &str = "sync-recovery";
pub const SYNC_WARN: &str = "sync-folder";

const DAY: u64 = 24 * 3600;
/// 설정을 고친 뒤 이만큼 조용하면 올린다.
const SYNC_DELAY: Duration = Duration::from_secs(5);
const MAX_CONFLICTS: usize = 50;

#[derive(Debug)]
pub struct Cloud {
    pub service: Arc<Service>,
    pub license: Arc<Verifier>,
    pub update: Arc<Verifier>,
    pub compat: Arc<Verifier>,
    /// 꺼져 있으면 모든 기능이 열려 있고 라이선스 화면이 없다 (ADR-014).
    pub(crate) paid_tiers: bool,
    st: Mutex<St>,
    /// 동기화는 한 번에 하나만.
    syncing: tokio::sync::Mutex<()>,
}

#[derive(Debug, Default)]
struct St {
    claims: Option<Claims>,
    state: Option<State>,
    devices: Vec<Device>,
    release: Option<Release>,
    package: Option<PathBuf>,
    checking: bool,
    peers: Vec<Peer>,
    /// 승인을 청한 기기와 맞춰 볼 코드 (기기 ID → 여섯 자리).
    codes: std::collections::BTreeMap<String, String>,
    sync_error: Option<&'static str>,
    pending: bool,
    running: bool,
    /// 마지막으로 맞출 때 겹쳐서 진 값이 있었다. 기록을 모두 되살리면 풀린다.
    conflicted: bool,
    recovery_saved: bool,
    recovery: Option<String>,
    join_code: Option<String>,
    timer: Option<x_core::scheduler::TimerId>,
}

impl Cloud {
    pub(crate) fn new(paid_tiers: bool) -> Self {
        Self {
            paid_tiers,
            service: Default::default(),
            license: Arc::new(Verifier::license()),
            update: Arc::new(Verifier::update()),
            compat: Arc::new(Verifier::compat()),
            st: Default::default(),
            syncing: Default::default(),
        }
    }
}

/// "다음 실행 때"를 고른 업데이트. 종료할 때 같은 파일인지 다시 본다.
#[derive(Serialize, Deserialize)]
struct PendingUpdate {
    path: PathBuf,
    release: Release,
}

/// 새 버전으로 처음 켰을 때 한 번 보여 줄 것 (FR-SET-091).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WhatsNew {
    pub version: String,
    pub notes: String,
}

fn fail(e: &NetError) -> CommandError {
    CommandError::Failed { reason: LocalizedText::new(e.key()) }
}

fn t(a: &Agent, k: &str) -> String {
    a.localizer.text(k)
}

fn get<T: serde::de::DeserializeOwned>(a: &Agent, k: &str) -> Option<T> {
    StateStore::get(a.db.as_ref(), "settings", k).and_then(|v| serde_json::from_value(v).ok())
}

fn put(a: &Agent, k: &str, v: serde_json::Value) {
    StateStore::set(a.db.as_ref(), "settings", k, v);
}

/// 네트워크는 막히는 호출이라 따로 돌린다.
async fn net<T: Send + 'static>(f: impl FnOnce() -> Result<T, NetError> + Send + 'static) -> Result<T, NetError> {
    tokio::task::spawn_blocking(f).await.unwrap_or(Err(NetError::Offline))
}

/// 이 앱을 만든 시각. 빌드가 넣지 않았으면 0이라 영구 라이선스의 업데이트 기한을 막지 않는다.
fn built_at() -> i64 {
    option_env!("X_BUILT_AT").and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// 서버와 다른 기기의 목록에 보일 이름. 컴퓨터 이름에는 사람 이름이 들어 있곤 해서 쓰지 않는다.
fn device_name(a: &Agent) -> String {
    let os = match a.manager.env().platform.os {
        x_pal::OsKind::Macos => "Mac",
        x_pal::OsKind::Windows => "Windows PC",
        x_pal::OsKind::Linux => "Linux PC",
    };
    format!("{os} {}", a.device_id().chars().take(4).collect::<String>())
}

impl Agent {
    #[doc(hidden)]
    pub fn cloud(&self) -> &Cloud {
        &self.cloud
    }

    /// 호환 표를 지금 받는다. 평소에는 하루 한 번의 확인이 부른다.
    #[doc(hidden)]
    pub async fn refresh_compat(self: &Arc<Self>) {
        crate::compat::refresh(self).await;
    }

    fn device_id(&self) -> String {
        get(self, "device_id").unwrap_or_else(|| {
            let id = x_cloud::sync::new_device_id();
            put(self, "device_id", json!(id));
            id
        })
    }

    /// 시계를 뒤로 돌려도 만료를 피할 수 없게 본 적 있는 가장 늦은 시각을 쓴다.
    fn license_now(&self) -> i64 {
        let last = get(self, "last_seen").unwrap_or(0);
        let now = effective_now(unix_now(), last);
        if now > last {
            put(self, "last_seen", json!(now));
        }
        now
    }

    fn token(&self) -> Option<String> {
        let b = self.manager.env().platform.secrets.get(TOKEN).ok().flatten()?;
        String::from_utf8(b).ok()
    }

    /// 저장된 토큰으로 티어를 다시 정한다. 네트워크를 쓰지 않는다.
    pub(crate) fn apply_license(self: &Arc<Self>) {
        let claims = self.token().and_then(|k| match self.cloud.license.claims(&k, &self.device_id()) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(error = ?e, "라이선스 토큰을 쓸 수 없음");
                None
            }
        });
        let state = claims.as_ref().map(|c| c.state(self.license_now(), built_at()));
        let pro = !self.cloud.paid_tiers || state.is_some_and(State::is_pro);
        {
            let mut s = self.cloud.st.lock();
            s.claims = claims;
            s.state = state;
        }
        let changed = self.dispatcher.policy().pro != pro;
        self.dispatcher.set_policy(x_command::Policy { pro });
        let was: bool = get(self, "was_pro").unwrap_or(false);
        if was != pro {
            put(self, "was_pro", json!(pro));
            // 데이터를 지우는 변화는 이때부터 유예 기간을 센다 (FR-SET-095).
            if pro {
                StateStore::remove(self.db.as_ref(), "settings", "pro_lost_at");
            } else {
                // 화면으로 재촉하지 않는다. 멈춘 기능은 라이선스 구획에 있다 (FR-SET-061).
                put(self, "pro_lost_at", json!(unix_now()));
            }
        }
        self.manager.env().bus.set("core.license.pro", json!(pro));
        // 티어 때문에 막힌 규칙을 풀거나, 이제 쓸 수 없는 규칙을 내린다 (FR-CTX-037).
        if let Some(e) = self.context.engine().filter(|_| changed) {
            e.recheck();
        }
        self.settings.refresh(self);
    }

    pub fn is_pro(&self) -> bool {
        !self.cloud.paid_tiers || self.cloud.st.lock().state.is_some_and(State::is_pro)
    }

    /// 시작할 때: 업데이트 뒤 첫 실행, 하루 한 번의 확인. 티어는 모듈보다 먼저 정해 두었다.
    pub(crate) fn start_cloud(self: &Arc<Self>) {
        self.note_update();
        self.manager.env().bus.set("settings.update.available", json!(false));
        publish_state(self);
        let me = Arc::downgrade(self);
        let daily = move || {
            if let Some(a) = me.upgrade() {
                let h = a.handle.clone();
                h.spawn(async move {
                    refresh_license(&a).await;
                    let auto = |k: &str| a.config.get(k).and_then(|v| v.as_bool()).unwrap_or(true);
                    if a.cloud.service.configured() && auto("settings.update.auto_check") {
                        let _ = check_update(&a, false).await;
                    }
                    crate::compat::refresh(&a).await;
                    let _ = sync_now(&a).await;
                });
            }
        };
        daily();
        self.manager.env().scheduler.every(Duration::from_secs(DAY), None, Arc::new(daily));
    }

    /// 새 버전으로 처음 켰는가.
    fn note_update(&self) {
        let now = env!("CARGO_PKG_VERSION");
        let last: Option<String> = get(self, "version");
        if last.as_deref() == Some(now) {
            return;
        }
        put(self, "version", json!(now));
        if last.is_some() {
            let notes = get(self, "pending_notes").unwrap_or_default();
            put(self, "whats_new", json!(WhatsNew { version: now.into(), notes }));
            put(self, "updated_at", json!(unix_now()));
        }
        StateStore::remove(self.db.as_ref(), "settings", "pending_notes");
        StateStore::remove(self.db.as_ref(), "settings", "pending_package");
    }

    pub(crate) fn whats_new(&self) -> Option<WhatsNew> {
        get(self, "whats_new")
    }

    pub(crate) fn seen_whats_new(&self) {
        StateStore::remove(self.db.as_ref(), "settings", "whats_new");
    }

    /// 되돌릴 이전 버전이 있는가 (FR-SET-104).
    pub(crate) fn can_roll_back(&self) -> bool {
        self.previous_app().exists()
    }

    fn previous_app(&self) -> PathBuf {
        self.dirs.data.join("previous/X.app")
    }

    /// "다음 실행 때"를 고른 업데이트를 종료하면서 바꾼다.
    pub(crate) fn install_on_quit(&self) {
        let pending = get::<PendingUpdate>(self, "pending_package");
        StateStore::remove(self.db.as_ref(), "settings", "pending_package");
        let Some(PendingUpdate { path: p, release: r }) = pending else { return };
        // 고른 뒤로 시간이 지났다. 그 사이 파일이 바뀌었거나 이미 더 새 버전이면 설치하지 않는다.
        let newer = update::compare(&r.version, env!("CARGO_PKG_VERSION")) == std::cmp::Ordering::Greater;
        if !newer || !update::intact(&r, &p) {
            tracing::warn!(newer, "받아 둔 업데이트가 확인한 것과 달라 설치하지 않음");
            return;
        }
        if let Err(e) = self.manager.env().platform.host.install_update(&p, &self.previous_app()) {
            tracing::warn!(error = %e, "업데이트를 설치하지 못함");
        }
    }

    /// 설정이 바뀌었다. 조금 기다렸다가 올린다.
    pub(crate) fn sync_soon(self: &Arc<Self>) {
        if !self.sync_on() {
            return;
        }
        let s = &self.manager.env().scheduler;
        let mut st = self.cloud.st.lock();
        st.pending = true;
        if let Some(old) = st.timer.take() {
            s.cancel(old);
        }
        let me = Arc::downgrade(self);
        st.timer = Some(s.after(
            SYNC_DELAY,
            None,
            Arc::new(move || {
                if let Some(a) = me.upgrade() {
                    let h = a.handle.clone();
                    h.spawn(async move { drop(sync_now(&a).await) });
                }
            }),
        ));
        drop(st);
        publish_state(self);
    }

    fn identity(&self) -> Option<Identity> {
        let b = self.manager.env().platform.secrets.get(IDENTITY).ok().flatten()?;
        serde_json::from_slice(&b).ok()
    }

    fn save_identity(&self, i: &Identity) -> Result<(), CommandError> {
        let b = serde_json::to_vec(i).map_err(|_| CommandError::failed("cloud.error.io"))?;
        self.manager.env().platform.secrets.set(IDENTITY, &b).map_err(CommandError::from)
    }

    fn sync_on(&self) -> bool {
        get::<bool>(self, "sync_on").unwrap_or(false) && self.identity().is_some_and(|i| i.joined())
    }
}

// ───────────────────────────── 라이선스 ─────────────────────────────

/// Pro가 아니어서 멈춘 기능의 이름.
pub fn stopped(a: &Agent) -> Vec<String> {
    let os = a.manager.env().platform.os;
    let reg = a.dispatcher.registry();
    let named = |k: &str, n: String| a.localizer.render(&LocalizedText::new(k).arg("name", n));
    let mut out: Vec<String> = Vec::new();
    for e in reg.visible(os) {
        let title = a.localizer.render(&e.spec.title);
        match e.spec.rule_tier {
            _ if e.spec.tier == Tier::Pro => out.push(title),
            Some(Tier::Pro) => out.push(named("license.stopped.in_rules", title)),
            _ => {}
        }
    }
    // 여기부터는 쓰고 있어서 실제로 멈춘 것만 적는다 (FR-SET-095).
    let rules = a.context.engine().map(|e| e.rules()).unwrap_or_default();
    let over = rules.into_iter().filter(|r| r.enabled).skip(x_context::engine::FREE_RULES);
    out.extend(over.map(|r| named("license.stopped.rule", r.name.clone())));
    let profiles = a.context.engine().map(|e| e.profiles()).unwrap_or_default();
    out.extend(
        profiles
            .into_iter()
            .filter(|p| p.set.contains_key("menubar"))
            .map(|p| named("license.stopped.profile", p.name)),
    );
    if a.config.get("launcher.clipboard.retention_days").and_then(|v| v.as_integer()) == Some(0) {
        out.push(t(a, "license.stopped.retention"));
    }
    out.extend(crate::settings_ui::pro_settings_in_use(a).into_iter().map(|n| named("license.stopped.setting", n)));
    out
}

async fn store_token(a: &Arc<Agent>, token: String) -> Result<(), CommandError> {
    // 서버가 준 것도 서명과 기기를 확인하고 나서 저장한다.
    let c = a.cloud.license.claims(&token, &a.device_id());
    c.map_err(|e| CommandError::Failed { reason: LocalizedText::new(reject_key(e)) })?;
    a.manager.env().platform.secrets.set(TOKEN, token.as_bytes()).map_err(CommandError::from)?;
    a.apply_license();
    Ok(())
}

fn reject_key(r: x_license::Reject) -> &'static str {
    match r {
        x_license::Reject::NoKey => "license.error.no_key",
        x_license::Reject::OtherDevice => "license.error.other_device",
        _ => "license.error.invalid",
    }
}

pub async fn activate(a: &Arc<Agent>, key: &str) -> CmdResult {
    let key = key.trim().to_string();
    let token = if x_license::looks_like_token(&key) {
        key
    } else {
        // 답을 확인할 수 없으면 키를 보내지 않는다.
        if !a.cloud.license.configured() {
            return Err(CommandError::failed("license.error.no_key"));
        }
        let (s, id, name) = (a.cloud.service.clone(), a.device_id(), device_name(a));
        net(move || x_cloud::license::activate(&s, &key, &id, &name)).await.map_err(|e| fail(&e))?
    };
    store_token(a, token).await?;
    refresh_devices(a).await;
    a.settings.refresh(a);
    Ok(Done::ok().feedback(Feedback::success("icon.settings", "license.activated")))
}

/// 이 기기의 활성화를 푼다. 서버에 알리지 못하면 자리가 계속 차 있으므로 실패로 둔다.
pub async fn deactivate(a: &Arc<Agent>, device: Option<String>) -> CmdResult {
    let token = a.token().ok_or_else(|| CommandError::failed("license.error.none"))?;
    let me = a.device_id();
    let target = device.unwrap_or_else(|| me.clone());
    let (s, k, d) = (a.cloud.service.clone(), token, target.clone());
    net(move || x_cloud::license::deactivate(&s, &k, &d)).await.map_err(|e| fail(&e))?;
    if target == me {
        a.manager.env().platform.secrets.delete(TOKEN).map_err(CommandError::from)?;
        a.cloud.st.lock().devices.clear();
        a.apply_license();
    } else {
        refresh_devices(a).await;
    }
    a.settings.refresh(a);
    Ok(Done::ok().feedback(Feedback::success("icon.settings", "license.deactivated")))
}

async fn refresh_devices(a: &Arc<Agent>) {
    let Some(k) = a.token() else { return };
    let s = a.cloud.service.clone();
    if let Ok(d) = net(move || x_cloud::license::devices(&s, &k)).await {
        a.cloud.st.lock().devices = d;
    }
}

/// 7일이 지났으면 새 토큰을 받는다. 실패하면 유예 기간 동안 지금 것을 쓴다.
pub async fn refresh_license(a: &Arc<Agent>) {
    // 활성화한 적이 없으면 확인할 것도, 다시 정할 티어도 없다.
    if a.token().is_none() {
        return;
    }
    let due = a.cloud.st.lock().claims.as_ref().is_some_and(|c| c.needs_refresh(unix_now()));
    if let (true, Some(k)) = (due, a.token()) {
        let s = a.cloud.service.clone();
        match net(move || x_cloud::license::refresh(&s, &k)).await {
            Ok(new) => drop(store_token(a, new).await),
            Err(e) => tracing::info!(error = e.key(), "라이선스 갱신을 미룸"),
        }
    }
    a.apply_license();
}

pub fn license_sections(a: &Agent) -> Vec<SettingSectionVm> {
    let s = a.cloud.st.lock();
    let state = match s.state {
        None | Some(State::None) => "free",
        Some(State::Active) => "active",
        Some(State::Grace) => "grace",
        Some(State::Expired) => "expired",
        Some(State::VersionTooNew) => "too_new",
    };
    let pro = s.state.is_some_and(State::is_pro);
    let mut rows = vec![info(t(a, "license.tier"), t(a, &format!("license.state.{state}")))];
    if s.claims.is_some() {
        rows.push(row(
            "",
            t(a, "license.deactivate"),
            t(a, "license.deactivate_desc"),
            ControlVm::Button {
                label: t(a, "license.deactivate"),
                command: Some("settings.license.deactivate".into()),
                args_json: "{}".into(),
                destructive: true,
            },
        ));
    } else {
        rows.push(row(
            "license-key",
            t(a, "license.key"),
            t(a, "license.key_desc"),
            ControlVm::Text { value: String::new() },
        ));
    }
    let mut out = vec![section("", rows)];
    if !s.devices.is_empty() {
        let me: Option<String> = get(a, "device_id");
        let rows = s
            .devices
            .iter()
            .map(|d| {
                if me.as_ref() == Some(&d.id) {
                    return info(&d.name, t(a, "license.this_device"));
                }
                press(format!("license-device:{}", d.id), &d.name, "", t(a, "license.release"))
            })
            .collect();
        out.push(section(t(a, "license.devices"), rows));
    }
    drop(s);
    let feature = t(a, if pro { "license.on" } else { "license.off" });
    out.push(section(t(a, "license.features"), stopped(a).into_iter().map(|n| info(n, &feature)).collect()));
    out
}

// ───────────────────────────── 업데이트 ─────────────────────────────

fn channel(a: &Agent) -> String {
    let v = a.config.get("settings.update.channel").and_then(|v| v.as_str().map(String::from));
    v.filter(|c| c == "beta").unwrap_or_else(|| "stable".into())
}

/// 새 버전을 찾는다. 있으면 알리고, 설정에 따라 미리 받아 둔다.
pub async fn check_update(a: &Arc<Agent>, by_user: bool) -> CmdResult {
    if std::mem::replace(&mut a.cloud.st.lock().checking, true) {
        return Err(CommandError::Ignored);
    }
    let r = find_update(a).await;
    a.cloud.st.lock().checking = false;
    let found = r.map_err(|e| fail(&e))?;
    put(a, "update_checked", json!(unix_now()));
    a.manager.env().bus.set("settings.update.available", json!(found.is_some()));
    let Some(r) = found else {
        a.settings.refresh(a);
        return Ok(Done::ok()
            .feedback(Feedback::success("icon.settings", "update.latest"))
            .result(json!({ "available": null })));
    };
    a.cloud.st.lock().release = Some(r.clone());
    let auto = a.config.get("settings.update.auto_download").and_then(|v| v.as_bool()).unwrap_or(true);
    if auto && let Err(e) = download(a, &r, &Default::default()).await {
        tracing::info!(error = e.key(), "업데이트를 미리 받지 못함");
    }
    if by_user {
        show_update(a);
    }
    a.status.publish(a);
    a.settings.refresh(a);
    Ok(Done::ok().result(json!({ "available": r.version })))
}

async fn find_update(a: &Arc<Agent>) -> Result<Option<Release>, NetError> {
    let (s, v, ch) = (a.cloud.service.clone(), a.cloud.update.clone(), channel(a));
    let key = format!("update_issued_{ch}");
    let last = get(a, &key).unwrap_or(0);
    let (found, at) = net(move || update::check(&s, &v, &ch, env!("CARGO_PKG_VERSION"), last)).await?;
    put(a, &key, json!(at));
    let os = a.manager.env().platform.host.os_version();
    // 이 OS에서 돌지 않는 버전은 권하지 않는다.
    Ok(found.filter(|r| {
        r.min_os.is_empty() || os.is_none_or(|o| update::compare(&o, &r.min_os) != std::cmp::Ordering::Less)
    }))
}

async fn download(a: &Arc<Agent>, r: &Release, p: &x_core::Progress) -> Result<PathBuf, NetError> {
    let (s, r2, dir, p) = (a.cloud.service.clone(), r.clone(), a.dirs.cache.join("updates"), p.clone());
    let path = net(move || {
        update::fetch(&s, &r2, &dir, |f| {
            p.report(Some(f as f32), None);
            !p.is_cancelled()
        })
    })
    .await?;
    a.cloud.st.lock().package = Some(path.clone());
    Ok(path)
}

fn notes(a: &Agent, r: &Release) -> String {
    let lang = a.localizer.lang().code();
    r.notes.get(lang).or_else(|| r.notes.get("en")).cloned().unwrap_or_default()
}

pub fn show_update(a: &Agent) {
    let Some(r) = a.cloud.st.lock().release.clone() else { return };
    a.views.show_sheet(
        a,
        SheetVm {
            id: UPDATE.into(),
            visible: true,
            title: a.localizer.render(&LocalizedText::new("update.found").arg("version", &r.version)),
            text: t(a, "update.text"),
            code: Some(notes(a, &r)),
            buttons: vec![
                button(a, "cancel", ButtonStyle::Cancel),
                button(a, "next_launch", ButtonStyle::Normal),
                button(a, "restart_now", ButtonStyle::Primary),
            ],
            ..Default::default()
        },
    );
}

/// 받아 둔 것을 설치하고 다시 시작한다. `later`면 종료할 때 바꾼다.
pub async fn install_update(a: &Arc<Agent>, later: bool, p: &x_core::Progress) -> CmdResult {
    let r = a.cloud.st.lock().release.clone().ok_or_else(|| CommandError::failed("update.none"))?;
    let path = download(a, &r, p).await.map_err(|e| match e {
        NetError::Cancelled => CommandError::Cancelled,
        e => fail(&e),
    })?;
    put(a, "pending_notes", json!(notes(a, &r)));
    if later {
        put(a, "pending_package", json!(PendingUpdate { path, release: r }));
        return Ok(Done::ok().feedback(Feedback::info("icon.settings", "update.later")));
    }
    let (host, keep) = (a.manager.env().platform.host.clone(), a.previous_app());
    let done = tokio::task::spawn_blocking(move || host.install_update(&path, &keep)).await;
    done.map_err(|_| CommandError::failed("cloud.error.io"))?.map_err(CommandError::from)?;
    a.shell.request(ShellRequest::Restart);
    Ok(Done::ok())
}

/// 이전 버전으로 되돌리고 다시 시작한다 (FR-SET-104).
pub fn roll_back(a: &Agent) -> CmdResult {
    a.manager.env().platform.host.restore_previous(&a.previous_app()).map_err(CommandError::from)?;
    crate::launch::clear_crashes(&a.dirs.data);
    a.shell.request(ShellRequest::Restart);
    Ok(Done::ok())
}

pub fn update_sections(a: &Agent) -> Vec<SettingSectionVm> {
    let run =
        |id: &str, label: &str, desc: String, b: &str| crate::rows::run(id, json!({}), t(a, label), desc, t(a, b));
    let mut rows = vec![info(t(a, "update.current"), env!("CARGO_PKG_VERSION"))];
    let checked = get(a, "update_checked").map(|ts| crate::data::ago(a, ts)).unwrap_or_else(|| t(a, "update.never"));
    let release = a.cloud.st.lock().release.clone();
    match release {
        Some(r) => rows.push(run("settings.update.install", "update.available", r.version, "update.show")),
        None if a.cloud.service.configured() => {
            rows.push(run("settings.update.check", "update.checked", checked, "update.check"))
        }
        None => rows.push(info(t(a, "update.checked"), t(a, "cloud.error.not_configured"))),
    }
    if a.can_roll_back() {
        rows.push(run("settings.update.rollback", "update.previous", String::new(), "update.rollback"));
    }
    vec![section("", rows)]
}

// ───────────────────────────── 동기화 ─────────────────────────────

fn paused(a: &Agent) -> bool {
    get::<i64>(a, "sync_paused_until").is_some_and(|u| u == i64::MAX || u > unix_now())
}

/// 잠시 멈추거나 다시 켠다. `secs`가 없으면 다시 켤 때까지.
pub fn pause_sync(a: &Arc<Agent>, secs: Option<i64>) -> CmdResult {
    let on = paused(a);
    if on {
        StateStore::remove(a.db.as_ref(), "settings", "sync_paused_until");
        a.sync_soon();
    } else {
        put(a, "sync_paused_until", json!(secs.map_or(i64::MAX, |s| unix_now() + s)));
    }
    publish_state(a);
    a.settings.refresh(a);
    Ok(Done::ok().feedback(Feedback::info("icon.settings", if on { "sync.resumed" } else { "sync.paused" })))
}

fn publish_state(a: &Agent) {
    let st = a.cloud.st.lock();
    let v = match () {
        () if !a.sync_on() => "off",
        () if paused(a) => "paused",
        () if st.running => "syncing",
        () if st.sync_error.is_some() => "error",
        () if st.pending => "pending",
        () if st.conflicted => "conflict",
        () => "idle",
    };
    a.manager.env().bus.set("settings.sync.state", json!(v));
}

/// 서버와 맞춘다. 겹친 자리는 나중 것이 이기고 기록에 남는다 (FR-SET-082).
pub async fn sync_now(a: &Arc<Agent>) -> CmdResult {
    if !a.sync_on() {
        return Err(CommandError::failed("sync.error.off"));
    }
    if paused(a) {
        return Err(CommandError::failed("sync.error.paused"));
    }
    if !a.is_pro() {
        return Err(CommandError::ProRequired);
    }
    let _one = a.cloud.syncing.lock().await;
    a.cloud.st.lock().running = true;
    publish_state(a);
    let r = sync_once(a).await;
    {
        let mut st = a.cloud.st.lock();
        st.running = false;
        if let Ok(n) = &r {
            st.conflicted = *n > 0;
        }
        st.sync_error = match &r {
            Ok(_) => None,
            Err(e) => Some(e.key()),
        };
        st.pending = r.is_err();
    }
    publish_state(a);
    a.settings.refresh(a);
    let n = r.map_err(|e| fail(&e))?;
    let text = LocalizedText::new("sync.done").arg("n", n);
    Ok(Done::ok().feedback(Feedback::success("icon.settings", text)).result(json!({ "conflicts": n })))
}

async fn sync_once(a: &Arc<Agent>) -> Result<usize, NetError> {
    let (mut me, token) = (a.identity().ok_or(NetError::Untrusted)?, a.token().ok_or(NetError::Untrusted)?);
    let st: SyncState = get(a, "sync_base").unwrap_or_default();
    let dir = a.dirs.config.clone();
    let io = |e: std::io::Error| NetError::Io(e.kind().to_string());
    let local = x_config::read_set(&dir).map_err(io)?;
    let (s, before) = (a.cloud.service.clone(), local.clone());
    // 다른 기기가 마스터 키를 바꿨으면 먼저 받아 저장한다.
    let (me, peers) = net({
        let (s, token) = (s.clone(), token.clone());
        move || {
            let c = Client { service: &s, bearer: &token };
            c.catch_up(&mut me)?;
            let peers = c.devices(&mut me).ok();
            Ok((me, peers))
        }
    })
    .await?;
    a.save_identity(&me).map_err(|_| NetError::Io("identity".into()))?;
    let out = net(move || {
        let c = Client { service: &s, bearer: &token };
        c.sync(&me, &st, &local, |n| {
            let m = std::fs::metadata(dir.join(n)).and_then(|m| m.modified()).ok();
            m.and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
        })
    })
    .await?;
    if let Some(p) = peers {
        a.cloud.st.lock().peers = p;
    }
    if !out.write.is_empty() {
        // 통신하는 동안 사용자가 고쳤으면 덮어쓰지 않고 다음 번에 다시 맞춘다.
        if x_config::read_set(&a.dirs.config).map_err(io)? != before {
            a.sync_soon();
            return Ok(0);
        }
        let r = a.config.apply_files(&out.write, "sync").map_err(|_| NetError::Io("write".into()))?;
        put(a, "sync_base", json!(out.state));
        a.on_config_change(crate::import::everything(a, r.0)).await;
    } else {
        put(a, "sync_base", json!(out.state));
    }
    put(a, "synced_at", json!(unix_now()));
    let n = out.conflicts.len();
    if n > 0 {
        let mut log: Vec<MergeConflict> = get(a, "sync_conflicts").unwrap_or_default();
        log.splice(0..0, out.conflicts);
        log.truncate(MAX_CONFLICTS);
        put(a, "sync_conflicts", json!(log));
    }
    Ok(n)
}

pub fn sync_sections(a: &Agent) -> Vec<SettingSectionVm> {
    let on = a.sync_on();
    let st = a.cloud.st.lock();
    let mut rows = vec![
        info(t(a, "sync.uploads"), t(a, "sync.uploads_value")),
        info(t(a, "sync.stays"), t(a, "sync.stays_value")),
    ];
    let blocked = if !a.cloud.service.configured() {
        Some(t(a, "cloud.error.not_configured"))
    } else if a.cloud.paid_tiers && !st.state.is_some_and(State::is_pro) {
        Some(t(a, "sync.needs_pro"))
    } else {
        None
    };
    let mut out = Vec::new();
    let act = |k: &str| {
        press(
            format!("sync.{k}"),
            t(a, &format!("sync.{k}")),
            t(a, &format!("sync.{k}_desc")),
            t(a, &format!("sync.{k}_go")),
        )
    };
    if on {
        let last = get(a, "synced_at").map(|ts| crate::data::ago(a, ts)).unwrap_or_else(|| t(a, "update.never"));
        rows.push(SettingRowVm { error: st.sync_error.map(|e| t(a, e)), ..info(t(a, "sync.last"), last) });
        rows.push(info(t(a, "sync.pending"), if st.pending { "1+" } else { "0" }));
        rows.push(crate::rows::run("settings.sync.now", json!({}), t(a, "sync.now"), "", t(a, "sync.now")));
        let p = paused(a);
        let label = t(a, if p { "sync.resume" } else { "sync.pause" });
        rows.push(crate::rows::run("settings.sync.pause", json!({}), &label, "", label.clone()));
        rows.extend([act("renew"), act("off"), act("delete")]);
    } else {
        rows.extend([act("create"), act("request")]);
        rows.push(row(
            "sync.recovery",
            t(a, "sync.recovery"),
            t(a, "sync.recovery_desc"),
            ControlVm::Text { value: String::new() },
        ));
        if a.identity().is_some_and(|i| i.joining()) {
            let mut r = act("finish");
            if let Some(code) = &st.join_code {
                r.description = a.localizer.render(&LocalizedText::new("sync.same_code").arg("code", code.clone()));
                r.control = press("", "", "", t(a, "sync.same_code_go")).control;
            }
            rows.push(r);
        }
    }
    if let Some(why) = blocked {
        for r in rows.iter_mut().filter(|r| r.key.starts_with("sync.")) {
            r.disabled_reason = Some(why.clone());
            r.pro = true;
        }
    }
    out.push(section(t(a, "sync.title"), rows));
    if on && !st.peers.is_empty() {
        let me = get::<String>(a, "device_id").unwrap_or_default();
        let mut rows = Vec::new();
        for d in &st.peers {
            if d.id == me {
                rows.push(info(&d.name, t(a, "license.this_device")));
                continue;
            }
            if !d.approved {
                // 코드를 보인 뒤에만 승인할 수 있다.
                let (desc, go) = match st.codes.get(&d.id) {
                    Some(c) => (LocalizedText::new("sync.approve_desc").arg("code", c.clone()), "sync.approve"),
                    None => (LocalizedText::new("sync.check_desc"), "sync.check"),
                };
                rows.push(press(format!("sync.approve:{}", d.id), &d.name, a.localizer.render(&desc), t(a, go)));
            }
            rows.push(press(format!("sync.remove:{}", d.id), &d.name, t(a, "sync.remove_desc"), t(a, "sync.remove")));
        }
        out.push(section(t(a, "license.devices"), rows));
    }
    drop(st);
    let log: Vec<MergeConflict> = get(a, "sync_conflicts").unwrap_or_default();
    if !log.is_empty() {
        let show = |v: &Option<toml::Value>| v.as_ref().map_or(t(a, "sync.absent"), |v| v.to_string());
        let rows = log
            .iter()
            .enumerate()
            .map(|(n, c)| {
                let (kept, lost) = (show(&c.kept), show(&c.lost));
                let d =
                    a.localizer.render(&LocalizedText::new("sync.conflict_desc").arg("kept", kept).arg("lost", lost));
                press(
                    format!("sync.conflict:{n}"),
                    format!("{} {}", c.file, x_config::show(&c.addr)),
                    d,
                    t(a, "sync.use_lost"),
                )
            })
            .collect();
        out.push(section(t(a, "sync.conflicts"), rows));
    }
    out
}

/// 동기화와 라이선스 화면의 줄. 다른 줄이면 `false`.
pub async fn set_value(a: &Arc<Agent>, key: &str, v: &str) -> bool {
    let text = literal(v).and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
    let r = if key == "license-key" {
        // 활동 기록에 남지 않게 민감한 인자로 커맨드를 부른다.
        let _ = a.invoke_async("settings.license.activate", json!({ "key": text }), Origin::Settings, true).await;
        return true;
    } else if let Some(d) = key.strip_prefix("license-device:") {
        deactivate(a, Some(d.into())).await.map(drop)
    } else if let Some(k) = key.strip_prefix("sync.") {
        sync_action(a, k, &text).await
    } else {
        return false;
    };
    if let Err(e) = r {
        a.hud.show(&Feedback::warning("icon.warning", e.message()));
    }
    publish_state(a);
    a.settings.refresh(a);
    true
}

async fn sync_action(a: &Arc<Agent>, what: &str, text: &str) -> Result<(), CommandError> {
    if let Some(n) = what.strip_prefix("conflict:").and_then(|n| n.parse::<usize>().ok()) {
        return use_lost(a, n).await;
    }
    if what == "off" {
        // 기기의 설정과 서버의 데이터는 그대로 둔다 (FR-SET-083).
        put(a, "sync_on", json!(false));
        return Ok(());
    }
    if !a.is_pro() {
        return Err(CommandError::ProRequired);
    }
    let token = a.token().ok_or_else(|| CommandError::failed("license.error.none"))?;
    if matches!(what, "create" | "request" | "recovery")
        && crate::data::managed_elsewhere(&a.dirs.config)
        && !get::<bool>(a, "sync_folder_ok").unwrap_or(false)
    {
        // 두 방식이 서로의 변경을 덮어쓸 수 있다 (FR-SET-084).
        a.views.show_sheet(
            a,
            SheetVm {
                id: SYNC_WARN.into(),
                visible: true,
                title: t(a, "sync.folder_title"),
                text: t(a, "sync.folder_text"),
                buttons: vec![
                    button(a, "cancel", ButtonStyle::Cancel),
                    button(a, "continue", ButtonStyle::Destructive),
                ],
                ..Default::default()
            },
        );
        return Ok(());
    }
    // 맞추는 일과 겹치면 서로의 기기 키를 덮어쓴다.
    let one = a.cloud.syncing.lock().await;
    let mut me = a.identity().unwrap_or_else(|| Identity::new(&a.device_id(), &device_name(a)));
    let (s, op, arg) = (a.cloud.service.clone(), what.to_string(), text.to_string());
    if op == "finish" && a.cloud.st.lock().join_code.is_none() {
        // 상대의 값을 저장한 뒤에 이쪽 난수를 밝힌다.
        let (s, token) = (s.clone(), token.clone());
        let pinned;
        (me, pinned) = net(move || {
            let p = Client { service: &s, bearer: &token }.pin_offer(&mut me)?;
            Ok((me, p))
        })
        .await
        .map_err(|e| fail(&e))?;
        a.save_identity(&me)?;
        if !pinned {
            return Err(CommandError::failed("sync.error.waiting"));
        }
    }
    let shown = match op.split_once(':') {
        Some((_, id)) => a.cloud.st.lock().codes.contains_key(id),
        None => a.cloud.st.lock().join_code.is_some(),
    };
    let seen = get::<SyncState>(a, "sync_base").unwrap_or_default().rev;
    enum Out {
        Recovery(String),
        Requested,
        Code(String),
        PeerCode(String, Option<String>),
        Approved(String),
        Refused(String),
        Joined(bool),
        Deleted,
    }
    let (me, out, peers) = net(move || {
        let c = Client { service: &s, bearer: &token };
        let out = match op.split_once(':').unwrap_or((&op, "")) {
            ("create", _) => Out::Recovery(c.create(&mut me)?),
            ("renew", _) => Out::Recovery(c.renew_recovery(&mut me)?),
            ("recovery", _) => {
                c.join_with_recovery(&mut me, &arg)?;
                Out::Joined(true)
            }
            ("request", _) => {
                c.request_join(&mut me)?;
                Out::Requested
            }
            ("finish", _) if !shown => Out::Code(c.join_code(&mut me)?),
            ("finish", _) => Out::Joined(c.finish_join(&mut me)?),
            ("approve", id) if !shown => Out::PeerCode(id.into(), c.check_request(&mut me, id)?),
            // 거절하면 붙잡아 둔 값도 버려야 하므로 결과를 나중에 본다.
            ("approve", id) => match c.approve(&mut me, id) {
                Ok(()) => Out::Approved(id.into()),
                Err(NetError::Untrusted) => Out::Refused(id.into()),
                Err(e) => return Err(e),
            },
            // 뺀 기기가 가진 키를 못 쓰게 한다. 복구 키도 새로 나온다.
            ("remove", id) => Out::Recovery(c.remove_device(&mut me, id, seen)?),
            ("delete", _) => {
                c.delete_all()?;
                Out::Deleted
            }
            _ => return Err(NetError::BadResponse),
        };
        let peers = c.devices(&mut me).unwrap_or_default();
        Ok((me, out, peers))
    })
    .await
    .map_err(|e| fail(&e))?;
    // 복구 키를 보이는 것이 먼저다. 저장에 실패해도 그 키로 되돌아올 수 있어야 한다.
    let saved = a.save_identity(&me);
    if !matches!(out, Out::Recovery(_)) {
        saved.clone()?;
    }
    drop(one);
    a.cloud.st.lock().peers = peers;
    match out {
        Out::Recovery(key) => {
            put(a, "sync_on", json!(true));
            {
                let mut st = a.cloud.st.lock();
                st.recovery = Some(key);
                st.recovery_saved = false;
            }
            show_recovery(a);
            saved?;
        }
        Out::Requested => a.cloud.st.lock().join_code = None,
        Out::Code(code) => a.cloud.st.lock().join_code = Some(code),
        Out::PeerCode(id, Some(code)) => drop(a.cloud.st.lock().codes.insert(id, code)),
        Out::PeerCode(_, None) => return Err(CommandError::failed("sync.error.waiting_code")),
        Out::Approved(id) => drop(a.cloud.st.lock().codes.remove(&id)),
        Out::Refused(id) => {
            a.cloud.st.lock().codes.remove(&id);
            return Err(fail(&NetError::Untrusted));
        }
        Out::Joined(false) => return Err(CommandError::failed("sync.error.waiting")),
        Out::Joined(true) => {
            put(a, "sync_on", json!(true));
            a.cloud.st.lock().join_code = None;
            sync_now(a).await?;
        }
        Out::Deleted => {
            put(a, "sync_on", json!(false));
            StateStore::remove(a.db.as_ref(), "settings", "sync_base");
            let _ = a.manager.env().platform.secrets.delete(IDENTITY);
        }
    }
    Ok(())
}

/// 복구 키는 이 화면에서 한 번만 보인다. 보관했다고 답해야 닫힌다 (FR-SET-079).
fn show_recovery(a: &Agent) {
    let st = a.cloud.st.lock();
    let Some(key) = st.recovery.clone() else { return };
    let saved = st.recovery_saved;
    drop(st);
    a.views.show_sheet(
        a,
        SheetVm {
            id: RECOVERY.into(),
            visible: true,
            title: t(a, "sync.recovery_title"),
            text: t(a, "sync.recovery_text"),
            code: Some(key),
            sections: vec![section("", vec![toggle("saved", t(a, "sync.recovery_saved"), "", saved)])],
            buttons: vec![SheetButtonVm { enabled: saved, ..button(a, "done", ButtonStyle::Primary) }],
            ..Default::default()
        },
    );
}

pub fn sheet_value(a: &Agent, id: &str, key: &str, v: &str) {
    if (id, key) == (RECOVERY, "saved") {
        a.cloud.st.lock().recovery_saved = v.trim() == "true";
        show_recovery(a);
    }
}

pub async fn sheet_button(a: &Arc<Agent>, id: &str, b: &str) {
    match (id, b) {
        (UPDATE, "restart_now" | "next_launch") => {
            a.views.close_sheet(a, id);
            let args = json!({ "later": b == "next_launch" });
            a.invoke("settings.update.install", args, Origin::Palette, true);
        }
        (RECOVERY, _) if !a.cloud.st.lock().recovery_saved => show_recovery(a),
        (RECOVERY, _) => {
            a.cloud.st.lock().recovery = None;
            a.views.close_sheet(a, id);
            let _ = sync_now(a).await;
        }
        (SYNC_WARN, "continue") => {
            put(a, "sync_folder_ok", json!(true));
            a.views.close_sheet(a, id);
        }
        _ => a.views.close_sheet(a, id),
    }
}

/// 진 값을 되살린다.
async fn use_lost(a: &Arc<Agent>, n: usize) -> Result<(), CommandError> {
    let mut log: Vec<MergeConflict> = get(a, "sync_conflicts").unwrap_or_default();
    if n >= log.len() {
        return Ok(());
    }
    let c = log.remove(n);
    if let Some(value) = c.lost {
        let item = PlanItem { file: c.file, addr: c.addr, value, current: c.kept };
        let r = a.config.apply_plan(&[item], "sync").map_err(|e| CommandError::Failed { reason: e.message() })?;
        a.on_config_change(crate::import::everything(a, r.0)).await;
    }
    a.cloud.st.lock().conflicted &= !log.is_empty();
    put(a, "sync_conflicts", json!(log));
    Ok(())
}
