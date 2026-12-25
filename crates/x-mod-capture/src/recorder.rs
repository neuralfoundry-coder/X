//! 녹화 (FR-CAP-050–060): 옵션 막대 → 카운트다운 → 녹화 → 자르기 → 저장.
//!
//! 픽셀은 PAL 안에서만 흐른다. 여기서는 상태와 시간, 파일만 다룬다.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time::Instant;
use x_core::scheduler::TimerId;
use x_core::{CmdResult, CommandError, Done};
use x_i18n::LocalizedText;
use x_ipc::launch::Launcher;
use x_ipc::media::GifJob;
use x_pal::input::{HookMsg, Mods};
use x_pal::{
    Capability, CaptureTarget, MediaKind, OsKind, Permission, PixelImage, RecordEffect, RecordEvent, RecordSpec,
    Recording, SystemEvent, VideoCodec, WebcamShape, WebcamSpec,
};
use x_viewmodel::capture::{ButtonVm, RecordVm, RectVm};
use x_viewmodel::{HudKind, Level, ShellRequest, StatusItemVm, TileState, TileVm, WidgetStyle};

use crate::instance::{Inner, Shot, failed};
use crate::name;
use crate::{MODULE_ID, RECORDING_KEY};

/// 여유 공간이 이보다 적으면 녹화를 끝낸다 (FR-CAP-055).
pub const MIN_FREE: u64 = 500 * 1024 * 1024;
const TICK: Duration = Duration::from_secs(1);
const SPACE_EVERY: u32 = 5;
/// 모듈이 멈출 때 시작 중이던 녹화가 거두어지기를 기다리는 시간.
const START_CANCEL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Options {
    pub system_audio: bool,
    pub microphone: bool,
    pub gif: bool,
    pub webcam: bool,
    pub clicks: bool,
    pub keys: bool,
}

pub(crate) struct Setup {
    target: CaptureTarget,
    area: RectVm,
    opt: Options,
}

pub(crate) struct Active {
    rec: Arc<dyn Recording>,
    path: PathBuf,
    opt: Options,
    area: RectVm,
    border: bool,
    since: Instant,
    /// 앞서 녹화한 시간.
    before: Duration,
    paused: bool,
    /// 잠자기·잠금으로 스스로 멈췄다.
    auto_paused: bool,
    ticks: u32,
    timer: TimerId,
}

impl Active {
    fn elapsed(&self) -> Duration {
        self.before + if self.paused { Duration::ZERO } else { self.since.elapsed() }
    }
}

pub(crate) struct Trim {
    path: PathBuf,
    gif: bool,
    area: RectVm,
    duration_ms: u64,
}

/// 시작하는 중. PAL이 스트림을 여는 동안에는 끊을 수 없으므로 표시만 하고, 시작하는 쪽이 보고 거둔다.
#[derive(Clone)]
pub(crate) struct Starting {
    cancelled: Arc<AtomicBool>,
    /// 시작하는 쪽이 끝나면 닫힌다.
    done: watch::Receiver<()>,
    /// 준비하는 동안 온 이벤트. 시작한 뒤에 처리한다.
    early: Arc<Mutex<Option<RecordEvent>>>,
}

#[derive(Default)]
pub(crate) enum RecState {
    #[default]
    Off,
    Setup(Setup),
    /// 카운트다운과 스트림 준비.
    Starting(Starting),
    Active(Active),
    Trim(Trim),
    Saving,
}

impl RecState {
    pub fn busy(&self) -> bool {
        !matches!(self, RecState::Off)
    }
    pub fn active(&self) -> bool {
        matches!(self, RecState::Active(_))
    }
}

pub fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

fn key_label(key: x_pal::input::Key, mods: Mods, os: OsKind) -> String {
    let names = if os == OsKind::Macos { ["⌃", "⌥", "⇧", "⌘"] } else { ["Ctrl+", "Alt+", "Shift+", "Win+"] };
    let mut s: String = [Mods::CTRL, Mods::ALT, Mods::SHIFT, Mods::CMD]
        .into_iter()
        .zip(names)
        .filter(|(m, _)| mods.contains(*m))
        .map(|(_, n)| n)
        .collect();
    s.push_str(&key.name());
    s
}

impl Inner {
    pub fn recording(&self) -> bool {
        self.st.lock().rec.active()
    }

    fn work_dir(&self) -> PathBuf {
        self.ctx.env.cache_dir.join("capture")
    }

    /// 진행 중인 것을 끝낸다. 새로 시작해야 하면 `false`.
    pub async fn toggle_recording(self: &Arc<Self>) -> Result<bool, CommandError> {
        enum Now {
            Off,
            Close,
            Countdown,
            Stop,
            Busy,
        }
        let now = match &self.st.lock().rec {
            RecState::Off => Now::Off,
            RecState::Setup(_) => Now::Close,
            RecState::Starting(_) => Now::Countdown,
            RecState::Active(_) => Now::Stop,
            RecState::Trim(_) | RecState::Saving => Now::Busy,
        };
        match now {
            Now::Off => return Ok(false),
            Now::Close => self.close_setup(),
            Now::Countdown => self.cancel_start(),
            Now::Stop => self.stop_recording(true).await?,
            Now::Busy => return Err(failed("capture.error.record_unsaved")),
        }
        Ok(true)
    }

    /// 시작하는 중이면 시작하지 않게 한다.
    fn cancel_start(&self) {
        if let RecState::Starting(s) = &self.st.lock().rec {
            s.cancelled.store(true, Ordering::SeqCst);
        }
        self.stop_countdown();
    }

    fn close_setup(&self) {
        self.st.lock().rec = RecState::Off;
        self.view("capture.record", off());
    }

    /// 대상이 정해졌다. 옵션 막대를 띄운다.
    pub async fn setup_recording(
        self: &Arc<Self>,
        target: CaptureTarget,
        area: RectVm,
        gif: Option<bool>,
    ) -> Result<(), CommandError> {
        self.ctx.blocking(|p| p.capture.record_capabilities()).await.require()?;
        let pro = self.pro();
        let opt = {
            let c = &self.cfg.read().record;
            Options {
                system_audio: c.system_audio,
                microphone: c.microphone,
                gif: gif.unwrap_or(c.gif),
                webcam: c.webcam && pro,
                clicks: c.show_clicks && pro,
                keys: c.show_keys && pro,
            }
        };
        {
            let mut st = self.st.lock();
            if !matches!(st.rec, RecState::Off | RecState::Setup(_)) {
                return Err(failed("capture.error.record_unsaved"));
            }
            st.rec = RecState::Setup(Setup { target, area, opt });
        }
        self.publish_setup().await;
        Ok(())
    }

    async fn publish_setup(&self) {
        let (mic, cam, hook) = self
            .ctx
            .blocking(|p| {
                (
                    p.capture.media_capabilities(MediaKind::Microphone),
                    p.capture.media_capabilities(MediaKind::Camera),
                    p.input.capabilities(),
                )
            })
            .await;
        let pro = self.pro();
        let (area, o) = match &self.st.lock().rec {
            RecState::Setup(s) => (s.area, s.opt),
            _ => return,
        };
        // 권한이 없으면 누를 수 있게 두고 누를 때 요청한다. 방법이 없을 때만 끈다.
        let why = |c: Option<&Capability>, needs_pro: bool| {
            if needs_pro && !pro {
                return Some(self.t("error.command.pro_required"));
            }
            match c {
                Some(Capability::Unsupported { reason }) => Some(self.render(reason)),
                _ => None,
            }
        };
        let hook_reason = |needs_pro| match &hook {
            Capability::Blocked { reason, .. } if pro => Some(self.render(reason)),
            c => why(Some(c), needs_pro),
        };
        let b = |id: &str, icon: &str, on: bool, disabled: Option<String>| ButtonVm {
            on: on && disabled.is_none(),
            disabled,
            ..ButtonVm::new(id, icon, self.t(&format!("capture.record.option.{id}")))
        };
        self.view(
            "capture.record",
            RecordVm {
                phase: "setup".into(),
                area,
                show_border: area.w > 0.0,
                toggles: vec![
                    b("system-audio", "icon.capture.audio", o.system_audio, None),
                    b("microphone", "icon.capture.microphone", o.microphone, why(Some(&mic), false)),
                    b("gif", "icon.capture.gif", o.gif, None),
                    b("webcam", "icon.capture.webcam", o.webcam, why(Some(&cam), true)),
                    b("clicks", "icon.capture.clicks", o.clicks, hook_reason(true)),
                    b("keys", "icon.capture.keys", o.keys, hook_reason(true)),
                ],
                start: self.t("capture.record.start"),
                cancel: self.t("capture.ask.cancel"),
                ..Default::default()
            },
        );
    }

    async fn toggle_option(&self, id: &str) {
        let media = match id {
            "microphone" => Some((MediaKind::Microphone, Permission::Microphone)),
            "webcam" => Some((MediaKind::Camera, Permission::Camera)),
            _ => None,
        };
        if let Some((kind, permission)) = media {
            let c = self.ctx.blocking(move |p| p.capture.media_capabilities(kind)).await;
            if let Capability::Blocked { reason, .. } = c {
                let request = ShellRequest::RequestPermission { permission: permission.id().into() };
                self.ctx.env.shell.request(request);
                self.hud(HudKind::Warning, "icon.warning", reason, None);
                return;
            }
        }
        let pro = self.pro();
        if let RecState::Setup(s) = &mut self.st.lock().rec {
            let o = &mut s.opt;
            match id {
                "system-audio" => o.system_audio = !o.system_audio,
                "microphone" => o.microphone = !o.microphone,
                "gif" => o.gif = !o.gif,
                "webcam" if pro => o.webcam = !o.webcam,
                "clicks" if pro => o.clicks = !o.clicks,
                "keys" if pro => o.keys = !o.keys,
                _ => {}
            }
        }
        let keys = matches!(&self.st.lock().rec, RecState::Setup(s) if s.opt.keys);
        if id == "keys" && keys {
            self.warn("capture.warn.keys_visible");
        }
        self.publish_setup().await;
    }

    /// 녹화가 쓰는 볼륨의 여유 공간. 찍는 동안은 캐시에, 끝나면 저장 폴더에 쓰므로 둘 중 적은 쪽이다.
    async fn free(&self) -> u64 {
        let (work, save) = (self.work_dir(), name::expand(&self.cfg.read().save_dir));
        self.ctx
            .blocking(move |p| {
                std::fs::create_dir_all(&work).ok();
                // 저장 폴더는 아직 없을 수 있다. 만들어질 볼륨은 가장 가까운 상위 폴더와 같다.
                let save = save.ancestors().find(|d| d.exists()).map(Path::to_path_buf);
                [Some(work), save].into_iter().flatten().filter_map(|d| p.capture.free_bytes(&d).ok()).min()
            })
            .await
            // 알 수 없으면 막지 않는다.
            .unwrap_or(u64::MAX)
    }

    pub async fn start_recording(self: &Arc<Self>) -> Result<(), CommandError> {
        // 이 함수가 끝나면 `done`이 닫힌다.
        let (_done, done) = watch::channel(());
        let gate = Starting { cancelled: Arc::default(), done, early: Arc::default() };
        let s = {
            let mut st = self.st.lock();
            match std::mem::replace(&mut st.rec, RecState::Starting(gate.clone())) {
                RecState::Setup(s) => s,
                other => {
                    st.rec = other;
                    return Err(CommandError::Ignored);
                }
            }
        };
        self.view("capture.record", off());
        let r = self.begin(s, &gate).await;
        if r.is_err() {
            self.st.lock().rec = RecState::Off;
            self.view("capture.record", off());
            self.publish_recording();
        }
        r
    }

    async fn begin(self: &Arc<Self>, s: Setup, gate: &Starting) -> Result<(), CommandError> {
        let cancelled = || gate.cancelled.load(Ordering::SeqCst);
        if self.free().await < MIN_FREE {
            return Err(failed("capture.error.no_space"));
        }
        let c = self.cfg.read().record.clone();
        if c.countdown_s > 0 {
            self.countdown(c.countdown_s, s.area, "capture.record.toggle").await?;
        }
        if cancelled() {
            return Err(CommandError::Cancelled);
        }
        let path = self.work_dir().join(format!("rec-{:016x}.mp4", rand::random::<u64>()));
        let webcam = s.opt.webcam.then(|| {
            let half = c.webcam_size / 2.0;
            let at = |far: bool| if far { 1.0 - half - 0.03 } else { half + 0.03 };
            WebcamSpec {
                shape: if c.webcam_rounded { WebcamShape::Rounded } else { WebcamShape::Circle },
                cx: at(c.webcam_corner.ends_with("right")),
                cy: at(c.webcam_corner.starts_with("bottom")),
                size: c.webcam_size,
                mirror: c.webcam_mirror,
            }
        });
        let mut options = self.options(c.cursor);
        options.shadow = false;
        let effects = s.opt.clicks || s.opt.keys;
        let spec = RecordSpec {
            target: s.target.clone(),
            options,
            path: path.clone(),
            codec: if c.hevc { VideoCodec::Hevc } else { VideoCodec::H264 },
            fps: c.fps,
            native_scale: c.native_scale,
            system_audio: s.opt.system_audio,
            microphone: s.opt.microphone,
            webcam,
            effects,
        };
        // 죽어도 다음 시작 때 살릴 수 있게 먼저 적는다 (FR-CAP-058).
        self.ctx.env.state.set(MODULE_ID, RECORDING_KEY, json!({ "path": path }));
        let (weak, tasks) = (self.weak(), self.ctx.tasks.clone());
        let listener = Box::new(move |ev: RecordEvent| {
            if let Some(i) = weak.upgrade() {
                tasks.spawn(async move { i.on_record_event(ev).await });
            }
        });
        let rec: Arc<dyn Recording> = match self.ctx.blocking(move |p| p.capture.record(spec, listener)).await {
            Ok(r) => Arc::from(r),
            Err(e) => {
                self.ctx.env.state.remove(MODULE_ID, RECORDING_KEY);
                let _ = std::fs::remove_file(&path);
                return Err(e.into());
            }
        };
        if effects {
            self.observe_input();
        }
        let timer = self.timer(TICK, true, |i| Box::pin(async move { i.tick().await }));
        let active = RecState::Active(Active {
            rec: rec.clone(),
            path: path.clone(),
            opt: s.opt,
            area: s.area,
            // 움직이는 창에는 테두리를 고정할 수 없다.
            border: matches!(s.target, CaptureTarget::Display { rect: Some(_), .. }),
            since: Instant::now(),
            before: Duration::ZERO,
            paused: false,
            auto_paused: false,
            ticks: 0,
            timer,
        });
        // 확인과 바꾸기를 한 잠금 안에서 한다. 이 뒤의 정지는 녹화 중 정지로 처리된다.
        let started = {
            let mut st = self.st.lock();
            let ok = !cancelled();
            if ok {
                st.rec = active;
            }
            ok
        };
        if !started {
            self.ctx.env.scheduler.cancel(timer);
            if effects {
                let _ = self.ctx.env.input.set_observe(false);
            }
            self.ctx
                .blocking(move |_| {
                    let _ = rec.stop();
                    let _ = std::fs::remove_file(&path);
                })
                .await;
            self.ctx.env.state.remove(MODULE_ID, RECORDING_KEY);
            return Err(CommandError::Cancelled);
        }
        self.publish_recording();
        let early = gate.early.lock().take();
        if let Some(ev) = early {
            let me = self.clone();
            self.ctx.tasks.spawn(async move { me.on_record_event(ev).await });
        }
        Ok(())
    }

    /// 키와 클릭을 녹화에 넘긴다. 녹화 중에만 관찰하고 어디에도 적지 않는다 (FR-CAP-060).
    fn observe_input(self: &Arc<Self>) {
        if !std::mem::replace(&mut self.st.lock().observing, true) {
            let weak = self.weak();
            let os = self.ctx.env.platform.os;
            self.ctx.env.input.subscribe(Arc::new(move |m| {
                if !matches!(m, HookMsg::ObservedClick | HookMsg::ObservedKey { .. }) {
                    return;
                }
                let Some(i) = weak.upgrade() else { return };
                let (rec, opt) = match &i.st.lock().rec {
                    RecState::Active(a) if !a.paused => (a.rec.clone(), a.opt),
                    _ => return,
                };
                let effect = match m {
                    HookMsg::ObservedClick if opt.clicks => {
                        i.ctx.env.platform.capture.pointer().ok().map(RecordEffect::Click)
                    }
                    // 암호를 입력하는 중이면 그리지 않는다. 녹화된 글자는 되돌릴 수 없다.
                    HookMsg::ObservedKey { .. } if i.ctx.env.platform.host.secure_input() => None,
                    HookMsg::ObservedKey { key, mods } if opt.keys => Some(RecordEffect::Key(key_label(key, mods, os))),
                    _ => None,
                };
                if let Some(e) = effect {
                    rec.effect(e);
                }
            }));
        }
        if self.ctx.env.input.set_observe(true).is_err() {
            self.warn("capture.warn.no_effects");
        }
    }

    async fn tick(self: Arc<Self>) {
        let (rec, check) = match &mut self.st.lock().rec {
            RecState::Active(a) => {
                a.ticks += 1;
                (a.rec.clone(), !a.paused && a.ticks.is_multiple_of(SPACE_EVERY))
            }
            _ => return,
        };
        self.ctx.blocking(move |_| rec.check()).await;
        self.publish_recording();
        if check && self.free().await < MIN_FREE {
            self.warn("capture.warn.space_stopped");
            if let Err(e) = self.stop_recording(true).await {
                self.report(&e);
            }
        }
    }

    /// 신호, 상태 항목, 타일, 테두리. 상태 항목은 설정으로 끌 수 없다 (FR-CAP-095).
    fn publish_recording(&self) {
        let now = match &self.st.lock().rec {
            RecState::Active(a) => Some((a.elapsed(), a.paused, a.area, a.border)),
            _ => None,
        };
        let bus = &self.ctx.env.bus;
        bus.set("capture.record.active", json!(now.is_some()));
        let Some((elapsed, paused, area, border)) = now else {
            bus.set("ui.status.capture", json!([]));
            bus.set("ui.tiles.capture", json!([]));
            return;
        };
        let time = clock(elapsed);
        let state = self.t(if paused { "capture.record.paused" } else { "capture.record.recording" });
        bus.set(
            "ui.status.capture",
            serde_json::to_value([StatusItemVm {
                id: "capture.record".into(),
                style: WidgetStyle::Text,
                icon: if paused { "icon.capture.pause" } else { "icon.capture.record" }.into(),
                text: time.clone(),
                text2: String::new(),
                fraction: None,
                series: Vec::new(),
                level: Level::Normal,
                tooltip: format!("{state} · {}", self.t("cmd.capture.record.toggle.title")),
                command: "capture.record.toggle".into(),
                args_json: String::new(),
            }])
            .unwrap_or_default(),
        );
        let tile = |id: &str, title: String, icon: &str, command: &str| TileVm {
            id: id.into(),
            title,
            subtitle: format!("{state} {time}"),
            icon: icon.into(),
            state: TileState::On,
            command: command.into(),
            args_json: String::new(),
            cols: 1,
            rows: 1,
            jobs: vec![],
        };
        bus.set(
            "ui.tiles.capture",
            serde_json::to_value([
                tile(
                    "capture.record.stop",
                    self.t("capture.record.stop"),
                    "icon.capture.stop",
                    "capture.record.toggle",
                ),
                tile(
                    "capture.record.pause",
                    self.t(if paused { "capture.record.resume" } else { "capture.record.pause_short" }),
                    if paused { "icon.capture.record" } else { "icon.capture.pause" },
                    "capture.record.pause",
                ),
            ])
            .unwrap_or_default(),
        );
        self.view(
            "capture.record",
            RecordVm { phase: "recording".into(), area, show_border: border, paused, ..Default::default() },
        );
    }

    async fn set_paused(&self, pause: bool, auto: bool) -> Result<(), CommandError> {
        let rec = match &self.st.lock().rec {
            RecState::Active(a) if a.paused != pause => a.rec.clone(),
            RecState::Active(_) => return Ok(()),
            _ => return Err(failed("capture.error.not_recording")),
        };
        self.ctx.blocking(move |_| if pause { rec.pause() } else { rec.resume() }).await?;
        if let RecState::Active(a) = &mut self.st.lock().rec {
            if pause {
                a.before = a.elapsed();
            } else {
                a.since = Instant::now();
            }
            a.paused = pause;
            a.auto_paused = pause && auto;
        }
        self.publish_recording();
        Ok(())
    }

    pub async fn pause_recording(&self) -> CmdResult {
        let paused = match &self.st.lock().rec {
            RecState::Active(a) => a.paused,
            _ => return Err(failed("capture.error.not_recording")),
        };
        self.set_paused(!paused, false).await?;
        Ok(Done::ok())
    }

    /// 잠들거나 잠기면 멈추고, 돌아오면 이어 갈지 묻는다 (§11).
    pub async fn on_system(self: &Arc<Self>, ev: SystemEvent) {
        if let SystemEvent::ScreenLocked(on) = ev {
            self.st.lock().locked = on;
        }
        match ev {
            SystemEvent::WillSleep | SystemEvent::ScreenLocked(true) => {
                let _ = self.set_paused(true, true).await;
            }
            _ => {
                let ask = {
                    let st = self.st.lock();
                    // 잠긴 채 깨어나면 물음이 보이지 않는다. 잠금이 풀릴 때 묻는다.
                    !st.locked && matches!(&st.rec, RecState::Active(a) if a.auto_paused)
                };
                if ask {
                    self.hud(
                        HudKind::Warning,
                        "icon.capture.pause",
                        LocalizedText::new("capture.warn.auto_paused"),
                        Some(("capture.record.resume", "capture.record.pause")),
                    );
                }
            }
        }
    }

    async fn on_record_event(self: Arc<Self>, ev: RecordEvent) {
        {
            let st = self.st.lock();
            match &st.rec {
                RecState::Active(_) => {}
                RecState::Starting(s) => {
                    *s.early.lock() = Some(ev);
                    return;
                }
                _ => return,
            }
        }
        match ev {
            RecordEvent::TargetGone => self.warn("capture.warn.target_gone"),
            RecordEvent::Failed(e) => {
                tracing::warn!(error = %e, "녹화 스트림이 끊겼다");
                self.warn("capture.warn.record_failed");
            }
        }
        if let Err(e) = self.stop_recording(true).await {
            self.report(&e);
        }
    }

    /// 멈춘다. `ask`면 자르기 화면을 띄운다.
    async fn stop_recording(self: &Arc<Self>, ask: bool) -> Result<(), CommandError> {
        let a = {
            let mut st = self.st.lock();
            match std::mem::replace(&mut st.rec, RecState::Saving) {
                RecState::Active(a) => a,
                other => {
                    st.rec = other;
                    return Ok(());
                }
            }
        };
        self.ctx.env.scheduler.cancel(a.timer);
        if a.opt.clicks || a.opt.keys {
            let _ = self.ctx.env.input.set_observe(false);
        }
        self.publish_recording();
        let (rec, path) = (a.rec.clone(), a.path.clone());
        let info = self
            .ctx
            .blocking(move |p| {
                let stopped = rec.stop();
                p.capture.video_info(&path).map_err(|e| stopped.err().unwrap_or(e))
            })
            .await;
        let info = match info {
            Ok(i) if i.duration_ms > 0 => i,
            _ => {
                // 재생할 것이 없다. 파일은 지우지 않고 다음 시작 때 한 번 더 본다.
                self.st.lock().rec = RecState::Off;
                self.view("capture.record", off());
                return Err(failed("capture.error.record_empty"));
            }
        };
        let t = Trim { path: a.path, gif: a.opt.gif, area: a.area, duration_ms: info.duration_ms };
        if !ask {
            let end = t.duration_ms;
            return self.store(t, 0, end).await;
        }
        let vm = self.trim_vm(&t);
        self.st.lock().rec = RecState::Trim(t);
        self.view("capture.record", vm);
        Ok(())
    }

    fn trim_vm(&self, t: &Trim) -> RecordVm {
        RecordVm {
            phase: "trim".into(),
            area: t.area,
            path: t.path.to_string_lossy().into_owned(),
            duration_ms: t.duration_ms,
            start_ms: 0,
            end_ms: t.duration_ms,
            save: self.t("capture.action.save"),
            discard: self.t("capture.record.discard"),
            range_label: self.t("capture.record.range"),
            ..Default::default()
        }
    }

    /// 자르고, 필요하면 GIF로 바꿔 저장 위치에 둔다.
    async fn store(self: &Arc<Self>, t: Trim, start_ms: u64, end_ms: u64) -> Result<(), CommandError> {
        self.view("capture.record", off());
        let (start, end) = (start_ms.min(t.duration_ms), end_ms.min(t.duration_ms));
        let trim = (end > start && (start > 0 || end < t.duration_ms)).then_some((start, end));
        if t.gif {
            self.hud(HudKind::Info, "icon.capture.gif", LocalizedText::new("capture.record.converting"), None);
        }
        let shot = Shot { video: true, ..Shot::of("record", None, None) };
        let r = self.export(t.path.clone(), trim, t.gif, &shot).await;
        match r {
            Ok((file, frame, as_gif)) => {
                self.ctx.env.state.remove(MODULE_ID, RECORDING_KEY);
                self.st.lock().rec = RecState::Off;
                if t.gif && !as_gif {
                    self.warn("capture.warn.gif_failed");
                }
                let frame = Arc::new(frame);
                let id = self.remember(frame.clone(), shot, Some(file.clone())).await;
                self.add_thumb(id, &frame, Some(file), true).await;
                Ok(())
            }
            Err(e) => {
                tracing::warn!(error = %e, "녹화를 저장하지 못했다");
                let vm = self.trim_vm(&t);
                self.st.lock().rec = RecState::Trim(t);
                self.view("capture.record", vm);
                Err(failed("capture.error.save"))
            }
        }
    }

    /// (저장한 파일, 대표 프레임, GIF로 저장했는가)
    async fn export(
        &self,
        src: PathBuf,
        trim: Option<(u64, u64)>,
        gif: bool,
        shot: &Shot,
    ) -> Result<(PathBuf, PixelImage, bool), String> {
        let (fps, width) = {
            let c = &self.cfg.read().record;
            (c.gif_fps, c.gif_max_width)
        };
        let info = {
            let s = src.clone();
            self.ctx.blocking(move |p| p.capture.video_info(&s)).await.unwrap_or_default()
        };
        let (dir, stem) = self.file_name(shot, info.w, info.h);
        let worker = self.worker.clone();
        self.ctx
            .blocking(move |p| {
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let mut work = src.clone();
                if let Some((a, b)) = trim {
                    work = src.with_extension("trim.mp4");
                    p.capture.trim(&src, &work, a, b).map_err(|e| e.to_string())?;
                }
                let mut frame = None;
                let _ = p.capture.video_frames(&work, 1, 1920, &mut |f| {
                    frame = Some(f);
                    false
                });
                let frame = frame.unwrap_or_else(|| PixelImage::filled(160, 90, 1.0, [40, 40, 40, 255]));
                let made = if gif { to_gif(p, &*worker, &work, &dir, &stem, fps, width).ok() } else { None };
                let as_gif = made.is_some();
                let file = match made {
                    Some(f) => {
                        let _ = std::fs::remove_file(&work);
                        f
                    }
                    None => move_to(&work, &name::unique(&dir, &stem, "mp4"))?,
                };
                if work != src {
                    let _ = std::fs::remove_file(&src);
                }
                Ok((file, frame, as_gif))
            })
            .await
    }

    pub async fn discard_recording(self: &Arc<Self>) -> CmdResult {
        let old = {
            let mut st = self.st.lock();
            match &st.rec {
                RecState::Off | RecState::Saving => return Err(failed("capture.error.not_recording")),
                RecState::Starting(_) => None,
                _ => Some(std::mem::take(&mut st.rec)),
            }
        };
        let Some(old) = old else {
            self.cancel_start();
            return Ok(Done::ok());
        };
        let path = match old {
            RecState::Active(a) => {
                self.ctx.env.scheduler.cancel(a.timer);
                let _ = self.ctx.env.input.set_observe(false);
                let _ = self.ctx.blocking(move |_| a.rec.stop()).await;
                Some(a.path)
            }
            RecState::Trim(t) => Some(t.path),
            _ => None,
        };
        if let Some(p) = path {
            let _ = std::fs::remove_file(p);
            self.ctx.env.state.remove(MODULE_ID, RECORDING_KEY);
        }
        self.publish_recording();
        self.view("capture.record", off());
        Ok(Done::ok())
    }

    /// 앞 실행에서 끝내지 못한 녹화를 저장 위치로 옮긴다 (FR-CAP-058). 다시 시작하지는 않는다.
    pub async fn rescue_recording(self: &Arc<Self>) {
        let state = &self.ctx.env.state;
        let path = state
            .get(MODULE_ID, RECORDING_KEY)
            .and_then(|v| v.get("path").and_then(Value::as_str).map(PathBuf::from))
            // 우리 작업 폴더의 파일만 건드린다.
            .filter(|p| p.parent() == Some(&*self.work_dir()));
        let Some(path) = path.filter(|p| p.exists()) else {
            state.remove(MODULE_ID, RECORDING_KEY);
            return;
        };
        let p2 = path.clone();
        let playable = self.ctx.blocking(move |p| p.capture.video_info(&p2)).await.is_ok_and(|i| i.duration_ms > 0);
        if !playable {
            let _ = std::fs::remove_file(&path);
            state.remove(MODULE_ID, RECORDING_KEY);
            self.warn("capture.warn.rescue_failed");
            return;
        }
        let shot = Shot { video: true, ..Shot::of("record", None, None) };
        match self.export(path, None, false, &shot).await {
            Ok((file, frame, _)) => {
                state.remove(MODULE_ID, RECORDING_KEY);
                self.remember(Arc::new(frame), shot, Some(file)).await;
                self.hud(
                    HudKind::Warning,
                    "icon.capture.record",
                    LocalizedText::new("capture.warn.rescued"),
                    Some(("capture.action.reveal", "capture.last.reveal")),
                );
            }
            Err(e) => tracing::warn!(error = %e, "녹화를 살리지 못했다. 다음 시작 때 다시 해 본다"),
        }
    }

    /// 모듈이 내려간다. 진행 중이던 녹화는 자르지 않고 그대로 저장한다.
    pub async fn shutdown_recording(self: &Arc<Self>) {
        let starting = match &self.st.lock().rec {
            RecState::Starting(s) => Some(s.done.clone()),
            _ => None,
        };
        if let Some(mut done) = starting {
            self.cancel_start();
            tokio::select! {
                // 보내는 값은 없다. 시작하는 쪽이 끝나 닫히면 오류로 깨어난다.
                _ = done.changed() => {}
                () = self.wait(START_CANCEL) => tracing::warn!("시작 중이던 녹화가 제때 끝나지 않았다"),
            }
        }
        let trim = {
            let mut st = self.st.lock();
            match std::mem::take(&mut st.rec) {
                RecState::Trim(t) => Some(t),
                other => {
                    st.rec = other;
                    None
                }
            }
        };
        let r = match trim {
            Some(t) => {
                let end = t.duration_ms;
                self.store(t, 0, end).await
            }
            None => self.stop_recording(false).await,
        };
        if let Err(e) = r {
            self.report(&e);
        }
    }

    pub async fn on_record(self: &Arc<Self>, v: Value) {
        let id = v.get("id").and_then(Value::as_str).unwrap_or("");
        match id {
            "start" => {
                // 카운트다운 동안 취소 의도를 받을 수 있게 따로 돌린다.
                let me = self.clone();
                self.ctx.tasks.spawn(async move {
                    if let Err(e) = me.start_recording().await {
                        me.report(&e);
                    }
                });
            }
            "cancel" => self.close_setup_if_open(),
            "save" => {
                let n = |k: &str| v.get(k).and_then(Value::as_u64);
                let t = {
                    let mut st = self.st.lock();
                    match std::mem::replace(&mut st.rec, RecState::Saving) {
                        RecState::Trim(t) => t,
                        other => {
                            st.rec = other;
                            return;
                        }
                    }
                };
                let end = n("end_ms").unwrap_or(t.duration_ms);
                let start = n("start_ms").unwrap_or(0);
                let me = self.clone();
                self.ctx.tasks.spawn(async move {
                    if let Err(e) = me.store(t, start, end).await {
                        me.report(&e);
                    }
                });
            }
            "discard" => {
                let _ = self.discard_recording().await;
            }
            other => self.toggle_option(other).await,
        }
    }

    fn close_setup_if_open(&self) {
        if matches!(self.st.lock().rec, RecState::Setup(_)) {
            self.close_setup();
        }
    }
}

fn off() -> RecordVm {
    RecordVm { phase: "off".into(), ..Default::default() }
}

fn move_to(src: &Path, dst: &Path) -> Result<PathBuf, String> {
    if std::fs::rename(src, dst).is_err() {
        // 다른 볼륨이면 옮길 수 없다.
        std::fs::copy(src, dst).map_err(|e| {
            let _ = std::fs::remove_file(dst);
            e.to_string()
        })?;
        let _ = std::fs::remove_file(src);
    }
    Ok(dst.to_path_buf())
}

/// 프레임은 이 프로세스가 직접 녹화한 파일에서 꺼내고, 색 줄이기와 GIF 쓰기는 작업 프로세스가 한다.
fn to_gif(
    p: &x_pal::Platform,
    worker: &dyn Launcher,
    src: &Path,
    dir: &Path,
    stem: &str,
    fps: u32,
    width: u32,
) -> Result<PathBuf, String> {
    let dst = name::unique(dir, stem, "gif");
    let f = std::fs::OpenOptions::new().write(true).create_new(true).open(&dst).map_err(|e| e.to_string())?;
    let run = || -> Result<(), String> {
        let mut g = GifJob::start(worker, &f, fps).map_err(|e| e.to_string())?;
        let mut bad = None;
        p.capture
            .video_frames(src, fps, width, &mut |f| {
                bad = g.push(f.w, f.h, &f.rgba).err();
                bad.is_none()
            })
            .map_err(|e| e.to_string())?;
        bad.map_or_else(|| g.finish(), Err).map_err(|e| e.to_string())
    };
    run().map(|()| dst.clone()).inspect_err(|e| {
        tracing::warn!(error = %e, "GIF로 바꾸지 못했다");
        let _ = std::fs::remove_file(&dst);
    })
}
