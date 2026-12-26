//! 확장 (docs/10, ADR-005, FR-CMD-044, FR-LAU-048).
//!
//! 확장 코드는 `x-exthost` 프로세스에서만 돈다. 여기서는 매니페스트를 읽어 커맨드로 등록하고, 확장이 부탁한 일을
//! 하나하나 허용 목록과 견준다. 화면은 런처가 그린다. 둘은 신호로만 이야기한다([`x_core::ext_view`]).

pub mod host;
mod manifest;
mod page;
mod storage;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::mpsc;
use x_command::CoreHandler;
use x_core::bus::CoreEvent;
use x_core::ext_view::*;
use x_core::store::StateStore;
use x_core::*;
use x_i18n::LocalizedText;
use x_ipc::ext::{Answer, Ask, Call, Event, Fault, FromHost, Item, MAX_ARGS, View, clamp_items, clamp_line};

use crate::Agent;
use host::{Failure, Host, Target, Turn};
use manifest::{Loaded, Manifest};
use storage::Storage;

pub use page::{SHEETS, page, set_value, sheet_button};

/// 개발 모드. 서명을 확인할 스토어가 없는 지금은 이것을 켜야 확장이 돈다 (docs/10 §7.3).
pub const DEV_MODE: &str = "settings.extensions.developer_mode";
/// 검색 결과를 고르면 부르는 내부 커맨드.
const OPEN_ITEM: &str = "ext.item.open";
/// 확장이 부를 수 없는 코어 모듈. 설정과 규칙을 고쳐 자기 권한을 넓힐 수 있다.
const CLOSED_MODULES: &[&str] = &["settings", "command", "context", x_command::USER_MODULE, x_command::EXT_MODULE];
/// 클립보드 히스토리는 어떤 확장도 다룰 수 없다 (docs/10 §4.2).
const CLOSED_PREFIX: &str = "launcher.clipboard.";
/// 처리하지 못하고 쌓아 두는 화면 이벤트의 수. 넘으면 버린다.
const MAX_EVENTS: usize = 64;

/// 이 기기의 기록. 사용자가 켜면서 본 권한과 그 뒤에 거둔 권한.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Record {
    enabled: bool,
    /// 동의 창에서 보인 권한.
    seen: BTreeSet<String>,
    storage: u64,
    #[serde(default)]
    revoked: BTreeSet<String>,
    /// 동의한 내용의 해시와 폴더. 옛 기록에는 없어서 비어 있고, 그러면 다시 동의를 받는다.
    #[serde(default)]
    digest: String,
    #[serde(default)]
    folder: String,
}

#[derive(Clone)]
struct Ext {
    m: Manifest,
    dir: PathBuf,
    /// 폴더 이름. 확장 폴더 바로 아래에만 둔다.
    folder: String,
    digest: String,
    component: [u8; 32],
    rec: Record,
}

fn call_perm(id: &str) -> String {
    format!("command:{id}")
}

fn signal_perm(id: &str) -> String {
    format!("signal:{id}")
}

impl Ext {
    /// 매니페스트가 요청하는 권한.
    fn wants(&self) -> BTreeSet<String> {
        let calls = self.m.calls.iter().map(|c| call_perm(c));
        calls.chain(self.m.signals.iter().map(|s| signal_perm(s))).collect()
    }
    /// 동의한 뒤로 요청이 늘었는가. 그러면 다시 동의할 때까지 멈춘다 (docs/10 §4.2).
    fn grew(&self) -> bool {
        self.m.storage > self.rec.storage || !self.wants().is_subset(&self.rec.seen)
    }
    /// 동의한 뒤로 파일이나 폴더가 바뀌었는가. 같은 ID를 쓰는 다른 코드가 동의를 물려받지 못한다.
    fn changed(&self) -> bool {
        self.rec.digest != self.digest || self.rec.folder != self.folder
    }
    fn on(&self) -> bool {
        self.rec.enabled && !self.changed() && !self.grew()
    }
    fn target(&self) -> Target {
        Target {
            ext: self.m.id.clone(),
            file: self.dir.join(manifest::COMPONENT),
            sha256: self.component,
            digest: self.digest.clone(),
        }
    }
    fn storage(&self, a: &Agent) -> Storage {
        Storage::new(&a.dirs.data.join("extension-data"), &self.m.id, &self.folder, self.m.storage)
    }
    fn allows(&self, perm: &str) -> bool {
        self.on() && self.wants().contains(perm) && !self.rec.revoked.contains(perm)
    }
}

#[derive(Default)]
struct Ui {
    /// 화면을 띄운 확장.
    owner: Option<String>,
    /// 화면이 새로 뜰 때마다 는다. 지난 화면에서 온 이벤트를 새 화면에 전하지 않는다.
    shown: u64,
    /// 사용자가 시킨 일을 하는 중인 확장: (겹친 수, 화면을 띄워도 되는 수).
    acting: HashMap<String, (u32, u32)>,
}

/// 한 확장의 이벤트 통로: (화면 번호, 한 일).
type Events = mpsc::Sender<(u64, ExtAction)>;

#[derive(Default)]
pub struct Extensions {
    pub(crate) host: Host,
    list: RwLock<BTreeMap<String, Ext>>,
    /// 읽지 못한 폴더와 이유.
    issues: RwLock<Vec<(String, LocalizedText)>>,
    /// 마지막으로 읽을 때의 개발 모드.
    dev: Mutex<Option<bool>>,
    ui: Mutex<Ui>,
    /// 확장마다 따로 둔다. 한 확장이 늦어도 다른 확장의 화면은 멈추지 않는다.
    events: Mutex<HashMap<String, Events>>,
    asks: page::Asks,
}

impl Agent {
    pub(crate) fn extension_dir(&self) -> PathBuf {
        self.dirs.data.join("extensions")
    }

    #[doc(hidden)]
    pub fn set_extension_host_for_test(&self, connect: host::Connect, idle: std::time::Duration) {
        self.extensions.host.set_for_test(connect, idle);
    }

    #[doc(hidden)]
    pub fn set_extension_call_limit_for_test(&self, limit: std::time::Duration) {
        self.extensions.host.set_call_limit_for_test(limit);
    }

    #[doc(hidden)]
    pub async fn extension_search_for_test(self: &Arc<Self>, ext: &str, query: &str) -> Vec<String> {
        search(self, ext, query, 5).await.into_iter().map(|h| h.title).collect()
    }

    /// 호스트를 띄운 뒤로 인스턴스를 연 횟수.
    #[doc(hidden)]
    pub fn extension_opens_for_test(&self) -> u32 {
        self.extensions.host.opens()
    }

    #[doc(hidden)]
    pub fn extension_host_running(&self) -> bool {
        self.extensions.host.running()
    }
}

/// 처리기를 건다. 한 번만 부른다.
pub fn start(a: &Arc<Agent>) {
    let me = Arc::downgrade(a);
    a.dispatcher.register_core(x_command::EXT_MODULE, Arc::new(ExtHandler(me.clone())));
    let of = me;
    a.dispatcher.set_ext_declared(Arc::new(move |ext, c| {
        of.upgrade().is_some_and(|a| a.extensions.allows(ext, &call_perm(c.as_str())) && callable(&a, c.as_str()))
    }));
}

pub fn dev_mode(a: &Agent) -> bool {
    a.config.get(DEV_MODE).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// 확장이 부를 수 있는 커맨드인가. 선언과 허용은 따로 본다.
fn callable(a: &Agent, id: &str) -> bool {
    let id = CommandId::new(id);
    let reg = a.dispatcher.registry();
    reg.get(&id).is_some_and(|e| {
        !e.spec.hidden
            && e.spec.risk != Risk::Privileged
            && !CLOSED_MODULES.contains(&e.module)
            && !id.as_str().starts_with(CLOSED_PREFIX)
    })
}

/// 동의만으로 부르게 해도 되는가. 나머지는 부를 때마다 묻는다 (docs/10 §4.2). 넘긴 인자 때문에 묻는 것은
/// 디스패처가 정한다.
fn plain(a: &Agent, id: &str) -> bool {
    let reg = a.dispatcher.registry();
    reg.get(&CommandId::new(id)).is_some_and(|e| e.spec.risk == Risk::Safe && !e.spec.guarded)
}

fn specs(e: &Ext) -> impl Iterator<Item = CommandSpec> + '_ {
    e.m.commands.iter().map(|c| {
        let mut s = CommandSpec::new(&format!("ext.{}.{}", e.m.id, c.id), "icon.app");
        // 사전에 없는 이름이므로 그대로 보인다.
        s.title = LocalizedText::new(&c.title);
        s.description = LocalizedText::new("ext.command.desc").arg("name", e.m.name.as_str());
        s.keywords = c.keywords.iter().cloned().chain([e.m.name.clone()]).collect();
        s
    })
}

fn open_item_spec() -> CommandSpec {
    let mut s = CommandSpec::new(OPEN_ITEM, "icon.app");
    s.args = ["ext", "item"].map(|n| ArgSpec::new(n, ArgKind::String).required()).into();
    s.hidden = true;
    s
}

/// 확장 폴더를 다시 읽고 커맨드를 등록한다. 개발 모드가 꺼졌거나 안전 모드면 아무것도 켜지지 않는다.
pub fn refresh(a: &Arc<Agent>) {
    let dev = dev_mode(a);
    *a.extensions.dev.lock() = Some(dev);
    let active = dev && !a.safe_mode.load(Ordering::SeqCst);
    let mut list: BTreeMap<String, Ext> = BTreeMap::new();
    let mut issues = Vec::new();
    // 개발 모드가 꺼져 있으면 보일 것도 돌릴 것도 없다. 파일을 읽지 않는다.
    let found = dev.then(|| std::fs::read_dir(a.extension_dir()).ok()).flatten();
    let mut dirs: Vec<PathBuf> = found.into_iter().flatten().flatten().map(|e| e.path()).collect();
    dirs.sort();
    for dir in dirs.into_iter().filter(|d| d.is_dir()) {
        let folder = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let Loaded { m, digest, component } = match manifest::load(&dir) {
            Ok(l) => l,
            Err(e) => {
                issues.push((folder, e));
                continue;
            }
        };
        let rec = a.db.get(x_command::EXT_MODULE, &m.id).and_then(|v| serde_json::from_value::<Record>(v).ok());
        let e = Ext { m, dir, folder, digest, component, rec: rec.unwrap_or_default() };
        let id = e.m.id.clone();
        // 같은 ID가 여럿이면 동의한 폴더의 것을, 없으면 이름이 앞서는 것을 쓴다.
        let twin = match list.get(&id) {
            Some(_) if e.folder == e.rec.folder => list.insert(id.clone(), e).map(|old| old.folder),
            Some(_) => Some(e.folder),
            None => list.insert(id.clone(), e).map(|old| old.folder),
        };
        if let Some(folder) = twin {
            issues.push((folder, LocalizedText::new("ext.error.duplicate").arg("what", id)));
        }
    }
    let on: Vec<&Ext> = list.values().filter(|e| active && e.on()).collect();
    let mut all: Vec<CommandSpec> = on.iter().flat_map(|e| specs(e)).collect();
    if !on.is_empty() {
        all.push(open_item_spec());
    }
    let on: BTreeSet<String> = on.iter().map(|e| e.m.id.clone()).collect();
    if !active {
        for e in list.values_mut() {
            // 기록은 두고 이번에만 끈다.
            e.rec.enabled = false;
        }
    }
    a.dispatcher.set_extensions(all);
    *a.extensions.list.write() = list;
    *a.extensions.issues.write() = issues;
    a.extensions.events.lock().retain(|ext, _| on.contains(ext));
    a.extensions.host.reset();
    a.extensions.drop_view(a, |owner| !on.contains(owner));
}

/// [`refresh`]한 뒤, 커맨드 목록을 보는 것들을 다시 맞춘다.
pub fn reload(a: &Arc<Agent>) {
    refresh(a);
    a.apply_user_commands();
    a.apply_keymap();
    a.settings.refresh(a);
}

/// 설정이 바뀌었다. 개발 모드가 바뀐 때만 다시 읽는다.
pub fn on_settings(a: &Arc<Agent>) {
    let on = dev_mode(a);
    let mut was = a.extensions.dev.lock();
    if *was != Some(on) {
        *was = Some(on);
        drop(was);
        reload(a);
    }
}

impl Extensions {
    fn allows(&self, ext: &str, perm: &str) -> bool {
        self.list.read().get(ext).is_some_and(|e| e.allows(perm))
    }

    pub fn showing(&self) -> bool {
        self.ui.lock().owner.is_some()
    }

    fn get(&self, ext: &str) -> Option<Ext> {
        self.list.read().get(ext).filter(|e| e.on()).cloned()
    }

    /// 검색 결과를 내는 확장: (ID, 이름).
    pub fn providers(&self) -> Vec<(String, String)> {
        self.list.read().values().filter(|e| e.on() && e.m.search).map(|e| (e.m.id.clone(), e.m.name.clone())).collect()
    }

    /// 조건에 맞는 확장의 화면을 거둔다.
    fn drop_view(&self, a: &Agent, when: impl Fn(&str) -> bool) {
        let gone = {
            let mut ui = self.ui.lock();
            let hit = ui.owner.as_deref().is_some_and(when);
            if hit { ui.owner.take() } else { None }
        };
        if gone.is_some() {
            emit(a, SIGNAL_EXT_VIEW, serde_json::Value::Null);
        }
    }

    pub fn host_gone(&self, a: &Arc<Agent>) {
        self.drop_view(a, |_| true);
    }

    /// 화면이 없고 검색도 하지 않으면 인스턴스를 내린다 (docs/10 §6).
    fn release(&self, ext: &str) {
        let shown = self.ui.lock().owner.as_deref() == Some(ext);
        let search = self.list.read().get(ext).is_some_and(|e| e.m.search);
        if !shown && !search {
            self.host.close(ext);
        }
    }

    pub fn on_message(&self, a: &Arc<Agent>, epoch: u64, ext: &str, m: FromHost) {
        match m {
            FromHost::Ask { id, ask, .. } => {
                let (a, ext) = (a.clone(), ext.to_string());
                a.handle.clone().spawn(async move {
                    let r = answer(&a, &ext, ask).await;
                    a.extensions.host.answer(epoch, id, r).await;
                });
            }
            FromHost::Render { view, .. } => self.render(a, ext, view),
            FromHost::Hud { message, .. } => {
                let Some(e) = self.get(ext) else { return };
                // 사용자가 시키지 않은 일(검색)로는 알림을 띄울 수 없다. 누가 띄웠는지 늘 붙인다.
                if self.ui.lock().acting.contains_key(&e.m.id) {
                    let t = LocalizedText::new("ext.hud").arg("name", &e.m.name).arg("message", clamp_line(message));
                    a.hud.show(&Feedback::info("icon.app", t));
                }
            }
            FromHost::CloseView { .. } => self.drop_view(a, |o| o == ext),
            // 확장이 쓴 글에는 개인 정보가 있을 수 있다. 내용은 기록하지 않는다.
            FromHost::Log { message, .. } => {
                tracing::debug!(ext, bytes = message.len(), "확장 로그");
            }
            FromHost::Hello { .. } | FromHost::Done { .. } => {}
        }
    }

    fn render(&self, a: &Arc<Agent>, ext: &str, mut view: View) {
        let Some(e) = self.get(ext) else { return };
        let previous = {
            let mut ui = self.ui.lock();
            let own = ui.owner.as_deref() == Some(ext);
            if !own && !ui.acting.get(ext).is_some_and(|(_, view)| *view > 0) {
                return;
            }
            ui.shown += u64::from(!own);
            ui.owner.replace(ext.into()).filter(|p| p != ext)
        };
        if let Some(p) = previous {
            self.release(&p);
        }
        // 호스트가 이미 잘랐지만 그 프로세스를 믿지 않는다.
        view.clamp();
        let mut vm = ExtView { ext: ext.into(), name: e.m.name, ..Default::default() };
        match view {
            View::List { title, placeholder, items, live } => {
                (vm.title, vm.placeholder, vm.live) = (title, placeholder, live);
                vm.items =
                    items.into_iter().map(|i| ExtItem { id: i.id, title: i.title, subtitle: i.subtitle }).collect();
            }
            View::Detail { title, body } => (vm.title, vm.body) = (title, Some(body)),
        }
        emit(a, SIGNAL_EXT_VIEW, json!(vm));
    }

    /// 런처가 보낸 이벤트. 확장마다 온 순서대로 하나씩 처리한다.
    pub fn on_signal(&self, a: &Arc<Agent>, value: serde_json::Value) {
        let Ok(e) = serde_json::from_value::<ExtEvent>(value) else { return };
        let shown = {
            let mut ui = self.ui.lock();
            if ui.owner.as_deref() != Some(e.ext.as_str()) {
                return;
            }
            if e.action == ExtAction::Close {
                ui.owner = None;
            }
            ui.shown
        };
        if e.action == ExtAction::Close {
            // 앞의 일이 끝나기를 기다리지 않는다. 도는 중이면 그 일이 끝날 때 내린다.
            self.release(&e.ext);
            self.host.arm_idle(a);
            return;
        }
        let mut events = self.events.lock();
        let tx = events.entry(e.ext.clone()).or_insert_with(|| listen(a, e.ext.clone()));
        if tx.try_send((shown, e.action)).is_err() {
            tracing::debug!(ext = e.ext, "확장이 밀려 이벤트를 버림");
        }
    }
}

/// 한 확장의 이벤트를 차례로 전하는 태스크. 통로를 버리면 끝난다.
fn listen(a: &Arc<Agent>, ext: String) -> Events {
    let (tx, mut rx) = mpsc::channel(MAX_EVENTS);
    let me = Arc::downgrade(a);
    a.handle.spawn(async move {
        let mut next = rx.recv().await;
        while let Some((shown, action)) = next {
            let later = rx.try_recv().ok();
            // 잇달아 친 검색어는 마지막 것만 전한다.
            if matches!((&action, &later), (ExtAction::Query(_), Some((_, ExtAction::Query(_))))) {
                next = later;
                continue;
            }
            let Some(a) = me.upgrade() else { return };
            on_event(&a, &ext, shown, action).await;
            drop(a);
            next = match later {
                Some(e) => Some(e),
                None => rx.recv().await,
            };
        }
    });
    tx
}

/// 값을 남기지 않고 알린다.
fn emit(a: &Agent, id: &str, value: serde_json::Value) {
    a.manager.env().bus.emit(CoreEvent::Signal { id: id.into(), value });
}

async fn on_event(a: &Arc<Agent>, ext: &str, shown: u64, action: ExtAction) {
    {
        let ui = a.extensions.ui.lock();
        if ui.owner.as_deref() != Some(ext) || ui.shown != shown {
            return;
        }
    }
    let call = match action {
        ExtAction::Query(q) => Event::Query(q),
        ExtAction::Select(id) => Event::Select(id),
        ExtAction::Close => return,
    };
    if let Err(err) = act(a, ext, Call::Event(call), true).await {
        a.extensions.drop_view(a, |o| o == ext);
        a.hud.show(&Feedback::warning("icon.warning", err.message()));
    }
}

/// 확장을 부른다. 파일이 동의한 것과 달라졌으면 다시 읽어 꺼진 상태로 둔다.
async fn call(a: &Arc<Agent>, e: &Ext, call: Call) -> Result<Vec<Item>, Failure> {
    let r = a.extensions.host.call(a, e.target(), call).await;
    if r == Err(Failure::Fault(Fault::Changed)) {
        let a = a.clone();
        a.handle.clone().spawn(async move { reload(&a) });
    }
    r
}

/// 사용자가 시킨 일을 확장에 맡긴다. 하는 동안에만 알림을, `view`일 때만 화면을 띄울 수 있다.
async fn act(a: &Arc<Agent>, ext: &str, what: Call, view: bool) -> Result<Vec<Item>, CommandError> {
    struct Acting<'a>(&'a Extensions, &'a str, u32);
    impl Drop for Acting<'_> {
        fn drop(&mut self) {
            let mut ui = self.0.ui.lock();
            if let Some(n) = ui.acting.get_mut(self.1) {
                *n = (n.0 - 1, n.1 - self.2);
                if n.0 == 0 {
                    ui.acting.remove(self.1);
                }
            }
        }
    }
    let e = a.extensions.get(ext).ok_or_else(|| CommandError::failed("ext.fault.off"))?;
    if view {
        // 화면은 런처가 그린다.
        a.manager.ensure_loaded(x_mod_launcher::MODULE_ID).await?;
    }
    let v = u32::from(view);
    {
        let mut ui = a.extensions.ui.lock();
        let n = ui.acting.entry(ext.into()).or_default();
        *n = (n.0 + 1, n.1 + v);
    }
    let _acting = Acting(&a.extensions, ext, v);
    call(a, &e, what).await.map_err(|f| CommandError::Failed { reason: why(f).arg("name", &e.m.name) })
}

fn why(f: Failure) -> LocalizedText {
    LocalizedText::new(match f {
        Failure::Host => "ext.fault.host",
        Failure::Fault(Fault::BadComponent) => "ext.fault.bad_component",
        Failure::Fault(Fault::MissingImport) => "ext.fault.missing_import",
        Failure::Fault(Fault::TimedOut) => "ext.fault.timed_out",
        Failure::Fault(Fault::OutOfMemory) => "ext.fault.out_of_memory",
        Failure::Fault(Fault::Crashed) => "ext.fault.crashed",
        Failure::Fault(Fault::Changed) => "ext.fault.changed",
    })
}

/// 통합 검색의 후보 (FR-LAU-048). 고르면 확장에 `select`로 알린다.
pub async fn search(a: &Arc<Agent>, ext: &str, query: &str, limit: usize) -> Vec<ProviderHit> {
    let Some(e) = a.extensions.get(ext).filter(|e| e.m.search && !query.is_empty()) else { return Vec::new() };
    let what = Call::Search { query: query.into(), limit: limit as u32 };
    let mut found = match call(a, &e, what).await {
        Ok(f) => f,
        Err(f) => {
            tracing::warn!(ext, reason = ?f, "확장 검색 실패");
            return Vec::new();
        }
    };
    found.truncate(limit);
    clamp_items(&mut found);
    let hit = |i: Item| {
        let mut command = Invocation::new(OPEN_ITEM, Origin::Palette);
        command.args.insert("ext".into(), ArgValue::Str(ext.into()));
        command.args.insert("item".into(), ArgValue::Str(i.id.clone()));
        ProviderHit {
            id: i.id,
            title: i.title,
            subtitle: i.subtitle,
            icon: "icon.app".into(),
            // 확장이 이미 골랐다. 런처가 제목으로 다시 거르지 않게 질의를 붙인다.
            keywords: vec![query.into()],
            command,
            actions: Vec::new(),
        }
    };
    found.into_iter().map(hit).collect()
}

/// 확장이 부탁한 일. 거절할 때는 확장이 알아볼 짧은 말만 돌려준다.
async fn answer(a: &Arc<Agent>, ext: &str, ask: Ask) -> Result<Answer, String> {
    let denied = || "denied".to_string();
    let e = a.extensions.get(ext).ok_or_else(denied)?;
    // 맡긴 일이 없는데 온 부탁은 받지 않는다.
    let turn = a.extensions.host.turn(ext).ok_or_else(denied)?;
    if !turn.count() {
        return Err("limit".into());
    }
    match ask {
        Ask::StorageGet(k) => store(turn, move |s| Ok(s.get(&k).map_or(Answer::None, Answer::Bytes))).await,
        Ask::StorageSet(k, v) => store(turn, move |s| s.set(k, v).map(|()| Answer::None)).await,
        Ask::StorageRemove(k) => {
            let remove = move |s: &mut Storage| {
                s.remove(&k);
                Ok(Answer::None)
            };
            store(turn, remove).await
        }
        Ask::Signal(id) => {
            // `ui.*`에는 화면에 보인 내용이 들어 있다.
            if id.starts_with("ui.") || !e.allows(&signal_perm(&id)) {
                return Err(denied());
            }
            Ok(a.manager.env().bus.get(&id).map_or(Answer::None, |v| Answer::Text(v.to_string())))
        }
        Ask::Command { id, args } => {
            if args.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() > MAX_ARGS {
                return Err("too-large".into());
            }
            let mut inv = Invocation::new(id, Origin::Extension(ext.into()));
            inv.args = args.into_iter().map(|(k, v)| (k, ArgValue::Str(v))).collect();
            let mut r = a.dispatcher.run(inv.clone()).await;
            if matches!(r, Err(CommandError::NeedsConfirmation)) && a.extensions.ui.lock().acting.contains_key(ext) {
                // 보여 준 것이 곧 실행할 것이 되게, 인자를 해석하고 대상을 고정한 뒤에 묻는다.
                if let Some((_, args, _)) = a.dispatcher.targets_with_args(&inv.command, &inv.args).into_iter().next() {
                    inv.args = args;
                }
                a.manager.pin(&mut inv).await;
                if !page::ask_command(a, &e, &inv, &turn).await {
                    return Err(denied());
                }
                // 묻는 사이 확장이 꺼지거나 바뀌었으면 그 허락은 쓰지 않는다.
                if a.extensions.get(ext).is_none_or(|now| now.digest != e.digest) {
                    return Err(denied());
                }
                inv.context.confirmed = true;
                // 사용자가 허락한 일(영역 고르기, 큰 압축 풀기)이 걸리는 시간도 확장의 탓이 아니다.
                let _paused = turn.wait_for_user();
                r = a.dispatcher.run(inv).await;
            }
            match r {
                Ok(o) => Ok(o.result.map_or(Answer::None, |v| Answer::Text(v.to_string()))),
                Err(CommandError::Denied { .. } | CommandError::NeedsConfirmation) => Err(denied()),
                Err(e) => Err(e.message().key),
            }
        }
    }
}

async fn store(
    turn: Arc<Turn>,
    f: impl FnOnce(&mut Storage) -> Result<Answer, &'static str> + Send + 'static,
) -> Result<Answer, String> {
    let r = tokio::task::spawn_blocking(move || turn.store(f).unwrap_or(Err("closed"))).await;
    r.unwrap_or(Err("io")).map_err(String::from)
}

struct ExtHandler(Weak<Agent>);

#[async_trait]
impl CoreHandler for ExtHandler {
    async fn handle(&self, inv: Invocation) -> CmdResult {
        let a = self.0.upgrade().ok_or_else(|| CommandError::failed("error.command.not_ready"))?;
        let unknown = || CommandError::UnknownCommand(inv.command.to_string());
        if inv.command.as_str() == OPEN_ITEM {
            if inv.origin != Origin::Palette {
                return Err(CommandError::Denied { reason: "error.command.internal_only".into() });
            }
            let item = inv.str_arg("item").unwrap_or_default().to_string();
            let ext = inv.str_arg("ext").unwrap_or_default();
            act(&a, ext, Call::Event(Event::Select(item)), true).await?;
            return Ok(Done::ok());
        }
        let rest = inv.command.as_str().strip_prefix("ext.").ok_or_else(unknown)?;
        let (ext, command) = rest.rsplit_once('.').ok_or_else(unknown)?;
        let e = a.extensions.get(ext).ok_or_else(unknown)?;
        let c = e.m.commands.iter().find(|c| c.id == command).ok_or_else(unknown)?;
        act(&a, ext, Call::Run { command: command.into(), args: Vec::new() }, c.view).await?;
        Ok(Done::ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 해시가 없던 때의 동의 기록은 읽히되 동의로 치지 않는다.
    #[test]
    fn fr_cmd_044_old_consent_records_need_a_new_consent() {
        let old = json!({ "enabled": true, "seen": [], "storage": 1 << 20, "revoked": [] });
        let m = manifest::parse("id = \"dev.a\"\nname = \"A\"\nversion = \"1\"\napi = \"1\"").unwrap();
        let mut e = Ext {
            m,
            dir: PathBuf::new(),
            folder: "a".into(),
            digest: "d1".into(),
            component: [0; 32],
            rec: serde_json::from_value(old).unwrap(),
        };
        assert!(e.rec.enabled && e.changed() && !e.on());
        e.rec = Record { digest: "d1".into(), folder: "a".into(), ..e.rec };
        assert!(e.on());
        e.folder = "b".into();
        assert!(!e.on(), "다른 폴더");
        (e.folder, e.digest) = ("a".into(), "d2".into());
        assert!(!e.on(), "다른 내용");
    }
}
