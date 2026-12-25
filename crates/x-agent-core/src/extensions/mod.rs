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
use tokio::sync::{mpsc, oneshot};
use x_command::CoreHandler;
use x_core::bus::CoreEvent;
use x_core::ext_view::*;
use x_core::store::StateStore;
use x_core::*;
use x_i18n::LocalizedText;
use x_ipc::ext::{Answer, Ask, Call, Event, Fault, FromHost, Item, View, clamp_items, clamp_line};

use crate::Agent;
use host::{Failure, Host};
use manifest::Manifest;
use storage::Storage;

pub use page::{ASK_SHEET, CONSENT_SHEET, ask_button, consent_button, page, set_value};

/// 개발 모드. 서명을 확인할 스토어가 없는 지금은 이것을 켜야 확장이 돈다 (docs/10 §7.3).
pub const DEV_MODE: &str = "settings.extensions.developer_mode";
/// 검색 결과를 고르면 부르는 내부 커맨드.
const OPEN_ITEM: &str = "ext.item.open";
/// 확장이 부를 수 없는 코어 모듈. 설정과 규칙을 고쳐 자기 권한을 넓힐 수 있다.
const CLOSED_MODULES: &[&str] = &["settings", "command", "context", x_command::USER_MODULE, x_command::EXT_MODULE];
/// 클립보드 히스토리는 어떤 확장도 다룰 수 없다 (docs/10 §4.2).
const CLOSED_PREFIX: &str = "launcher.clipboard.";

/// 이 기기의 기록. 사용자가 켜면서 본 권한과 그 뒤에 거둔 권한.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Record {
    enabled: bool,
    /// 동의 창에서 보인 권한.
    seen: BTreeSet<String>,
    storage: u64,
    #[serde(default)]
    revoked: BTreeSet<String>,
}

#[derive(Clone)]
struct Ext {
    m: Manifest,
    dir: PathBuf,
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
    fn on(&self) -> bool {
        self.rec.enabled && !self.grew()
    }
    fn allows(&self, perm: &str) -> bool {
        self.on() && self.wants().contains(perm) && !self.rec.revoked.contains(perm)
    }
}

#[derive(Default)]
struct Ui {
    /// 화면을 띄운 확장.
    owner: Option<String>,
    /// 사용자가 시킨 일을 하는 중인 확장: (겹친 수, 화면을 띄워도 되는 수).
    acting: HashMap<String, (u32, u32)>,
}

type AskReply = oneshot::Sender<bool>;

#[derive(Default)]
pub struct Extensions {
    pub(crate) host: Host,
    /// 호스트 안의 번호 → 확장.
    names: Mutex<HashMap<u32, String>>,
    list: RwLock<BTreeMap<String, Ext>>,
    /// 읽지 못한 폴더와 이유.
    issues: RwLock<Vec<(String, LocalizedText)>>,
    /// 마지막으로 읽을 때의 개발 모드.
    dev: Mutex<Option<bool>>,
    ui: Mutex<Ui>,
    events: Mutex<Option<mpsc::UnboundedSender<ExtEvent>>>,
    consent: Mutex<Option<String>>,
    asking: Mutex<Option<AskReply>>,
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
    pub fn extension_host_running(&self) -> bool {
        self.extensions.host.running()
    }
}

/// 처리기와 이벤트 통로를 건다. 한 번만 부른다.
pub fn start(a: &Arc<Agent>) {
    let me = Arc::downgrade(a);
    a.dispatcher.register_core(x_command::EXT_MODULE, Arc::new(ExtHandler(me.clone())));
    let of = me.clone();
    a.dispatcher.set_ext_declared(Arc::new(move |ext, c| {
        of.upgrade().is_some_and(|a| a.extensions.allows(ext, &call_perm(c.as_str())) && callable(&a, c.as_str()))
    }));
    let (tx, mut rx) = mpsc::unbounded_channel::<ExtEvent>();
    *a.extensions.events.lock() = Some(tx);
    a.handle.spawn(async move {
        while let Some(e) = rx.recv().await {
            let Some(a) = me.upgrade() else { break };
            on_event(&a, e).await;
        }
    });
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

/// 동의만으로 부르게 해도 되는가. 나머지는 처음 부를 때 다시 묻는다 (docs/10 §4.2).
fn plain(a: &Agent, id: &str) -> bool {
    let reg = a.dispatcher.registry();
    reg.get(&CommandId::new(id)).is_some_and(|e| e.spec.risk == Risk::Safe && e.spec.risk_rules.is_empty())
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
    let mut list = BTreeMap::new();
    let mut issues = Vec::new();
    let mut dirs: Vec<PathBuf> =
        std::fs::read_dir(a.extension_dir()).into_iter().flatten().flatten().map(|e| e.path()).collect();
    dirs.sort();
    for dir in dirs.into_iter().filter(|d| d.is_dir()) {
        let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match manifest::load(&dir) {
            Ok(m) if list.contains_key(&m.id) => {
                issues.push((name, LocalizedText::new("ext.error.duplicate").arg("what", &m.id)));
            }
            Ok(m) => {
                let rec = a.db.get(x_command::EXT_MODULE, &m.id).and_then(|v| serde_json::from_value(v).ok());
                list.insert(m.id.clone(), Ext { m, dir, rec: rec.unwrap_or_default() });
            }
            Err(e) => issues.push((name, e)),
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
    // 바뀌었을 수 있는 코드를 계속 돌리지 않는다.
    a.extensions.host.stop();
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

    pub fn on_message(&self, a: &Arc<Agent>, epoch: u64, m: FromHost) {
        let name = |n: u32| self.names.lock().get(&n).cloned();
        match m {
            FromHost::Ask { id, ext, ask } => {
                let Some(ext) = name(ext) else { return };
                let a = a.clone();
                a.handle.clone().spawn(async move {
                    let r = answer(&a, &ext, ask).await;
                    a.extensions.host.answer(epoch, id, r);
                });
            }
            FromHost::Render { ext, view } => {
                if let Some(ext) = name(ext) {
                    self.render(a, &ext, view);
                }
            }
            FromHost::Hud { ext, message } => {
                let Some(e) = name(ext).and_then(|x| self.get(&x)) else { return };
                // 사용자가 시키지 않은 일(검색)로는 알림을 띄울 수 없다. 누가 띄웠는지 늘 붙인다.
                if self.ui.lock().acting.contains_key(&e.m.id) {
                    let t = LocalizedText::new("ext.hud").arg("name", &e.m.name).arg("message", clamp_line(message));
                    a.hud.show(&Feedback::info("icon.app", t));
                }
            }
            FromHost::CloseView { ext } => {
                if let Some(ext) = name(ext) {
                    self.drop_view(a, |o| o == ext);
                }
            }
            // 확장이 쓴 글에는 개인 정보가 있을 수 있다. 내용은 기록하지 않는다.
            FromHost::Log { ext, message } => {
                tracing::debug!(ext = name(ext).unwrap_or_default(), bytes = message.len(), "확장 로그");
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

    /// 런처가 보낸 이벤트. 온 순서대로 하나씩 처리한다.
    pub fn on_signal(&self, value: serde_json::Value) {
        if let Ok(e) = serde_json::from_value::<ExtEvent>(value)
            && let Some(tx) = self.events.lock().as_ref()
        {
            let _ = tx.send(e);
        }
    }
}

/// 값을 남기지 않고 알린다.
fn emit(a: &Agent, id: &str, value: serde_json::Value) {
    a.manager.env().bus.emit(CoreEvent::Signal { id: id.into(), value });
}

async fn on_event(a: &Arc<Agent>, e: ExtEvent) {
    let owns = a.extensions.ui.lock().owner.as_deref() == Some(e.ext.as_str());
    if !owns {
        return;
    }
    let call = match e.action {
        ExtAction::Query(q) => Event::Query(q),
        ExtAction::Select(id) => Event::Select(id),
        ExtAction::Close => {
            a.extensions.ui.lock().owner = None;
            a.extensions.release(&e.ext);
            a.extensions.host.arm_idle(a);
            return;
        }
    };
    if let Err(err) = act(a, &e.ext, Call::Event(call), true).await {
        a.extensions.drop_view(a, |o| o == e.ext);
        a.hud.show(&Feedback::warning("icon.warning", err.message()));
    }
}

/// 사용자가 시킨 일을 확장에 맡긴다. 하는 동안에만 알림을, `view`일 때만 화면을 띄울 수 있다.
async fn act(a: &Arc<Agent>, ext: &str, call: Call, view: bool) -> Result<Vec<Item>, CommandError> {
    struct Acting<'a>(&'a Extensions, &'a str, u32);
    impl Drop for Acting<'_> {
        fn drop(&mut self) {
            {
                let mut ui = self.0.ui.lock();
                if let Some(n) = ui.acting.get_mut(self.1) {
                    *n = (n.0 - 1, n.1 - self.2);
                    if n.0 == 0 {
                        ui.acting.remove(self.1);
                    }
                }
            }
            self.0.release(self.1);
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
    let r = a.extensions.host.call(a, ext, &e.dir.join(manifest::COMPONENT), call).await;
    r.map_err(|f| CommandError::Failed { reason: why(f).arg("name", &e.m.name) })
}

fn why(f: Failure) -> LocalizedText {
    LocalizedText::new(match f {
        Failure::Host => "ext.fault.host",
        Failure::Fault(Fault::BadComponent) => "ext.fault.bad_component",
        Failure::Fault(Fault::MissingImport) => "ext.fault.missing_import",
        Failure::Fault(Fault::TimedOut) => "ext.fault.timed_out",
        Failure::Fault(Fault::OutOfMemory) => "ext.fault.out_of_memory",
        Failure::Fault(Fault::Crashed) => "ext.fault.crashed",
    })
}

/// 통합 검색의 후보 (FR-LAU-048). 고르면 확장에 `select`로 알린다.
pub async fn search(a: &Arc<Agent>, ext: &str, query: &str, limit: usize) -> Vec<ProviderHit> {
    let Some(e) = a.extensions.get(ext).filter(|e| e.m.search && !query.is_empty()) else { return Vec::new() };
    let call = Call::Search { query: query.into(), limit: limit as u32 };
    let mut found = match a.extensions.host.call(a, ext, &e.dir.join(manifest::COMPONENT), call).await {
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
    let store = |f: fn(&Storage, String, Vec<u8>) -> Result<Answer, &'static str>, k: String, v: Vec<u8>| {
        let s = Storage::new(&a.dirs.data.join("extension-data"), &e.m.id, e.m.storage);
        async move { tokio::task::spawn_blocking(move || f(&s, k, v)).await.unwrap_or(Err("io")).map_err(String::from) }
    };
    match ask {
        Ask::StorageGet(k) => store(|s, k, _| Ok(s.get(&k).map_or(Answer::None, Answer::Bytes)), k, vec![]).await,
        Ask::StorageSet(k, v) => store(|s, k, v| s.set(k, v).map(|()| Answer::None), k, v).await,
        Ask::StorageRemove(k) => store(|s, k, _| s.remove(&k).map(|()| Answer::None), k, vec![]).await,
        Ask::Signal(id) => {
            // `ui.*`에는 화면에 보인 내용이 들어 있다.
            if id.starts_with("ui.") || !e.allows(&signal_perm(&id)) {
                return Err(denied());
            }
            Ok(a.manager.env().bus.get(&id).map_or(Answer::None, |v| Answer::Text(v.to_string())))
        }
        Ask::Command { id, args } => {
            let mut inv = Invocation::new(id, Origin::Extension(ext.into()));
            inv.args = args.into_iter().map(|(k, v)| (k, ArgValue::Str(v))).collect();
            let mut r = a.dispatcher.run(inv.clone()).await;
            if matches!(r, Err(CommandError::NeedsConfirmation)) && a.extensions.ui.lock().acting.contains_key(ext) {
                if !page::ask_command(a, &e, &inv).await {
                    return Err(denied());
                }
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
