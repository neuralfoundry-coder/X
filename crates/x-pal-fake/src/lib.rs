//! 가짜 PAL (15 §2.3). 모든 트레이트를 하나의 스크립트형 세계 위에 구현한다.
//!
//! 할 수 있는 일:
//! - 창, 디스플레이, 장치, 배터리 상태를 만들고 바꾼다.
//! - 입력 이벤트를 주입한다 ([`Fake::inject`]).
//! - 능력 값을 조작한다 ([`Fake::set_capability`]).
//! - 호출 기록을 남긴다 ([`Fake::calls`]).
//! - 실패를 주입한다 ([`Fake::fail_next`]).
//! - OS별 능력 프로파일 ([`Profile`]).
#![forbid(unsafe_code)]

mod capture;
mod charge;
mod file_ops;
mod menubar;
mod network;
mod notifications;
mod peripherals;
pub mod selection;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use parking_lot::Mutex;
use x_pal::input::{Decision, HookCore, InputHub, RawEvent};
use x_pal::*;

/// 세 OS의 능력 차이를 흉내 낸다. 같은 시나리오를 프로파일마다 돌린다 (15 §2.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Macos,
    Windows,
    LinuxX11,
    LinuxWayland,
}

impl Profile {
    pub const ALL: [Profile; 4] = [Profile::Macos, Profile::Windows, Profile::LinuxX11, Profile::LinuxWayland];

    pub fn os(self) -> OsKind {
        match self {
            Profile::Macos => OsKind::Macos,
            Profile::Windows => OsKind::Windows,
            _ => OsKind::Linux,
        }
    }
}

/// 호출 기록 한 줄.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    SetFrame(WindowId, Rect),
    Focus(WindowId),
    Acquire(AwakeKind, String),
    Release(AssertionId),
    PointerSet(PointerValues),
    Launch(String),
    ClipboardWrite,
    Paste,
    /// 붙여넣은 순간의 클립보드 글.
    PasteText(String),
    CopyKey,
    Tap(x_pal::input::Key, usize),
    TypeText(String),
    OpenWith(String, String),
    SystemAction(SystemAction),
    SynthScroll(f64, f64),
    Terminate(i32, bool),
    Open(String),
}

/// 창이 요청을 어떻게 받아들이는지 (보정 표 시험용, specs/02 §8.5).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowQuirk {
    pub min_w: i32,
    pub min_h: i32,
    /// 크기 단위(터미널 글자 칸 등). 0이면 없음.
    pub size_step: i32,
    /// 첫 번째 크기 요청을 무시한다(`size-twice` 보정이 필요한 앱).
    pub ignore_first_resize: bool,
}

#[derive(Default)]
pub struct World {
    pub displays: Vec<Display>,
    pub windows: BTreeMap<WindowId, WindowInfo>,
    pub quirks: HashMap<WindowId, WindowQuirk>,
    pub resize_seen: HashMap<WindowId, bool>,
    pub focused: Option<WindowId>,
    pub caps: HashMap<&'static str, Capability>,
    pub calls: Vec<Call>,
    pub fail_next: HashMap<&'static str, PalError>,
    pub assertions: BTreeMap<u64, (AwakeKind, String)>,
    pub next_assertion: u64,
    pub battery: BatteryState,
    pub cpu: CpuSample,
    pub memory: MemorySample,
    pub volumes: Vec<VolumeSample>,
    pub disk_io: DiskIoCounters,
    pub network: Vec<NetCounters>,
    pub processes: Vec<ProcessSample>,
    pub pointer: PointerValues,
    pub natural_scroll: Option<bool>,
    pub devices: Vec<InputDevice>,
    pub apps: Vec<AppEntry>,
    pub files: Vec<FileHit>,
    pub clipboard: ClipContent,
    pub clipboard_count: u64,
    pub secrets: HashMap<String, Vec<u8>>,
    pub idle_seconds: f64,
    pub lid_closed: Option<bool>,
    pub on_ac: Option<bool>,
    pub hook: Option<HookCore>,
    pub display_listeners: Vec<Listener<()>>,
    pub window_listeners: Vec<Listener<WindowEvent>>,
    pub system_listeners: Vec<Listener<SystemEvent>>,
    pub app_listeners: Vec<Listener<()>>,
    /// 런처가 쓰는 선택·입력 상태.
    pub launcher: selection::LauncherWorld,
}

/// 가짜 PAL. `Arc<Fake>`를 그대로 각 트레이트 객체로 쓴다.
#[derive(Clone)]
pub struct Fake {
    pub profile: Profile,
    world: Arc<Mutex<World>>,
}

impl std::fmt::Debug for Fake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fake").field("profile", &self.profile).finish_non_exhaustive()
    }
}

pub const MAIN_DISPLAY: Rect = Rect::new(0, 0, 1920, 1080);
/// 메뉴바 25 px를 뺀 작업 영역.
pub const MAIN_WORK: Rect = Rect::new(0, 25, 1920, 1055);

impl Fake {
    /// 디스플레이 하나, 창 하나가 있는 기본 세계.
    pub fn new(profile: Profile) -> Self {
        let mut w = World {
            displays: vec![Display {
                id: DisplayId("main".into()),
                frame: MAIN_DISPLAY,
                work_area: MAIN_WORK,
                scale: 2.0,
                primary: true,
                builtin: true,
            }],
            battery: BatteryState {
                present: true,
                percent: Some(76.0),
                charging: Some(false),
                on_ac: Some(false),
                cycle_count: Some(120),
                health_percent: Some(92.0),
                ..Default::default()
            },
            pointer: PointerValues { speed: Some(0.5), acceleration: Some(true) },
            natural_scroll: None,
            on_ac: Some(false),
            lid_closed: Some(false),
            next_assertion: 1,
            ..Default::default()
        };
        w.windows.insert(
            WindowId(1),
            WindowInfo {
                id: WindowId(1),
                app_id: "com.example.editor".into(),
                pid: 100,
                frame: Rect::new(200, 200, 800, 600),
                fullscreen: false,
                movable: true,
                resizable: true,
                is_dialog: false,
                title: Some("secret title".into()),
            },
        );
        w.focused = Some(WindowId(1));
        if profile == Profile::LinuxWayland {
            w.caps.insert("windows", Capability::unsupported("pal.windows.wayland_unsupported"));
        }
        Self { profile, world: Arc::new(Mutex::new(w)) }
    }

    /// 이 가짜로 [`Platform`]을 만든다.
    pub fn platform(&self) -> Platform {
        let a = Arc::new(self.clone());
        Platform {
            os: self.profile.os(),
            displays: a.clone(),
            windows: a.clone(),
            input: a.clone(),
            power: a.clone(),
            battery: a.clone(),
            sensors: a.clone(),
            processes: a.clone(),
            pointer: a.clone(),
            devices: a.clone(),
            apps: a.clone(),
            files: a.clone(),
            clipboard: a.clone(),
            text: a.clone(),
            system_actions: a.clone(),
            system_state: a.clone(),
            secrets: a.clone(),
            capture: a.clone(),
            menubar: a.clone(),
            notifications: a.clone(),
            charge: a.clone(),
            network: a.clone(),
            peripherals: a.clone(),
            selection: a.clone(),
            file_ops: a.clone(),
        }
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut World) -> R) -> R {
        f(&mut self.world.lock())
    }

    pub fn calls(&self) -> Vec<Call> {
        self.world.lock().calls.clone()
    }

    pub fn clear_calls(&self) {
        self.world.lock().calls.clear();
    }

    pub fn set_capability(&self, service: &'static str, cap: Capability) {
        self.world.lock().caps.insert(service, cap);
    }

    /// 다음 `service` 호출 한 번을 실패시킨다.
    pub fn fail_next(&self, service: &'static str, err: PalError) {
        self.world.lock().fail_next.insert(service, err);
    }

    pub fn add_window(&self, info: WindowInfo) {
        let id = info.id;
        self.world.lock().windows.insert(id, info);
        self.emit_window(WindowEvent::Created(id));
    }

    pub fn close_window(&self, id: WindowId) {
        self.world.lock().windows.remove(&id);
        self.emit_window(WindowEvent::Closed(id));
    }

    /// 창 없이 앱만 활성화한다.
    pub fn activate(&self, app_id: &str) {
        self.emit_window(WindowEvent::AppActivated(app_id.to_string()));
    }

    pub fn focus_window(&self, id: Option<WindowId>) {
        let app = {
            let mut w = self.world.lock();
            w.focused = id;
            id.and_then(|i| w.windows.get(&i)).map(|i| i.app_id.clone())
        };
        if let Some(id) = id {
            self.emit_window(WindowEvent::Focused(id));
        }
        if let Some(app) = app {
            self.emit_window(WindowEvent::AppActivated(app));
        }
    }

    pub fn frame(&self, id: WindowId) -> Rect {
        self.world.lock().windows[&id].frame
    }

    pub fn set_quirk(&self, id: WindowId, q: WindowQuirk) {
        self.world.lock().quirks.insert(id, q);
    }

    pub fn set_displays(&self, displays: Vec<Display>) {
        let listeners = {
            let mut w = self.world.lock();
            w.displays = displays;
            std::mem::take(&mut w.display_listeners)
        };
        for l in &listeners {
            l(());
        }
        self.world.lock().display_listeners.extend(listeners);
    }

    pub fn emit_system(&self, ev: SystemEvent) {
        let listeners = std::mem::take(&mut self.world.lock().system_listeners);
        for l in &listeners {
            l(ev.clone());
        }
        self.world.lock().system_listeners.extend(listeners);
    }

    fn emit_window(&self, ev: WindowEvent) {
        let listeners = std::mem::take(&mut self.world.lock().window_listeners);
        for l in &listeners {
            l(ev.clone());
        }
        self.world.lock().window_listeners.extend(listeners);
    }

    /// 입력 이벤트를 주입한다. 훅이 없으면 `Pass`.
    pub fn inject(&self, ev: RawEvent, now_us: u64) -> Decision {
        let mut w = self.world.lock();
        match w.hook.as_mut() {
            Some(core) => core.on_event(&ev, false, now_us),
            None => Decision::Pass,
        }
    }

    /// OS가 훅을 끊었다가 다시 설치한 상황.
    pub fn simulate_hook_reinstall(&self, now_us: u64) {
        if let Some(core) = self.world.lock().hook.as_mut() {
            core.on_reinstalled(now_us);
        }
    }

    pub fn active_assertions(&self) -> Vec<(AwakeKind, String)> {
        self.world.lock().assertions.values().cloned().collect()
    }

    fn cap(&self, service: &'static str) -> Capability {
        self.world.lock().caps.get(service).cloned().unwrap_or(Capability::Available(()))
    }

    fn check(&self, service: &'static str) -> PalResult<()> {
        let mut w = self.world.lock();
        if let Some(e) = w.fail_next.remove(service) {
            return Err(e);
        }
        drop(w);
        self.cap(service).require()
    }

    fn log(&self, c: Call) {
        self.world.lock().calls.push(c);
    }
}

impl Displays for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("displays")
    }
    fn displays(&self) -> PalResult<Vec<Display>> {
        self.check("displays")?;
        Ok(self.world.lock().displays.clone())
    }
    fn watch(&self, listener: Listener<()>) {
        self.world.lock().display_listeners.push(listener);
    }
}

fn apply_quirk(req: Rect, q: &WindowQuirk, first: bool, current: Rect) -> Rect {
    let mut r = req;
    if q.ignore_first_resize && first {
        r.w = current.w;
        r.h = current.h;
    }
    r.w = r.w.max(q.min_w);
    r.h = r.h.max(q.min_h);
    if q.size_step > 0 {
        r.w -= r.w % q.size_step;
        r.h -= r.h % q.size_step;
    }
    r
}

impl Windows for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("windows")
    }
    fn focused(&self) -> PalResult<Option<WindowInfo>> {
        self.check("windows")?;
        let w = self.world.lock();
        Ok(w.focused.and_then(|id| w.windows.get(&id).cloned()))
    }
    fn get(&self, id: WindowId) -> PalResult<WindowInfo> {
        self.check("windows")?;
        self.world.lock().windows.get(&id).cloned().ok_or(PalError::NotFound)
    }
    fn list(&self) -> PalResult<Vec<WindowInfo>> {
        self.check("windows")?;
        Ok(self.world.lock().windows.values().cloned().collect())
    }
    fn set_frame(&self, id: WindowId, frame: Rect) -> PalResult<()> {
        self.check("windows")?;
        self.log(Call::SetFrame(id, frame));
        let mut w = self.world.lock();
        let quirk = w.quirks.get(&id).copied().unwrap_or_default();
        let first = !w.resize_seen.get(&id).copied().unwrap_or(false);
        w.resize_seen.insert(id, true);
        let win = w.windows.get_mut(&id).ok_or(PalError::NotFound)?;
        if !win.movable {
            return Err(PalError::Rejected { reason: "pal.windows.not_movable".into() });
        }
        let mut target = apply_quirk(frame, &quirk, first, win.frame);
        if !win.resizable {
            target.w = win.frame.w;
            target.h = win.frame.h;
        }
        win.frame = target;
        drop(w);
        self.emit_window(WindowEvent::Moved(id));
        Ok(())
    }
    fn focus(&self, id: WindowId) -> PalResult<()> {
        self.check("windows")?;
        self.log(Call::Focus(id));
        self.focus_window(Some(id));
        Ok(())
    }
    fn watch(&self, listener: Listener<WindowEvent>) {
        self.world.lock().window_listeners.push(listener);
    }
}

impl InputHub for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("input")
    }
    fn install(&self, core: HookCore) -> PalResult<()> {
        self.check("input")?;
        self.world.lock().hook = Some(core);
        Ok(())
    }
    fn uninstall(&self) {
        self.world.lock().hook = None;
    }
    fn installed(&self) -> bool {
        self.world.lock().hook.is_some()
    }
    fn synthesize_scroll(&self, dx_px: f64, dy_px: f64) -> PalResult<()> {
        self.log(Call::SynthScroll(dx_px, dy_px));
        Ok(())
    }
    fn release_synthesized(&self) {}
}

impl PowerAssertions for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("power")
    }
    fn acquire(&self, kind: AwakeKind, reason: &str) -> PalResult<AssertionId> {
        self.check("power")?;
        self.log(Call::Acquire(kind, reason.to_string()));
        let mut w = self.world.lock();
        let id = w.next_assertion;
        w.next_assertion += 1;
        w.assertions.insert(id, (kind, reason.to_string()));
        Ok(AssertionId(id))
    }
    fn release(&self, id: AssertionId) -> PalResult<()> {
        self.log(Call::Release(id));
        self.world.lock().assertions.remove(&id.0).map(|_| ()).ok_or(PalError::NotFound)
    }
}

impl Battery for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("battery")
    }
    fn read(&self) -> PalResult<BatteryState> {
        self.check("battery")?;
        Ok(self.world.lock().battery.clone())
    }
}

impl Sensors for Fake {
    fn capabilities(&self, group: SensorGroup) -> Capability {
        match group {
            SensorGroup::Temperature | SensorGroup::Fan | SensorGroup::Gpu => {
                Capability::unsupported("pal.sensors.unsupported")
            }
            _ => self.cap("sensors"),
        }
    }
    fn cpu(&self) -> PalResult<CpuSample> {
        self.check("sensors")?;
        Ok(self.world.lock().cpu.clone())
    }
    fn memory(&self) -> PalResult<MemorySample> {
        self.check("sensors")?;
        Ok(self.world.lock().memory.clone())
    }
    fn volumes(&self) -> PalResult<Vec<VolumeSample>> {
        self.check("sensors")?;
        Ok(self.world.lock().volumes.clone())
    }
    fn disk_io(&self) -> PalResult<DiskIoCounters> {
        self.check("sensors")?;
        Ok(self.world.lock().disk_io)
    }
    fn network(&self) -> PalResult<Vec<NetCounters>> {
        self.check("sensors")?;
        Ok(self.world.lock().network.clone())
    }
    fn temperatures(&self) -> PalResult<Vec<(String, f32)>> {
        Err(PalError::unsupported("pal.sensors.unsupported"))
    }
}

impl Processes for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("processes")
    }
    fn list(&self) -> PalResult<Vec<ProcessSample>> {
        self.check("processes")?;
        Ok(self.world.lock().processes.clone())
    }
    fn terminate(&self, pid: i32, force: bool) -> PalResult<()> {
        self.log(Call::Terminate(pid, force));
        Ok(())
    }
}

impl PointerSettings for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("pointer")
    }
    fn get(&self) -> PalResult<PointerValues> {
        self.check("pointer")?;
        Ok(self.world.lock().pointer)
    }
    fn set(&self, values: PointerValues) -> PalResult<()> {
        self.check("pointer")?;
        self.log(Call::PointerSet(values));
        let mut w = self.world.lock();
        if values.speed.is_some() {
            w.pointer.speed = values.speed;
        }
        if values.acceleration.is_some() {
            w.pointer.acceleration = values.acceleration;
        }
        Ok(())
    }
    fn restore(&self, original: PointerValues) -> PalResult<()> {
        self.check("pointer")?;
        self.log(Call::PointerSet(original));
        self.world.lock().pointer = original;
        Ok(())
    }
    fn natural_scroll(&self) -> PalResult<Option<bool>> {
        Ok(self.world.lock().natural_scroll)
    }
}

impl Devices for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("devices")
    }
    fn list(&self) -> PalResult<Vec<InputDevice>> {
        Ok(self.world.lock().devices.clone())
    }
    fn watch(&self, _listener: Listener<()>) {}
}

impl Apps for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("apps")
    }
    fn list(&self) -> PalResult<Vec<AppEntry>> {
        self.check("apps")?;
        Ok(self.world.lock().apps.clone())
    }
    fn launch(&self, id: &str) -> PalResult<()> {
        self.check("apps")?;
        self.log(Call::Launch(id.to_string()));
        Ok(())
    }
    fn open_with(&self, id: &str, target: &str) -> PalResult<()> {
        self.check("apps")?;
        self.log(Call::OpenWith(id.to_string(), target.to_string()));
        Ok(())
    }
    fn watch(&self, listener: Listener<()>) {
        self.world.lock().app_listeners.push(listener);
    }
}

impl FileSearch for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("files")
    }
    fn query(&self, text: &str, _roots: &[String], limit: usize) -> PalResult<Vec<FileHit>> {
        self.check("files")?;
        let t = text.to_lowercase();
        Ok(self.world.lock().files.iter().filter(|f| f.name.to_lowercase().contains(&t)).take(limit).cloned().collect())
    }
    fn open(&self, path: &str) -> PalResult<()> {
        self.log(Call::Open(path.to_string()));
        Ok(())
    }
    fn reveal(&self, path: &str) -> PalResult<()> {
        self.log(Call::Open(path.to_string()));
        Ok(())
    }
    fn info(&self, path: &str, head_bytes: usize) -> PalResult<FileInfo> {
        self.check("files")?;
        let mut i = self.world.lock().launcher.file_info.get(path).cloned().ok_or(PalError::NotFound)?;
        i.head = i.head.map(|h| h.chars().take(head_bytes).collect());
        Ok(i)
    }
}

impl Clipboard for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("clipboard")
    }
    fn change_count(&self) -> PalResult<u64> {
        Ok(self.world.lock().clipboard_count)
    }
    fn read(&self) -> PalResult<ClipContent> {
        self.check("clipboard")?;
        let mut w = self.world.lock();
        w.launcher.clipboard_reads += 1;
        Ok(w.clipboard.clone())
    }
    fn write(&self, content: &ClipContent) -> PalResult<()> {
        self.check("clipboard")?;
        self.log(Call::ClipboardWrite);
        let mut w = self.world.lock();
        w.clipboard = ClipContent { from_self: true, ..content.clone() };
        w.clipboard_count += 1;
        Ok(())
    }
    fn formats(&self) -> PalResult<ClipFormats> {
        self.check("clipboard")?;
        let w = self.world.lock();
        let c = &w.clipboard;
        Ok(ClipFormats {
            concealed: c.concealed,
            transient: c.transient,
            from_self: c.from_self,
            source_app: c.source_app.clone(),
        })
    }
    fn snapshot(&self) -> PalResult<ClipSnapshot> {
        self.check("clipboard")?;
        let raw = serde_json::to_vec(&self.world.lock().clipboard).map_err(|e| PalError::Os(e.to_string()))?;
        Ok(ClipSnapshot(vec![vec![("fake".into(), raw)]]))
    }
    fn restore(&self, snapshot: &ClipSnapshot) -> PalResult<()> {
        self.check("clipboard")?;
        let raw = snapshot.0.first().and_then(|i| i.first()).ok_or(PalError::NotFound)?;
        let mut w = self.world.lock();
        w.clipboard = serde_json::from_slice(&raw.1).map_err(|e| PalError::Os(e.to_string()))?;
        w.clipboard_count += 1;
        Ok(())
    }
}

impl Fake {
    /// 다른 앱이 클립보드에 쓴 상황.
    pub fn external_copy(&self, content: ClipContent) {
        let mut w = self.world.lock();
        w.clipboard = content;
        w.clipboard_count += 1;
    }
}

impl TextInjection for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("text")
    }
    fn paste(&self) -> PalResult<()> {
        self.check("text")?;
        self.log(Call::Paste);
        let mut w = self.world.lock();
        if w.launcher.record_text
            && let Some(t) = w.clipboard.text.clone()
        {
            w.calls.push(Call::PasteText(t));
        }
        Ok(())
    }
    fn copy(&self) -> PalResult<()> {
        self.check("text")?;
        self.log(Call::CopyKey);
        let next = self.world.lock().launcher.copy_yields.clone();
        if let Some(c) = next {
            self.external_copy(c);
        }
        Ok(())
    }
    fn tap(&self, key: x_pal::input::Key, count: usize) -> PalResult<()> {
        self.check("text")?;
        self.log(Call::Tap(key, count));
        Ok(())
    }
    fn type_text(&self, text: &str) -> PalResult<()> {
        self.check("text")?;
        self.log(Call::TypeText(text.to_string()));
        Ok(())
    }
    fn input_state(&self) -> PalResult<InputState> {
        Ok(self.world.lock().launcher.input_state)
    }
}

impl SystemActions for Fake {
    fn capabilities(&self, _action: SystemAction) -> Capability {
        self.cap("system_actions")
    }
    fn perform(&self, action: SystemAction) -> PalResult<()> {
        self.check("system_actions")?;
        self.log(Call::SystemAction(action));
        Ok(())
    }
}

impl SystemState for Fake {
    fn capabilities(&self) -> Capability {
        self.cap("system_state")
    }
    fn idle_seconds(&self) -> PalResult<f64> {
        Ok(self.world.lock().idle_seconds)
    }
    fn lid_closed(&self) -> PalResult<Option<bool>> {
        Ok(self.world.lock().lid_closed)
    }
    fn on_ac_power(&self) -> PalResult<Option<bool>> {
        Ok(self.world.lock().on_ac)
    }
    fn watch(&self, listener: Listener<SystemEvent>) {
        self.world.lock().system_listeners.push(listener);
    }
}

impl Secrets for Fake {
    fn get(&self, key: &str) -> PalResult<Option<Vec<u8>>> {
        Ok(self.world.lock().secrets.get(key).cloned())
    }
    fn set(&self, key: &str, value: &[u8]) -> PalResult<()> {
        self.world.lock().secrets.insert(key.to_string(), value.to_vec());
        Ok(())
    }
    fn delete(&self, key: &str) -> PalResult<()> {
        self.world.lock().secrets.remove(key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_profile_reports_unsupported_windows() {
        let f = Fake::new(Profile::LinuxWayland);
        let p = f.platform();
        assert!(!p.windows.capabilities().is_available());
        assert!(matches!(p.windows.focused(), Err(PalError::Unsupported { .. })));
    }

    #[test]
    fn quirks_apply_min_size() {
        let f = Fake::new(Profile::Macos);
        f.set_quirk(WindowId(1), WindowQuirk { min_w: 900, ..Default::default() });
        f.platform().windows.set_frame(WindowId(1), Rect::new(0, 25, 500, 500)).unwrap();
        assert_eq!(f.frame(WindowId(1)).w, 900);
    }
}
