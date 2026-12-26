//! 동작 중인 모듈: 선택, 찍기, 캡처 후 동작.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use x_core::scheduler::TimerId;
use x_core::{CmdResult, CommandError, Done, Feedback, Invocation, ModuleContext, ModuleError, ModuleInstance, Origin};
use x_i18n::LocalizedText;
use x_ipc::launch::SharedLauncher;
use x_ipc::media::{self, MediaError, Picture};
use x_pal::{
    CaptureOptions, CaptureTarget, CaptureWindow, ClipContent, Display, DisplayId, PalError, Permission, PixelImage,
    Platform, Point, RectF, SystemEvent, TextSpec,
};
use x_viewmodel::capture::*;
use x_viewmodel::capture_select::{ColorFormat, Mode, Outcome, Ratio, SelectDisplay, SelectInit, SelectWindow};
use x_viewmodel::frames::{self, FrameHandle};
use x_viewmodel::{ActionVm, HudKind, HudVm, ShellRequest};

use crate::annot::Doc;
use crate::config::{After, CaptureConfig, Snap};
use crate::draw::{self, TextRenderer};
use crate::editor::Editor;
use crate::history::{History, NewCapture};
use crate::image::{self, Format};
use crate::name::{self, NameParts};
use crate::recorder::RecState;
use crate::stitch::{Step, Stitcher};
use crate::uploader::UploadJob;
use crate::{MODULE_ID, PINS_KEY, RECORDING_KEY};

const LAST_AREA: &str = "last_area";
const ALLOWED: &str = "external_allowed";

/// 허용 기록에 적는 외부 표면의 이름. 사용자의 표면이면 `None`.
fn external(origin: &Origin) -> Option<String> {
    match origin {
        Origin::Cli => Some("cli".into()),
        Origin::Extension(id) => Some(format!("extension:{id}")),
        Origin::Url(from) => Some(format!("url:{from}")),
        _ => None,
    }
}

/// 이 출처에 준 허용을 거둔다. 같은 ID의 확장이 다른 코드로 바뀌었을 때 물려받지 않게 한다.
pub fn forget_external(state: &dyn x_core::store::StateStore, origin: &Origin) {
    let allowed: Vec<String> =
        state.get(MODULE_ID, ALLOWED).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    let who = external(origin);
    let left: Vec<&String> = allowed.iter().filter(|a| Some(*a) != who.as_ref()).collect();
    if left.len() < allowed.len() {
        state.set(MODULE_ID, ALLOWED, json!(left));
    }
}
const EXPLAINED: &str = "permission_explained";
const HINTS: &str = "hint_count";
const SEQ: &str = "sequence";
pub(crate) const TOOLS_KEY: &str = "tools";
pub(crate) const COLORS: &str = "colors";
/// 묻는 창을 이만큼 내버려 두면 거절로 본다.
const ASK_TIMEOUT: Duration = Duration::from_secs(120);
const INDEX_DELAY: Duration = Duration::from_secs(5);
const MAINTAIN_EVERY: Duration = Duration::from_secs(24 * 3600);
const SCROLL_TICK: Duration = Duration::from_millis(250);

// ───────────────────────────── 상태 ─────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Purpose {
    Shot { after: Option<Vec<After>>, delay: u32 },
    Text,
    Pin,
    Scroll { manual: bool },
    Color { format: ColorFormat },
    Ruler,
    Record { gif: Option<bool> },
}

type Reply = oneshot::Sender<Result<Value, CommandError>>;

struct Session {
    id: u64,
    command: String,
    purpose: Purpose,
    mode: Mode,
    /// 화면 멈춤 방식일 때 디스플레이별로 먼저 찍은 이미지.
    frozen: HashMap<String, Arc<PixelImage>>,
    images: Vec<FrameHandle>,
    windows: Vec<CaptureWindow>,
    displays: Vec<Display>,
    external: bool,
    /// 결과를 기다리는 외부 호출.
    reply: Option<Reply>,
}

/// 찍은 한 장과 그 출처.
#[derive(Clone, Debug, Default)]
pub(crate) struct Shot {
    pub mode: &'static str,
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    /// 찍은 자리 (전역 논리 좌표).
    pub area: Option<RectVm>,
    pub video: bool,
}

impl Shot {
    pub fn of(mode: &'static str, w: Option<&CaptureWindow>, area: Option<RectVm>) -> Self {
        Self {
            mode,
            app_id: w.map(|w| w.app_id.clone()).unwrap_or_default(),
            app_name: w.map(|w| w.app_name.clone()).unwrap_or_default(),
            title: w.map(|w| w.title.clone()).unwrap_or_default(),
            area,
            video: false,
        }
    }
}

/// 기록을 끈 동안의 캡처. 썸네일·편집기·마지막 캡처가 쓰는 동안만 메모리에 둔다.
pub(crate) struct Mem {
    pub image: Arc<PixelImage>,
    pub doc: Doc,
    pub shot: Shot,
}

pub(crate) struct Thumb {
    pub id: i64,
    pub image: FrameHandle,
    pub label: String,
    pub file: Option<PathBuf>,
    /// 내용이 바뀔 때마다 는다. 끌어낼 파일을 만드는 사이에 고쳤는지 본다.
    pub rev: u64,
    pub dragging: bool,
    pub video: bool,
    pub timer: Option<TimerId>,
}

/// 끌어내기용으로 X가 만든 평문 사본.
pub(crate) struct DragFile {
    pub capture: i64,
    pub path: PathBuf,
    /// 끌고 있는 동안에는 지우지 않는다.
    pub dragging: bool,
    /// 받은 앱이 다 읽었을 만큼 지나면 지운다.
    pub timer: Option<TimerId>,
}

pub(crate) struct Pin {
    pub id: i64,
    /// 기록 ID. 지워졌을 수 있다.
    pub capture: Option<i64>,
    pub image: Arc<PixelImage>,
    pub frame_handle: FrameHandle,
    pub frame: RectVm,
    pub opacity: f64,
    pub click_through: bool,
    /// 저장된 이미지 이름.
    pub file: Option<String>,
    /// 셸이 알려 준 OS 창 번호.
    pub window: Option<u32>,
}

#[derive(Default)]
pub(crate) struct HistoryView {
    pub open: bool,
    pub query: String,
    pub app: String,
    pub mode: String,
    pub date: String,
    pub shown: usize,
    pub images: HashMap<i64, FrameHandle>,
}

#[derive(Default)]
pub(crate) struct State {
    next: u64,
    /// 입력 관찰 구독은 해제할 수 없어 모듈마다 한 번만 한다.
    pub observing: bool,
    session: Option<Session>,
    /// 카운트다운: (번호, 커맨드, 취소 신호)
    countdown: Option<(u64, String, oneshot::Sender<()>)>,
    ask: Option<oneshot::Sender<String>>,
    scroll_stop: bool,
    scrolling: bool,
    pub mem: HashMap<i64, Mem>,
    pub last: Option<i64>,
    /// 마지막으로 저장한 파일. 기록이 꺼져 있어도 "파일 위치 열기"가 된다.
    pub files: HashMap<i64, PathBuf>,
    pub thumbs: VecDeque<Thumb>,
    pub drags: Vec<DragFile>,
    /// 기록에 적지 못한 주석. 잃으면 가리지 않은 원본이 나간다.
    pub unsaved: HashMap<i64, Doc>,
    pub pins: Vec<Pin>,
    pub editor: Option<Editor>,
    pub history: HistoryView,
    pub rec: RecState,
    pub job: Option<UploadJob>,
    pub code: Option<String>,
    indexing: bool,
    /// 하루에 한 번 하는 기록 정리.
    daily: Option<TimerId>,
    /// 화면이 잠겨 있다.
    pub locked: bool,
}

/// OS 글꼴로 그린 글자. 같은 글자를 다시 그리지 않는다.
struct TextCache {
    platform: Platform,
    cache: Mutex<HashMap<String, Arc<PixelImage>>>,
}

impl TextRenderer for TextCache {
    fn text(&self, s: &TextSpec) -> Option<Arc<PixelImage>> {
        let key = format!("{s:?}");
        if let Some(i) = self.cache.lock().get(&key) {
            return Some(i.clone());
        }
        let i = Arc::new(self.platform.capture.rasterize_text(s).ok()?);
        let mut c = self.cache.lock();
        if c.len() >= 128 {
            c.clear();
        }
        c.insert(key, i.clone());
        Some(i)
    }
}

pub(crate) struct Inner {
    pub ctx: ModuleContext,
    pub cfg: RwLock<CaptureConfig>,
    pub st: Mutex<State>,
    history: tokio::sync::OnceCell<Option<Arc<History>>>,
    renderer: Arc<TextCache>,
    /// 이미지 해독과 GIF 변환을 맡는 작업 프로세스.
    pub worker: SharedLauncher,
}

pub(crate) struct Capture(pub Arc<Inner>);

pub(crate) async fn start(ctx: ModuleContext, worker: SharedLauncher) -> Arc<dyn ModuleInstance> {
    let inner = Arc::new(Inner {
        cfg: RwLock::new(CaptureConfig::from_toml(&ctx.config)),
        st: Mutex::default(),
        history: tokio::sync::OnceCell::new(),
        renderer: Arc::new(TextCache { platform: ctx.env.platform.clone(), cache: Mutex::default() }),
        worker,
        ctx,
    });
    let bus = &inner.ctx.env.bus;
    bus.set("capture.selection.active", json!(false));
    bus.set("capture.record.active", json!(false));
    bus.set("capture.pin.count", json!(0));

    let on = |inner: &Arc<Inner>| (Arc::downgrade(inner), inner.ctx.tasks.clone());
    let (weak, tasks) = on(&inner);
    inner.ctx.env.platform.displays.watch(Box::new(move |()| {
        if let Some(i) = weak.upgrade() {
            // 선택 중에 화면 구성이 바뀌면 표가 맞지 않는다 (§11).
            tasks.spawn(async move { _ = i.cancel_selection() });
        }
    }));
    let (weak, tasks) = on(&inner);
    inner.ctx.env.platform.system_state.watch(Box::new(move |ev| {
        if let Some(i) = weak.upgrade()
            && matches!(ev, SystemEvent::WillSleep | SystemEvent::DidWake | SystemEvent::ScreenLocked(_))
        {
            tasks.spawn(async move { i.on_system(ev).await });
        }
    }));
    let state = &inner.ctx.env.state;
    if state.get(MODULE_ID, PINS_KEY).is_some() {
        inner.restore_pins().await;
    }
    if state.get(MODULE_ID, RECORDING_KEY).is_some() {
        inner.rescue_recording().await;
    }
    inner.clean_drag_dir().await;
    inner.maintain().await;
    let daily = inner.timer(MAINTAIN_EVERY, true, |i| Box::pin(async move { i.maintain().await }));
    inner.st.lock().daily = Some(daily);
    Arc::new(Capture(inner))
}

pub(crate) fn rv(r: impl Into<RectF>) -> RectVm {
    let r = r.into();
    RectVm::new(r.x, r.y, r.w, r.h)
}

fn cancelled() -> CmdResult {
    Err(CommandError::Cancelled)
}

pub(crate) fn failed(key: &str) -> CommandError {
    CommandError::failed(key)
}

// ───────────────────────────── 공통 도구 ─────────────────────────────

impl Inner {
    pub fn weak(self: &Arc<Self>) -> Weak<Self> {
        Arc::downgrade(self)
    }

    pub fn t(&self, key: &str) -> String {
        self.ctx.env.localizer.text(key)
    }

    pub fn render(&self, t: &LocalizedText) -> String {
        self.ctx.env.localizer.render(t)
    }

    pub fn view(&self, kind: &str, vm: impl serde::Serialize) {
        self.ctx.env.shell.view(kind, serde_json::to_value(vm).unwrap_or_default());
    }

    pub fn hud(&self, kind: HudKind, icon: &str, text: LocalizedText, action: Option<(&str, &str)>) {
        self.ctx.env.shell.hud(HudVm {
            kind,
            icon: icon.into(),
            text: self.render(&text),
            action: action.map(|(label, cmd)| ActionVm {
                label: self.t(label),
                command: cmd.into(),
                args_json: String::new(),
            }),
            secondary: None,
            duration_ms: 4000,
            progress: None,
        });
    }

    pub fn warn(&self, key: &str) {
        self.hud(HudKind::Warning, "icon.warning", LocalizedText::new(key), None);
    }

    pub fn pro(&self) -> bool {
        self.ctx.env.pro()
    }

    pub fn renderer(&self) -> Arc<dyn TextRenderer + Send + Sync> {
        self.renderer.clone()
    }

    /// 스케줄러로 기다린다 (떠도는 타이머를 만들지 않는다).
    pub async fn wait(&self, d: Duration) {
        let (tx, rx) = oneshot::channel();
        let tx = Mutex::new(Some(tx));
        self.ctx.env.scheduler.after(
            d,
            Some(self.ctx.account.clone()),
            Arc::new(move || {
                if let Some(t) = tx.lock().take() {
                    let _ = t.send(());
                }
            }),
        );
        let _ = rx.await;
    }

    pub fn timer(
        self: &Arc<Self>,
        d: Duration,
        repeat: bool,
        f: impl Fn(Arc<Inner>) -> futures::future::BoxFuture<'static, ()> + Send + Sync + 'static,
    ) -> TimerId {
        let (weak, tasks) = (self.weak(), self.ctx.tasks.clone());
        let f: x_core::scheduler::TimerFn = Arc::new(move || {
            if let Some(i) = weak.upgrade() {
                tasks.spawn(f(i));
            }
        });
        let account = Some(self.ctx.account.clone());
        if repeat { self.ctx.env.scheduler.every(d, account, f) } else { self.ctx.env.scheduler.after(d, account, f) }
    }

    /// 기록 저장소. 열지 못하면(비밀 저장소 잠김 등) 메모리에만 둔다.
    pub async fn history(&self) -> Option<Arc<History>> {
        self.history
            .get_or_init(|| async {
                let dir = self.ctx.env.data_dir.clone();
                match self.ctx.blocking(move |p| History::open(&dir, &*p.secrets)).await {
                    Ok(h) => Some(Arc::new(h)),
                    Err(e) => {
                        tracing::warn!(error = %e, "캡처 기록을 열지 못했다");
                        None
                    }
                }
            })
            .await
            .clone()
    }

    pub async fn with_history<T: Send + 'static>(&self, f: impl FnOnce(&History) -> T + Send + 'static) -> Option<T> {
        let h = self.history().await?;
        Some(self.ctx.blocking(move |_| f(&h)).await)
    }

    /// 사용자에게 묻고 누른 버튼의 ID를 받는다. 닫거나 내버려 두면 `None`.
    pub async fn ask(&self, title: LocalizedText, body: LocalizedText, buttons: &[&str]) -> Option<String> {
        let (tx, rx) = oneshot::channel();
        // 먼저 떠 있던 물음은 거절된다.
        self.st.lock().ask = Some(tx);
        self.view(
            "capture.permission",
            PermissionVm {
                visible: true,
                title: self.render(&title),
                body: self.render(&body),
                buttons: buttons.iter().map(|b| ButtonVm::new(b, "", self.t(&format!("capture.ask.{b}")))).collect(),
            },
        );
        let r = tokio::select! {
            r = rx => r.ok(),
            () = self.wait(ASK_TIMEOUT) => None,
        };
        if self.st.lock().ask.as_ref().is_none_or(oneshot::Sender::is_closed) {
            self.st.lock().ask = None;
            self.view("capture.permission", PermissionVm::default());
        }
        r.filter(|b| b != "cancel")
    }

    pub fn answer(&self, id: String) {
        if let Some(tx) = self.st.lock().ask.take() {
            let _ = tx.send(id);
        }
    }

    /// 외부 표면에서 온 첫 호출은 허용을 받는다 (FR-CAP-095).
    async fn admit(&self, origin: &Origin) -> Result<(), CommandError> {
        let Some(who) = external(origin) else { return Ok(()) };
        let state = &self.ctx.env.state;
        let mut allowed: Vec<String> =
            state.get(MODULE_ID, ALLOWED).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        if allowed.contains(&who) {
            return Ok(());
        }
        let name = match origin {
            Origin::Extension(id) => id.clone(),
            o => self.t(&format!("capture.external.{}", o.label())),
        };
        let r = self
            .ask(
                LocalizedText::new("capture.external.title"),
                LocalizedText::new("capture.external.body").arg("who", name),
                &["allow", "cancel"],
            )
            .await;
        if r.as_deref() != Some("allow") {
            return Err(CommandError::Denied { reason: LocalizedText::new("capture.external.denied") });
        }
        allowed.push(who);
        state.set(MODULE_ID, ALLOWED, json!(allowed));
        Ok(())
    }

    // ───────────────────────────── 권한 (FR-CAP-094) ─────────────────────────────

    /// 화면을 읽을 수 있으면 `None`. 없으면 이유를 보이고 시스템 선택기로 고른 대상을 돌려준다.
    async fn access(&self) -> Result<Option<CaptureTarget>, CommandError> {
        let cap = self.ctx.blocking(|p| p.capture.capabilities()).await;
        let Err(e) = cap.require() else { return Ok(None) };
        if !matches!(e, PalError::Blocked { .. }) {
            return Err(e.into());
        }
        let state = &self.ctx.env.state;
        if state.get(MODULE_ID, EXPLAINED).is_none() {
            state.set(MODULE_ID, EXPLAINED, json!(true));
            let r = self
                .ask(
                    LocalizedText::new("capture.permission.title"),
                    LocalizedText::new("capture.permission.body"),
                    &["open-settings", "use-picker", "cancel"],
                )
                .await;
            match r.as_deref() {
                Some("open-settings") => {
                    let permission = Permission::ScreenRecording.id().to_string();
                    self.ctx.env.shell.request(ShellRequest::RequestPermission { permission: permission.clone() });
                    self.ctx.env.shell.request(ShellRequest::OpenPermissionSettings { permission });
                    return Err(e.into());
                }
                Some("use-picker") => {}
                _ => return Err(CommandError::Cancelled),
            }
        }
        match self.ctx.blocking(|p| p.capture.pick()).await {
            Ok(t) => Ok(Some(t)),
            Err(PalError::NotFound) => Err(CommandError::Cancelled),
            // 선택기도 없으면 권한 이유를 그대로 알린다. HUD가 설정 버튼을 붙인다.
            Err(_) => Err(e.into()),
        }
    }

    pub fn options(&self, cursor: bool) -> CaptureOptions {
        let c = self.cfg.read();
        CaptureOptions {
            cursor,
            shadow: c.window_shadow,
            hide_desktop_icons: !c.desktop_icons,
            keep_own: if c.pins { self.st.lock().pins.iter().filter_map(|p| p.window).collect() } else { Vec::new() },
        }
    }

    pub async fn still(&self, target: CaptureTarget) -> Result<PixelImage, CommandError> {
        let o = self.options(self.cfg.read().cursor);
        Ok(self.ctx.blocking(move |p| p.capture.still(&target, &o)).await?)
    }

    pub async fn displays(&self) -> Result<Vec<Display>, CommandError> {
        Ok(self.ctx.blocking(|p| p.displays.displays()).await?)
    }

    async fn windows(&self) -> Vec<CaptureWindow> {
        self.ctx.blocking(|p| p.capture.windows()).await.unwrap_or_default()
    }

    async fn pointer_display(&self) -> Result<Display, CommandError> {
        let ds = self.displays().await?;
        let p = self.ctx.blocking(|p| p.capture.pointer()).await.unwrap_or(Point { x: 0, y: 0 });
        ds.iter()
            .find(|d| rv(d.frame).contains(p.x.into(), p.y.into()))
            .or_else(|| ds.iter().find(|d| d.primary))
            .or(ds.first())
            .cloned()
            .ok_or_else(|| failed("capture.error.no_display"))
    }

    // ───────────────────────────── 선택 ─────────────────────────────

    fn set_selecting(&self, on: bool) {
        self.ctx.env.bus.set("capture.selection.active", json!(on));
    }

    pub fn stop_countdown(&self) {
        self.cancel_countdown(None);
    }

    pub fn cancel_selection(&self) -> bool {
        let s = self.st.lock().session.take();
        let Some(s) = s else { return false };
        self.view("capture.overlay", OverlayVm { session: s.id, ..Default::default() });
        self.set_selecting(false);
        if let Some(r) = s.reply {
            let _ = r.send(Err(CommandError::Cancelled));
        }
        true
    }

    fn cancel_countdown(&self, command: Option<&str>) -> bool {
        let mut st = self.st.lock();
        if st.countdown.as_ref().is_some_and(|c| command.is_none_or(|n| n == c.1)) {
            if let Some((_, _, tx)) = st.countdown.take() {
                let _ = tx.send(());
            }
            drop(st);
            self.view("capture.countdown", CountdownVm::default());
            return true;
        }
        false
    }

    /// 선택을 시작한다. 같은 커맨드가 고르는 중이면 취소하고, 다른 커맨드면 모드만 바꾼다 (§5).
    async fn select(self: &Arc<Self>, inv: &Invocation, mode: Mode, purpose: Purpose) -> CmdResult {
        let command = inv.command.as_str();
        if self.cancel_countdown(Some(command)) {
            return cancelled();
        }
        let external = !inv.origin.is_user_surface();
        // 결과를 돌려받을 수 있는 곳만 기다린다.
        let (tx, rx) = oneshot::channel();
        let mut tx = matches!(inv.origin, Origin::Cli | Origin::Extension(_)).then_some(tx);
        let open = self.st.lock().session.as_ref().map(|s| s.command == command);
        match open {
            Some(true) => {
                self.cancel_selection();
                return cancelled();
            }
            Some(false) => {
                let vm = {
                    let mut st = self.st.lock();
                    let Some(s) = &mut st.session else { return cancelled() };
                    s.command = command.into();
                    s.purpose = purpose;
                    s.mode = mode;
                    s.external = external;
                    if let Some(old) = std::mem::replace(&mut s.reply, tx.take()) {
                        let _ = old.send(Err(CommandError::Cancelled));
                    }
                    self.overlay_vm(s, None, vec![], (0.0, 0.0))
                };
                self.view("capture.overlay", vm);
            }
            None => {
                if let Some(target) = self.access().await? {
                    return self.picked(target, purpose, external).await;
                }
                self.open_overlay(command, mode, purpose, external, tx.take()).await?;
            }
        }
        if external && matches!(inv.origin, Origin::Cli | Origin::Extension(_)) {
            return match rx.await {
                Ok(r) => r.map(|v| Done::ok().result(v)),
                Err(_) => cancelled(),
            };
        }
        Ok(Done::ok())
    }

    async fn open_overlay(
        self: &Arc<Self>,
        command: &str,
        mode: Mode,
        purpose: Purpose,
        external: bool,
        reply: Option<Reply>,
    ) -> Result<(), CommandError> {
        let (freeze, magnifier, snap) = {
            let c = self.cfg.read();
            (c.freeze, c.magnifier, c.snap)
        };
        let displays = self.displays().await?;
        let windows = self.windows().await;
        let pointer = self.ctx.blocking(|p| p.capture.pointer()).await.unwrap_or(Point { x: 0, y: 0 });
        let mut elements = Vec::new();
        if snap == Snap::Element
            && let Some(w) = windows.iter().find(|w| rv(w.frame).contains(pointer.x.into(), pointer.y.into()))
        {
            let w = w.clone();
            // 요소를 읽지 못하면 창 맞춤으로 동작한다 (FR-CAP-012).
            let r = self.ctx.blocking(move |p| p.capture.elements(&w)).await.unwrap_or_default();
            elements = r.into_iter().map(rv).collect();
        }
        let exact = matches!(purpose, Purpose::Color { .. } | Purpose::Ruler);
        let mut frozen = HashMap::new();
        let mut images = Vec::new();
        if freeze || magnifier || exact {
            let o = self.options(freeze && self.cfg.read().cursor);
            let ids: Vec<DisplayId> = displays.iter().map(|d| d.id.clone()).collect();
            let shots = self
                .ctx
                .blocking(move |p| {
                    ids.into_iter()
                        .map(|id| (id.0.clone(), p.capture.still(&CaptureTarget::Display { id, rect: None }, &o)))
                        .collect::<Vec<_>>()
                })
                .await;
            for (id, r) in shots {
                let img = r?;
                images.push((id.clone(), frames::publish(img.w, img.h, img.rgba.clone())));
                if freeze {
                    frozen.insert(id, Arc::new(img));
                }
            }
        }
        let refs: HashMap<String, FrameHandle> = images.into_iter().collect();
        let state = &self.ctx.env.state;
        let hints = state.get(MODULE_ID, HINTS).and_then(|v| v.as_u64()).unwrap_or(0);
        let hint = (hints < 5).then(|| {
            state.set(MODULE_ID, HINTS, json!(hints + 1));
            self.t(match mode {
                Mode::Color => "capture.hint.color",
                Mode::Ruler => "capture.hint.ruler",
                _ => "capture.hint.area",
            })
        });
        let vm = {
            let mut st = self.st.lock();
            st.next += 1;
            let mut s = Session {
                id: st.next,
                command: command.into(),
                purpose,
                mode,
                frozen,
                images: Vec::new(),
                windows,
                displays,
                external,
                reply,
            };
            let mut vm = self.overlay_vm(&s, hint, elements, (pointer.x.into(), pointer.y.into()));
            for d in &mut vm.displays {
                d.image = refs.get(&d.id).map(FrameHandle::get);
            }
            if let Ok(mut init) = serde_json::from_str::<SelectInit>(&vm.init) {
                for d in &mut init.displays {
                    d.image = refs.get(&d.id).map(|h| h.get().id);
                }
                vm.init = serde_json::to_string(&init).unwrap_or_default();
            }
            s.images = refs.into_values().collect();
            st.session = Some(s);
            vm
        };
        self.set_selecting(true);
        self.view("capture.overlay", vm);
        Ok(())
    }

    fn overlay_vm(&self, s: &Session, hint: Option<String>, elements: Vec<RectVm>, pointer: (f64, f64)) -> OverlayVm {
        let c = self.cfg.read();
        let shot = matches!(s.purpose, Purpose::Shot { .. });
        let init = SelectInit {
            mode: s.mode,
            can_switch: !matches!(s.purpose, Purpose::Color { .. } | Purpose::Ruler | Purpose::Scroll { .. }),
            displays: s
                .displays
                .iter()
                .map(|d| SelectDisplay { id: d.id.0.clone(), frame: rv(d.frame), scale: d.scale.into(), image: None })
                .collect(),
            windows: s.windows.iter().map(|w| SelectWindow { id: w.id, frame: rv(w.frame) }).collect(),
            elements,
            snap: c.snap != Snap::Off,
            adjust: c.adjust && shot,
            magnifier: c.magnifier || matches!(s.purpose, Purpose::Color { .. }),
            color_format: match &s.purpose {
                Purpose::Color { format } => *format,
                _ => c.color_format,
            },
            ratios: c.ratios.iter().filter_map(|r| Ratio::parse(r)).collect(),
            pointer,
        };
        OverlayVm {
            visible: true,
            session: s.id,
            init: serde_json::to_string(&init).unwrap_or_default(),
            displays: init
                .displays
                .iter()
                .map(|d| OverlayDisplayVm { id: d.id.clone(), frame: d.frame, image: None })
                .collect(),
            freeze: !s.frozen.is_empty(),
            hint,
            toolbar: if init.adjust {
                [
                    ("copy", "icon.capture.copy"),
                    ("save", "icon.capture.save"),
                    ("annotate", "icon.capture.edit"),
                    ("pin", "icon.capture.pin"),
                    ("ocr", "icon.capture.text"),
                    ("record", "icon.capture.record"),
                ]
                .map(|(id, icon)| ButtonVm::new(id, icon, self.t(&format!("capture.action.{id}"))))
                .to_vec()
            } else {
                Vec::new()
            },
            ratios: c
                .ratios
                .iter()
                .map(|r| if r == "free" { self.t("capture.ratio.free") } else { r.clone() })
                .collect(),
        }
    }

    /// 셸이 선택을 끝냈다.
    pub async fn on_overlay(self: &Arc<Self>, v: Value) {
        if let Some(c) = v.get("copy_color").and_then(Value::as_str) {
            self.copy_color(c).await;
            return;
        }
        let id = v.get("session").and_then(Value::as_u64);
        let Ok(outcome) = serde_json::from_value::<Outcome>(v.get("outcome").cloned().unwrap_or_default()) else {
            return;
        };
        let s = {
            let mut st = self.st.lock();
            match &st.session {
                Some(s) if Some(s.id) == id => st.session.take(),
                _ => None,
            }
        };
        let Some(s) = s else { return };
        self.view("capture.overlay", OverlayVm { session: s.id, ..Default::default() });
        self.set_selecting(false);
        // 찍고 처리하는 동안 다른 의도(다시 부르기 등)를 막지 않는다.
        let me = self.clone();
        self.ctx.tasks.spawn(async move { me.complete(s, outcome).await });
    }

    async fn complete(self: Arc<Self>, mut s: Session, outcome: Outcome) {
        let reply = s.reply.take();
        let r = self.run_selection(s, outcome).await;
        match (reply, r) {
            (Some(tx), r) => {
                if let Err(e) = &r {
                    self.report(e);
                }
                let _ = tx.send(r);
            }
            (None, Err(e)) => self.report(&e),
            _ => {}
        }
    }

    /// 커맨드가 끝난 뒤에 난 실패는 여기서 알린다. 조용히 실패하지 않는다.
    pub fn report(&self, e: &CommandError) {
        if !matches!(e, CommandError::Cancelled) {
            self.hud(HudKind::Error, "icon.warning", e.message(), None);
        }
    }

    async fn run_selection(self: &Arc<Self>, s: Session, outcome: Outcome) -> Result<Value, CommandError> {
        let mut purpose = s.purpose.clone();
        let (target, area, window, action) = match outcome {
            Outcome::Cancel => return Err(CommandError::Cancelled),
            Outcome::Color { value } => {
                self.copy_color(&value).await;
                return Ok(json!({ "color": value }));
            }
            Outcome::Area { display, rect, action } => {
                self.ctx.env.state.set(MODULE_ID, LAST_AREA, json!({ "display": display, "rect": rect }));
                let (cx, cy) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
                let w = s.windows.iter().find(|w| rv(w.frame).contains(cx, cy)).cloned();
                (area_target(&display, &rect), rect, w, action)
            }
            Outcome::Window { id, action } => {
                let w = s.windows.iter().find(|w| w.id == id).cloned();
                let area = w.as_ref().map(|w| rv(w.frame)).unwrap_or_default();
                (CaptureTarget::Window(id), area, w, action)
            }
        };
        match action.as_deref() {
            Some("copy") => set_after(&mut purpose, After::Copy),
            Some("save") => set_after(&mut purpose, After::Save),
            Some("annotate") => set_after(&mut purpose, After::Editor),
            Some("pin") => purpose = Purpose::Pin,
            Some("ocr") => purpose = Purpose::Text,
            Some("record") => purpose = Purpose::Record { gif: None },
            _ => {}
        }
        let is_window = matches!(target, CaptureTarget::Window(_));
        let mode = if is_window { "window" } else { "area" };
        match purpose {
            Purpose::Record { gif } => {
                self.setup_recording(target, area, gif).await?;
                return Ok(json!({}));
            }
            Purpose::Scroll { manual } => return self.scroll(target, area, window, manual, s.external).await,
            _ => {}
        }
        if let Purpose::Shot { delay, .. } = &purpose
            && *delay > 0
        {
            self.countdown(*delay, area, &s.command).await?;
        }
        // 멈춘 화면에서 골랐으면 그 이미지에서 자른다. 지연을 두었으면 센 뒤에 다시 찍는다.
        let delayed = matches!(purpose, Purpose::Shot { delay: 1.., .. });
        let frozen = match &target {
            _ if delayed || s.frozen.is_empty() => None,
            CaptureTarget::Display { id, .. } => s.displays.iter().find(|d| d.id == *id),
            // 창도 멈춘 화면에서 자른다. 두 화면에 걸쳤으면 많이 걸친 쪽이다.
            _ => {
                let shared = |d: &Display| {
                    let r = rv(d.frame).intersect(&area);
                    r.w.max(0.0) * r.h.max(0.0)
                };
                s.displays.iter().filter(|d| shared(d) > 0.0).max_by(|a, b| shared(a).total_cmp(&shared(b)))
            }
        }
        .and_then(|d| Some((s.frozen.get(&d.id.0)?.clone(), d)));
        let img = match frozen {
            Some((img, d)) => {
                let k = f64::from(d.scale);
                let px = |v: f64| (v * k).round() as i64;
                let (x, y) = (area.x - f64::from(d.frame.x), area.y - f64::from(d.frame.y));
                image::crop(&img, px(x), px(y), px(area.w), px(area.h))
            }
            None => self.still(target).await?,
        };
        self.finish(img, Shot::of(mode, window.as_ref(), Some(area)), purpose, s.external).await
    }

    /// 찍은 이미지를 목적에 맞게 처리한다.
    async fn finish(
        self: &Arc<Self>,
        img: PixelImage,
        shot: Shot,
        purpose: Purpose,
        external: bool,
    ) -> Result<Value, CommandError> {
        match purpose {
            Purpose::Text => self.recognize(img).await,
            Purpose::Pin => self.deliver(img, shot, &[After::Pin], external).await,
            Purpose::Shot { after, .. } => {
                let after = after.unwrap_or_else(|| self.cfg.read().after.clone());
                self.deliver(img, shot, &after, external).await
            }
            _ => Err(failed("capture.error.needs_permission")),
        }
    }

    /// 시스템 선택기로 고른 대상을 찍는다. 영역은 편집기의 자르기로 고르게 한다 (FR-CAP-094).
    async fn picked(self: &Arc<Self>, target: CaptureTarget, purpose: Purpose, external: bool) -> CmdResult {
        if let Purpose::Record { gif } = purpose {
            self.setup_recording(target, RectVm::default(), gif).await?;
            return Ok(Done::ok());
        }
        let img = self.still(target).await?;
        let shot = Shot::of("picker", None, None);
        let choose_area = matches!(purpose, Purpose::Shot { .. });
        let v = self.finish(img, shot, purpose, external).await?;
        if choose_area && let Some(id) = v.get("id").and_then(Value::as_i64) {
            self.open_editor(id, true).await?;
        }
        Ok(Done::ok().result(v))
    }

    // ───────────────────────────── 카운트다운 ─────────────────────────────

    /// 센다. 취소하면 오류. 표시는 X의 창이라 캡처에 찍히지 않고, 찍기 전에 내린다.
    pub async fn countdown(&self, seconds: u32, area: RectVm, command: &str) -> Result<(), CommandError> {
        let (tx, mut rx) = oneshot::channel();
        let id = {
            let mut st = self.st.lock();
            st.next += 1;
            let id = st.next;
            st.countdown = Some((id, command.to_string(), tx));
            id
        };
        let mut ok = true;
        for left in (1..=seconds).rev() {
            self.view("capture.countdown", CountdownVm { visible: true, seconds: left, area });
            tokio::select! {
                _ = &mut rx => { ok = false; break }
                () = self.wait(Duration::from_secs(1)) => {}
            }
        }
        self.view("capture.countdown", CountdownVm::default());
        let mut st = self.st.lock();
        if st.countdown.as_ref().is_some_and(|c| c.0 == id) {
            st.countdown = None;
        }
        if ok { Ok(()) } else { Err(CommandError::Cancelled) }
    }

    // ───────────────────────────── 캡처 후 동작 ─────────────────────────────

    /// 저장·복사할 때의 이미지. `scale = "1x"`면 줄인다 (FR-CAP-026).
    fn output(&self, img: &PixelImage) -> PixelImage {
        if self.cfg.read().native_scale { img.clone() } else { image::to_logical(img) }
    }

    pub async fn copy(&self, img: Arc<PixelImage>, file: Option<&Path>) -> Result<(), CommandError> {
        let img = self.output(&img);
        let files = file.map(|f| f.to_string_lossy().into_owned()).into_iter().collect();
        self.ctx
            .blocking(move |p| {
                let png = image::encode(&img, Format::Png, 100).map_err(PalError::Os)?;
                p.clipboard.write(&ClipContent { image_png: Some(png), files, from_self: true, ..Default::default() })
            })
            .await
            .map_err(|_| failed("capture.error.copy"))
    }

    /// 저장 위치에 쓴다. 이미 있는 파일은 덮어쓰지 않는다.
    pub async fn save(&self, img: Arc<PixelImage>, shot: &Shot) -> Result<PathBuf, CommandError> {
        let img = self.output(&img);
        let (format, quality) = {
            let c = self.cfg.read();
            (c.format.for_size(&img), c.quality)
        };
        let (dir, stem) = self.file_name(shot, img.w, img.h);
        self.ctx
            .blocking(move |_| {
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let bytes = image::encode(&img, format, quality)?;
                write_new(&dir, &stem, format.ext(), &bytes)
            })
            .await
            .map_err(|_| failed("capture.error.save"))
    }

    /// 저장 폴더와 확장자 없는 이름. 부를 때마다 `{seq}`가 늘어난다.
    pub fn file_name(&self, shot: &Shot, w: u32, h: u32) -> (PathBuf, String) {
        let c = self.cfg.read();
        let state = &self.ctx.env.state;
        let seq = if c.name_template.contains("{seq}") {
            let n = state.get(MODULE_ID, SEQ).and_then(|v| v.as_u64()).unwrap_or(0) + 1;
            state.set(MODULE_ID, SEQ, json!(n));
            n
        } else {
            0
        };
        let parts = NameParts {
            mode: self.t(&format!("capture.mode.{}", shot.mode)),
            app: shot.app_name.clone(),
            title: shot.title.clone(),
            seq,
            w,
            h,
        };
        (name::expand(&c.save_dir), name::render(&c.name_template, &parts, chrono::Local::now()))
    }

    /// 기록에 넣고 ID를 준다. 기록을 껐거나 쓸 수 없으면 메모리에 둔다(음수 ID).
    pub async fn remember(&self, img: Arc<PixelImage>, shot: Shot, file: Option<PathBuf>) -> i64 {
        let on = self.cfg.read().history;
        let mut id = None;
        if on {
            let (i, s, f) = (img.clone(), shot.clone(), file.clone());
            let r = self
                .with_history(move |h| {
                    h.add(
                        &i,
                        &NewCapture {
                            video: s.video,
                            mode: s.mode,
                            app_id: &s.app_id,
                            app_name: &s.app_name,
                            title: &s.title,
                            file: f.as_deref(),
                        },
                        x_core::unix_now(),
                    )
                })
                .await;
            match r {
                Some(Ok(n)) => id = Some(n),
                _ => self.warn("capture.error.history"),
            }
        }
        let mut st = self.st.lock();
        let id = id.unwrap_or_else(|| {
            st.next += 1;
            let id = -(st.next as i64);
            st.mem.insert(id, Mem { image: img, doc: Doc::default(), shot });
            id
        });
        st.last = Some(id);
        if let Some(f) = file {
            st.files.insert(id, f);
        }
        drop(st);
        self.drop_unused();
        id
    }

    /// 아무 데서도 쓰지 않는 메모리 캡처를 버린다.
    pub fn drop_unused(&self) {
        let mut st = self.st.lock();
        let mut used: HashSet<i64> = st.thumbs.iter().map(|t| t.id).collect();
        used.extend(st.last);
        used.extend(st.editor.as_ref().map(|e| e.capture));
        used.extend(st.pins.iter().filter_map(|p| p.capture));
        st.mem.retain(|id, _| used.contains(id));
        st.files.retain(|id, _| used.contains(id));
    }

    /// 클립보드가 먼저다. 저장·기록·썸네일은 그 뒤에 한다 (§8.1).
    pub async fn deliver(
        self: &Arc<Self>,
        img: PixelImage,
        shot: Shot,
        after: &[After],
        external: bool,
    ) -> Result<Value, CommandError> {
        if img.w == 0 || img.h == 0 {
            return Err(failed("capture.error.empty"));
        }
        let img = Arc::new(img);
        if self.cfg.read().shutter_sound {
            self.view("capture.shutter", json!({}));
        }
        let has = |a: After| after.contains(&a);
        let mut problems = Vec::new();
        let mut stamp = None;
        let mut copied = false;
        if has(After::Copy) {
            match self.copy(img.clone(), None).await {
                Ok(()) => {
                    copied = true;
                    stamp = self.ctx.blocking(|p| p.clipboard.change_count().ok()).await;
                }
                Err(e) => problems.push(e),
            }
        }
        let mut file = None;
        if has(After::Save) {
            match self.save(img.clone(), &shot).await {
                Ok(p) => file = Some(p),
                Err(e) => problems.push(e),
            }
        }
        // 그 사이 사용자가 다른 것을 복사하지 않았으면 파일 참조를 함께 넣는다 (FR-CAP-027).
        if copied
            && let Some(f) = &file
            && stamp.is_some()
            && self.ctx.blocking(|p| p.clipboard.change_count().ok()).await == stamp
        {
            let _ = self.copy(img.clone(), Some(f)).await;
        }
        let id = self.remember(img.clone(), shot.clone(), file.clone()).await;
        if has(After::Pin)
            && let Err(e) = self.pin(img.clone(), Some(id), shot.area).await
        {
            problems.push(e);
        }
        if has(After::Thumbnail) {
            self.add_thumb(id, &img, file.clone(), false).await;
        }
        if has(After::Editor)
            && let Err(e) = self.open_editor(id, false).await
        {
            problems.push(e);
        }
        let shown = has(After::Thumbnail) || has(After::Editor) || has(After::Pin);
        if let Some(e) = problems.first() {
            self.hud(
                HudKind::Warning,
                "icon.warning",
                e.message(),
                Some(("capture.ask.open-capture-settings", "settings.window.open")),
            );
        } else if image::mostly_black(&img) {
            self.warn("capture.warn.black");
        } else if !shown || external {
            let key = match (copied, file.is_some()) {
                (true, true) => "capture.done.copied_saved",
                (true, false) => "capture.done.copied",
                (false, true) => "capture.done.saved",
                _ => "capture.done.recorded",
            };
            self.hud(HudKind::Success, "icon.capture.area", LocalizedText::new(key), None);
        }
        self.schedule_index();
        let mut v = json!({ "id": id, "width": img.w, "height": img.h });
        if let Some(f) = &file {
            v["path"] = json!(f);
        }
        Ok(v)
    }

    // ───────────────────────────── 글자·코드·색 ─────────────────────────────

    /// 인식해 클립보드에 넣는다. 결과에는 글자 수만 싣는다 (§12).
    pub async fn recognize(self: &Arc<Self>, img: PixelImage) -> Result<Value, CommandError> {
        let (langs, merge) = {
            let c = self.cfg.read();
            (c.ocr_languages.clone(), c.merge_lines)
        };
        let (lines, codes) = self.ctx.blocking(move |p| (p.capture.ocr(&img, &langs), p.capture.codes(&img))).await;
        if let Some(c) = codes.unwrap_or_default().into_iter().next() {
            let mut buttons = vec![ButtonVm::new("copy", "icon.capture.copy", self.t("capture.action.copy"))];
            if c.text.starts_with("https://") || c.text.starts_with("http://") {
                buttons.push(ButtonVm::new("open", "icon.capture.reveal", self.t("capture.action.open")));
            }
            buttons.push(ButtonVm::new("close", "icon.capture.close", self.t("capture.action.close")));
            self.st.lock().code = Some(c.text.clone());
            // 주소여도 스스로 열지 않는다 (FR-CAP-067).
            self.view("capture.code", CodeVm { visible: true, text: c.text, buttons });
            return Ok(json!({ "code": c.kind }));
        }
        let text = crate::text::join(&lines?, merge);
        if text.is_empty() {
            return Err(failed("capture.error.no_text"));
        }
        let n = text.chars().count();
        let t = LocalizedText::new("capture.done.text").arg("line", crate::text::first_line(&text, 40)).arg("n", n);
        self.copy_text(text).await?;
        self.hud(HudKind::Success, "icon.capture.text", t, None);
        Ok(json!({ "characters": n }))
    }

    pub async fn copy_text(&self, text: String) -> Result<(), CommandError> {
        self.ctx
            .blocking(move |p| {
                p.clipboard.write(&ClipContent { text: Some(text), from_self: true, ..Default::default() })
            })
            .await
            .map_err(|_| failed("capture.error.copy"))
    }

    async fn copy_color(&self, value: &str) {
        if let Err(e) = self.copy_text(value.to_string()).await {
            return self.report(&e);
        }
        let state = &self.ctx.env.state;
        let mut recent: Vec<String> =
            state.get(MODULE_ID, COLORS).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        recent.retain(|c| c != value);
        recent.insert(0, value.to_string());
        recent.truncate(10);
        state.set(MODULE_ID, COLORS, json!(recent));
        let t = LocalizedText::new("capture.done.color").arg("value", value);
        self.hud(HudKind::Success, "icon.capture.color", t, None);
    }

    /// 글자 색인을 나중에, 한 번에 하나씩 만든다 (FR-CAP-077).
    fn schedule_index(self: &Arc<Self>) {
        if !self.cfg.read().history || std::mem::replace(&mut self.st.lock().indexing, true) {
            return;
        }
        self.timer(INDEX_DELAY, false, |i| {
            Box::pin(async move {
                let more = i.index_one().await;
                i.st.lock().indexing = false;
                if more {
                    i.schedule_index();
                }
            })
        });
    }

    async fn index_one(&self) -> bool {
        let Some(h) = self.history().await else { return false };
        let langs = self.cfg.read().ocr_languages.clone();
        self.ctx
            .blocking(move |p| {
                if !p.capture.ocr_capabilities().is_available() {
                    return false;
                }
                let ids = h.unindexed(2);
                let Some(id) = ids.first() else { return false };
                let text = h
                    .image(*id)
                    .ok()
                    .and_then(|i| p.capture.ocr(&i, &langs).ok())
                    .map(|l| crate::text::join(&l, false))
                    // 읽지 못한 것도 빈 글자로 적어 같은 항목을 되풀이하지 않는다.
                    .unwrap_or_default();
                h.set_text(*id, &text).is_ok() && ids.len() > 1
            })
            .await
    }

    /// 보존 규칙 (FR-CAP-078). 시작할 때와 하루에 한 번, 설정이 바뀔 때.
    pub async fn maintain(self: &Arc<Self>) {
        let (on, days, mb) = {
            let c = self.cfg.read();
            (c.history, c.retention_days, c.max_size_mb)
        };
        let path = self.ctx.env.data_dir.join("blobs").join("capture");
        // 기록이 한 번도 없었으면 저장소를 만들지 않는다.
        if on && path.exists() {
            let r = self.with_history(move |h| h.enforce(x_core::unix_now(), days, mb)).await;
            if let Some(Err(e)) = r {
                tracing::warn!(error = %e, "캡처 기록 정리 실패");
            }
            self.forget_missing().await;
        }
    }

    // ───────────────────────────── 스크롤 캡처 (FR-CAP-007) ─────────────────────────────

    async fn scroll(
        self: &Arc<Self>,
        target: CaptureTarget,
        area: RectVm,
        window: Option<CaptureWindow>,
        manual: bool,
        external: bool,
    ) -> Result<Value, CommandError> {
        let cancel_text = self.t("capture.scroll.stop");
        let show = |text: String| {
            self.view("capture.scroll", ScrollVm { visible: true, area, text, stop: cancel_text.clone() });
        };
        {
            let mut st = self.st.lock();
            if std::mem::replace(&mut st.scrolling, true) {
                return Err(CommandError::Ignored);
            }
            st.scroll_stop = false;
        }
        show(self.t(if manual { "capture.scroll.manual" } else { "capture.scroll.auto" }));
        let r = self.scroll_loop(target, area, manual, &show).await;
        self.st.lock().scrolling = false;
        self.view("capture.scroll", ScrollVm::default());
        let (img, end) = r?;
        let h = img.h;
        let after = self.cfg.read().after.clone();
        let v = self.deliver(img, Shot::of("scroll", window.as_ref(), Some(area)), &after, external).await?;
        match end {
            Step::Lost => {
                let t = LocalizedText::new("capture.scroll.lost").arg("h", h);
                self.hud(HudKind::Warning, "icon.capture.scroll", t, None);
            }
            Step::Full => self.warn("capture.scroll.full"),
            _ => {}
        }
        Ok(v)
    }

    async fn scroll_loop(
        &self,
        target: CaptureTarget,
        area: RectVm,
        manual: bool,
        show: &(dyn Fn(String) + Sync),
    ) -> Result<(PixelImage, Step), CommandError> {
        let mut o = self.options(false);
        o.keep_own.clear();
        let grab = || {
            let (t, o) = (target.clone(), o.clone());
            self.ctx.blocking(move |p| p.capture.still(&t, &o))
        };
        let mut s = Stitcher::new(grab().await?);
        let (mut still, mut lost) = (0, 0);
        // 한 번에 화면의 절반을 넘긴다: 겹치는 부분이 넉넉해야 이음매를 찾는다.
        let step = (area.h * 0.5).clamp(40.0, 600.0);
        // 스크롤은 포인터 아래 창으로 간다. 고르고 나면 포인터가 영역의 모서리나 밖에 있다.
        let inside = |p: Point| {
            let (x, y) = (f64::from(p.x), f64::from(p.y));
            x > area.x && x < area.x + area.w - 1.0 && y > area.y && y < area.y + area.h - 1.0
        };
        let pointer = || self.ctx.blocking(|p| p.capture.pointer());
        if !manual && !pointer().await.is_ok_and(inside) {
            let to = Point { x: (area.x + area.w / 2.0) as i32, y: (area.y + area.h / 2.0) as i32 };
            self.ctx.blocking(move |p| p.capture.move_pointer(to)).await?;
        }
        let end = loop {
            if self.st.lock().scroll_stop {
                break Step::Still;
            }
            if !manual {
                // 사용자가 포인터를 밖으로 옮겼으면 다른 창을 스크롤하지 않고 돌아오기를 기다린다.
                if !pointer().await.is_ok_and(inside) {
                    show(self.t("capture.scroll.outside"));
                    self.wait(SCROLL_TICK).await;
                    continue;
                }
                self.ctx.blocking(move |p| p.input.synthesize_scroll(0.0, -step)).await?;
            }
            self.wait(SCROLL_TICK).await;
            let img = grab().await?;
            let (back, r) = self
                .ctx
                .blocking(move |_| {
                    let r = s.push(img);
                    (s, r)
                })
                .await;
            s = back;
            match r {
                Step::Added(_) => {
                    (still, lost) = (0, 0);
                    show(self.render(&LocalizedText::new("capture.scroll.progress").arg("h", s.height())));
                }
                Step::Still if manual => {}
                Step::Still => {
                    still += 1;
                    if still >= 3 {
                        break Step::Still;
                    }
                }
                // 움직이는 중에 찍혔을 수 있으니 한 번 더 본다. 직접 스크롤할 때는 되돌아올 틈을 준다.
                Step::Lost => {
                    lost += 1;
                    if lost >= if manual { 40 } else { 2 } {
                        break Step::Lost;
                    }
                    if manual {
                        show(self.t("capture.scroll.slow"));
                    }
                }
                Step::Full => break Step::Full,
            }
        };
        Ok((s.finish(), end))
    }

    // ───────────────────────────── 기록에서 꺼내기 ─────────────────────────────

    /// 원본, 주석, 출처.
    pub async fn load(&self, id: i64) -> Result<(Arc<PixelImage>, Doc, Shot), CommandError> {
        let (img, doc, shot) = self.load_saved(id).await?;
        let doc = self.st.lock().unsaved.get(&id).cloned().unwrap_or(doc);
        Ok((img, doc, shot))
    }

    async fn load_saved(&self, id: i64) -> Result<(Arc<PixelImage>, Doc, Shot), CommandError> {
        if let Some(m) = self.st.lock().mem.get(&id) {
            return Ok((m.image.clone(), m.doc.clone(), m.shot.clone()));
        }
        self.with_history(move |h| {
            let e = h.get(id).ok_or("gone")?;
            let mode = ["area", "window", "screen", "scroll", "picker", "import", "record"]
                .into_iter()
                .find(|m| *m == e.mode)
                .unwrap_or("area");
            let shot = Shot { mode, app_name: e.app_name, title: e.title, video: e.video, ..Default::default() };
            // 주석이 먼저다: 그 사이 원본을 가린 이미지로 바꾸면 가림이 두 번 그려질 뿐 빠지지 않는다.
            // 주석을 읽지 못하면 가림이 있었는지 알 수 없으므로 원본을 내주지 않는다.
            let doc = h.doc(id)?;
            Ok::<_, String>((Arc::new(h.image(id)?), doc, shot))
        })
        .await
        .and_then(Result::ok)
        .ok_or_else(|| failed("capture.error.gone"))
    }

    /// 주석까지 합친 이미지.
    pub async fn flat(&self, id: i64) -> Result<(Arc<PixelImage>, Shot, bool), CommandError> {
        // 편집 중이면 화면에 보이는 것을 내보낸다.
        let live = self.st.lock().editor.as_ref().filter(|e| e.capture == id).map(|e| e.doc.clone());
        let (img, doc, shot) = self.load(id).await?;
        let doc = live.unwrap_or(doc);
        if doc == Doc::default() {
            return Ok((img, shot, false));
        }
        let redacted = doc.has_redaction();
        let r = self.renderer.clone();
        let out = self.ctx.blocking(move |_| draw::render(&img, &doc, &*r)).await;
        Ok((Arc::new(out), shot, redacted))
    }

    /// 글자를 읽을 이미지. 가림이 있으면 가린 것을 읽는다: 가린 글자가 클립보드로 나가면 안 된다.
    pub async fn readable(&self, id: i64) -> Result<Arc<PixelImage>, CommandError> {
        match self.flat(id).await? {
            (img, _, true) => Ok(img),
            _ => Ok(self.load(id).await?.0),
        }
    }

    pub async fn last_id(&self) -> Result<i64, CommandError> {
        if let Some(id) = self.st.lock().last {
            return Ok(id);
        }
        self.with_history(|h| h.latest().map(|e| e.id)).await.flatten().ok_or_else(|| failed("capture.error.no_last"))
    }

    pub async fn clipboard_image(&self) -> Result<PixelImage, CommandError> {
        let worker = self.worker.clone();
        self.ctx
            .blocking(move |p| {
                let c = p.clipboard.read().ok()?;
                match (c.image_png, c.files.first()) {
                    (Some(b), _) => pixels(media::decode_bytes(&*worker, &b)),
                    (None, Some(f)) => open_image(&*worker, Path::new(f)),
                    _ => None,
                }
            })
            .await
            .ok_or_else(|| failed("capture.error.no_clipboard_image"))
    }
}

/// 사용자가 고른 파일은 이 프로세스에서 해석하지 않는다. 연 핸들만 작업 프로세스에 넘긴다 (ADR-003).
fn open_image(worker: &dyn x_ipc::launch::Launcher, p: &Path) -> Option<PixelImage> {
    let f = std::fs::File::open(p).ok()?;
    f.metadata().ok()?.is_file().then(|| pixels(media::decode_image(worker, &f)))?
}

fn pixels(r: Result<Picture, MediaError>) -> Option<PixelImage> {
    match r {
        Ok(p) => Some(PixelImage { w: p.w, h: p.h, scale: if p.hidpi { 2.0 } else { 1.0 }, rgba: p.rgba }),
        Err(e) => {
            tracing::warn!(error = %e, "이미지를 해독하지 못했다");
            None
        }
    }
}

fn area_target(display: &str, r: &RectVm) -> CaptureTarget {
    CaptureTarget::Display { id: DisplayId(display.into()), rect: Some(RectF::new(r.x, r.y, r.w, r.h)) }
}

fn set_after(p: &mut Purpose, a: After) {
    let delay = if let Purpose::Shot { delay, .. } = p { *delay } else { 0 };
    *p = Purpose::Shot { after: Some(vec![a]), delay };
}

/// 새 파일로만 쓴다. 이름을 고른 뒤 다른 프로그램이 같은 이름을 만들었으면 다음 번호로 간다.
pub(crate) fn write_new(dir: &Path, stem: &str, ext: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write;
    for _ in 0..100 {
        let p = name::unique(dir, stem, ext);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(mut f) => {
                return f.write_all(bytes).map(|()| p.clone()).map_err(|e| {
                    let _ = std::fs::remove_file(&p);
                    e.to_string()
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("no free name".into())
}

// ───────────────────────────── 커맨드 ─────────────────────────────

fn shot_args(inv: &Invocation) -> Result<Purpose, CommandError> {
    let delay = match inv.i64_arg("delay").or_else(|| inv.str_arg("delay").and_then(x_core::args::parse_duration)) {
        None | Some(0) => 0,
        Some(n) if (1..=60).contains(&n) => n as u32,
        Some(_) => return Err(CommandError::invalid("delay", "capture.error.delay")),
    };
    let after = match inv.args.get("after") {
        None => None,
        Some(v) => {
            let items: Vec<String> = match v {
                x_core::ArgValue::List(l) => l.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
                v => v.as_str().unwrap_or("").split(',').map(String::from).collect(),
            };
            Some(
                items
                    .iter()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| After::parse(s).ok_or_else(|| CommandError::invalid("after", "capture.error.after")))
                    .collect::<Result<Vec<_>, _>>()?,
            )
        }
    };
    Ok(Purpose::Shot { after, delay })
}

impl Capture {
    async fn screen(&self, inv: &Invocation) -> CmdResult {
        let i = &self.0;
        let purpose = shot_args(inv)?;
        if i.cancel_countdown(Some(inv.command.as_str())) {
            return cancelled();
        }
        i.cancel_selection();
        let external = !inv.origin.is_user_surface();
        if let Some(t) = i.access().await? {
            return i.picked(t, purpose, external).await;
        }
        let ds = match inv.str_arg("display") {
            None | Some("") => vec![i.pointer_display().await?],
            Some("all") => i.displays().await?,
            Some(id) => {
                let ds = i.displays().await?;
                // 번호(1부터)로도 고를 수 있다.
                let n = id.parse::<usize>().ok().and_then(|n| n.checked_sub(1));
                let d = ds
                    .iter()
                    .find(|d| d.id.0 == id)
                    .or_else(|| ds.get(n?))
                    .cloned()
                    .ok_or_else(|| CommandError::invalid("display", "capture.error.no_display"))?;
                vec![d]
            }
        };
        if let Purpose::Shot { delay: s @ 1.., .. } = purpose {
            i.countdown(s, rv(ds[0].frame), inv.command.as_str()).await?;
        }
        // 모두 먼저 찍고 나서 처리한다: 디스플레이 사이의 시각 차이를 줄인다.
        let mut shots = Vec::new();
        for d in ds {
            let img = i.still(CaptureTarget::Display { id: d.id.clone(), rect: None }).await?;
            shots.push((img, Shot::of("screen", None, Some(rv(d.frame)))));
        }
        let mut out = Vec::new();
        for (img, shot) in shots {
            out.push(i.finish(img, shot, purpose.clone(), external).await?);
        }
        Ok(Done::ok().result(if out.len() == 1 { out.remove(0) } else { json!(out) }))
    }

    async fn repeat(&self, inv: &Invocation) -> CmdResult {
        let i = &self.0;
        let purpose = shot_args(inv)?;
        if i.cancel_countdown(Some(inv.command.as_str())) {
            return cancelled();
        }
        #[derive(serde::Deserialize)]
        struct Last {
            display: String,
            rect: RectVm,
        }
        let last: Last = i
            .ctx
            .env
            .state
            .get(MODULE_ID, LAST_AREA)
            .and_then(|v| serde_json::from_value(v).ok())
            .ok_or_else(|| failed("capture.error.no_area"))?;
        let external = !inv.origin.is_user_surface();
        if let Some(t) = i.access().await? {
            return i.picked(t, purpose, external).await;
        }
        let d = i.displays().await?.into_iter().find(|d| d.id.0 == last.display);
        // 디스플레이가 없어졌거나 작아졌으면 엉뚱한 곳을 찍지 않는다.
        let fits = d.is_some_and(|d| {
            let f = rv(d.frame);
            let r = f.intersect(&last.rect);
            r.w > 0.0 && (r.w - last.rect.w).abs() < 0.5 && (r.h - last.rect.h).abs() < 0.5
        });
        if !fits {
            return Err(failed("capture.error.area_gone"));
        }
        if let Purpose::Shot { delay: s @ 1.., .. } = purpose {
            i.countdown(s, last.rect, inv.command.as_str()).await?;
        }
        let img = i.still(area_target(&last.display, &last.rect)).await?;
        let v = i.finish(img, Shot::of("area", None, Some(last.rect)), purpose, external).await?;
        Ok(Done::ok().result(v))
    }
}

#[async_trait]
impl ModuleInstance for Capture {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        let i = &self.0;
        let id = inv.command.as_str();
        // 멈추거나 치우는 일에는 허용을 묻지 않는다.
        let stopping = matches!(
            id,
            "capture.record.pause" | "capture.record.discard" | "capture.upload.cancel" | "capture.pin.close-all"
        ) || (id == "capture.record.toggle" && i.recording());
        if !stopping {
            i.admit(&inv.origin).await?;
        }
        match id {
            "capture.screenshot.area" => i.select(&inv, Mode::Area, shot_args(&inv)?).await,
            "capture.screenshot.window" => i.select(&inv, Mode::Window, shot_args(&inv)?).await,
            "capture.screenshot.screen" => self.screen(&inv).await,
            "capture.screenshot.repeat" => self.repeat(&inv).await,
            "capture.screenshot.scroll" => {
                if i.st.lock().scrolling {
                    i.st.lock().scroll_stop = true;
                    return Ok(Done::ok());
                }
                i.select(&inv, Mode::Area, Purpose::Scroll { manual: inv.str_arg("mode") == Some("manual") }).await
            }
            "capture.pin.area" => i.select(&inv, Mode::Area, Purpose::Pin).await,
            "capture.color.pick" => {
                let format = inv.str_arg("format").and_then(ColorFormat::parse).unwrap_or(i.cfg.read().color_format);
                i.select(&inv, Mode::Color, Purpose::Color { format }).await
            }
            "capture.ruler.show" => i.select(&inv, Mode::Ruler, Purpose::Ruler).await,
            "capture.text.recognize" => match inv.str_arg("source") {
                Some("last") => {
                    let img = i.readable(i.last_id().await?).await?;
                    Ok(Done::ok().result(i.recognize((*img).clone()).await?))
                }
                Some("clipboard") => Ok(Done::ok().result(i.recognize(i.clipboard_image().await?).await?)),
                _ => i.select(&inv, Mode::Area, Purpose::Text).await,
            },
            "capture.record.toggle" => {
                if i.toggle_recording().await? {
                    return Ok(Done::ok());
                }
                let gif = inv.str_arg("format").map(|f| f == "gif");
                let purpose = Purpose::Record { gif };
                match inv.str_arg("target") {
                    Some("screen") => {
                        if let Some(t) = i.access().await? {
                            return i.picked(t, purpose, false).await;
                        }
                        let d = i.pointer_display().await?;
                        let area = rv(d.frame);
                        i.setup_recording(CaptureTarget::Display { id: d.id, rect: None }, area, gif).await?;
                        // 화면 앞에 사람이 없을 수 있는 호출은 옵션 막대에서 기다리지 않는다.
                        if !inv.origin.is_user_surface() {
                            i.start_recording().await?;
                        }
                        Ok(Done::ok())
                    }
                    Some("window") => i.select(&inv, Mode::Window, purpose).await,
                    _ => i.select(&inv, Mode::Area, purpose).await,
                }
            }
            "capture.record.pause" => i.pause_recording().await,
            "capture.record.discard" => i.discard_recording().await,
            "capture.pin.clipboard" => {
                let img = Arc::new(i.clipboard_image().await?);
                i.pin(img, None, None).await?;
                Ok(Done::ok())
            }
            "capture.pin.close-all" => i.close_all_pins().await,
            "capture.pin.click-through" => i.toggle_click_through().await,
            "capture.last.copy" => i.act(i.last_id().await?, "copy").await,
            "capture.last.annotate" => i.act(i.last_id().await?, "annotate").await,
            "capture.last.pin" => i.act(i.last_id().await?, "pin").await,
            "capture.last.save" => i.act(i.last_id().await?, "save").await,
            "capture.last.reveal" => i.act(i.last_id().await?, "reveal").await,
            "capture.last.upload" => {
                let id = i.last_id().await?;
                i.upload_capture(id, inv.str_arg("target")).await
            }
            "capture.upload.file" => {
                let path = name::expand(inv.str_arg("path").unwrap_or(""));
                i.upload_file(path, inv.str_arg("target"), None).await
            }
            "capture.upload.cancel" => i.cancel_upload(),
            "capture.upload.retry" => i.retry_upload().await,
            "capture.editor.open" => {
                let img = match inv.str_arg("path").filter(|p| !p.is_empty()) {
                    Some(p) => {
                        let p = name::expand(p);
                        let worker = i.worker.clone();
                        i.ctx
                            .blocking(move |_| open_image(&*worker, &p))
                            .await
                            .ok_or_else(|| failed("capture.error.open_image"))?
                    }
                    None => i.clipboard_image().await?,
                };
                let id = i.remember(Arc::new(img), Shot::of("import", None, None), None).await;
                i.open_editor(id, false).await?;
                Ok(Done::ok())
            }
            "capture.history.show" => i.show_history(inv.str_arg("query").unwrap_or("")).await,
            "capture.history.clear" => {
                let age = inv
                    .i64_arg("older_than")
                    .or_else(|| inv.str_arg("older_than").and_then(x_core::args::parse_duration));
                let before = age.map(|s| x_core::unix_now() - s);
                let n = i
                    .with_history(move |h| h.clear(before))
                    .await
                    .and_then(Result::ok)
                    .ok_or_else(|| failed("capture.error.history"))?;
                i.st.lock().last = None;
                i.forget_missing().await;
                i.refresh_history().await;
                Ok(Done::ok()
                    .feedback(Feedback::success(
                        "icon.system.trash",
                        LocalizedText::new("capture.done.cleared").arg("n", n),
                    ))
                    .result(json!({ "deleted": n })))
            }
            _ => Err(CommandError::UnknownCommand(inv.command.0)),
        }
    }

    async fn on_config_changed(&self, config: &toml::Value) -> Result<(), ModuleError> {
        *self.0.cfg.write() = CaptureConfig::from_toml(config);
        self.0.publish_thumbs();
        self.0.maintain().await;
        Ok(())
    }

    async fn on_intent(&self, surface: &str, intent: Value) {
        let i = &self.0;
        let id = |k: &str| intent.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match surface {
            "overlay" => i.on_overlay(intent).await,
            "countdown" => {
                i.cancel_countdown(None);
            }
            "permission" => i.answer(id("id")),
            "scroll" => i.st.lock().scroll_stop = true,
            "thumb" => i.on_thumb(intent).await,
            "pin" => i.on_pin(intent).await,
            "editor" => i.on_editor(intent).await,
            "record" => i.on_record(intent).await,
            "history" => i.on_history(intent).await,
            "code" => i.on_code(&id("id")).await,
            _ => {}
        }
    }

    async fn stop(&self) {
        let i = &self.0;
        i.cancel_selection();
        i.cancel_countdown(None);
        i.st.lock().scroll_stop = true;
        i.close_editor().await;
        i.shutdown_recording().await;
        let _ = i.cancel_upload();
        // 고정 창은 화면에서만 내린다. 목록이 남아 있어 다음에 복원된다.
        i.st.lock().pins.clear();
        i.view("capture.pins", PinsVm::default());
        let timers: Vec<TimerId> = {
            let mut st = i.st.lock();
            let daily = st.daily.take();
            let t = st.thumbs.iter().filter_map(|t| t.timer).chain(daily).collect();
            st.thumbs.clear();
            t
        };
        timers.into_iter().for_each(|t| i.ctx.env.scheduler.cancel(t));
        i.purge_drags(|_| true).await;
        i.publish_thumbs();
        i.hide_all();
        let bus = &i.ctx.env.bus;
        bus.set("capture.pin.count", json!(0));
        bus.set("ui.status.capture", json!([]));
    }

    /// 녹화 중이거나 창이 떠 있으면 남는다 (§1). 기록을 꺼서 메모리에만 있는 마지막 캡처도 버리지 않는다.
    fn idle(&self) -> bool {
        let st = self.0.st.lock();
        !(st.session.is_some()
            || st.countdown.is_some()
            || st.ask.is_some()
            || st.scrolling
            || !st.thumbs.is_empty()
            || !st.pins.is_empty()
            || !st.drags.is_empty()
            || st.editor.is_some()
            || st.history.open
            || st.rec.busy()
            || st.job.as_ref().is_some_and(|j| j.running)
            || st.code.is_some()
            || !st.mem.is_empty()
            || st.indexing)
    }

    fn status(&self) -> Value {
        let busy = !self.idle();
        let st = self.0.st.lock();
        json!({ "busy": busy, "pins": st.pins.len(), "recording": st.rec.active() })
    }
}
