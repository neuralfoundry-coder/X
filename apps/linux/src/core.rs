//! 코어와 화면 사이: 뷰 모델은 큐로 받아 UI 스레드에서 그리고, 의도는 바로 보낸다.

use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::Arc;

use futures::channel::mpsc::UnboundedSender;
use serde_json::{Value, json};
use x_agent_core::Agent;
use x_core::Origin;
use x_i18n::{Catalog, Lang};
use x_viewmodel::sheet::SheetVm;
use x_viewmodel::*;

pub enum Msg {
    Palette(PaletteVm),
    Hud(HudVm),
    Status(StatusItemsVm),
    Panel(PanelVm),
    Settings(SettingsVm),
    SafeMode(SafeModeVm),
    Request(ShellRequest),
    View(String, Value),
    Tray(crate::tray::Event),
}

/// 임의 스레드에서 불린다. 큐에 넣기만 한다.
pub struct Sink(pub UnboundedSender<Msg>);

impl Sink {
    fn send(&self, m: Msg) {
        let _ = self.0.unbounded_send(m);
    }
}

impl ShellSink for Sink {
    fn palette(&self, vm: PaletteVm) {
        self.send(Msg::Palette(vm));
    }
    fn hud(&self, vm: HudVm) {
        self.send(Msg::Hud(vm));
    }
    fn status_items(&self, vm: StatusItemsVm) {
        self.send(Msg::Status(vm));
    }
    fn panel(&self, vm: PanelVm) {
        self.send(Msg::Panel(vm));
    }
    fn settings(&self, vm: SettingsVm) {
        self.send(Msg::Settings(vm));
    }
    fn safe_mode(&self, vm: SafeModeVm) {
        self.send(Msg::SafeMode(vm));
    }
    fn request(&self, r: ShellRequest) {
        self.send(Msg::Request(r));
    }
    fn view(&self, kind: &str, vm: Value) {
        self.send(Msg::View(kind.into(), vm));
    }
}

/// 의도를 보내는 손잡이. 코어가 뜨기 전이거나 뜨지 못했으면 아무것도 하지 않는다.
#[derive(Clone, Default)]
pub struct Core(Rc<OnceCell<Arc<Agent>>>);

impl Core {
    pub fn set(&self, a: Arc<Agent>) {
        let _ = self.0.set(a);
    }

    pub fn invoke(&self, command: &str, args: Value, origin: Origin) {
        self.call(command, args, origin, false);
    }

    /// 사용자가 이미 확인한 커맨드.
    pub fn confirmed(&self, command: &str, origin: Origin) {
        self.call(command, json!({}), origin, true);
    }

    fn call(&self, command: &str, args: Value, origin: Origin, confirmed: bool) {
        if let Some(a) = self.0.get().filter(|_| !command.is_empty()) {
            a.invoke(command, args, origin, confirmed);
        }
    }

    /// 인자가 JSON 문자열로 온 커맨드.
    pub fn invoke_json(&self, command: &str, args: &str, origin: Origin) {
        self.invoke(command, serde_json::from_str(args).unwrap_or_else(|_| json!({})), origin);
    }

    pub fn palette(&self, i: PaletteIntent) {
        if let (Some(a), Ok(v)) = (self.0.get(), serde_json::to_value(i)) {
            a.palette_intent(v);
        }
    }

    pub fn settings(&self, i: SettingsIntent) {
        if let Ok(v) = serde_json::to_value(i) {
            self.settings_raw(v);
        }
    }

    pub fn settings_raw(&self, v: Value) {
        if let Some(a) = self.0.get() {
            a.settings_intent(v);
        }
    }

    /// 모듈 화면의 의도 (압축, 캡처).
    pub fn module(&self, module: &str, surface: &str, v: Value) {
        if let Some(a) = self.0.get() {
            a.module_intent(module, surface, v);
        }
    }

    pub fn panel(&self, visible: bool) {
        if let Some(a) = self.0.get() {
            a.panel(visible);
        }
    }

    pub fn sheet(&self, vm: &SheetVm, id: &str, value: &str) {
        self.invoke(&vm.command, json!({"sheet": vm.id, "id": id, "value": value}), Origin::Panel);
    }

    pub fn text(&self, key: &str) -> String {
        match self.0.get() {
            Some(a) => a.localizer().text(key),
            None => Catalog::builtin().text(Lang::En, key),
        }
    }

    pub fn shutdown(&self) {
        if let Some(a) = self.0.get() {
            a.shutdown();
        }
    }
}
