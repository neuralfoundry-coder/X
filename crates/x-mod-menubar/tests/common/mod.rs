//! 가짜 PAL 위에서 모듈을 띄우는 환경. 설정 쓰기(`settings.config.set`)를 흉내 내 다시 모듈에 알린다.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use x_core::accounting::Accounting;
use x_core::bus::SignalBus;
use x_core::manager::InputService;
use x_core::scheduler::Scheduler;
use x_core::store::{Ledger, LedgerEntry, MemoryStore};
use x_core::tasks::TaskSet;
use x_core::*;
use x_i18n::{Catalog, Lang};
use x_mod_menubar::MenubarModule;
use x_pal_fake::{Fake, Profile};
use x_viewmodel::*;

#[derive(Default)]
pub struct Rec {
    pub huds: Mutex<Vec<HudVm>>,
    pub views: Mutex<Vec<(String, Value)>>,
    pub requests: Mutex<Vec<ShellRequest>>,
}

impl ShellSink for Rec {
    fn palette(&self, _: PaletteVm) {}
    fn hud(&self, vm: HudVm) {
        self.huds.lock().push(vm);
    }
    fn status_items(&self, _: StatusItemsVm) {}
    fn panel(&self, _: PanelVm) {}
    fn settings(&self, _: SettingsVm) {}
    fn safe_mode(&self, _: SafeModeVm) {}
    fn request(&self, r: ShellRequest) {
        self.requests.lock().push(r);
    }
    fn view(&self, kind: &str, vm: Value) {
        self.views.lock().push((kind.into(), vm));
    }
}

pub struct NoCatalog;
impl CommandCatalog for NoCatalog {
    fn entries(&self) -> Vec<CommandEntry> {
        Vec::new()
    }
}

/// 설정 파일과 프리셋 저장을 맡는 코어 흉내.
#[derive(Default)]
pub struct Core {
    pub config: Mutex<toml::Table>,
    pub presets: Mutex<Vec<ArgValues>>,
    pub instance: OnceLock<Arc<dyn ModuleInstance>>,
}

#[async_trait]
impl Invoker for Core {
    async fn invoke(&self, inv: Invocation) -> Result<Outcome, CommandError> {
        assert_eq!(inv.origin, Origin::Internal);
        match inv.command.as_str() {
            "settings.config.set" => {
                let v: toml::Table = toml::from_str(&format!("v = {}", inv.str_arg("value").unwrap())).unwrap();
                set(&mut self.config.lock(), inv.str_arg("key").unwrap(), v["v"].clone());
                let cfg = toml::Value::Table(self.config.lock()["menubar"].as_table().unwrap().clone());
                if let Some(i) = self.instance.get() {
                    i.on_config_changed(&cfg).await.unwrap();
                }
            }
            "settings.preset.bind" => self.presets.lock().push(inv.args),
            other => return Err(CommandError::UnknownCommand(other.into())),
        }
        Ok(Outcome { status: OutcomeStatus::Done, result: None, message: None, undoable: false, undo_token: None })
    }
}

fn set(t: &mut toml::Table, key: &str, v: toml::Value) {
    match key.split_once('.') {
        Some((h, rest)) => {
            let sub = t.entry(h).or_insert_with(|| toml::Value::Table(toml::Table::new()));
            set(sub.as_table_mut().unwrap(), rest, v)
        }
        None => {
            t.insert(key.into(), v);
        }
    }
}

/// 장부 쓰기 실패를 흉내 낸다.
pub struct FailLedger;
impl Ledger for FailLedger {
    fn record(&self, _: &str, _: &str, _: Value) -> Result<(), String> {
        Err("disk full".into())
    }
    fn entries(&self, _: &str) -> Vec<LedgerEntry> {
        Vec::new()
    }
    fn all(&self) -> Vec<LedgerEntry> {
        Vec::new()
    }
    fn clear(&self, _: &str, _: &str) {}
}

pub struct T {
    pub fake: Fake,
    pub store: Arc<MemoryStore>,
    pub rec: Arc<Rec>,
    pub core: Arc<Core>,
    pub bus: SignalBus,
    pub m: Arc<dyn ModuleInstance>,
}

pub fn table(verified: bool) -> Value {
    let entries = if verified {
        json!([{ "backend": "fake", "min": [27, 2, 1], "max": [27, 2, 1], "builds": ["26B131"] }])
    } else {
        json!([])
    };
    json!({ "version": 9, "entries": entries })
}

pub fn fake() -> Fake {
    let f = Fake::new(Profile::Macos);
    f.set_bar_items(&[
        ("com.a", "0", "가"),
        ("com.vpn", "0", "사내 VPN"),
        ("com.mic", "0", "마이크"),
        ("com.clock", "0", "시계"),
    ]);
    f.bar(|b| b.items[3].locked = true);
    f
}

pub struct Opts {
    pub config: &'static str,
    pub consent: bool,
    pub verified: bool,
    pub store: Option<Arc<MemoryStore>>,
    pub ledger: Option<Arc<dyn Ledger>>,
}

impl Default for Opts {
    fn default() -> Self {
        Self { config: "", consent: true, verified: true, store: None, ledger: None }
    }
}

pub async fn start(fake: &Fake, o: Opts) -> T {
    use x_core::store::StateStore;
    let store = o.store.unwrap_or_default();
    if o.consent {
        store.set("menubar", "consent_manage", json!(true));
    }
    let rt = tokio::runtime::Handle::current();
    let (rec, core) = (Arc::new(Rec::default()), Arc::new(Core::default()));
    let cfg: toml::Table = toml::from_str(o.config).unwrap();
    core.config.lock().insert("menubar".into(), toml::Value::Table(cfg.clone()));
    let platform = fake.platform();
    let bus = SignalBus::new();
    bus.set("compat.menubar.table", table(o.verified));
    let env = ModuleEnv {
        input: InputService::new(platform.input.clone()),
        platform,
        bus: bus.clone(),
        scheduler: Scheduler::start(&rt),
        ledger: o.ledger.unwrap_or_else(|| store.clone()),
        state: store.clone(),
        shell: rec.clone(),
        localizer: Arc::new(Localizer::new(Catalog::builtin(), Lang::Ko)),
        data_dir: PathBuf::from("/nonexistent"),
        cache_dir: PathBuf::from("/nonexistent"),
        accounting: Accounting::new(),
        invoker: core.clone(),
        commands: Arc::new(NoCatalog),
        runtime: rt.clone(),
    };
    let account = env.accounting.account("menubar");
    let ctx = ModuleContext {
        id: "menubar",
        tasks: TaskSet::new("menubar", Arc::new(|m, p| panic!("{m} 모듈 패닉: {p}")), account.clone(), rt),
        env,
        config: toml::Value::Table(cfg),
        account,
    };
    let m = MenubarModule.start(ctx).await.unwrap();
    let _ = core.instance.set(m.clone());
    T { fake: fake.clone(), store, rec, core, bus, m }
}

/// 다른 앱 항목 관리가 켜진 구역 모드.
pub const SECTIONS: &str = r#"
manage_others = true
mode = "sections"
bar = { use = "never" }
items = [
  { app = "com.vpn", item = "0", section = "hidden" },
  { app = "com.mic", item = "0", section = "always-hidden" },
]
"#;

impl T {
    pub async fn run(&self, id: &str, args: &[(&str, Value)]) -> CmdResult {
        self.run_from(id, args, Origin::Hotkey).await
    }

    pub async fn run_from(&self, id: &str, args: &[(&str, Value)], o: Origin) -> CmdResult {
        let mut inv = Invocation::new(id, o);
        for (k, v) in args {
            inv.args.insert(k.to_string(), serde_json::from_value(v.clone()).unwrap());
        }
        self.m.handle(inv).await
    }

    pub async fn set(&self, key: &str, value: &str) {
        let inv = Invocation::new("settings.config.set", Origin::Internal)
            .with_arg("key", ArgValue::Str(key.into()))
            .with_arg("value", ArgValue::Str(value.into()));
        self.core.invoke(inv).await.unwrap();
    }

    pub async fn intent(&self, surface: &str, v: Value) {
        self.m.on_intent(surface, v).await;
    }

    pub fn signal(&self, id: &str) -> Value {
        self.bus.get(id).unwrap_or(Value::Null)
    }

    pub fn state(&self) -> String {
        self.signal("menubar.backend.state").as_str().unwrap_or("").into()
    }

    pub fn view(&self, kind: &str) -> Value {
        self.rec.views.lock().iter().rev().find(|(k, _)| k == kind).map(|(_, v)| v.clone()).unwrap_or(Value::Null)
    }

    pub fn visible(&self) -> Vec<String> {
        self.fake.bar_visible()
    }

    pub fn shows(&self, app: &str) -> bool {
        self.visible().iter().any(|k| k.starts_with(app))
    }

    pub fn has_hud(&self, part: &str) -> bool {
        self.rec.huds.lock().iter().any(|h| h.text.contains(part))
    }

    /// 조건이 될 때까지 기다린다. 가짜 PAL 호출이 블로킹 풀을 거치므로 실제 시간을 쓴다.
    pub async fn until(&self, what: &str, f: impl Fn(&T) -> bool) {
        for _ in 0..400 {
            if f(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("시간 초과: {what}");
    }
}
